//! Single-turn Codex App Server execution bound to an active `executions` row.
use super::*;
use crate::{blueprint::Settings, codex, ids};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::time::Duration;

#[derive(Clone)]
struct Job {
    run_id: String,
    container_name: String,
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
        let row: Option<(String, String, String, String, String, i64, String)> = tx
            .query_row(
                "SELECT i.container_name, r.engine_type, r.engine_executable, i.runtime_settings,
                        e.state, e.deadline, i.state
                 FROM executions e
                 JOIN instances i ON i.instance_id = e.instance_id
                 JOIN revision_cache r ON r.revision_id = i.revision_id
                 WHERE e.run_id = ?1 AND e.token_delivered_at IS NOT NULL",
                [&run_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()
            .map_err(|_| Problem::internal())?;
        let Some((
            container_name,
            engine_type,
            engine_executable,
            settings_json,
            exec_state,
            deadline,
            inst_state,
        )) = row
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
        let model = input
            .model
            .or(settings.llm.model)
            .filter(|m| !m.trim().is_empty() && m.len() <= 128 && !m.chars().any(char::is_control))
            .ok_or_else(|| Problem::validation("缺少有效的 model 参数"))?;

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
            },
            model,
        )
    };

    tokio::spawn(async move {
        let result = execute(&state, &job, &model, &input.goal).await;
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
    model: &str,
    goal: &str,
) -> Result<String, &'static str> {
    check_active(state, &job.run_id)?;
    let driver = state.driver.clone();
    let cname = job.container_name.clone();
    let rid = job.run_id.clone();
    let root = tokio::task::spawn_blocking(move || driver.start_codex(&cname, &rid))
        .await
        .map_err(|_| "Codex service start failed")?
        .map_err(|_| "Codex service start failed")?;
    let sock = PathBuf::from(format!("run/ac-{}/rpc.sock", job.run_id));
    let work = codex::execute(&root, &sock, "/workspace", model, goal);
    tokio::pin!(work);
    let mut poll = tokio::time::interval(Duration::from_millis(250));
    loop {
        tokio::select! {
            res = &mut work => return res,
            _ = poll.tick() => {
                check_active(state, &job.run_id)?;
                let driver = state.driver.clone();
                let cname = job.container_name.clone();
                let rid = job.run_id.clone();
                if let Ok(Some(reason)) = tokio::task::spawn_blocking(move || driver.codex_exit(&cname, &rid)).await {
                    return Err(reason);
                }
            }
        }
    }
}

async fn finish(state: Arc<NodeApp>, job: Job, result: Result<String, &'static str>) {
    let driver = state.driver.clone();
    let cname = job.container_name.clone();
    let rid = job.run_id.clone();
    let stopped = tokio::task::spawn_blocking(move || driver.stop_codex(&cname, &rid)).await;
    if !matches!(stopped, Ok(Ok(()))) {
        eprintln!("failed to stop codex unit for {}", job.run_id);
        return;
    }
    let token_driver = state.driver.clone();
    let cname = job.container_name.clone();
    let rid = job.run_id.clone();
    let removed =
        tokio::task::spawn_blocking(move || token_driver.remove_run_token(&cname, &rid)).await;

    if let Ok(db) = state.db.lock() {
        if matches!(removed, Ok(Ok(()))) {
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
