//! Node-local workspace registry, revision cache, environment leases, and execution state machine.
use crate::{
    artifact_publish::PublishedArtifact,
    blueprint::{Environment, Package},
    ids::{self, valid_id, valid_run_id, valid_storage_key},
    network,
    problem::Failure,
    resources::{self, Limits},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserNetwork {
    pub tenant_id: String,
    pub cidr: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NodeStats {
    pub active_executions: u32,
    pub running_instances: u32,
    pub preparing_instances: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpsertWorkspaceInput {
    pub tenant_id: String,
    pub epoch: i64,
    #[serde(default)]
    pub storage_key: Option<String>,
    #[serde(default)]
    pub disk_quota_bytes: Option<i64>,
    #[serde(default)]
    pub state: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceView {
    pub workspace_id: String,
    pub tenant_id: String,
    pub storage_key: String,
    pub epoch: i64,
    pub disk_quota_bytes: Option<i64>,
    pub state: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceListView {
    pub workspaces: Vec<WorkspaceView>,
}

pub fn is_draining(db: &Connection) -> rusqlite::Result<bool> {
    let flag: i64 = db.query_row("SELECT draining FROM node_meta WHERE id = 1", [], |r| {
        r.get(0)
    })?;
    Ok(flag != 0)
}

pub fn set_draining(db: &Connection, draining: bool) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE node_meta SET draining = ?1, updated_at = unixepoch() WHERE id = 1",
        [i64::from(draining)],
    )?;
    Ok(())
}

pub fn set_node_id(db: &Connection, node_id: &str) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE node_meta SET node_id = ?1, updated_at = unixepoch() WHERE id = 1",
        [node_id],
    )?;
    Ok(())
}

pub fn node_stats(db: &Connection) -> rusqlite::Result<NodeStats> {
    let active_executions: u32 = db.query_row(
        "SELECT COUNT(*) FROM executions WHERE ended_at IS NULL",
        [],
        |r| r.get(0),
    )?;
    let running_instances: u32 = db.query_row(
        "SELECT COUNT(*) FROM instances WHERE state = 'running'",
        [],
        |r| r.get(0),
    )?;
    let preparing_instances: u32 = db.query_row(
        "SELECT COUNT(*) FROM instances WHERE state = 'preparing'",
        [],
        |r| r.get(0),
    )?;
    Ok(NodeStats {
        active_executions,
        running_instances,
        preparing_instances,
    })
}

pub fn get_workspace(db: &Connection, workspace_id: &str) -> Result<WorkspaceView, Failure> {
    if !valid_id(workspace_id) {
        return Err(Failure::Invalid);
    }
    db.query_row(
        "SELECT workspace_id, tenant_id, storage_key, epoch, disk_quota_bytes, state, created_at, updated_at
         FROM local_workspaces WHERE workspace_id = ?1",
        [workspace_id],
        |r| {
            Ok(WorkspaceView {
                workspace_id: r.get(0)?,
                tenant_id: r.get(1)?,
                storage_key: r.get(2)?,
                epoch: r.get(3)?,
                disk_quota_bytes: r.get(4)?,
                state: r.get(5)?,
                created_at: r.get(6)?,
                updated_at: r.get(7)?,
            })
        },
    )
    .optional()?
    .ok_or(Failure::NotFound)
}

pub fn upsert_workspace(
    db: &mut Connection,
    workspace_id: &str,
    input: UpsertWorkspaceInput,
) -> Result<WorkspaceView, Failure> {
    if !valid_id(workspace_id) || !valid_id(&input.tenant_id) || input.epoch < 1 {
        return Err(Failure::Invalid);
    }
    if input.disk_quota_bytes.is_some_and(|q| q <= 0) {
        return Err(Failure::Invalid);
    }
    let state = input.state.as_deref().unwrap_or("active");
    if !matches!(state, "active" | "migrating") {
        return Err(Failure::Invalid);
    }
    if let Some(ref key) = input.storage_key
        && !valid_storage_key(key)
    {
        return Err(Failure::Invalid);
    }

    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing: Option<(String, String, i64, String)> = tx
        .query_row(
            "SELECT tenant_id, storage_key, epoch, state FROM local_workspaces WHERE workspace_id = ?1",
            [workspace_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;

    if let Some((existing_tenant, existing_key, existing_epoch, existing_state)) = existing {
        if existing_state == "deleted" || existing_tenant != input.tenant_id {
            return Err(Failure::Conflict);
        }
        if let Some(ref req_key) = input.storage_key
            && req_key != &existing_key
        {
            return Err(Failure::Conflict);
        }
        if input.epoch < existing_epoch {
            return Err(Failure::StaleEpoch);
        }
        if input.epoch > existing_epoch {
            let busy: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM executions WHERE workspace_id = ?1 AND ended_at IS NULL)",
                [workspace_id],
                |r| r.get(0),
            )?;
            if busy {
                return Err(Failure::Conflict);
            }
        }
        tx.execute(
            "UPDATE local_workspaces
             SET epoch = ?1, disk_quota_bytes = COALESCE(?2, disk_quota_bytes), state = ?3, updated_at = unixepoch()
             WHERE workspace_id = ?4",
            params![input.epoch, input.disk_quota_bytes, state, workspace_id],
        )?;
    } else {
        let storage_key = match input.storage_key {
            Some(key) => key,
            None => ids::random_hex(16).map_err(|_| Failure::Storage)?,
        };
        let inserted = tx.execute(
            "INSERT INTO local_workspaces(workspace_id, tenant_id, storage_key, epoch, disk_quota_bytes, state)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(storage_key) DO NOTHING",
            params![workspace_id, input.tenant_id, storage_key, input.epoch, input.disk_quota_bytes, state],
        )?;
        if inserted == 0 {
            return Err(Failure::Conflict);
        }
    }
    let view = tx.query_row(
        "SELECT workspace_id, tenant_id, storage_key, epoch, disk_quota_bytes, state, created_at, updated_at
         FROM local_workspaces WHERE workspace_id = ?1",
        [workspace_id],
        |r| {
            Ok(WorkspaceView {
                workspace_id: r.get(0)?,
                tenant_id: r.get(1)?,
                storage_key: r.get(2)?,
                epoch: r.get(3)?,
                disk_quota_bytes: r.get(4)?,
                state: r.get(5)?,
                created_at: r.get(6)?,
                updated_at: r.get(7)?,
            })
        },
    )?;
    tx.commit()?;
    Ok(view)
}

pub fn delete_workspace(db: &mut Connection, workspace_id: &str) -> Result<String, Failure> {
    if !valid_id(workspace_id) {
        return Err(Failure::Invalid);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (storage_key, state): (String, String) = tx
        .query_row(
            "SELECT storage_key, state FROM local_workspaces WHERE workspace_id = ?1",
            [workspace_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or(Failure::NotFound)?;
    if state == "deleted" {
        return Ok(storage_key);
    }
    let busy: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM instances WHERE workspace_id = ?1 AND state IN ('preparing', 'running'))",
        [workspace_id],
        |r| r.get(0),
    )?;
    if busy {
        return Err(Failure::Conflict);
    }
    tx.execute(
        "UPDATE local_workspaces SET state = 'deleted', updated_at = unixepoch() WHERE workspace_id = ?1",
        [workspace_id],
    )?;
    tx.commit()?;
    Ok(storage_key)
}

pub fn list_workspaces(
    db: &Connection,
    tenant_id: Option<&str>,
    include_deleted: bool,
) -> Result<Vec<WorkspaceView>, Failure> {
    if let Some(tid) = tenant_id
        && !valid_id(tid)
    {
        return Err(Failure::Invalid);
    }
    let mut stmt = db.prepare(
        "SELECT workspace_id, tenant_id, storage_key, epoch, disk_quota_bytes, state, created_at, updated_at
         FROM local_workspaces
         WHERE (?1 IS NULL OR tenant_id = ?1)
           AND (?2 != 0 OR state <> 'deleted')
         ORDER BY updated_at DESC, workspace_id ASC",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, i64::from(include_deleted)], |r| {
            Ok(WorkspaceView {
                workspace_id: r.get(0)?,
                tenant_id: r.get(1)?,
                storage_key: r.get(2)?,
                epoch: r.get(3)?,
                disk_quota_bytes: r.get(4)?,
                state: r.get(5)?,
                created_at: r.get(6)?,
                updated_at: r.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EnvironmentInput {
    pub run_id: String,
    pub tenant_id: String,
    pub user_id: String,
    pub workspace_id: String,
    pub workspace_epoch: i64,
    pub revision_id: String,
    pub package: Package,
    pub ttl_seconds: i64,
}

pub(crate) struct Reservation {
    pub run_id: String,
    pub instance_id: String,
    pub container_name: String,
    pub storage_key: String,
    pub revision_id: String,
    pub environment: Environment,
    pub network: UserNetwork,
    pub limits: Limits,
    pub deadline: i64,
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentStatus {
    pub run_id: String,
    pub instance_id: String,
    pub state: String,
    pub outcome: Option<String>,
    pub deadline: i64,
    pub artifacts: Vec<PublishedArtifact>,
}

// Allocate a new instance for every Run, even for identical revisions and users.
pub(crate) fn prepare_environment(
    db: &mut Connection,
    req: EnvironmentInput,
    ip_pool: Option<&str>,
) -> Result<Reservation, Failure> {
    if !valid_id(&req.tenant_id)
        || !valid_id(&req.workspace_id)
        || !valid_id(&req.user_id)
        || !valid_id(&req.revision_id)
        || !valid_run_id(&req.run_id)
        || req.workspace_epoch < 1
        || !(1..=3600).contains(&req.ttl_seconds)
    {
        return Err(Failure::Invalid);
    }
    let environment = req.package.preview().map_err(|_| Failure::Invalid)?;
    let package_hash =
        ids::sha256_hex(&serde_json::to_vec(&req.package).map_err(|_| Failure::Storage)?);
    let run_id = req.run_id;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if is_draining(&tx)? {
        return Err(Failure::Draining);
    }
    let run_exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM executions WHERE run_id = ?1)",
        [&run_id],
        |r| r.get(0),
    )?;
    if run_exists {
        return Err(Failure::Conflict);
    }

    let ws: (String, String, i64, String) = tx
        .query_row(
            "SELECT tenant_id, storage_key, epoch, state FROM local_workspaces WHERE workspace_id = ?1",
            [&req.workspace_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?
        .ok_or(Failure::NotFound)?;
    if ws.0 != req.tenant_id || ws.3 != "active" {
        return Err(Failure::Conflict);
    }
    if ws.2 != req.workspace_epoch {
        return Err(Failure::StaleEpoch);
    }
    let storage_key = ws.1;

    let changed = tx.execute(
        "INSERT INTO revision_cache(revision_id, package_hash) VALUES (?1, ?2)
         ON CONFLICT(revision_id) DO UPDATE SET last_used_at=unixepoch()
         WHERE package_hash=excluded.package_hash",
        params![req.revision_id, package_hash],
    )?;
    if changed != 1 {
        return Err(Failure::Conflict);
    }
    let assigned_cidr = network::allocate(&tx, &req.tenant_id, ip_pool)?;
    let limits = resources::compute_initial_limits(&tx, &req.tenant_id)?;
    let mut chosen = None;
    for _ in 0..10 {
        let hex = ids::random_hex(16).map_err(|_| Failure::Storage)?;
        let name = format!("ac-{}", &hex[..8]);
        let taken: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM instances WHERE container_name = ?1)",
            [&name],
            |r| r.get(0),
        )?;
        if !taken {
            chosen = Some((ids::ulid("inst_"), name));
            break;
        }
    }

    let (instance_id, container_name) = chosen.ok_or(Failure::Storage)?;
    tx.execute(
        "INSERT INTO instances(instance_id, tenant_id, workspace_id, storage_key, pool_key, revision_id,
            container_name, assigned_cidr, cpu_percent, memory_bytes, tasks_max, state)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'preparing')",
        params![instance_id, req.tenant_id, req.workspace_id, storage_key, format!("task:default:{run_id}"),
            req.revision_id, container_name, assigned_cidr, limits.cpu_percent, limits.memory_bytes, limits.tasks_max])?;
    let deadline = ids::now_secs() + req.ttl_seconds;
    tx.execute(
        "INSERT INTO executions(run_id, instance_id, tenant_id, workspace_id, workspace_epoch, user_id, state, deadline)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'reserved', ?7)",
        params![run_id, instance_id, req.tenant_id, req.workspace_id, req.workspace_epoch, req.user_id, deadline])?;
    tx.commit()?;
    Ok(Reservation {
        run_id,
        instance_id,
        container_name,
        storage_key,
        revision_id: req.revision_id,
        environment,
        network: UserNetwork {
            tenant_id: req.tenant_id,
            cidr: assigned_cidr,
        },
        limits,
        deadline,
    })
}
pub fn record_revision_system_path(
    db: &Connection,
    revision_id: &str,
    system_path: &str,
) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE revision_cache SET system_path = ?1, last_used_at = unixepoch() WHERE revision_id = ?2",
        params![system_path, revision_id],
    )?;
    Ok(())
}

pub fn mark_instance_ready(
    db: &Connection,
    instance_id: &str,
    system_path: &str,
) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE instances SET state = 'running', system_path = ?1 WHERE instance_id = ?2 AND state = 'preparing'",
        params![system_path, instance_id],
    )?;
    Ok(())
}

pub fn mark_instance_failed(
    db: &Connection,
    instance_id: &str,
    reason: &str,
) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE instances SET state = 'failed', failure = ?1, retired_at = COALESCE(retired_at, unixepoch())
         WHERE instance_id = ?2 AND state IN ('preparing', 'running')",
        params![reason, instance_id],
    )?;
    Ok(())
}

pub fn mark_instance_stopped(db: &Connection, instance_id: &str) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE instances SET state = 'stopped', retired_at = COALESCE(retired_at, unixepoch())
         WHERE instance_id = ?1",
        [instance_id],
    )?;
    Ok(())
}

pub fn abort_execution_reservation(
    db: &Connection,
    run_id: &str,
    outcome: &str,
) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE executions
         SET state = 'ended', outcome = ?1, ended_at = COALESCE(ended_at, unixepoch())
         WHERE run_id = ?2 AND state = 'reserved'",
        params![outcome, run_id],
    )?;
    Ok(())
}

pub fn activate_environment(db: &Connection, run_id: &str) -> Result<(), Failure> {
    let changed = db.execute(
        "UPDATE executions SET state='leased', started_at=unixepoch()
         WHERE run_id=?1 AND state='reserved' AND deadline>unixepoch()
           AND EXISTS (SELECT 1 FROM local_workspaces w WHERE workspace_id=executions.workspace_id
                       AND w.epoch=executions.workspace_epoch AND w.state='active')",
        [run_id],
    )?;
    if changed == 1 {
        Ok(())
    } else {
        Err(Failure::Conflict)
    }
}

pub fn get_environment(db: &Connection, run_id: &str) -> Result<EnvironmentStatus, Failure> {
    if !valid_run_id(run_id) {
        return Err(Failure::Invalid);
    }
    db.query_row(
        "SELECT instance_id,state,outcome,deadline,artifacts_json FROM executions WHERE run_id=?1",
        [run_id],
        |r| {
            let artifacts: String = r.get(4)?;
            Ok(EnvironmentStatus {
                run_id: run_id.to_owned(),
                instance_id: r.get(0)?,
                state: r.get(1)?,
                outcome: r.get(2)?,
                deadline: r.get(3)?,
                artifacts: serde_json::from_str(&artifacts).map_err(|err| {
                    rusqlite::Error::FromSqlConversionFailure(
                        4,
                        rusqlite::types::Type::Text,
                        Box::new(err),
                    )
                })?,
            })
        },
    )
    .optional()?
    .ok_or(Failure::NotFound)
}

pub fn cancel_environment(db: &Connection, run_id: &str) -> Result<(), Failure> {
    if !valid_run_id(run_id) {
        return Err(Failure::Invalid);
    }
    let changed = db.execute(
        "UPDATE executions SET state='ended',outcome='cancelled',ended_at=unixepoch()
        WHERE run_id=?1 AND ended_at IS NULL",
        [run_id],
    )?;
    if changed == 0
        && !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM executions WHERE run_id=?1)",
            [run_id],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Err(Failure::NotFound);
    }
    Ok(())
}
pub fn retire_idle_instances(
    db: &mut Connection,
    tenant_id: &str,
    pool_key: Option<&str>,
    instance_id: Option<&str>,
) -> Result<Vec<(String, String)>, Failure> {
    if !valid_id(tenant_id) {
        return Err(Failure::Invalid);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut stmt = tx.prepare(
        "SELECT i.instance_id, i.container_name
         FROM instances i
         WHERE i.tenant_id = ?1
           AND (?2 IS NULL OR i.pool_key = ?2)
           AND (?3 IS NULL OR i.instance_id = ?3)
           AND i.state = 'running' AND i.retired_at IS NULL
           AND i.changing IN (0, 2)
           AND NOT EXISTS (SELECT 1 FROM executions WHERE instance_id = i.instance_id AND ended_at IS NULL)",
    )?;
    let candidates = stmt
        .query_map(params![tenant_id, pool_key, instance_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    for (id, _) in &candidates {
        tx.execute(
            "UPDATE instances SET retired_at = unixepoch() WHERE instance_id = ?1",
            [id],
        )?;
    }
    tx.commit()?;
    Ok(candidates)
}

pub fn recover_on_startup(db: &Connection) -> rusqlite::Result<Vec<String>> {
    db.execute("UPDATE instances SET changing = 2 WHERE changing = 1", [])?;
    let mut stmt = db.prepare("SELECT container_name FROM instances WHERE state = 'preparing'")?;
    let stale_containers = stmt
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    drop(stmt);
    db.execute(
        "UPDATE instances
         SET state = 'failed', failure = 'node agent restarted during provisioning', retired_at = COALESCE(retired_at, unixepoch())
         WHERE state = 'preparing'",
        [],
    )?;
    db.execute(
        "UPDATE executions
         SET state = 'ended', outcome = 'interrupted', ended_at = unixepoch()
         WHERE state IN ('reserved', 'leased')",
        [],
    )?;
    Ok(stale_containers)
}

pub fn reap(db: &Connection) -> rusqlite::Result<usize> {
    db.execute(
        "UPDATE executions
         SET state = 'ended', outcome = 'expired', ended_at = deadline
         WHERE state IN ('reserved', 'leased') AND deadline <= unixepoch()",
        [],
    )?;
    db.execute(
        "UPDATE instances
         SET retired_at = unixepoch()
         WHERE state = 'running' AND retired_at IS NULL AND changing IN (0, 2)
           AND NOT EXISTS (SELECT 1 FROM executions WHERE instance_id = instances.instance_id AND ended_at IS NULL)",
        [],
    )
}

pub fn retired_containers(db: &Connection) -> rusqlite::Result<Vec<(String, String)>> {
    let mut stmt = db.prepare(
        "SELECT instance_id, container_name
         FROM instances
         WHERE state = 'running' AND retired_at IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM executions WHERE instance_id = instances.instance_id AND ended_at IS NULL)",
    )?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}
