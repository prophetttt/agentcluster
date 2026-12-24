//! Node-local workspace registry, revision cache, container pool scheduler, and execution state machine.
use crate::{
    blueprint::{Package, Settings},
    ids::{self, valid_id, valid_run_id, valid_storage_key},
    network,
    problem::Failure,
    resources::{self, Limits},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    #[default]
    PerUser,
    PerTask,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Policy {
    #[serde(default)]
    pub mode: Mode,
    #[serde(default = "default_max")]
    pub max_instances: u32,
    #[serde(default = "default_idle")]
    pub idle_timeout_seconds: u32,
    #[serde(default = "default_destroy")]
    pub destroy_on_idle: bool,
}

fn default_max() -> u32 {
    20
}
fn default_idle() -> u32 {
    600
}
fn default_destroy() -> bool {
    true
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            mode: Mode::PerUser,
            max_instances: default_max(),
            idle_timeout_seconds: default_idle(),
            destroy_on_idle: default_destroy(),
        }
    }
}

impl Policy {
    pub fn valid(&self) -> bool {
        (1..=100).contains(&self.max_instances) && self.idle_timeout_seconds <= 86400
    }
}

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
pub struct RevisionView {
    pub revision_id: String,
    pub package_hash: String,
    pub engine_type: String,
    pub engine_executable: String,
    pub system_path: Option<String>,
    pub default_settings: Settings,
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateExecutionInput {
    #[serde(default)]
    pub run_id: Option<String>,
    pub tenant_id: String,
    pub workspace_id: String,
    pub workspace_epoch: i64,
    pub revision_id: String,
    #[serde(default)]
    pub package: Option<Package>,
    #[serde(default)]
    pub settings: Option<Settings>,
    #[serde(default)]
    pub pool_key: Option<String>,
    pub ttl_seconds: i64,
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub blueprint_key: Option<String>,
    #[serde(default)]
    pub source_id: Option<String>,
}

pub struct PreparedExecution {
    pub run_id: String,
    pub instance_id: String,
    pub container_name: String,
    pub tenant_id: String,
    pub workspace_id: String,
    pub workspace_epoch: i64,
    pub storage_key: String,
    pub revision_id: String,
    pub package: Package,
    pub settings: Settings,
    pub network: UserNetwork,
    pub initial_limits: Option<Limits>,
    pub deadline: i64,
    pub user_id: Option<String>,
    pub task_id: Option<String>,
    pub agent_id: Option<String>,
    pub blueprint_key: Option<String>,
    pub source_id: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionLeaseView {
    pub run_id: String,
    pub instance_id: String,
    pub container_name: String,
    pub tenant_id: String,
    pub workspace_id: String,
    pub workspace_epoch: i64,
    pub revision_id: String,
    pub assigned_cidr: String,
    pub state: String,
    pub expires_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionStatusView {
    pub run_id: String,
    pub instance_id: String,
    pub container_name: String,
    pub tenant_id: String,
    pub workspace_id: String,
    pub workspace_epoch: i64,
    pub state: String,
    pub outcome: Option<String>,
    pub deadline: i64,
    pub token_delivered: bool,
    pub token_removed: bool,
    pub turn_status: Option<String>,
    pub output: Option<String>,
    pub error: Option<String>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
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

fn upsert_revision_in(
    tx: &Connection,
    revision_id: &str,
    package: &Package,
) -> Result<(String, Package, Settings, Option<String>), Failure> {
    if !valid_id(revision_id) {
        return Err(Failure::Invalid);
    }
    let preview = package.preview().map_err(|_| Failure::Invalid)?;
    let files_json = serde_json::to_string(package).map_err(|_| Failure::Storage)?;
    let settings_json = serde_json::to_string(&preview.settings).map_err(|_| Failure::Storage)?;
    let package_hash = ids::sha256_hex(files_json.as_bytes());
    let existing: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT package_hash, system_path FROM revision_cache WHERE revision_id = ?1",
            [revision_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((existing_hash, system_path)) = existing {
        if existing_hash != package_hash {
            return Err(Failure::Conflict);
        }
        tx.execute(
            "UPDATE revision_cache SET last_used_at = unixepoch() WHERE revision_id = ?1",
            [revision_id],
        )?;
        Ok((package_hash, package.clone(), preview.settings, system_path))
    } else {
        tx.execute(
            "INSERT INTO revision_cache(revision_id, package_hash, package_files, engine_type, engine_executable, default_settings)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                revision_id,
                package_hash,
                files_json,
                preview.build.engine.r#type,
                preview.build.engine.executable,
                settings_json,
            ],
        )?;
        Ok((package_hash, package.clone(), preview.settings, None))
    }
}

pub fn put_revision(
    db: &mut Connection,
    revision_id: &str,
    package: &Package,
) -> Result<RevisionView, Failure> {
    let preview = package.preview().map_err(|_| Failure::Invalid)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (package_hash, _, default_settings, system_path) =
        upsert_revision_in(&tx, revision_id, package)?;
    tx.commit()?;
    Ok(RevisionView {
        revision_id: revision_id.to_owned(),
        package_hash,
        engine_type: preview.build.engine.r#type,
        engine_executable: preview.build.engine.executable,
        system_path,
        default_settings,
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

pub fn prepare_execution(
    db: &mut Connection,
    req: &CreateExecutionInput,
    ip_pool: Option<&str>,
) -> Result<PreparedExecution, Failure> {
    if !valid_id(&req.tenant_id)
        || !valid_id(&req.workspace_id)
        || !valid_id(&req.revision_id)
        || req.workspace_epoch < 1
        || !(1..=3600).contains(&req.ttl_seconds)
    {
        return Err(Failure::Invalid);
    }
    if let Some(ref run_id) = req.run_id
        && !valid_run_id(run_id)
    {
        return Err(Failure::Invalid);
    }
    if let Some(ref pool_key) = req.pool_key
        && (pool_key.is_empty() || pool_key.len() > 128)
    {
        return Err(Failure::Invalid);
    }
    if [
        &req.user_id,
        &req.task_id,
        &req.agent_id,
        &req.blueprint_key,
        &req.source_id,
    ]
    .into_iter()
    .flatten()
    .any(|s| !valid_id(s))
    {
        return Err(Failure::Invalid);
    }

    let run_id = req.run_id.clone().unwrap_or_else(|| ids::ulid("run_"));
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

    let (package, default_settings) = if let Some(ref inline_pkg) = req.package {
        let (_, pkg, defaults, _) = upsert_revision_in(&tx, &req.revision_id, inline_pkg)?;
        (pkg, defaults)
    } else {
        let row: (String, String) = tx
            .query_row(
                "SELECT package_files, default_settings FROM revision_cache WHERE revision_id = ?1",
                [&req.revision_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .ok_or(Failure::NotFound)?;
        tx.execute(
            "UPDATE revision_cache SET last_used_at = unixepoch() WHERE revision_id = ?1",
            [&req.revision_id],
        )?;
        let pkg: Package = serde_json::from_str(&row.0).map_err(|_| Failure::Storage)?;
        let defaults: Settings = serde_json::from_str(&row.1).map_err(|_| Failure::Storage)?;
        (pkg, defaults)
    };

    let settings = match req.settings {
        Some(ref custom) => {
            custom.validate().map_err(|_| Failure::Invalid)?;
            if !custom.matches_declaration(&default_settings) {
                return Err(Failure::Invalid);
            }
            custom.clone()
        }
        None => default_settings,
    };
    let config_hash = settings.config_hash();
    let policy = &settings.instance_policy;
    if !policy.valid() {
        return Err(Failure::Invalid);
    }

    let pool_key = match req.pool_key {
        Some(ref k) => k.clone(),
        None => match policy.mode {
            Mode::PerUser => req
                .agent_id
                .as_deref()
                .map(|a| format!("agent:{a}"))
                .unwrap_or_else(|| "default".into()),
            Mode::PerTask => format!(
                "task:{}:{}",
                req.agent_id.as_deref().unwrap_or("default"),
                req.task_id.as_deref().unwrap_or(&run_id)
            ),
        },
    };

    let assigned_cidr = network::allocate(&tx, &req.tenant_id, ip_pool)?;

    // Retire idle containers in the same pool that are running an older revision or config.
    tx.execute(
        "UPDATE instances
         SET retired_at = unixepoch()
         WHERE tenant_id = ?1 AND workspace_id = ?2 AND pool_key = ?3
           AND state = 'running' AND retired_at IS NULL
           AND (revision_id <> ?4 OR config_hash <> ?5 OR assigned_cidr <> ?6)
           AND NOT EXISTS (SELECT 1 FROM executions WHERE instance_id = instances.instance_id AND ended_at IS NULL)
           AND NOT EXISTS (SELECT 1 FROM executions WHERE instance_id = instances.instance_id AND token_delivered_at IS NOT NULL AND token_removed_at IS NULL)",
        params![req.tenant_id, req.workspace_id, pool_key, req.revision_id, config_hash, assigned_cidr],
    )?;

    let reusable: Option<(String, String)> = tx
        .query_row(
            "SELECT instance_id, container_name
             FROM instances i
             WHERE tenant_id = ?1 AND workspace_id = ?2 AND pool_key = ?3
               AND revision_id = ?4 AND config_hash = ?5 AND assigned_cidr = ?6
               AND state = 'running' AND retired_at IS NULL AND changing = 0
               AND NOT EXISTS (SELECT 1 FROM executions WHERE instance_id = i.instance_id AND ended_at IS NULL)
               AND NOT EXISTS (SELECT 1 FROM executions WHERE instance_id = i.instance_id AND token_delivered_at IS NOT NULL AND token_removed_at IS NULL)
             LIMIT 1",
            params![req.tenant_id, req.workspace_id, pool_key, req.revision_id, config_hash, assigned_cidr],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    let (instance_id, container_name, initial_limits) = if let Some((id, name)) = reusable {
        (id, name, None)
    } else {
        let pool_total: u32 = tx.query_row(
            "SELECT COUNT(*) FROM instances
             WHERE tenant_id = ?1 AND workspace_id = ?2 AND pool_key = ?3
               AND state IN ('preparing', 'running') AND retired_at IS NULL",
            params![req.tenant_id, req.workspace_id, pool_key],
            |r| r.get(0),
        )?;
        if pool_total >= policy.max_instances {
            return Err(Failure::Conflict);
        }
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
        let settings_json = serde_json::to_string(&settings).map_err(|_| Failure::Storage)?;
        let idle_seconds = policy
            .destroy_on_idle
            .then_some(i64::from(policy.idle_timeout_seconds));
        tx.execute(
            "INSERT INTO instances(
                instance_id, tenant_id, workspace_id, storage_key, pool_key,
                revision_id, config_hash, runtime_settings, container_name,
                assigned_cidr, cpu_percent, memory_bytes, tasks_max, state, idle_seconds
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 'preparing', ?14)",
            params![
                instance_id,
                req.tenant_id,
                req.workspace_id,
                storage_key,
                pool_key,
                req.revision_id,
                config_hash,
                settings_json,
                container_name,
                assigned_cidr,
                limits.cpu_percent,
                limits.memory_bytes,
                limits.tasks_max,
                idle_seconds,
            ],
        )?;
        network::reserve_ports(&tx, &req.tenant_id, &instance_id, &settings)?;
        (instance_id, container_name, Some(limits))
    };

    let deadline = ids::now_secs() + req.ttl_seconds;
    tx.execute(
        "INSERT INTO executions(
            run_id, instance_id, tenant_id, workspace_id, workspace_epoch,
            user_id, task_id, agent_id, blueprint_key, source_id,
            state, deadline
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'reserved', ?11)",
        params![
            run_id,
            instance_id,
            req.tenant_id,
            req.workspace_id,
            req.workspace_epoch,
            req.user_id,
            req.task_id,
            req.agent_id,
            req.blueprint_key,
            req.source_id,
            deadline,
        ],
    )?;
    tx.commit()?;

    Ok(PreparedExecution {
        run_id,
        instance_id,
        container_name,
        tenant_id: req.tenant_id.clone(),
        workspace_id: req.workspace_id.clone(),
        workspace_epoch: req.workspace_epoch,
        storage_key,
        revision_id: req.revision_id.clone(),
        package,
        settings,
        network: UserNetwork {
            tenant_id: req.tenant_id.clone(),
            cidr: assigned_cidr,
        },
        initial_limits,
        deadline,
        user_id: req.user_id.clone(),
        task_id: req.task_id.clone(),
        agent_id: req.agent_id.clone(),
        blueprint_key: req.blueprint_key.clone(),
        source_id: req.source_id.clone(),
    })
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

pub fn activate_execution(
    db: &Connection,
    run_id: &str,
    jti: &str,
) -> Result<ExecutionLeaseView, Failure> {
    let changed = db.execute(
        "UPDATE executions
         SET state = 'leased', token_jti = ?1, token_delivered_at = unixepoch()
         WHERE run_id = ?2 AND state = 'reserved'",
        params![jti, run_id],
    )?;
    if changed != 1 {
        return Err(Failure::Conflict);
    }
    db.query_row(
        "SELECT e.run_id, e.instance_id, i.container_name, e.tenant_id, e.workspace_id,
                e.workspace_epoch, i.revision_id, i.assigned_cidr, e.state, e.deadline
         FROM executions e
         JOIN instances i ON i.instance_id = e.instance_id
         WHERE e.run_id = ?1",
        [run_id],
        |r| {
            Ok(ExecutionLeaseView {
                run_id: r.get(0)?,
                instance_id: r.get(1)?,
                container_name: r.get(2)?,
                tenant_id: r.get(3)?,
                workspace_id: r.get(4)?,
                workspace_epoch: r.get(5)?,
                revision_id: r.get(6)?,
                assigned_cidr: r.get(7)?,
                state: r.get(8)?,
                expires_at: r.get(9)?,
            })
        },
    )
    .map_err(Failure::from)
}

pub fn get_execution(db: &Connection, run_id: &str) -> Result<ExecutionStatusView, Failure> {
    if !valid_run_id(run_id) {
        return Err(Failure::Invalid);
    }
    db.query_row(
        "SELECT e.run_id, e.instance_id, i.container_name, e.tenant_id, e.workspace_id,
                e.workspace_epoch, e.state, e.outcome, e.deadline,
                e.token_delivered_at IS NOT NULL, e.token_removed_at IS NOT NULL,
                e.turn_status, e.output, e.error, e.created_at, e.started_at, e.ended_at
         FROM executions e
         JOIN instances i ON i.instance_id = e.instance_id
         WHERE e.run_id = ?1",
        [run_id],
        |r| {
            Ok(ExecutionStatusView {
                run_id: r.get(0)?,
                instance_id: r.get(1)?,
                container_name: r.get(2)?,
                tenant_id: r.get(3)?,
                workspace_id: r.get(4)?,
                workspace_epoch: r.get(5)?,
                state: r.get(6)?,
                outcome: r.get(7)?,
                deadline: r.get(8)?,
                token_delivered: r.get(9)?,
                token_removed: r.get(10)?,
                turn_status: r.get(11)?,
                output: r.get(12)?,
                error: r.get(13)?,
                created_at: r.get(14)?,
                started_at: r.get(15)?,
                ended_at: r.get(16)?,
            })
        },
    )
    .optional()?
    .ok_or(Failure::NotFound)
}

/// Cancels a leased/reserved execution immediately, or moves an executing turn to `stopping`.
/// Returns `Some(container_name)` when a running turn must be stopped asynchronously.
pub fn cancel_execution(
    db: &mut Connection,
    run_id: &str,
) -> Result<Option<(String, bool)>, Failure> {
    if !valid_run_id(run_id) {
        return Err(Failure::Invalid);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let row: Option<(String, String)> = tx
        .query_row(
            "SELECT e.state, i.container_name
             FROM executions e JOIN instances i ON i.instance_id = e.instance_id
             WHERE e.run_id = ?1",
            [run_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((state, container_name)) = row else {
        return Err(Failure::NotFound);
    };
    let result = match state.as_str() {
        "reserved" | "leased" => {
            tx.execute(
                "UPDATE executions SET state = 'ended', outcome = 'cancelled', ended_at = unixepoch() WHERE run_id = ?1",
                [run_id],
            )?;
            None
        }
        "executing" => {
            tx.execute(
                "UPDATE executions SET state = 'stopping' WHERE run_id = ?1",
                [run_id],
            )?;
            Some((container_name, true))
        }
        "stopping" => Some((container_name, false)),
        "ended" => None,
        _ => return Err(Failure::Storage),
    };
    tx.commit()?;
    Ok(result)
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
           AND idle_seconds IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM executions WHERE instance_id = instances.instance_id AND ended_at IS NULL)
           AND COALESCE((SELECT MAX(ended_at) FROM executions WHERE instance_id = instances.instance_id), started_at) + idle_seconds <= unixepoch()",
        [],
    )
}

pub fn tokens_to_remove(db: &Connection) -> rusqlite::Result<Vec<(String, String)>> {
    let mut stmt = db.prepare(
        "SELECT e.run_id, i.container_name
         FROM executions e
         JOIN instances i ON i.instance_id = e.instance_id
         WHERE i.state = 'running'
           AND e.token_delivered_at IS NOT NULL
           AND e.token_removed_at IS NULL
           AND (e.ended_at IS NOT NULL OR e.deadline <= unixepoch())",
    )?;
    let rows = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn mark_token_removed(db: &Connection, run_id: &str) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE executions SET token_removed_at = COALESCE(token_removed_at, unixepoch()) WHERE run_id = ?1",
        [run_id],
    )?;
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrations;

    fn sample_package(port: u16) -> Package {
        Package {
            files: [(
                "agent.nix".into(),
                format!(
                    r#"{{ pkgs, ... }}: {{
  schemaVersion = 1;
  metadata = {{ name = "test-agent"; version = "1.0.0"; }};
  engine = {{ type = "codex"; package = pkgs.codex; executable = "codex"; }};
  network = {{ mode = "bridge"; ports = [ {{ name = "web"; default = {port}; protocol = "tcp"; environment = "PORT"; editable = true; }} ]; }};
}}"#
                ),
            )]
            .into(),
        }
    }

    #[test]
    fn workspace_epoch_fencing_and_instance_reuse() {
        let path =
            std::env::temp_dir().join(format!("ac-node-sched-{}.sqlite", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut db = migrations::open(&path).unwrap();

        let ws = upsert_workspace(
            &mut db,
            "ws_alice",
            UpsertWorkspaceInput {
                tenant_id: "ten_alice".into(),
                epoch: 2,
                storage_key: None,
                disk_quota_bytes: Some(1024 * 1024),
                state: None,
            },
        )
        .unwrap();
        assert_eq!(ws.epoch, 2);

        // Stale epoch rejected.
        assert_eq!(
            upsert_workspace(
                &mut db,
                "ws_alice",
                UpsertWorkspaceInput {
                    tenant_id: "ten_alice".into(),
                    epoch: 1,
                    storage_key: None,
                    disk_quota_bytes: None,
                    state: None,
                },
            ),
            Err(Failure::StaleEpoch)
        );

        let rev = put_revision(&mut db, "rev_1", &sample_package(8080)).unwrap();
        assert_eq!(rev.engine_type, "codex");

        let req = |run_id: &str, epoch: i64, pool_key: &str| CreateExecutionInput {
            run_id: Some(run_id.into()),
            tenant_id: "ten_alice".into(),
            workspace_id: "ws_alice".into(),
            workspace_epoch: epoch,
            revision_id: "rev_1".into(),
            package: None,
            settings: None,
            pool_key: Some(pool_key.into()),
            ttl_seconds: 300,
            user_id: Some("usr_alice".into()),
            task_id: Some("tsk_1".into()),
            agent_id: Some("agt_1".into()),
            blueprint_key: Some("bp_dev".into()),
            source_id: Some("src_openai".into()),
        };

        assert_eq!(
            prepare_execution(&mut db, &req("run_old", 1, "dev"), Some("10.247.0.16/30")).err(),
            Some(Failure::StaleEpoch)
        );

        let p1 =
            prepare_execution(&mut db, &req("run_1", 2, "dev"), Some("10.247.0.16/30")).unwrap();
        mark_instance_ready(&db, &p1.instance_id, "/nix/store/mock").unwrap();
        activate_execution(&db, "run_1", "jti_1").unwrap();

        // Port conflict when another pool tries the same port for the same tenant.
        assert_eq!(
            prepare_execution(
                &mut db,
                &req("run_conflict", 2, "other"),
                Some("10.247.0.16/30")
            )
            .err(),
            Some(Failure::Conflict)
        );

        // Drain blocks new executions.
        set_draining(&db, true).unwrap();
        assert_eq!(
            prepare_execution(&mut db, &req("run_drain", 2, "dev"), Some("10.247.0.16/30")).err(),
            Some(Failure::Draining)
        );
        set_draining(&db, false).unwrap();

        // Cancel & remove token frees instance for reuse.
        cancel_execution(&mut db, "run_1").unwrap();
        mark_token_removed(&db, "run_1").unwrap();
        let p2 =
            prepare_execution(&mut db, &req("run_2", 2, "dev"), Some("10.247.0.16/30")).unwrap();
        assert_eq!(p1.instance_id, p2.instance_id);
        assert!(p2.initial_limits.is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
