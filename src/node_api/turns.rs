//! Single-turn Codex App Server execution bound to an active `executions` row.
use super::*;
use crate::{
    blueprint::{LlmMode, Settings},
    codex, ids,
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
}

#[derive(Clone)]
struct Job {
    run_id: String,
    container_name: String,
    has_run_token: bool,
    shared_codex: bool,
    model_provider: Option<&'static str>,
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

    let (job, model) = {
        let mut db = lock_db(&state)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| Problem::internal())?;
        let row: Option<TurnRow> = tx
            .query_row(
                "SELECT i.container_name, i.tenant_id, r.engine_type, r.engine_executable,
                        i.runtime_settings, e.state, e.deadline, i.state,
                        e.token_delivered_at IS NOT NULL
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
        if engine_type != "codex" || engine_executable != "codex" {
            return Err(Problem::validation("当前角色包不是 Codex 引擎"));
        }
        let settings: Settings =
            serde_json::from_str(&settings_json).map_err(|_| Problem::internal())?;
        if settings.llm.mode == LlmMode::Gateway && !token_delivered {
            return Err(Problem::not_found("执行不存在或凭证尚未投递"));
        }
        let shared_codex = settings.instance_policy.max_concurrent_tasks > 1;
        let override_model = scheduler::validate_optional_model(input.model.as_deref())
            .map_err(Problem::validation)?;
        // chose the actual LLM mode
        let (model, model_provider, has_run_token) = match settings.llm.mode {
            LlmMode::Gateway => {
                let model = override_model
                    .or(settings.llm.model)
                    .ok_or_else(|| Problem::validation("缺少有效的 model 参数"))?;
                (Some(model), Some("cluster"), true)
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
                (Some(model), Some("runtime"), false)
            }
            LlmMode::Builtin => (override_model.or(settings.llm.model), None, false),
        };

        tx.execute(
            "UPDATE executions
             SET state = 'executing', turn_status = 'running', turn_goal = ?1, turn_model = ?2,
                 started_at = unixepoch()
             WHERE run_id = ?3 AND state = 'leased'",
            params![&input.goal, &model, &run_id],
        )
        .map_err(|_| Problem::internal())?;
        tx.commit().map_err(|_| Problem::internal())?;
        (
            Job {
                run_id,
                container_name,
                has_run_token,
                shared_codex,
                model_provider,
            },
            model,
        )
    };

    tokio::spawn(async move {
        let result = execute(&state, &job, model.as_deref(), &input.goal).await;
        finish(state, job, result).await;
    });
    Ok(StatusCode::ACCEPTED)
}

pub(super) fn recover(db: &Connection) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE executions
         SET state = 'ended', outcome = 'interrupted', turn_status = 'interrupted',
             error = 'node agent restarted during execution', ended_at = unixepoch()
         WHERE state IN ('executing', 'stopping')",
        [],
    )?;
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

async fn execute(
    state: &NodeApp,
    job: &Job,
    model: Option<&str>,
    goal: &str,
) -> Result<String, &'static str> {
    check_active(state, &job.run_id)?;
    let driver = state.driver.clone();
    let cname = job.container_name.clone();
    let rid = job.run_id.clone();
    let shared = job.shared_codex;
    let root = tokio::task::spawn_blocking(move || driver.start_codex(&cname, &rid, shared))
        .await
        .map_err(|_| "Codex service start failed")?
        .map_err(|_| "Codex service start failed")?;
    let bearer_token = if shared && job.has_run_token {
        let driver = state.driver.clone();
        let cname = job.container_name.clone();
        let rid = job.run_id.clone();
        Some(
            tokio::task::spawn_blocking(move || driver.read_run_token(&cname, &rid))
                .await
                .map_err(|_| "failed to read Run JWT")?
                .map_err(|_| "failed to read Run JWT")?,
        )
    } else {
        None
    };
    let sock = if shared {
        PathBuf::from("run/ac-shared/rpc.sock")
    } else {
        PathBuf::from(format!("run/ac-{}/rpc.sock", job.run_id))
    };
    let cwd = if shared {
        format!("/workspace/runs/{}", job.run_id)
    } else {
        "/workspace".to_owned()
    };
    let (abort_tx, abort_rx) = tokio::sync::watch::channel(false);
    let work = codex::execute_session(
        codex::Session {
            root: &root,
            path: &sock,
            cwd: &cwd,
            model,
            model_provider: job.model_provider,
            bearer_token: bearer_token.as_deref(),
            shared,
            goal,
        },
        abort_rx,
    );
    tokio::pin!(work);
    let mut poll = tokio::time::interval(Duration::from_millis(250));
    let mut abort_reason: Option<&'static str> = None;
    loop {
        tokio::select! {
            res = &mut work => {
                return match abort_reason {
                    Some(reason) => Err(reason),
                    None => res,
                };
            }
            _ = poll.tick(), if abort_reason.is_none() => {
                if let Err(reason) = check_active(state, &job.run_id) {
                    if shared {
                        abort_reason = Some(reason);
                        let _ = abort_tx.send(true);
                    } else {
                        return Err(reason);
                    }
                } else {
                    let driver = state.driver.clone();
                    let cname = job.container_name.clone();
                    let rid = job.run_id.clone();
                    if let Ok(Some(reason)) = tokio::task::spawn_blocking(move || driver.codex_exit(&cname, &rid, shared)).await {
                        return Err(reason);
                    }
                }
            }
        }
    }
}

async fn finish(state: Arc<NodeApp>, job: Job, result: Result<String, &'static str>) {
    let driver = state.driver.clone();
    let cname = job.container_name.clone();
    let rid = job.run_id.clone();
    let shared = job.shared_codex;
    let stopped =
        tokio::task::spawn_blocking(move || driver.stop_codex(&cname, &rid, shared)).await;
    if !matches!(stopped, Ok(Ok(()))) {
        eprintln!("failed to stop codex unit for {}", job.run_id);
        return;
    }
    let removed = if job.has_run_token {
        let token_driver = state.driver.clone();
        let cname = job.container_name.clone();
        let rid = job.run_id.clone();
        matches!(
            tokio::task::spawn_blocking(move || token_driver.remove_run_token(&cname, &rid)).await,
            Ok(Ok(()))
        )
    } else {
        false
    };

    if let Ok(db) = state.db.lock() {
        if removed {
            let _ = scheduler::mark_token_removed(&db, &job.run_id);
        }
        let current: Option<String> = db
            .query_row(
                "SELECT state FROM executions WHERE run_id = ?1",
                [&job.run_id],
                |r| r.get(0),
            )
            .ok();
        let (status, output, error) = match (current.as_deref(), result) {
            (Some("stopping"), _) | (_, Err("cancelled")) => ("cancelled", None, None),
            (_, Err("expired")) => ("expired", None, Some("execution lease expired")),
            (_, Ok(text)) => ("succeeded", Some(text), None),
            (_, Err(err)) => ("failed", None, Some(err)),
        };
        let _ = db.execute(
            "UPDATE executions
             SET state = 'ended', outcome = ?1, turn_status = ?1,
                 output = ?2, error = ?3, ended_at = unixepoch()
             WHERE run_id = ?4 AND ended_at IS NULL",
            params![status, output, error, job.run_id],
        );
    }
    state.cleanup.notify_one();
}
