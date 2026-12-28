//! Engine-agnostic single-turn execution bound to an active `executions` row.
use super::*;
use crate::{
    blueprint::{LlmMode, Settings},
    engine::{AgentEngine, TurnRequest},
    ids,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::time::Duration;

struct TurnRow {
    container_name: String,
    tenant_id: String,
    engine_type: String,
    engine_executable: String,
    settings_json: String,
    exec_state: String,
    deadline: i64,
    inst_state: String,
    token_delivered: bool,
    instance_id: String,
    storage_key: String,
}

#[derive(Clone)]
struct Job {
    engine: Arc<dyn AgentEngine>,
    request: TurnRequest,
    has_run_token: bool,
    instance_id: String,
    storage_key: String,
}

pub(super) async fn submit(
    State(state): State<Arc<NodeApp>>,
    RoutePath(run_id): RoutePath<String>,
    headers: HeaderMap,
    Json(input): Json<TurnInput>,
) -> Result<StatusCode, Problem> {
    authorize(&headers, &state)?;
    if !ids::valid_run_id(&run_id) {
        return Err(Problem::validation("runId 无效"));
    }
    if input.goal.trim().is_empty() || input.goal.len() > 128 * 1024 {
        return Err(Problem::validation("goal 必须非空且不超过 128 KiB"));
    }

    let job = {
        let mut db = lock_db(&state)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| Problem::internal())?;
        let row: Option<TurnRow> = tx
            .query_row(
                "SELECT i.container_name, i.tenant_id, r.engine_type, r.engine_executable,
                        i.runtime_settings, e.state, e.deadline, i.state,
                        e.token_delivered_at IS NOT NULL, i.instance_id, i.storage_key
                 FROM executions e
                 JOIN instances i ON i.instance_id = e.instance_id
                 JOIN revision_cache r ON r.revision_id = i.revision_id
                 WHERE e.run_id = ?1",
                [&run_id],
                |r| {
                    Ok(TurnRow {
                        container_name: r.get(0)?,
                        tenant_id: r.get(1)?,
                        engine_type: r.get(2)?,
                        engine_executable: r.get(3)?,
                        settings_json: r.get(4)?,
                        exec_state: r.get(5)?,
                        deadline: r.get(6)?,
                        inst_state: r.get(7)?,
                        token_delivered: r.get(8)?,
                        instance_id: r.get(9)?,
                        storage_key: r.get(10)?,
                    })
                },
            )
            .optional()
            .map_err(|_| Problem::internal())?;
        let Some(TurnRow {
            container_name,
            tenant_id,
            engine_type,
            engine_executable,
            settings_json,
            exec_state,
            deadline,
            inst_state,
            token_delivered,
            instance_id,
            storage_key,
        }) = row
        else {
            return Err(Problem::not_found("执行不存在或凭证尚未投递"));
        };
        if inst_state != "running" || deadline <= ids::now_secs() {
            return Err(Problem::conflict("容器未运行或执行租约已过期"));
        }
        if exec_state != "leased" {
            return Err(Problem::conflict("当前执行已有回合运行或已结束"));
        }
        let engine = state
            .engines
            .resolve(&engine_type, &engine_executable)
            .map_err(Problem::validation)?;
        let settings: Settings =
            serde_json::from_str(&settings_json).map_err(|_| Problem::internal())?;
        if settings.llm.mode == LlmMode::Gateway && !token_delivered {
            return Err(Problem::not_found("执行不存在或凭证尚未投递"));
        }
        let shared_instance = settings.instance_policy.max_concurrent_tasks > 1;
        let override_model = scheduler::validate_optional_model(input.model.as_deref())
            .map_err(Problem::validation)?;
        //chose LLM stream
        let (model, has_run_token) = match settings.llm.mode {
            LlmMode::Gateway => {
                let model = override_model
                    .or(settings.llm.model)
                    .ok_or_else(|| Problem::validation("缺少有效的 model 参数"))?;
                (Some(model), true)
            }
            LlmMode::Runtime => {
                let cred_default_model =
                    if let Some(cred_id) = settings.llm.credential_ref.as_deref() {
                        scheduler::resolve_llm_credential(&tx, &tenant_id, cred_id)
                            .map_err(Problem::from_failure)?
                            .and_then(|c| c.default_model)
                    } else {
                        None
                    };
                let model = override_model
                    .or(settings.llm.model)
                    .or(cred_default_model)
                    .ok_or_else(|| Problem::validation("缺少有效的 model 参数"))?;
                (Some(model), false)
            }
            LlmMode::Builtin => (override_model.or(settings.llm.model), false),
        };

        let continuity = crate::session::Continuity::load(
            &tx,
            &run_id,
            &container_name,
            state.instance_root.as_deref(),
        )?;
        tx.execute(
            "UPDATE executions
             SET state = 'executing', turn_status = 'running', turn_goal = ?1, turn_model = ?2,
                 started_at = unixepoch()
             WHERE run_id = ?3 AND state = 'leased'",
            params![&input.goal, &model, &run_id],
        )
        .map_err(|_| Problem::internal())?;
        tx.commit().map_err(|_| Problem::internal())?;
        Job {
            engine,
            request: TurnRequest {
                continuity,
                run_id,
                container_name,
                executable: engine_executable,
                llm_mode: settings.llm.mode,
                model,
                goal: input.goal,
                shared_instance,
            },
            has_run_token,
            instance_id,
            storage_key,
        }
    };

    tokio::spawn(async move {
        eprintln!("agent_turn run={} stage=prepare", job.request.run_id);
        let result = execute(&state, &job).await;
        finish(state, job, result).await;
    });
    Ok(StatusCode::ACCEPTED)
}

pub(super) fn recover(db: &Connection, instance_root: Option<&Path>) -> rusqlite::Result<()> {
    let mut stmt = db.prepare(
        "SELECT e.run_id, i.storage_key
         FROM executions e
         JOIN instances i ON i.instance_id = e.instance_id
         WHERE e.state IN ('executing', 'stopping')",
    )?;
    let inflight = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);

    for (run_id, storage_key) in inflight {
        let orphan_published = instance_root.is_some_and(|root| {
            root.join("workspaces")
                .join(&storage_key)
                .join("published")
                .join(&run_id)
                .exists()
        });
        let err_msg = if orphan_published {
            eprintln!(
                "WARN: reconcile run {run_id}: published directory existed before SQLite commit; marking interrupted"
            );
            "node agent restarted after artifact directory publication before commit; reconcile run directory"
        } else {
            "node agent restarted during execution"
        };
        db.execute(
            "UPDATE executions
             SET state = 'ended', outcome = 'interrupted', turn_status = 'interrupted',
                 error = ?1, artifacts_json = '[]', ended_at = unixepoch()
             WHERE run_id = ?2 AND state IN ('executing', 'stopping')",
            params![err_msg, run_id],
        )?;
    }
    Ok(())
}

fn check_active(state: &NodeApp, run_id: &str) -> Result<(), &'static str> {
    let db = state.db.lock().map_err(|_| "storage")?;
    let (active, valid): (bool, bool) = db
        .query_row(
            "SELECT state = 'executing', deadline > unixepoch() FROM executions WHERE run_id = ?1",
            [run_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(|_| "storage")?;
    if !active {
        Err("cancelled")
    } else if !valid {
        Err("expired")
    } else {
        Ok(())
    }
}

async fn execute(state: &NodeApp, job: &Job) -> Result<(String, bool), String> {
    check_active(state, &job.request.run_id).map_err(str::to_owned)?;
    let driver = state.driver.clone();
    let mut request = job.request.clone();
    let name = request.container_name.clone();
    let run_id = request.run_id.clone();
    let artifact_output =
        tokio::task::spawn_blocking(move || driver.prepare_artifact_output(&name, &run_id))
            .await
            .map_err(|_| "artifact directory preparation interrupted".to_owned())?
            .map_err(|err| format!("artifact directory preparation failed: {err}"))?;
    if let Some(path) = &artifact_output {
        request.goal = format!(
            "Only the current Run delivery path applies. Workspace input files are under /workspace/shared. Place completed deliverables as regular files directly in {path}. The runtime publishes files from that directory automatically after a successful turn. Keep intermediate files elsewhere.\n\n{}",
            request.goal
        );
    }
    check_active(state, &request.run_id).map_err(str::to_owned)?;
    let (abort_tx, abort_rx) = tokio::sync::watch::channel(false);
    let work = job.engine.execute_turn(&state.driver, &request, abort_rx);
    tokio::pin!(work);
    let mut poll = tokio::time::interval(Duration::from_millis(250));
    loop {
        tokio::select! {
            res = &mut work => return res.map(|output| (output, artifact_output.is_some())),
            _ = poll.tick() => {
                if let Err(reason) = check_active(state, &job.request.run_id) {
                    let _ = abort_tx.send(true);
                    let _ = tokio::time::timeout(Duration::from_secs(5), &mut work).await;
                    return Err(reason.to_owned());
                }
            }
        }
    }
}

async fn finish(state: Arc<NodeApp>, job: Job, result: Result<(String, bool), String>) {
    let handle = job.request.handle();
    eprintln!(
        "agent_turn run={} stage=cleanup engine_ok={}",
        handle.run_id,
        result.is_ok()
    );
    if let Err(err) = job.engine.cleanup_turn(&state.driver, &handle).await {
        eprintln!(
            "failed to clean up engine turn for {}: {err}",
            handle.run_id
        );
        return;
    }
    eprintln!("agent_turn run={} stage=token_cleanup", handle.run_id);
    let removed = if job.has_run_token {
        let token_driver = state.driver.clone();
        let cname = handle.container_name.clone();
        let rid = handle.run_id.clone();
        matches!(
            tokio::task::spawn_blocking(move || token_driver.remove_run_token(&cname, &rid)).await,
            Ok(Ok(()))
        )
    } else {
        false
    };

    eprintln!("agent_turn run={} stage=artifacts", handle.run_id);
    let staged = if matches!(&result, Ok((_, true))) {
        let root = state.instance_root.clone();
        let name = handle.container_name.clone();
        let run_id = handle.run_id.clone();
        let instance_id = job.instance_id;
        let storage_key = job.storage_key;
        if let Err(reason) = check_active(&state, &handle.run_id) {
            Err(reason.to_owned())
        } else {
            tokio::task::spawn_blocking(move || {
                let root = root.ok_or_else(|| std::io::Error::other("missing instance root"))?;
                crate::artifact_publish::stage_run(
                    &root,
                    &instance_id,
                    &storage_key,
                    &name,
                    &run_id,
                )
            })
            .await
            .map_err(|_| "artifact collection interrupted".to_owned())
            .and_then(|result| result.map_err(|err| format!("artifact collection failed: {err}")))
        }
    } else {
        Ok(None)
    };

    if let Ok(db) = state.db.lock() {
        if removed {
            let _ = scheduler::mark_token_removed(&db, &handle.run_id);
        }
        let current: Option<String> = db
            .query_row(
                "SELECT CASE WHEN state='executing' AND deadline<=unixepoch() THEN 'expired' ELSE state END FROM executions WHERE run_id = ?1",
                [&handle.run_id],
                |r| r.get(0),
            )
            .ok();
        let mut artifacts_json = String::from("[]");
        let mut result = result.map(|(text, _)| text);
        if current.as_deref() == Some("executing") {
            result = result.and_then(|text| {
                if let Some(staged) = staged? {
                    let artifacts = staged
                        .commit()
                        .map_err(|err| format!("artifact publication failed: {err}"))?;
                    artifacts_json = serde_json::to_string(&artifacts)
                        .map_err(|err| format!("artifact manifest failed: {err}"))?;
                }
                Ok(text)
            });
        }
        let (status, output, error) = match (current.as_deref(), result) {
            (Some("expired"), _) => ("expired", None, Some("execution lease expired".to_owned())),
            (Some("stopping"), _) => ("cancelled", None, None),
            (_, Err(ref err)) if err == "cancelled" => ("cancelled", None, None),
            (_, Err(ref err)) if err == "expired" => {
                ("expired", None, Some("execution lease expired".to_owned()))
            }
            (_, Ok(text)) => ("succeeded", Some(text), None),
            (_, Err(err)) => ("failed", None, Some(err)),
        };
        eprintln!(
            "agent_turn run={} stage=commit outcome={status}",
            handle.run_id
        );
        let persist = (|| -> rusqlite::Result<()> {
            let tx = db.unchecked_transaction()?;
            let updated = tx.execute(
                "UPDATE executions
             SET state = 'ended', outcome = ?1, turn_status = ?1,
                 output = ?2, error = ?3, ended_at = unixepoch(), artifacts_json = ?5
             WHERE run_id = ?4 AND ended_at IS NULL",
                params![status, output, error, handle.run_id, artifacts_json],
            )?;
            if updated == 1
                && status == "succeeded"
                && let Some(c) = &job.request.continuity
            {
                c.commit(&tx)?;
            }
            tx.commit()
        })();
        if let Err(err) = persist {
            eprintln!(
                "failed to record terminal state for {}: {err}",
                handle.run_id
            );
        }
    }
    state.outbox_notify.notify_one();
    state.cleanup.notify_one();
}
