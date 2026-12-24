//! ADR 0011: First-class tasks model, dependencies, state machine, events, results, and fencing.
use crate::{account::Principal, ids, problem::Problem};
use axum::http::StatusCode;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ArtifactRef {
    pub revision_id: String,
}

#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateTaskInput {
    pub project_id: i64,
    pub installation_id: String,
    pub title: String,
    pub goal: String,
    #[serde(default)]
    pub acceptance_criteria: Option<serde_json::Value>,
    #[serde(default)]
    pub inputs: Vec<ArtifactRef>,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub rework_of: Option<String>,
    #[serde(default = "default_max_attempts")]
    pub max_attempts: i64,
    #[serde(default = "default_max_duration")]
    pub max_duration_seconds: i64,
}

fn default_max_attempts() -> i64 {
    3
}
fn default_max_duration() -> i64 {
    900
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TaskView {
    pub task_id: String,
    pub project_id: i64,
    pub installation_id: String,
    pub title: String,
    pub goal: String,
    pub acceptance_criteria: Option<serde_json::Value>,
    pub inputs: Vec<ArtifactRef>,
    pub depends_on: Vec<String>,
    pub rework_of: Option<String>,
    pub state: String,
    pub blocked_reason: Option<String>,
    pub verification: String,
    pub acceptance: String,
    pub current_run_id: Option<String>,
    pub attempts: i64,
    pub max_attempts: i64,
    pub max_duration_seconds: i64,
    pub version: i64,
    pub created_by: String,
    pub requested_by: String,
    pub created_at: String,
    pub updated_at: String,
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TaskEventView {
    pub task_id: String,
    pub seq: i64,
    pub run_id: Option<String>,
    #[serde(rename = "type")]
    pub event_type: String,
    pub payload: serde_json::Value,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunView {
    pub run_id: String,
    pub task_id: Option<String>,
    pub generation: i64,
    pub installation_id: String,
    pub instance_id: String,
    pub revision_id: i64,
    pub phase: String,
    pub outcome: Option<String>,
    pub failure_code: Option<String>,
    pub assigned_cidr: Option<String>,
    pub created_at: String,
    pub provisioned_at: Option<String>,
    pub executing_at: Option<String>,
    pub ended_at: Option<String>,
    pub deadline: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TaskResultView {
    pub run_id: String,
    pub completion: String,
    pub summary: String,
    pub outputs: Vec<ArtifactRef>,
    pub self_reported_checks: Option<serde_json::Value>,
    pub open_issues: Option<serde_json::Value>,
    pub created_at: String,
}

#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AcceptanceInput {
    pub decision: String,
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub rework_goal: Option<String>,
}

#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SubmitResultInput {
    pub completion: String,
    pub summary: String,
    #[serde(default)]
    pub outputs: Vec<ArtifactRef>,
    #[serde(default)]
    pub self_reported_checks: Option<serde_json::Value>,
    #[serde(default)]
    pub open_issues: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RunEventInput {
    #[serde(rename = "type")]
    pub event_type: String,
    #[serde(default)]
    pub payload: serde_json::Value,
}

#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HelpRequestInput {
    pub reason: String,
    #[serde(default)]
    pub details: Option<String>,
}

pub fn append_event(
    tx: &Transaction<'_>,
    task_id: &str,
    run_id: Option<&str>,
    event_type: &str,
    payload: serde_json::Value,
) -> Result<i64, Problem> {
    let seq: i64 = tx
        .query_row(
            "SELECT COALESCE(MAX(seq), 0) + 1 FROM task_events WHERE task_id = ?1",
            [task_id],
            |r| r.get(0),
        )
        .map_err(|_| Problem::internal())?;
    let body = serde_json::to_string(&payload).map_err(|_| Problem::internal())?;
    tx.execute(
        "INSERT INTO task_events(task_id, seq, run_id, type, payload, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, unixepoch())",
        params![task_id, seq, run_id, event_type, body],
    )
    .map_err(|_| Problem::internal())?;
    Ok(seq)
}

fn check_no_cycle(tx: &Transaction<'_>, task_id: &str, deps: &[String]) -> Result<(), Problem> {
    let mut visited = HashSet::new();
    let mut queue: VecDeque<String> = deps.iter().cloned().collect();
    while let Some(cur) = queue.pop_front() {
        if cur == task_id {
            return Err(Problem::dependency_cycle());
        }
        if !visited.insert(cur.clone()) {
            continue;
        }
        let mut stmt = tx
            .prepare("SELECT depends_on_task_id FROM task_dependencies WHERE task_id = ?1")
            .map_err(|_| Problem::internal())?;
        let next: Vec<String> = stmt
            .query_map([&cur], |r| r.get(0))
            .map_err(|_| Problem::internal())?
            .collect::<Result<_, _>>()
            .map_err(|_| Problem::internal())?;
        for n in next {
            queue.push_back(n);
        }
    }
    Ok(())
}

pub fn create_task(
    db: &mut Connection,
    principal: &Principal,
    tenant_id: &str,
    created_by_user_id: &str,
    input: &CreateTaskInput,
    idempotency_key: Option<&str>,
    raw_body_hash: Option<&str>,
) -> Result<(StatusCode, TaskView), Problem> {
    let title = input.title.trim();
    if title.is_empty() || title.chars().count() > 256 {
        return Err(Problem::validation("title 必须为 1-256 个字符"));
    }
    if input.goal.len() > 131_072 {
        return Err(Problem::validation("goal 长度不能超过 128 KiB"));
    }
    if input.max_attempts < 1 || input.max_duration_seconds < 1 {
        return Err(Problem::validation("maxAttempts 和 maxDurationSeconds 必须 >= 1"));
    }
    if let (Some(key), Some(hash)) = (idempotency_key, raw_body_hash)
        && let Some(cached) = crate::account::check_idempotency(db, tenant_id, key, hash)?
    {
        let view: TaskView = serde_json::from_str(&cached.body).map_err(|_| Problem::internal())?;
        return Ok((cached.status, view));
    }

    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| Problem::internal())?;

    // Validate project belongs to tenant.
    let project_ok: Option<i64> = tx
        .query_row(
            "SELECT p.id FROM projects p JOIN workspaces w ON w.id = p.workspace_id
             WHERE p.id = ?1 AND w.tenant_id = ?2",
            params![input.project_id, tenant_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| Problem::internal())?;
    if project_ok.is_none() {
        return Err(Problem::not_found("项目不存在"));
    }

    // Validate installation belongs to tenant and is active.
    let inst_status: Option<String> = tx
        .query_row(
            "SELECT status FROM user_agents WHERE id = ?1 AND tenant_id = ?2",
            params![input.installation_id, tenant_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| Problem::internal())?;
    match inst_status.as_deref() {
        None => return Err(Problem::not_found("安装不存在")),
        Some("active") => {}
        Some(_) => {
            return Err(Problem::conflict(
                "installation_inactive",
                "安装不可用",
                "该 Agent 安装已移除",
            ))
        }
    }

    // Validate rework_of belongs to same tenant if specified.
    if let Some(ref rework_id) = input.rework_of {
        let exists: Option<String> = tx
            .query_row(
                "SELECT id FROM tasks_v2 WHERE id = ?1 AND tenant_id = ?2",
                params![rework_id, tenant_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|_| Problem::internal())?;
        if exists.is_none() {
            return Err(Problem::not_found("原任务不存在"));
        }
    }

    let task_id = ids::ulid("tsk_");
    // Validate dependencies belong to the same project and tenant.
    let mut has_unfinished_dep = false;
    for dep in &input.depends_on {
        if dep == &task_id {
            return Err(Problem::dependency_cycle());
        }
        let dep_state: Option<String> = tx
            .query_row(
                "SELECT state FROM tasks_v2 WHERE id = ?1 AND tenant_id = ?2 AND project_id = ?3",
                params![dep, tenant_id, input.project_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|_| Problem::internal())?;
        let Some(state) = dep_state else {
            return Err(Problem::validation(format!("依赖任务 {dep} 不属于该项目")));
        };
        if state != "delivered" {
            has_unfinished_dep = true;
        }
    }
    check_no_cycle(&tx, &task_id, &input.depends_on)?;

    let (initial_state, blocked_reason) = if has_unfinished_dep {
        ("blocked", Some("dependency"))
    } else {
        ("queued", None)
    };
    let ac_json = input
        .acceptance_criteria
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| Problem::internal())?;
    let inputs_json = serde_json::to_string(&input.inputs).map_err(|_| Problem::internal())?;
    let now = ids::now_secs();
    tx.execute(
        "INSERT INTO tasks_v2(
            id, tenant_id, project_id, installation_id, created_by_user_id, requested_by,
            title, goal, acceptance_criteria, inputs, rework_of, state, blocked_reason,
            idempotency_key, request_hash, version, attempts, max_attempts, max_duration_seconds,
            created_at, updated_at
        ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,1,0,?16,?17,?18,?18)",
        params![
            task_id,
            tenant_id,
            input.project_id,
            input.installation_id,
            created_by_user_id,
            principal.requested_by(),
            title,
            input.goal,
            ac_json,
            inputs_json,
            input.rework_of,
            initial_state,
            blocked_reason,
            idempotency_key,
            raw_body_hash,
            input.max_attempts,
            input.max_duration_seconds,
            now,
        ],
    )
    .map_err(|_| Problem::internal())?;
    for dep in &input.depends_on {
        tx.execute(
            "INSERT OR IGNORE INTO task_dependencies(task_id, depends_on_task_id) VALUES (?1, ?2)",
            params![task_id, dep],
        )
        .map_err(|_| Problem::internal())?;
    }
    append_event(
        &tx,
        &task_id,
        None,
        "task.created",
        serde_json::json!({
            "state": initial_state,
            "blockedReason": blocked_reason,
            "installationId": input.installation_id,
        }),
    )?;
    tx.commit().map_err(|_| Problem::internal())?;

    let view = get_task(db, tenant_id, &task_id)?;
    if let (Some(key), Some(hash)) = (idempotency_key, raw_body_hash) {
        let body = serde_json::to_string(&view).map_err(|_| Problem::internal())?;
        crate::account::store_idempotency(db, tenant_id, key, hash, StatusCode::ACCEPTED, &body)?;
    }
    Ok((StatusCode::ACCEPTED, view))
}

fn load_deps(db: &Connection, task_id: &str) -> Result<Vec<String>, Problem> {
    let mut stmt = db
        .prepare("SELECT depends_on_task_id FROM task_dependencies WHERE task_id = ?1 ORDER BY depends_on_task_id")
        .map_err(|_| Problem::internal())?;
    let rows = stmt
        .query_map([task_id], |r| r.get::<_, String>(0))
        .map_err(|_| Problem::internal())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|_| Problem::internal())
}

pub fn get_task(db: &Connection, tenant_id: &str, task_id: &str) -> Result<TaskView, Problem> {
    let row = db
        .query_row(
            "SELECT id, project_id, installation_id, title, goal, acceptance_criteria, inputs,
                    rework_of, state, blocked_reason, verification, acceptance, current_run_id,
                    attempts, max_attempts, max_duration_seconds, version,
                    created_by_user_id, requested_by, created_at, updated_at, finished_at
             FROM tasks_v2 WHERE id = ?1 AND tenant_id = ?2",
            params![task_id, tenant_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, Option<String>>(9)?,
                    r.get::<_, String>(10)?,
                    r.get::<_, String>(11)?,
                    r.get::<_, Option<String>>(12)?,
                    r.get::<_, i64>(13)?,
                    r.get::<_, i64>(14)?,
                    r.get::<_, i64>(15)?,
                    r.get::<_, i64>(16)?,
                    r.get::<_, String>(17)?,
                    r.get::<_, String>(18)?,
                    r.get::<_, i64>(19)?,
                    r.get::<_, i64>(20)?,
                    r.get::<_, Option<i64>>(21)?,
                ))
            },
        )
        .optional()
        .map_err(|_| Problem::internal())?;
    let Some((
        id,
        project_id,
        installation_id,
        title,
        goal,
        ac_raw,
        inputs_raw,
        rework_of,
        state,
        blocked_reason,
        verification,
        acceptance,
        current_run_id,
        attempts,
        max_attempts,
        max_duration_seconds,
        version,
        created_by,
        requested_by,
        created_at,
        updated_at,
        finished_at,
    )) = row
    else {
        return Err(Problem::not_found("任务不存在"));
    };
    let acceptance_criteria = ac_raw.and_then(|s| serde_json::from_str(&s).ok());
    let inputs: Vec<ArtifactRef> = serde_json::from_str(&inputs_raw).unwrap_or_default();
    let depends_on = load_deps(db, &id)?;
    Ok(TaskView {
        task_id: id,
        project_id,
        installation_id,
        title,
        goal,
        acceptance_criteria,
        inputs,
        depends_on,
        rework_of,
        state,
        blocked_reason,
        verification,
        acceptance,
        current_run_id,
        attempts,
        max_attempts,
        max_duration_seconds,
        version,
        created_by,
        requested_by,
        created_at: ids::format_rfc3339(created_at),
        updated_at: ids::format_rfc3339(updated_at),
        finished_at: ids::opt_rfc3339(finished_at),
    })
}

pub fn list_tasks(
    db: &Connection,
    tenant_id: &str,
    project_id: Option<i64>,
    state: Option<&str>,
    installation_id: Option<&str>,
    cursor: Option<&str>,
    limit: i64,
) -> Result<Page<TaskView>, Problem> {
    let limit = limit.clamp(1, 200);
    let cursor_pair: Option<(i64, String)> = if let Some(c) = cursor {
        let bytes = ids::base64url_decode(c).ok_or_else(|| Problem::validation("cursor 无效"))?;
        let s = String::from_utf8(bytes).map_err(|_| Problem::validation("cursor 无效"))?;
        let (ts_s, id_s) = s
            .split_once(':')
            .ok_or_else(|| Problem::validation("cursor 无效"))?;
        let ts = ts_s
            .parse::<i64>()
            .map_err(|_| Problem::validation("cursor 无效"))?;
        Some((ts, id_s.to_owned()))
    } else {
        None
    };

    let fetch_limit = limit + 1;
    let mut sql = String::from(
        "SELECT id, created_at FROM tasks_v2 WHERE tenant_id = ?1",
    );
    let mut values: Vec<rusqlite::types::Value> = vec![tenant_id.to_owned().into()];
    if let Some(pid) = project_id {
        values.push(pid.into());
        sql.push_str(&format!(" AND project_id = ?{}", values.len()));
    }
    if let Some(st) = state {
        values.push(st.to_owned().into());
        sql.push_str(&format!(" AND state = ?{}", values.len()));
    }
    if let Some(iid) = installation_id {
        values.push(iid.to_owned().into());
        sql.push_str(&format!(" AND installation_id = ?{}", values.len()));
    }
    if let Some((ts, ref cid)) = cursor_pair {
        values.push(ts.into());
        let p_ts = values.len();
        values.push(cid.clone().into());
        let p_id = values.len();
        sql.push_str(&format!(
            " AND (created_at < ?{p_ts} OR (created_at = ?{p_ts} AND id < ?{p_id}))"
        ));
    }
    values.push(fetch_limit.into());
    sql.push_str(&format!(
        " ORDER BY created_at DESC, id DESC LIMIT ?{}",
        values.len()
    ));

    let mut stmt = db.prepare(&sql).map_err(|_| Problem::internal())?;
    let rows: Vec<(String, i64)> = stmt
        .query_map(rusqlite::params_from_iter(values), |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .map_err(|_| Problem::internal())?
        .collect::<Result<_, _>>()
        .map_err(|_| Problem::internal())?;

    let has_more = rows.len() as i64 > limit;
    let slice = if has_more { &rows[..limit as usize] } else { &rows[..] };
    let next_cursor = if has_more {
        slice
            .last()
            .map(|(id, ts)| ids::base64url_encode(format!("{ts}:{id}").as_bytes()))
    } else {
        None
    };
    let mut items = Vec::with_capacity(slice.len());
    for (id, _) in slice {
        items.push(get_task(db, tenant_id, id)?);
    }
    Ok(Page { items, next_cursor })
}

fn check_if_match(current_version: i64, if_match: Option<i64>) -> Result<(), Problem> {
    if let Some(expected) = if_match
        && expected != current_version
    {
        return Err(Problem::precondition_failed(format!(
            "当前版本为 {current_version}，与 If-Match 不一致"
        )));
    }
    Ok(())
}

pub fn cancel_task(
    db: &mut Connection,
    tenant_id: &str,
    task_id: &str,
    if_match: Option<i64>,
) -> Result<TaskView, Problem> {
    let current = get_task(db, tenant_id, task_id)?;
    check_if_match(current.version, if_match)?;
    match current.state.as_str() {
        "cancelled" => return Ok(current),
        "delivered" => {
            return Err(Problem::conflict(
                "task_state_conflict",
                "任务已交付",
                "已交付的任务不能取消",
            ))
        }
        _ => {}
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| Problem::internal())?;
    let now = ids::now_secs();
    if matches!(current.state.as_str(), "queued" | "blocked" | "failed" | "interrupted") {
        let changed = tx
            .execute(
                "UPDATE tasks_v2 SET state = 'cancelled', blocked_reason = NULL, cancel_requested_at = ?1,
                        finished_at = ?1, updated_at = ?1, version = version + 1
                 WHERE id = ?2 AND state = ?3 AND version = ?4",
                params![now, task_id, current.state, current.version],
            )
            .map_err(|_| Problem::internal())?;
        if changed != 1 {
            return Err(Problem::precondition_failed("任务状态已变更，请重试"));
        }
        append_event(
            &tx,
            task_id,
            None,
            "task.state_changed",
            serde_json::json!({ "from": current.state, "to": "cancelled" }),
        )?;
    } else {
        // dispatching / running: record cancellation request; actual transition happens on process exit confirmation.
        let changed = tx
            .execute(
                "UPDATE tasks_v2 SET cancel_requested_at = COALESCE(cancel_requested_at, ?1),
                        updated_at = ?1, version = version + 1
                 WHERE id = ?2 AND state = ?3 AND version = ?4",
                params![now, task_id, current.state, current.version],
            )
            .map_err(|_| Problem::internal())?;
        if changed != 1 {
            return Err(Problem::precondition_failed("任务状态已变更，请重试"));
        }
        append_event(
            &tx,
            task_id,
            current.current_run_id.as_deref(),
            "task.cancel_requested",
            serde_json::json!({ "state": current.state }),
        )?;
    }
    tx.commit().map_err(|_| Problem::internal())?;
    get_task(db, tenant_id, task_id)
}

pub fn retry_task(
    db: &mut Connection,
    tenant_id: &str,
    task_id: &str,
    if_match: Option<i64>,
) -> Result<TaskView, Problem> {
    let current = get_task(db, tenant_id, task_id)?;
    check_if_match(current.version, if_match)?;
    if !matches!(current.state.as_str(), "failed" | "interrupted") {
        return Err(Problem::conflict(
            "task_state_conflict",
            "任务状态不允许重试",
            "只有 failed 或 interrupted 状态的任务可以重试",
        ));
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| Problem::internal())?;
    let now = ids::now_secs();
    let changed = tx
        .execute(
            "UPDATE tasks_v2 SET state = 'queued', blocked_reason = NULL, finished_at = NULL,
                    cancel_requested_at = NULL, updated_at = ?1, version = version + 1
             WHERE id = ?2 AND state = ?3 AND version = ?4",
            params![now, task_id, current.state, current.version],
        )
        .map_err(|_| Problem::internal())?;
    if changed != 1 {
        return Err(Problem::precondition_failed("任务状态已变更，请重试"));
    }
    append_event(
        &tx,
        task_id,
        None,
        "task.state_changed",
        serde_json::json!({ "from": current.state, "to": "queued", "reason": "retry" }),
    )?;
    tx.commit().map_err(|_| Problem::internal())?;
    get_task(db, tenant_id, task_id)
}

pub fn accept_task(
    db: &mut Connection,
    principal: &Principal,
    tenant_id: &str,
    user_id: &str,
    task_id: &str,
    input: &AcceptanceInput,
) -> Result<(TaskView, Option<TaskView>), Problem> {
    if !matches!(input.decision.as_str(), "accepted" | "changes_requested") {
        return Err(Problem::validation("decision 必须为 accepted 或 changes_requested"));
    }
    let current = get_task(db, tenant_id, task_id)?;
    if current.state != "delivered" {
        return Err(Problem::conflict(
            "task_state_conflict",
            "任务尚未交付",
            "只有 delivered 状态的任务可以验收",
        ));
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| Problem::internal())?;
    let now = ids::now_secs();
    tx.execute(
        "UPDATE tasks_v2 SET acceptance = ?1, updated_at = ?2, version = version + 1
         WHERE id = ?3 AND version = ?4",
        params![input.decision, now, task_id, current.version],
    )
    .map_err(|_| Problem::internal())?;
    append_event(
        &tx,
        task_id,
        current.current_run_id.as_deref(),
        "task.acceptance_recorded",
        serde_json::json!({ "decision": input.decision, "comment": input.comment }),
    )?;
    tx.commit().map_err(|_| Problem::internal())?;
    let updated = get_task(db, tenant_id, task_id)?;
    let rework = if input.decision == "changes_requested"
        && let Some(goal) = input.rework_goal.as_deref()
    {
        let (_, rw) = create_task(
            db,
            principal,
            tenant_id,
            user_id,
            &CreateTaskInput {
                project_id: current.project_id,
                installation_id: current.installation_id,
                title: format!("Rework: {}", current.title),
                goal: goal.to_owned(),
                acceptance_criteria: current.acceptance_criteria,
                inputs: current.inputs,
                depends_on: Vec::new(),
                rework_of: Some(current.task_id),
                max_attempts: current.max_attempts,
                max_duration_seconds: current.max_duration_seconds,
            },
            None,
            None,
        )?;
        Some(rw)
    } else {
        None
    };
    Ok((updated, rework))
}

pub fn list_task_events(
    db: &Connection,
    tenant_id: &str,
    task_id: &str,
    after_seq: i64,
    limit: i64,
) -> Result<Vec<TaskEventView>, Problem> {
    // Ensure task belongs to tenant.
    let _ = get_task(db, tenant_id, task_id)?;
    let limit = limit.clamp(1, 200);
    let mut stmt = db
        .prepare(
            "SELECT task_id, seq, run_id, type, payload, created_at
             FROM task_events WHERE task_id = ?1 AND seq > ?2
             ORDER BY seq ASC LIMIT ?3",
        )
        .map_err(|_| Problem::internal())?;
    let rows = stmt
        .query_map(params![task_id, after_seq, limit], |r| {
            let payload_raw: String = r.get(4)?;
            let payload = serde_json::from_str(&payload_raw).unwrap_or(serde_json::Value::Null);
            Ok(TaskEventView {
                task_id: r.get(0)?,
                seq: r.get(1)?,
                run_id: r.get(2)?,
                event_type: r.get(3)?,
                payload,
                created_at: ids::format_rfc3339(r.get(5)?),
            })
        })
        .map_err(|_| Problem::internal())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|_| Problem::internal())
}

fn map_phase(run_state: &str, instance_state: Option<&str>) -> String {
    match run_state {
        "reserved" => match instance_state {
            Some("preparing") => "provisioning".into(),
            _ => "issuing".into(),
        },
        "issuing" => "issuing".into(),
        "leased" => "ready".into(),
        "executing" => "executing".into(),
        "stopping" => "stopping".into(),
        "ended" => "ended".into(),
        other => other.into(),
    }
}

pub fn get_run(
    db: &Connection,
    run_id: &str,
    tenant_filter: Option<&str>,
    include_host_details: bool,
) -> Result<RunView, Problem> {
    let row = db
        .query_row(
            "SELECT r.run_id, r.v2_task_id, r.generation, i.agent_id, r.instance_id, r.revision_id,
                    r.state, i.state, r.outcome, r.failure_code, i.assigned_cidr,
                    r.created_at, r.provisioned_at, r.executing_at, r.ended_at, r.deadline,
                    i.container_name, a.tenant_id
             FROM task_runs r
             JOIN agent_instances i ON i.id = r.instance_id
             JOIN user_agents a ON a.id = i.agent_id
             WHERE r.run_id = ?1",
            [run_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<String>>(8)?,
                    r.get::<_, Option<String>>(9)?,
                    r.get::<_, Option<String>>(10)?,
                    r.get::<_, i64>(11)?,
                    r.get::<_, Option<i64>>(12)?,
                    r.get::<_, Option<i64>>(13)?,
                    r.get::<_, Option<i64>>(14)?,
                    r.get::<_, Option<i64>>(15)?,
                    r.get::<_, Option<String>>(16)?,
                    r.get::<_, String>(17)?,
                ))
            },
        )
        .optional()
        .map_err(|_| Problem::internal())?;
    let Some((
        id,
        v2_task_id,
        generation,
        installation_id,
        instance_id,
        revision_id,
        state,
        instance_state,
        outcome,
        failure_code,
        assigned_cidr,
        created_at,
        provisioned_at,
        executing_at,
        ended_at,
        deadline,
        container_name,
        owner_tenant,
    )) = row
    else {
        return Err(Problem::not_found("Run 不存在"));
    };
    if let Some(tf) = tenant_filter
        && tf != owner_tenant
    {
        return Err(Problem::not_found("Run 不存在"));
    }
    Ok(RunView {
        run_id: id,
        task_id: v2_task_id,
        generation,
        installation_id,
        instance_id,
        revision_id,
        phase: map_phase(&state, instance_state.as_deref()),
        outcome,
        failure_code,
        assigned_cidr,
        created_at: ids::format_rfc3339(created_at),
        provisioned_at: ids::opt_rfc3339(provisioned_at),
        executing_at: ids::opt_rfc3339(executing_at),
        ended_at: ids::opt_rfc3339(ended_at),
        deadline: ids::opt_rfc3339(deadline),
        container_name: if include_host_details {
            container_name
        } else {
            None
        },
    })
}

pub fn list_task_runs(
    db: &Connection,
    tenant_id: &str,
    task_id: &str,
) -> Result<Vec<RunView>, Problem> {
    let _ = get_task(db, tenant_id, task_id)?;
    let mut stmt = db
        .prepare("SELECT run_id FROM task_runs WHERE v2_task_id = ?1 ORDER BY generation DESC")
        .map_err(|_| Problem::internal())?;
    let ids_list: Vec<String> = stmt
        .query_map([task_id], |r| r.get(0))
        .map_err(|_| Problem::internal())?
        .collect::<Result<_, _>>()
        .map_err(|_| Problem::internal())?;
    let mut out = Vec::with_capacity(ids_list.len());
    for rid in ids_list {
        out.push(get_run(db, &rid, Some(tenant_id), false)?);
    }
    Ok(out)
}

pub fn list_runs_admin(
    db: &Connection,
    user_id: Option<&str>,
    state: Option<&str>,
    installation_id: Option<&str>,
    limit: i64,
) -> Result<Vec<RunView>, Problem> {
    let limit = limit.clamp(1, 200);
    let mut sql = String::from(
        "SELECT r.run_id FROM task_runs r JOIN agent_instances i ON i.id = r.instance_id WHERE 1=1",
    );
    let mut values: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(u) = user_id {
        values.push(u.to_owned().into());
        sql.push_str(&format!(" AND r.user_id = ?{}", values.len()));
    }
    if let Some(s) = state {
        values.push(s.to_owned().into());
        sql.push_str(&format!(" AND r.state = ?{}", values.len()));
    }
    if let Some(iid) = installation_id {
        values.push(iid.to_owned().into());
        sql.push_str(&format!(" AND i.agent_id = ?{}", values.len()));
    }
    values.push(limit.into());
    sql.push_str(&format!(
        " ORDER BY r.created_at DESC, r.run_id DESC LIMIT ?{}",
        values.len()
    ));
    let mut stmt = db.prepare(&sql).map_err(|_| Problem::internal())?;
    let ids_list: Vec<String> = stmt
        .query_map(rusqlite::params_from_iter(values), |r| r.get(0))
        .map_err(|_| Problem::internal())?
        .collect::<Result<_, _>>()
        .map_err(|_| Problem::internal())?;
    let mut out = Vec::with_capacity(ids_list.len());
    for rid in ids_list {
        out.push(get_run(db, &rid, None, true)?);
    }
    Ok(out)
}

pub fn get_run_result(
    db: &Connection,
    tenant_filter: Option<&str>,
    run_id: &str,
) -> Result<TaskResultView, Problem> {
    // Authorization check via get_run.
    let _ = get_run(db, run_id, tenant_filter, false)?;
    let row = db
        .query_row(
            "SELECT run_id, completion, summary, outputs, self_reported_checks, open_issues, created_at
             FROM task_results WHERE run_id = ?1",
            [run_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, i64>(6)?,
                ))
            },
        )
        .optional()
        .map_err(|_| Problem::internal())?;
    let Some((rid, completion, summary, outputs_raw, checks_raw, issues_raw, created_at)) = row
    else {
        return Err(Problem::not_found("Run 结果不存在"));
    };
    Ok(TaskResultView {
        run_id: rid,
        completion,
        summary,
        outputs: serde_json::from_str(&outputs_raw).unwrap_or_default(),
        self_reported_checks: checks_raw.and_then(|s| serde_json::from_str(&s).ok()),
        open_issues: issues_raw.and_then(|s| serde_json::from_str(&s).ok()),
        created_at: ids::format_rfc3339(created_at),
    })
}

/// Execution plane: submit a Run result with strict generation fencing (ADR 0011).
pub fn submit_run_result(
    db: &mut Connection,
    run_id: &str,
    input: &SubmitResultInput,
) -> Result<TaskResultView, Problem> {
    if !matches!(
        input.completion.as_str(),
        "completed" | "partial" | "blocked" | "failed"
    ) {
        return Err(Problem::validation("completion 值无效"));
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| Problem::internal())?;
    let row: Option<(String, Option<String>, i64)> = tx
        .query_row(
            "SELECT state, v2_task_id, generation FROM task_runs WHERE run_id = ?1",
            [run_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|_| Problem::internal())?;
    let Some((run_state, v2_task_id, generation)) = row else {
        return Err(Problem::not_found("Run 不存在"));
    };
    if run_state != "executing" {
        return Err(Problem::conflict(
            "stale_run",
            "Run 不处于 executing 状态",
            "只有 executing 状态的 Run 可以提交结果",
        ));
    }
    if let Some(ref tid) = v2_task_id {
        let max_gen: i64 = tx
            .query_row(
                "SELECT MAX(generation) FROM task_runs WHERE v2_task_id = ?1",
                [tid],
                |r| r.get(0),
            )
            .map_err(|_| Problem::internal())?;
        if generation < max_gen {
            return Err(Problem::conflict(
                "stale_run",
                "Run 代次已过期",
                "非当前代次的 Run 不能提交结果",
            ));
        }
    }
    let outputs_json = serde_json::to_string(&input.outputs).map_err(|_| Problem::internal())?;
    let checks_json = input
        .self_reported_checks
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| Problem::internal())?;
    let issues_json = input
        .open_issues
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|_| Problem::internal())?;
    let now = ids::now_secs();
    tx.execute(
        "INSERT INTO task_results(run_id, completion, summary, outputs, self_reported_checks, open_issues, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            run_id,
            input.completion,
            input.summary,
            outputs_json,
            checks_json,
            issues_json,
            now
        ],
    )
    .map_err(|_| {
        Problem::conflict(
            "stale_run",
            "结果已提交",
            "该 Run 已经提交过结果",
        )
    })?;
    let outcome = match input.completion.as_str() {
        "completed" | "partial" => "succeeded",
        "blocked" => "succeeded",
        _ => "failed",
    };
    tx.execute(
        "UPDATE task_runs SET state = 'ended', outcome = ?1, ended_at = ?2 WHERE run_id = ?3",
        params![outcome, now, run_id],
    )
    .map_err(|_| Problem::internal())?;
    if let Some(ref tid) = v2_task_id {
        let (new_state, blocked_reason, finished_at) = match input.completion.as_str() {
            "completed" | "partial" => ("delivered", None, Some(now)),
            "blocked" => ("blocked", Some("user_input"), None),
            _ => ("failed", None, Some(now)),
        };
        tx.execute(
            "UPDATE tasks_v2 SET state = ?1, blocked_reason = ?2, finished_at = ?3, updated_at = ?4, version = version + 1
             WHERE id = ?5",
            params![new_state, blocked_reason, finished_at, now, tid],
        )
        .map_err(|_| Problem::internal())?;
        append_event(
            &tx,
            tid,
            Some(run_id),
            "result.submitted",
            serde_json::json!({
                "completion": input.completion,
                "state": new_state,
            }),
        )?;
    }
    tx.commit().map_err(|_| Problem::internal())?;
    get_run_result(db, None, run_id)
}

pub fn append_run_event(
    db: &mut Connection,
    run_id: &str,
    input: &RunEventInput,
) -> Result<i64, Problem> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| Problem::internal())?;
    let task_id: Option<String> = tx
        .query_row(
            "SELECT v2_task_id FROM task_runs WHERE run_id = ?1",
            [run_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| Problem::internal())?
        .flatten();
    let Some(tid) = task_id else {
        return Err(Problem::not_found("Run 未关联 v2 任务"));
    };
    let seq = append_event(&tx, &tid, Some(run_id), &input.event_type, input.payload.clone())?;
    tx.commit().map_err(|_| Problem::internal())?;
    Ok(seq)
}

pub fn submit_help_request(
    db: &mut Connection,
    run_id: &str,
    input: &HelpRequestInput,
) -> Result<i64, Problem> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| Problem::internal())?;
    let task_id: Option<String> = tx
        .query_row(
            "SELECT v2_task_id FROM task_runs WHERE run_id = ?1",
            [run_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| Problem::internal())?
        .flatten();
    let Some(tid) = task_id else {
        return Err(Problem::not_found("Run 未关联 v2 任务"));
    };
    let now = ids::now_secs();
    tx.execute(
        "UPDATE tasks_v2 SET state = 'blocked', blocked_reason = 'help_requested', updated_at = ?1, version = version + 1
         WHERE id = ?2 AND state = 'running'",
        params![now, tid],
    )
    .map_err(|_| Problem::internal())?;
    let seq = append_event(
        &tx,
        &tid,
        Some(run_id),
        "help.requested",
        serde_json::json!({ "reason": input.reason, "details": input.details }),
    )?;
    tx.commit().map_err(|_| Problem::internal())?;
    Ok(seq)
}
