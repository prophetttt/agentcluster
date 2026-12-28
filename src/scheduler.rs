//! Node-local workspace registry, revision cache, container pool scheduler, and execution state machine.
use crate::{
    blueprint::{Build, LlmMode, Metadata, Package, Settings},
    ids::{self, valid_id, valid_run_id, valid_storage_key},
    network,
    problem::Failure,
    resources::{self, Limits},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum LlmWireApi {
    #[default]
    Responses,
    Chat,
}

impl LlmWireApi {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Responses => "responses",
            Self::Chat => "chat",
        }
    }

    fn from_db(s: &str) -> Result<Self, Failure> {
        match s {
            "responses" => Ok(Self::Responses),
            "chat" => Ok(Self::Chat),
            _ => Err(Failure::Storage),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PutLlmCredentialInput {
    pub tenant_id: String,
    pub name: String,
    pub api_url: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub wire_api: Option<LlmWireApi>,
    #[serde(default)]
    pub default_model: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LlmCredentialView {
    pub credential_id: String,
    pub tenant_id: String,
    pub name: String,
    pub api_url: String,
    pub api_key_hint: String,
    pub wire_api: LlmWireApi,
    pub default_model: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct LlmCredentialListView {
    pub credentials: Vec<LlmCredentialView>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedLlmCredential {
    pub credential_id: String,
    pub api_url: String,
    pub api_key: String,
    pub wire_api: LlmWireApi,
    pub default_model: Option<String>,
}

impl fmt::Debug for ResolvedLlmCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedLlmCredential")
            .field("credential_id", &self.credential_id)
            .field("api_url", &self.api_url)
            .field("api_key", &"[REDACTED]")
            .field("wire_api", &self.wire_api)
            .field("default_model", &self.default_model)
            .finish()
    }
}

impl ResolvedLlmCredential {
    pub fn fingerprint(&self) -> String {
        let bytes = serde_json::to_vec(&(
            &self.credential_id,
            &self.api_url,
            &self.api_key,
            self.wire_api.as_str(),
        ))
        .expect("credential fingerprint serialization is infallible");
        ids::sha256_hex(&bytes)
    }
}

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
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent_tasks: u32,
    #[serde(default = "default_idle")]
    pub idle_timeout_seconds: u32,
    #[serde(default = "default_destroy")]
    pub destroy_on_idle: bool,
}

fn default_max() -> u32 {
    20
}
fn default_max_concurrent() -> u32 {
    1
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
            max_concurrent_tasks: default_max_concurrent(),
            idle_timeout_seconds: default_idle(),
            destroy_on_idle: default_destroy(),
        }
    }
}

impl Policy {
    pub fn valid(&self) -> bool {
        (1..=100).contains(&self.max_instances)
            && (1..=64).contains(&self.max_concurrent_tasks)
            && self.idle_timeout_seconds <= 86400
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
#[serde(rename_all = "camelCase")]
pub struct RevisionSummaryView {
    pub revision_id: String,
    pub package_hash: String,
    pub metadata: Metadata,
    pub engine_type: String,
    pub engine_executable: String,
    pub system_path: Option<String>,
    pub default_settings: Settings,
    pub file_names: Vec<String>,
    pub created_at: i64,
    pub last_used_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RevisionDetailView {
    pub revision_id: String,
    pub package_hash: String,
    pub metadata: Metadata,
    pub engine_type: String,
    pub engine_executable: String,
    pub system_path: Option<String>,
    pub default_settings: Settings,
    pub build: Build,
    pub package: Package,
    pub file_names: Vec<String>,
    pub created_at: i64,
    pub last_used_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RevisionListView {
    pub revisions: Vec<RevisionSummaryView>,
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PutPersonalBlueprintInput {
    pub tenant_id: String,
    pub name: String,
    pub revision_id: String,
    pub settings: Settings,
    #[serde(default)]
    pub pool_key: Option<String>,
    #[serde(default)]
    pub default_workspace_id: Option<String>,
    #[serde(default)]
    pub default_ttl_seconds: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PersonalBlueprintView {
    pub blueprint_id: String,
    pub tenant_id: String,
    pub name: String,
    pub revision_id: String,
    pub engine_type: String,
    pub engine_executable: String,
    pub settings: Settings,
    pub config_hash: String,
    pub pool_key: Option<String>,
    pub default_workspace_id: Option<String>,
    pub default_ttl_seconds: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PersonalBlueprintListView {
    pub blueprints: Vec<PersonalBlueprintView>,
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceListView {
    pub workspaces: Vec<WorkspaceView>,
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionListView {
    pub executions: Vec<ExecutionStatusView>,
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateExecutionInput {
    /// Optional node-local Codex conversation. Omit for an ephemeral thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Reject a missing or stale checkpoint. Zero requires a fresh session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_session_version: Option<i64>,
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
    pub engine_type: String,
    pub package: Package,
    pub settings: Settings,
    pub llm_credential: Option<ResolvedLlmCredential>,
    pub network: UserNetwork,
    pub initial_limits: Option<Limits>,
    pub deadline: i64,
    pub user_id: Option<String>,
    pub task_id: Option<String>,
    pub agent_id: Option<String>,
    pub blueprint_key: Option<String>,
    pub source_id: Option<String>,
}

pub struct CancelledTurn {
    pub container_name: String,
    pub engine_type: String,
    pub engine_executable: String,
    pub shared_instance: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionLeaseView {
    /// Optional node-local Codex conversation. Omit for an ephemeral thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Input checkpoint generation at reservation (0 starts a new thread).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_version: Option<i64>,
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
    /// Optional node-local Codex conversation. Omit for an ephemeral thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Input checkpoint generation at reservation (0 starts a new thread).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_version: Option<i64>,
    pub run_id: String,
    pub instance_id: String,
    pub container_name: String,
    pub tenant_id: String,
    pub workspace_id: String,
    pub workspace_epoch: i64,
    pub revision_id: String,
    pub assigned_cidr: String,
    pub blueprint_key: Option<String>,
    pub state: String,
    pub outcome: Option<String>,
    pub deadline: i64,
    pub token_delivered: bool,
    pub token_removed: bool,
    pub turn_status: Option<String>,
    pub turn_goal: Option<String>,
    pub turn_model: Option<String>,
    pub output: Option<String>,
    /// Published files, empty for runs without a recorded publication.
    #[serde(default)]
    #[schema(required = true)]
    pub artifacts: Vec<crate::artifact_publish::PublishedArtifact>,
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

fn fallback_metadata(revision_id: &str) -> Metadata {
    Metadata {
        name: revision_id.to_owned(),
        version: "0.0.0".to_owned(),
        display_name: None,
        description: None,
        author: None,
    }
}

pub fn list_revisions(db: &Connection) -> Result<Vec<RevisionSummaryView>, Failure> {
    let mut stmt = db.prepare(
        "SELECT revision_id, package_hash, package_files, engine_type, engine_executable,
                default_settings, system_path, created_at, last_used_at
         FROM revision_cache
         ORDER BY last_used_at DESC, created_at DESC, revision_id ASC",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, i64>(8)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut out = Vec::with_capacity(rows.len());
    for (
        revision_id,
        package_hash,
        package_files,
        engine_type,
        engine_executable,
        default_settings_json,
        system_path,
        created_at,
        last_used_at,
    ) in rows
    {
        let default_settings: Settings =
            serde_json::from_str(&default_settings_json).map_err(|_| Failure::Storage)?;
        let (metadata, file_names) = match serde_json::from_str::<Package>(&package_files) {
            Ok(pkg) => {
                let names = pkg.files.keys().cloned().collect();
                let meta = pkg
                    .preview()
                    .map(|p| p.build.metadata)
                    .unwrap_or_else(|_| fallback_metadata(&revision_id));
                (meta, names)
            }
            Err(_) => (fallback_metadata(&revision_id), Vec::new()),
        };
        out.push(RevisionSummaryView {
            revision_id,
            package_hash,
            metadata,
            engine_type,
            engine_executable,
            system_path,
            default_settings,
            file_names,
            created_at,
            last_used_at,
        });
    }
    Ok(out)
}

pub fn get_revision(db: &Connection, revision_id: &str) -> Result<RevisionDetailView, Failure> {
    if !valid_id(revision_id) {
        return Err(Failure::Invalid);
    }
    let row: (
        String,
        String,
        String,
        String,
        String,
        String,
        Option<String>,
        i64,
        i64,
    ) = db
        .query_row(
            "SELECT revision_id, package_hash, package_files, engine_type, engine_executable,
                    default_settings, system_path, created_at, last_used_at
             FROM revision_cache WHERE revision_id = ?1",
            [revision_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                ))
            },
        )
        .optional()?
        .ok_or(Failure::NotFound)?;

    let (
        revision_id,
        package_hash,
        package_files,
        engine_type,
        engine_executable,
        default_settings_json,
        system_path,
        created_at,
        last_used_at,
    ) = row;
    let package: Package = serde_json::from_str(&package_files).map_err(|_| Failure::Storage)?;
    let default_settings: Settings =
        serde_json::from_str(&default_settings_json).map_err(|_| Failure::Storage)?;
    let preview = package.preview().map_err(|_| Failure::Storage)?;
    let file_names = package.files.keys().cloned().collect();
    Ok(RevisionDetailView {
        revision_id,
        package_hash,
        metadata: preview.build.metadata.clone(),
        engine_type,
        engine_executable,
        system_path,
        default_settings,
        build: preview.build,
        package,
        file_names,
        created_at,
        last_used_at,
    })
}

pub fn delete_revision(
    db: &mut Connection,
    revision_id: &str,
) -> Result<(), (Failure, Option<String>)> {
    if !valid_id(revision_id) {
        return Err((Failure::Invalid, Some("revisionId 无效".into())));
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| (Failure::from(e), None))?;
    let exists: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM revision_cache WHERE revision_id = ?1)",
            [revision_id],
            |r| r.get(0),
        )
        .map_err(|e| (Failure::from(e), None))?;
    if !exists {
        return Err((Failure::NotFound, Some("目标角色包不存在".into())));
    }
    let inst_count: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM instances WHERE revision_id = ?1",
            [revision_id],
            |r| r.get(0),
        )
        .map_err(|e| (Failure::from(e), None))?;
    if inst_count > 0 {
        return Err((
            Failure::Conflict,
            Some("仍有容器实例引用该角色包，无法删除".into()),
        ));
    }
    let bp_count: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM personal_blueprints WHERE revision_id = ?1",
            [revision_id],
            |r| r.get(0),
        )
        .map_err(|e| (Failure::from(e), None))?;
    if bp_count > 0 {
        return Err((
            Failure::Conflict,
            Some("仍有个人 Blueprint 引用该角色包，无法删除".into()),
        ));
    }
    tx.execute(
        "DELETE FROM revision_cache WHERE revision_id = ?1",
        [revision_id],
    )
    .map_err(|e| (Failure::from(e), None))?;
    tx.commit().map_err(|e| (Failure::from(e), None))?;
    Ok(())
}

struct PersonalBlueprintRow {
    blueprint_id: String,
    tenant_id: String,
    name: String,
    revision_id: String,
    engine_type: String,
    engine_executable: String,
    settings_json: String,
    pool_key: Option<String>,
    default_workspace_id: Option<String>,
    default_ttl_seconds: i64,
    created_at: i64,
    updated_at: i64,
}

fn read_personal_blueprint_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<PersonalBlueprintRow> {
    Ok(PersonalBlueprintRow {
        blueprint_id: r.get(0)?,
        tenant_id: r.get(1)?,
        name: r.get(2)?,
        revision_id: r.get(3)?,
        engine_type: r.get(4)?,
        engine_executable: r.get(5)?,
        settings_json: r.get(6)?,
        pool_key: r.get(7)?,
        default_workspace_id: r.get(8)?,
        default_ttl_seconds: r.get(9)?,
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
    })
}

fn map_personal_blueprint_row(row: PersonalBlueprintRow) -> Result<PersonalBlueprintView, Failure> {
    let settings: Settings =
        serde_json::from_str(&row.settings_json).map_err(|_| Failure::Storage)?;
    let config_hash = settings.config_hash();
    Ok(PersonalBlueprintView {
        blueprint_id: row.blueprint_id,
        tenant_id: row.tenant_id,
        name: row.name,
        revision_id: row.revision_id,
        engine_type: row.engine_type,
        engine_executable: row.engine_executable,
        settings,
        config_hash,
        pool_key: row.pool_key,
        default_workspace_id: row.default_workspace_id,
        default_ttl_seconds: row.default_ttl_seconds,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

pub fn list_personal_blueprints(
    db: &Connection,
    tenant_id: Option<&str>,
) -> Result<Vec<PersonalBlueprintView>, Failure> {
    if let Some(tid) = tenant_id
        && !valid_id(tid)
    {
        return Err(Failure::Invalid);
    }
    let mut stmt = db.prepare(
        "SELECT pb.blueprint_id, pb.tenant_id, pb.name, pb.revision_id,
                r.engine_type, r.engine_executable, pb.runtime_settings,
                pb.pool_key, pb.default_workspace_id, pb.default_ttl_seconds,
                pb.created_at, pb.updated_at
         FROM personal_blueprints pb
         JOIN revision_cache r ON r.revision_id = pb.revision_id
         WHERE (?1 IS NULL OR pb.tenant_id = ?1)
         ORDER BY pb.updated_at DESC, pb.created_at DESC, pb.blueprint_id ASC",
    )?;
    let rows = stmt
        .query_map([tenant_id], read_personal_blueprint_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter().map(map_personal_blueprint_row).collect()
}

pub fn get_personal_blueprint(
    db: &Connection,
    blueprint_id: &str,
) -> Result<PersonalBlueprintView, Failure> {
    if !valid_id(blueprint_id) {
        return Err(Failure::Invalid);
    }
    let row = db
        .query_row(
            "SELECT pb.blueprint_id, pb.tenant_id, pb.name, pb.revision_id,
                    r.engine_type, r.engine_executable, pb.runtime_settings,
                    pb.pool_key, pb.default_workspace_id, pb.default_ttl_seconds,
                    pb.created_at, pb.updated_at
             FROM personal_blueprints pb
             JOIN revision_cache r ON r.revision_id = pb.revision_id
             WHERE pb.blueprint_id = ?1",
            [blueprint_id],
            read_personal_blueprint_row,
        )
        .optional()?
        .ok_or(Failure::NotFound)?;
    map_personal_blueprint_row(row)
}

pub fn upsert_personal_blueprint(
    db: &mut Connection,
    blueprint_id: &str,
    input: PutPersonalBlueprintInput,
) -> Result<PersonalBlueprintView, (Failure, Option<String>)> {
    if !valid_id(blueprint_id) {
        return Err((Failure::Invalid, Some("blueprintId 无效".into())));
    }
    if !valid_id(&input.tenant_id) {
        return Err((Failure::Invalid, Some("tenantId 无效".into())));
    }
    if !valid_id(&input.revision_id) {
        return Err((Failure::Invalid, Some("revisionId 无效".into())));
    }
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 128 || name.chars().any(char::is_control) {
        return Err((
            Failure::Invalid,
            Some("name 必须为 1-128 个字符且不含控制字符".into()),
        ));
    }
    let pool_key = input
        .pool_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(ref pk) = pool_key
        && pk.len() > 128
    {
        return Err((Failure::Invalid, Some("poolKey 长度不能超过 128".into())));
    }
    let default_workspace_id = input
        .default_workspace_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(ref ws) = default_workspace_id
        && !valid_id(ws)
    {
        return Err((Failure::Invalid, Some("defaultWorkspaceId 无效".into())));
    }
    let default_ttl_seconds = input.default_ttl_seconds.unwrap_or(600);
    if !(1..=3600).contains(&default_ttl_seconds) {
        return Err((
            Failure::Invalid,
            Some("defaultTtlSeconds 必须在 1 到 3600 之间".into()),
        ));
    }

    input
        .settings
        .validate()
        .map_err(|msg| (Failure::Invalid, Some(msg)))?;

    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| (Failure::from(e), None))?;
    if input.settings.llm.mode == LlmMode::Runtime {
        let Some(ref cred_id) = input.settings.llm.credential_ref else {
            return Err((
                Failure::Invalid,
                Some("runtime 模式必须指定已保存的 credentialRef".into()),
            ));
        };
        let exists: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM llm_credentials WHERE credential_id = ?1 AND tenant_id = ?2)",
                params![cred_id, input.tenant_id],
                |r| r.get(0),
            )
            .map_err(|e| (Failure::from(e), None))?;
        if !exists {
            return Err((
                Failure::Invalid,
                Some("指定的 LLM 凭证不存在或不属于当前租户".into()),
            ));
        }
    }
    let default_settings_json: String = tx
        .query_row(
            "SELECT default_settings FROM revision_cache WHERE revision_id = ?1",
            [&input.revision_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| (Failure::from(e), None))?
        .ok_or_else(|| (Failure::NotFound, Some("引用的全局角色包不存在".into())))?;
    let default_settings: Settings =
        serde_json::from_str(&default_settings_json).map_err(|_| (Failure::Storage, None))?;
    if !input.settings.matches_declaration(&default_settings) {
        return Err((
            Failure::Invalid,
            Some("运行配置的端口声明与 agent.nix 不匹配，仅允许修改 editable=true 的端口".into()),
        ));
    }

    let settings_json =
        serde_json::to_string(&input.settings).map_err(|_| (Failure::Storage, None))?;
    tx.execute(
        "INSERT INTO personal_blueprints(
            blueprint_id, tenant_id, name, revision_id, runtime_settings,
            pool_key, default_workspace_id, default_ttl_seconds
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(blueprint_id) DO UPDATE SET
            tenant_id = excluded.tenant_id,
            name = excluded.name,
            revision_id = excluded.revision_id,
            runtime_settings = excluded.runtime_settings,
            pool_key = excluded.pool_key,
            default_workspace_id = excluded.default_workspace_id,
            default_ttl_seconds = excluded.default_ttl_seconds,
            updated_at = unixepoch()",
        params![
            blueprint_id,
            input.tenant_id,
            name,
            input.revision_id,
            settings_json,
            pool_key,
            default_workspace_id,
            default_ttl_seconds,
        ],
    )
    .map_err(|e| (Failure::from(e), None))?;
    tx.commit().map_err(|e| (Failure::from(e), None))?;
    get_personal_blueprint(db, blueprint_id).map_err(|e| (e, None))
}

pub fn validate_llm_api_url(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 512
        || trimmed.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c, '#' | '?' | '"' | '\'' | '\\' | '$' | '`')
        })
    {
        return Err("LLM apiUrl 无效");
    }
    let uri: axum::http::Uri = trimmed.parse().map_err(|_| "LLM apiUrl 无效")?;
    if !matches!(uri.scheme_str(), Some("http" | "https")) {
        return Err("LLM apiUrl 仅支持 http 或 https");
    }
    let auth = uri.authority().ok_or("LLM apiUrl 缺少主机地址")?;
    if auth.as_str().contains('@') || auth.host().is_empty() {
        return Err("LLM apiUrl 主机地址无效");
    }
    Ok(trimmed.trim_end_matches('/').to_owned())
}

pub fn validate_llm_api_key(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 4096 || trimmed.chars().any(char::is_control) {
        return Err("LLM apiKey 必须非空、不超过 4096 字符且不含控制字符");
    }
    Ok(trimmed.to_owned())
}

pub fn validate_optional_model(raw: Option<&str>) -> Result<Option<String>, &'static str> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > 128 || trimmed.chars().any(char::is_control) {
        return Err("model 长度不能超过 128 且不含控制字符");
    }
    Ok(Some(trimmed.to_owned()))
}

fn mask_api_key(key: &str) -> String {
    if key.len() >= 8 && key.is_ascii() {
        format!("****{}", &key[key.len() - 4..])
    } else {
        "****".into()
    }
}

struct LlmCredentialRow {
    credential_id: String,
    tenant_id: String,
    name: String,
    api_url: String,
    api_key: String,
    wire_api: String,
    default_model: Option<String>,
    created_at: i64,
    updated_at: i64,
}

fn read_llm_credential_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<LlmCredentialRow> {
    Ok(LlmCredentialRow {
        credential_id: r.get(0)?,
        tenant_id: r.get(1)?,
        name: r.get(2)?,
        api_url: r.get(3)?,
        api_key: r.get(4)?,
        wire_api: r.get(5)?,
        default_model: r.get(6)?,
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
    })
}

fn map_llm_credential_row(row: LlmCredentialRow) -> Result<LlmCredentialView, Failure> {
    Ok(LlmCredentialView {
        credential_id: row.credential_id,
        tenant_id: row.tenant_id,
        name: row.name,
        api_url: row.api_url,
        api_key_hint: mask_api_key(&row.api_key),
        wire_api: LlmWireApi::from_db(&row.wire_api)?,
        default_model: row.default_model,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

pub fn list_llm_credentials(
    db: &Connection,
    tenant_id: Option<&str>,
) -> Result<Vec<LlmCredentialView>, Failure> {
    if let Some(tid) = tenant_id
        && !valid_id(tid)
    {
        return Err(Failure::Invalid);
    }
    let mut stmt = db.prepare(
        "SELECT credential_id, tenant_id, name, api_url, api_key, wire_api, default_model,
                created_at, updated_at
         FROM llm_credentials
         WHERE (?1 IS NULL OR tenant_id = ?1)
         ORDER BY updated_at DESC, created_at DESC, credential_id ASC",
    )?;
    let rows = stmt
        .query_map([tenant_id], read_llm_credential_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter().map(map_llm_credential_row).collect()
}

pub fn get_llm_credential(
    db: &Connection,
    credential_id: &str,
) -> Result<LlmCredentialView, Failure> {
    if !valid_id(credential_id) {
        return Err(Failure::Invalid);
    }
    let row = db
        .query_row(
            "SELECT credential_id, tenant_id, name, api_url, api_key, wire_api, default_model,
                    created_at, updated_at
             FROM llm_credentials
             WHERE credential_id = ?1",
            [credential_id],
            read_llm_credential_row,
        )
        .optional()?
        .ok_or(Failure::NotFound)?;
    map_llm_credential_row(row)
}

pub fn resolve_llm_credential(
    db: &Connection,
    tenant_id: &str,
    credential_id: &str,
) -> Result<Option<ResolvedLlmCredential>, Failure> {
    if !valid_id(tenant_id) || !valid_id(credential_id) {
        return Err(Failure::Invalid);
    }
    let row: Option<(String, String, String, String, Option<String>)> = db
        .query_row(
            "SELECT credential_id, api_url, api_key, wire_api, default_model
             FROM llm_credentials
             WHERE credential_id = ?1 AND tenant_id = ?2",
            params![credential_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    match row {
        Some((credential_id, api_url, api_key, wire_api, default_model)) => {
            Ok(Some(ResolvedLlmCredential {
                credential_id,
                api_url,
                api_key,
                wire_api: LlmWireApi::from_db(&wire_api)?,
                default_model,
            }))
        }
        None => Ok(None),
    }
}

pub fn upsert_llm_credential(
    db: &mut Connection,
    credential_id: &str,
    input: PutLlmCredentialInput,
) -> Result<LlmCredentialView, (Failure, Option<String>)> {
    if !valid_id(credential_id) {
        return Err((Failure::Invalid, Some("credentialId 无效".into())));
    }
    if !valid_id(&input.tenant_id) {
        return Err((Failure::Invalid, Some("tenantId 无效".into())));
    }
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 128 || name.chars().any(char::is_control) {
        return Err((
            Failure::Invalid,
            Some("name 必须为 1-128 个字符且不含控制字符".into()),
        ));
    }
    let api_url =
        validate_llm_api_url(&input.api_url).map_err(|msg| (Failure::Invalid, Some(msg.into())))?;
    let wire_api = input.wire_api.unwrap_or_default();
    let default_model = validate_optional_model(input.default_model.as_deref())
        .map_err(|msg| (Failure::Invalid, Some(msg.into())))?;

    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| (Failure::from(e), None))?;
    let existing: Option<(String, String)> = tx
        .query_row(
            "SELECT tenant_id, api_key FROM llm_credentials WHERE credential_id = ?1",
            [credential_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| (Failure::from(e), None))?;
    let api_key = match (existing, input.api_key) {
        (Some((existing_tenant, _)), _) if existing_tenant != input.tenant_id => {
            return Err((Failure::Conflict, Some("LLM 凭证已归属其他租户".into())));
        }
        (Some(_), Some(new_key)) | (None, Some(new_key)) => {
            validate_llm_api_key(&new_key).map_err(|msg| (Failure::Invalid, Some(msg.into())))?
        }
        (Some((_, existing_key)), None) => existing_key,
        (None, None) => {
            return Err((
                Failure::Invalid,
                Some("新建 LLM 凭证必须提供 apiKey".into()),
            ));
        }
    };

    tx.execute(
        "INSERT INTO llm_credentials(
            credential_id, tenant_id, name, api_url, api_key, wire_api, default_model
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(credential_id) DO UPDATE SET
            name = excluded.name,
            api_url = excluded.api_url,
            api_key = excluded.api_key,
            wire_api = excluded.wire_api,
            default_model = excluded.default_model,
            updated_at = unixepoch()",
        params![
            credential_id,
            input.tenant_id,
            name,
            api_url,
            api_key,
            wire_api.as_str(),
            default_model,
        ],
    )
    .map_err(|e| (Failure::from(e), None))?;
    tx.commit().map_err(|e| (Failure::from(e), None))?;
    get_llm_credential(db, credential_id).map_err(|e| (e, None))
}

pub fn delete_llm_credential(
    db: &mut Connection,
    credential_id: &str,
) -> Result<(), (Failure, Option<String>)> {
    if !valid_id(credential_id) {
        return Err((Failure::Invalid, Some("credentialId 无效".into())));
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|e| (Failure::from(e), None))?;
    let exists: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM llm_credentials WHERE credential_id = ?1)",
            [credential_id],
            |r| r.get(0),
        )
        .map_err(|e| (Failure::from(e), None))?;
    if !exists {
        return Err((Failure::NotFound, Some("目标 LLM 凭证不存在".into())));
    }
    let bp_refs: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM personal_blueprints
             WHERE json_extract(runtime_settings, '$.llm.credentialRef') = ?1",
            [credential_id],
            |r| r.get(0),
        )
        .map_err(|e| (Failure::from(e), None))?;
    let inst_refs: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM instances
             WHERE state IN ('preparing', 'running')
               AND json_extract(runtime_settings, '$.llm.credentialRef') = ?1",
            [credential_id],
            |r| r.get(0),
        )
        .map_err(|e| (Failure::from(e), None))?;
    if bp_refs > 0 || inst_refs > 0 {
        return Err((
            Failure::Conflict,
            Some("仍有个人 Blueprint 或运行中容器引用该 LLM 凭证，无法删除".into()),
        ));
    }
    tx.execute(
        "DELETE FROM llm_credentials WHERE credential_id = ?1",
        [credential_id],
    )
    .map_err(|e| (Failure::from(e), None))?;
    tx.commit().map_err(|e| (Failure::from(e), None))?;
    Ok(())
}

pub fn delete_personal_blueprint(db: &mut Connection, blueprint_id: &str) -> Result<(), Failure> {
    if !valid_id(blueprint_id) {
        return Err(Failure::Invalid);
    }
    let changed = db.execute(
        "DELETE FROM personal_blueprints WHERE blueprint_id = ?1",
        [blueprint_id],
    )?;
    if changed == 0 {
        return Err(Failure::NotFound);
    }
    Ok(())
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

fn map_execution_status_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ExecutionStatusView> {
    Ok(ExecutionStatusView {
        session_id: r.get(23)?,
        session_version: r.get(24)?,
        run_id: r.get(0)?,
        instance_id: r.get(1)?,
        container_name: r.get(2)?,
        tenant_id: r.get(3)?,
        workspace_id: r.get(4)?,
        workspace_epoch: r.get(5)?,
        revision_id: r.get(6)?,
        assigned_cidr: r.get(7)?,
        blueprint_key: r.get(8)?,
        state: r.get(9)?,
        outcome: r.get(10)?,
        deadline: r.get(11)?,
        token_delivered: r.get(12)?,
        token_removed: r.get(13)?,
        turn_status: r.get(14)?,
        turn_goal: r.get(15)?,
        turn_model: r.get(16)?,
        output: r.get(17)?,
        error: r.get(18)?,
        created_at: r.get(19)?,
        started_at: r.get(20)?,
        ended_at: r.get(21)?,
        artifacts: serde_json::from_str(&r.get::<_, String>(22)?).map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(
                22,
                rusqlite::types::Type::Text,
                Box::new(err),
            )
        })?,
    })
}

pub fn list_executions(
    db: &Connection,
    tenant_id: Option<&str>,
    blueprint_key: Option<&str>,
    instance_id: Option<&str>,
    limit: usize,
) -> Result<Vec<ExecutionStatusView>, Failure> {
    if let Some(tid) = tenant_id
        && !valid_id(tid)
    {
        return Err(Failure::Invalid);
    }
    if let Some(bk) = blueprint_key
        && !valid_id(bk)
    {
        return Err(Failure::Invalid);
    }
    if let Some(iid) = instance_id
        && !valid_id(iid)
    {
        return Err(Failure::Invalid);
    }
    let clamped = limit.clamp(1, 200) as i64;
    let mut stmt = db.prepare(
        "SELECT e.run_id, e.instance_id, i.container_name, e.tenant_id, e.workspace_id,
                e.workspace_epoch, i.revision_id, i.assigned_cidr, e.blueprint_key,
                e.state, e.outcome, e.deadline,
                e.token_delivered_at IS NOT NULL, e.token_removed_at IS NOT NULL,
                e.turn_status, e.turn_goal, e.turn_model, e.output, e.error,
                e.created_at, e.started_at, e.ended_at, e.artifacts_json, e.session_id, e.session_version
         FROM executions e
         JOIN instances i ON i.instance_id = e.instance_id
         WHERE (?1 IS NULL OR e.tenant_id = ?1)
           AND (?2 IS NULL OR e.blueprint_key = ?2)
           AND (?3 IS NULL OR e.instance_id = ?3)
         ORDER BY e.created_at DESC, e.run_id DESC
         LIMIT ?4",
    )?;
    let rows = stmt
        .query_map(
            params![tenant_id, blueprint_key, instance_id, clamped],
            map_execution_status_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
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
        &req.session_id,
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

    let (engine_type, package, default_settings) = if let Some(ref inline_pkg) = req.package {
        let preview = inline_pkg.preview().map_err(|_| Failure::Invalid)?;
        let (_, pkg, defaults, _) = upsert_revision_in(&tx, &req.revision_id, inline_pkg)?;
        (preview.build.engine.r#type, pkg, defaults)
    } else {
        let row: (String, String, String) = tx
            .query_row(
                "SELECT engine_type, package_files, default_settings FROM revision_cache WHERE revision_id = ?1",
                [&req.revision_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .ok_or(Failure::NotFound)?;
        tx.execute(
            "UPDATE revision_cache SET last_used_at = unixepoch() WHERE revision_id = ?1",
            [&req.revision_id],
        )?;
        let pkg: Package = serde_json::from_str(&row.1).map_err(|_| Failure::Storage)?;
        let defaults: Settings = serde_json::from_str(&row.2).map_err(|_| Failure::Storage)?;
        (row.0, pkg, defaults)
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
    let (llm_credential, config_hash) = if settings.llm.mode == LlmMode::Runtime {
        let cred_id = settings
            .llm
            .credential_ref
            .as_deref()
            .ok_or(Failure::Invalid)?;
        let cred = resolve_llm_credential(&tx, &req.tenant_id, cred_id)?.ok_or(Failure::Invalid)?;
        let hash = ids::sha256_hex(
            format!("{}:{}", settings.config_hash(), cred.fingerprint()).as_bytes(),
        );
        (Some(cred), hash)
    } else {
        (None, settings.config_hash())
    };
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

    if req
        .expected_session_version
        .is_some_and(|v| v < 0 || req.session_id.is_none())
    {
        return Err(Failure::Invalid);
    }
    let session_version =
        if let Some(id) = &req.session_id {
            if engine_type != "codex" || policy.max_concurrent_tasks != 1 || req.user_id.is_none() {
                return Err(Failure::Invalid);
            }
            tx.execute(
            "INSERT INTO codex_sessions(session_id,tenant_id,workspace_id,workspace_epoch,user_id,
             revision_id,agent_id,blueprint_key,source_id,config_hash)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) ON CONFLICT(session_id) DO NOTHING",
            params![id, req.tenant_id, req.workspace_id, req.workspace_epoch, req.user_id,
                req.revision_id,req.agent_id,req.blueprint_key,req.source_id,config_hash])?;
            let version: i64 = tx
                .query_row(
                    "SELECT version FROM codex_sessions WHERE session_id=?1 AND tenant_id=?2
             AND workspace_id=?3 AND workspace_epoch=?4 AND user_id=?5 AND revision_id=?6
             AND agent_id IS ?7 AND blueprint_key IS ?8 AND source_id IS ?9 AND config_hash=?10",
                    params![
                        id,
                        req.tenant_id,
                        req.workspace_id,
                        req.workspace_epoch,
                        req.user_id,
                        req.revision_id,
                        req.agent_id,
                        req.blueprint_key,
                        req.source_id,
                        config_hash
                    ],
                    |r| r.get(0),
                )
                .optional()?
                .ok_or(Failure::Forbidden)?;
            if req.expected_session_version.is_some_and(|v| v != version) {
                return Err(Failure::Conflict);
            }
            if tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM executions WHERE session_id=?1 AND ended_at IS NULL)",
                [id],
                |r| r.get::<_, bool>(0),
            )? {
                return Err(Failure::Conflict);
            }
            Some(version)
        } else {
            None
        };

    let assigned_cidr = network::allocate(&tx, &req.tenant_id, ip_pool)?;

    // Retire idle containers for the same user+pool that are running an older revision or config.
    tx.execute(
        "UPDATE instances
         SET retired_at = unixepoch()
         WHERE tenant_id = ?1 AND workspace_id = ?2 AND pool_key = ?3 AND user_id IS ?7
           AND state = 'running' AND retired_at IS NULL
           AND (revision_id <> ?4 OR config_hash <> ?5 OR assigned_cidr <> ?6)
           AND NOT EXISTS (SELECT 1 FROM executions WHERE instance_id = instances.instance_id AND ended_at IS NULL)
           AND NOT EXISTS (SELECT 1 FROM executions WHERE instance_id = instances.instance_id AND token_delivered_at IS NOT NULL AND token_removed_at IS NULL)",
        params![
            req.tenant_id,
            req.workspace_id,
            pool_key,
            req.revision_id,
            config_hash,
            assigned_cidr,
            req.user_id,
        ],
    )?;

    let max_concurrent = i64::from(policy.max_concurrent_tasks);
    let reusable: Option<(String, String)> = tx
        .query_row(
            "SELECT i.instance_id, i.container_name
             FROM instances i
             WHERE i.tenant_id = ?1 AND i.workspace_id = ?2 AND i.pool_key = ?3 AND i.user_id IS ?8
               AND i.revision_id = ?4 AND i.config_hash = ?5 AND i.assigned_cidr = ?6
               AND i.state = 'running' AND i.retired_at IS NULL AND i.changing = 0
               AND (
                   SELECT COUNT(*) FROM executions e
                   WHERE e.instance_id = i.instance_id
                     AND (e.ended_at IS NULL OR (e.token_delivered_at IS NOT NULL AND e.token_removed_at IS NULL))
               ) < ?7
             ORDER BY (
                 SELECT COUNT(*) FROM executions e
                 WHERE e.instance_id = i.instance_id AND e.ended_at IS NULL
             ) DESC, i.started_at ASC
             LIMIT 1",
            params![
                req.tenant_id,
                req.workspace_id,
                pool_key,
                req.revision_id,
                config_hash,
                assigned_cidr,
                max_concurrent,
                req.user_id,
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    let (instance_id, container_name, initial_limits) = if let Some((id, name)) = reusable {
        (id, name, None)
    } else {
        let pool_total: u32 = tx.query_row(
            "SELECT COUNT(*) FROM instances
             WHERE tenant_id = ?1 AND workspace_id = ?2 AND pool_key = ?3 AND user_id IS ?4
               AND state IN ('preparing', 'running') AND retired_at IS NULL",
            params![req.tenant_id, req.workspace_id, pool_key, req.user_id],
            |r| r.get(0),
        )?;
        if pool_total >= policy.max_instances {
            return Err(Failure::Conflict);
        }
        let limits = resources::compute_initial_limits_for(
            &tx,
            &req.tenant_id,
            policy.max_concurrent_tasks,
        )?;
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
                instance_id, tenant_id, user_id, workspace_id, storage_key, pool_key,
                revision_id, config_hash, runtime_settings, container_name,
                assigned_cidr, cpu_percent, memory_bytes, tasks_max, state, idle_seconds
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, 'preparing', ?15)",
            params![
                instance_id,
                req.tenant_id,
                req.user_id,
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
            state, deadline, session_id, session_version
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'reserved', ?11, ?12, ?13)",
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
            req.session_id,
            session_version,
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
        engine_type,
        package,
        settings,
        llm_credential,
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
    jti: Option<&str>,
) -> Result<ExecutionLeaseView, Failure> {
    let changed = match jti {
        Some(jti) => db.execute(
            "UPDATE executions
             SET state = 'leased', token_jti = ?1, token_delivered_at = unixepoch()
             WHERE run_id = ?2 AND state = 'reserved'",
            params![jti, run_id],
        )?,
        None => db.execute(
            "UPDATE executions
             SET state = 'leased', token_jti = NULL, token_delivered_at = NULL
             WHERE run_id = ?1 AND state = 'reserved'",
            [run_id],
        )?,
    };
    if changed != 1 {
        return Err(Failure::Conflict);
    }
    db.query_row(
        "SELECT e.run_id, e.instance_id, i.container_name, e.tenant_id, e.workspace_id,
                e.workspace_epoch, i.revision_id, i.assigned_cidr, e.state, e.deadline, e.session_id, e.session_version
         FROM executions e
         JOIN instances i ON i.instance_id = e.instance_id
         WHERE e.run_id = ?1",
        [run_id],
        |r| {
            Ok(ExecutionLeaseView {
                session_id:r.get(10)?,session_version:r.get(11)?,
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
                e.workspace_epoch, i.revision_id, i.assigned_cidr, e.blueprint_key,
                e.state, e.outcome, e.deadline,
                e.token_delivered_at IS NOT NULL, e.token_removed_at IS NOT NULL,
                e.turn_status, e.turn_goal, e.turn_model, e.output, e.error,
                e.created_at, e.started_at, e.ended_at, e.artifacts_json, e.session_id, e.session_version
         FROM executions e
         JOIN instances i ON i.instance_id = e.instance_id
         WHERE e.run_id = ?1",
        [run_id],
        map_execution_status_row,
    )
    .optional()?
    .ok_or(Failure::NotFound)
}

/// Cancels a leased/reserved execution immediately, or moves an executing turn to `stopping`.
/// Returns `Some(CancelledTurn)` when a running turn must be stopped asynchronously.
pub fn cancel_execution(
    db: &mut Connection,
    run_id: &str,
) -> Result<Option<CancelledTurn>, Failure> {
    if !valid_run_id(run_id) {
        return Err(Failure::Invalid);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let row: Option<(String, String, String, String, String)> = tx
        .query_row(
            "SELECT e.state, i.container_name, i.runtime_settings, r.engine_type, r.engine_executable
             FROM executions e
             JOIN instances i ON i.instance_id = e.instance_id
             JOIN revision_cache r ON r.revision_id = i.revision_id
             WHERE e.run_id = ?1",
            [run_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((state, container_name, settings_json, engine_type, engine_executable)) = row else {
        return Err(Failure::NotFound);
    };
    let shared_instance = serde_json::from_str::<Settings>(&settings_json)
        .map(|s| s.instance_policy.max_concurrent_tasks > 1)
        .unwrap_or(false);
    let cancelled = CancelledTurn {
        container_name,
        engine_type,
        engine_executable,
        shared_instance,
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
            Some(cancelled)
        }
        "stopping" => Some(cancelled),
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
            session_id: Some("ses_alice".into()),
            expected_session_version: None,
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
        let lease = activate_execution(&db, "run_1", Some("jti_1")).unwrap();
        assert_eq!(lease.session_version, Some(0));
        assert_eq!(
            get_execution(&db, "run_1").unwrap().session_id.as_deref(),
            Some("ses_alice")
        );
        let mut other = req("run_other", 2, "dev");
        other.user_id = Some("usr_bob".into());
        assert_eq!(
            prepare_execution(&mut db, &other, Some("10.247.0.16/30")).err(),
            Some(Failure::Forbidden)
        );
        other.user_id = None;
        assert_eq!(
            prepare_execution(&mut db, &other, Some("10.247.0.16/30")).err(),
            Some(Failure::Invalid)
        );

        // The same session cannot have two concurrent writers.
        assert_eq!(
            prepare_execution(&mut db, &req("run_busy", 2, "dev"), Some("10.247.0.16/30")).err(),
            Some(Failure::Conflict)
        );
        let mut conflict = req("run_conflict", 2, "other");
        conflict.session_id = None;
        // Port conflict when another pool tries the same port for the same tenant.
        assert_eq!(
            prepare_execution(&mut db, &conflict, Some("10.247.0.16/30")).err(),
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
        let mut stale = req("run_stale", 2, "dev");
        stale.expected_session_version = Some(1);
        assert_eq!(
            prepare_execution(&mut db, &stale, Some("10.247.0.16/30")).err(),
            Some(Failure::Conflict)
        );
        let p2 =
            prepare_execution(&mut db, &req("run_2", 2, "dev"), Some("10.247.0.16/30")).unwrap();
        assert_eq!(p1.instance_id, p2.instance_id);
        assert!(p2.initial_limits.is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn session_checkpoint_survives_instance_and_db_restart() {
        use crate::session::Continuity;
        use std::{fs, sync::Arc};
        let node = crate::support::SocketDir::create();
        let path = node.0.join("node.sqlite");
        let mut db = migrations::open(&path).unwrap();
        upsert_workspace(
            &mut db,
            "ws_a",
            UpsertWorkspaceInput {
                tenant_id: "ten_a".into(),
                epoch: 1,
                storage_key: None,
                disk_quota_bytes: None,
                state: None,
            },
        )
        .unwrap();
        put_revision(&mut db, "rev_1", &sample_package(8080)).unwrap();
        let reserve = |db: &mut Connection, run: &str, version: i64| {
            let req: CreateExecutionInput = serde_json::from_value(serde_json::json!({
                "tenantId":"ten_a","userId":"usr_a","workspaceId":"ws_a","workspaceEpoch":1,
                "revisionId":"rev_1","sessionId":"ses_a","expectedSessionVersion":version,
                "runId":run,"ttlSeconds":300
            }))
            .unwrap();
            if version == 0 {
                // A failed reservation must roll back both the Run and the Session.
                assert_eq!(
                    prepare_execution(db, &req, None).err(),
                    Some(Failure::IpPoolMissing)
                );
                network::set(db, "ten_a", Some("10.247.0.17/32")).unwrap();
            }
            let p = prepare_execution(db, &req, None).unwrap();
            mark_instance_ready(db, &p.instance_id, "/nix/store/mock").unwrap();
            let lease = activate_execution(db, run, Some(run)).unwrap();
            assert_eq!(lease.session_version, Some(version));
            lease
        };
        let a = reserve(&mut db, "run_a", 0);
        let mut c = Continuity::load(&db, "run_a", &a.container_name, Some(&node.0))
            .unwrap()
            .unwrap();
        let guest = crate::support::SocketDir::create();
        let home = guest.0.canonicalize().unwrap();
        Arc::get_mut(&mut c).unwrap().local_guest(&home);
        let thread = "12345678-1234-1234-1234-123456789abc";
        let relative = format!("sessions/2026/12/28/rollout-test-{thread}.jsonl");
        let file = home.join(&relative);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(
            &file,
            r#"{"type":"session_meta","payload":{"id":"12345678-1234-1234-1234-123456789abc"}}
{"type":"event_msg","payload":{"type":"task_started","turn_id":"t"}}
{"type":"response_item","payload":{"type":"message","role":"user","content":"question"}}
{"type":"response_item","payload":{"type":"function_call_output","output":"private-tool-data"}}
{"type":"response_item","payload":{"type":"message","role":"assistant","content":"unique-answer"}}
{"type":"event_msg","payload":{"type":"task_complete","turn_id":"t"}}
"#,
        )
        .unwrap();
        assert!(c.capture(file.to_str().unwrap(), "wrong", "t").is_err());
        c.capture(file.to_str().unwrap(), thread, "t").unwrap();
        drop(guest);
        let tx = db.transaction().unwrap();
        c.commit(&tx).unwrap();
        tx.rollback().unwrap();
        let tx = db.transaction().unwrap();
        tx.execute("UPDATE executions SET state='ended',outcome='succeeded',ended_at=unixepoch() WHERE run_id='run_a'",[]).unwrap();
        c.commit(&tx).unwrap();
        tx.commit().unwrap();
        assert!(c.commit(&db).is_err());
        mark_instance_stopped(&db, &a.instance_id).unwrap();
        drop(c);
        drop(db);

        let mut db = migrations::open(&path).unwrap();
        let b = reserve(&mut db, "run_b", 1);
        assert_ne!(a.instance_id, b.instance_id);
        let load = || Continuity::load(&db, "run_b", &b.container_name, Some(&node.0));
        let mut resumed = load().unwrap().unwrap();
        assert_eq!(resumed.thread(), Some(thread));
        let guest = crate::support::SocketDir::create();
        let home = guest.0.canonicalize().unwrap();
        Arc::get_mut(&mut resumed).unwrap().local_guest(&home);
        resumed.restore().unwrap();
        let history = fs::read_to_string(home.join(relative)).unwrap();
        assert!(history.contains("unique-answer"));
        assert!(!history.contains("private-tool-data"));
        let blob: Vec<u8> = db
            .query_row("SELECT checkpoint FROM codex_sessions", [], |r| r.get(0))
            .unwrap();
        assert!(!String::from_utf8_lossy(&blob).contains("unique-answer"));
        db.execute("UPDATE codex_sessions SET checkpoint=zeroblob(64)", [])
            .unwrap();
        assert!(load().is_err());
        db.execute("UPDATE local_workspaces SET epoch=2", [])
            .unwrap();
        assert_eq!(
            db.query_row("SELECT count(*) FROM codex_sessions", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn bin_packs_concurrent_runs_onto_busier_container_to_save_memory() {
        let path = std::env::temp_dir().join(format!(
            "ac-node-sched-binpack-{}.sqlite",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let mut db = migrations::open(&path).unwrap();

        upsert_workspace(
            &mut db,
            "ws_crawl",
            UpsertWorkspaceInput {
                tenant_id: "ten_crawl".into(),
                epoch: 1,
                storage_key: None,
                disk_quota_bytes: None,
                state: None,
            },
        )
        .unwrap();

        let pkg = Package {
            files: [(
                "agent.nix".into(),
                r#"{ pkgs, ... }: {
  schemaVersion = 1;
  metadata = { name = "crawl"; version = "1.0.0"; };
  engine = { type = "codex"; package = pkgs.codex; executable = "codex"; };
  llm = { mode = "builtin"; };
  instancePolicy = { mode = "per-user"; maxInstances = 3; maxConcurrentTasks = 3; };
}"#
                .into(),
            )]
            .into(),
        };
        put_revision(&mut db, "rev_crawl", &pkg).unwrap();

        let mk_req = |run_id: &str| CreateExecutionInput {
            session_id: None,
            expected_session_version: None,
            run_id: Some(run_id.into()),
            tenant_id: "ten_crawl".into(),
            workspace_id: "ws_crawl".into(),
            workspace_epoch: 1,
            revision_id: "rev_crawl".into(),
            package: None,
            settings: None,
            pool_key: Some("crawler".into()),
            ttl_seconds: 300,
            user_id: None,
            task_id: None,
            agent_id: None,
            blueprint_key: None,
            source_id: None,
        };

        let mut shared = mk_req("run_shared");
        shared.user_id = Some("usr_crawl".into());
        shared.session_id = Some("ses_crawl".into());
        assert_eq!(
            prepare_execution(&mut db, &shared, Some("10.247.0.16/29")).err(),
            Some(Failure::Invalid)
        );
        // Fill container A (3 runs) and container B (3 runs).
        let a1 = prepare_execution(&mut db, &mk_req("run_a1"), Some("10.247.0.16/29")).unwrap();
        mark_instance_ready(&db, &a1.instance_id, "/nix/store/mock").unwrap();
        activate_execution(&db, "run_a1", None).unwrap();
        for rid in ["run_a2", "run_a3"] {
            let p = prepare_execution(&mut db, &mk_req(rid), Some("10.247.0.16/29")).unwrap();
            assert_eq!(p.instance_id, a1.instance_id);
            activate_execution(&db, rid, None).unwrap();
        }

        let b1 = prepare_execution(&mut db, &mk_req("run_b1"), Some("10.247.0.16/29")).unwrap();
        assert_ne!(b1.instance_id, a1.instance_id);
        mark_instance_ready(&db, &b1.instance_id, "/nix/store/mock").unwrap();
        activate_execution(&db, "run_b1", None).unwrap();
        for rid in ["run_b2", "run_b3"] {
            let p = prepare_execution(&mut db, &mk_req(rid), Some("10.247.0.16/29")).unwrap();
            assert_eq!(p.instance_id, b1.instance_id);
            activate_execution(&db, rid, None).unwrap();
        }

        // Free 1 slot on B (leaving 2 active) and 2 slots on A (leaving 1 active).
        // Bin-packing must pick B first so A can drain to idle and be destroyed.
        cancel_execution(&mut db, "run_b3").unwrap();
        cancel_execution(&mut db, "run_a2").unwrap();
        cancel_execution(&mut db, "run_a3").unwrap();

        let next = prepare_execution(&mut db, &mk_req("run_next"), Some("10.247.0.16/29")).unwrap();
        assert_eq!(next.instance_id, b1.instance_id);

        // A different user in the exact same tenant, workspace, and pool_key must NEVER match
        // an existing user's container (neither concurrently nor when idle).
        let mut alice_req = mk_req("run_alice_1");
        alice_req.user_id = Some("usr_alice".into());
        let alice_1 = prepare_execution(&mut db, &alice_req, Some("10.247.0.16/29")).unwrap();
        assert_ne!(alice_1.instance_id, a1.instance_id);
        assert_ne!(alice_1.instance_id, b1.instance_id);
        mark_instance_ready(&db, &alice_1.instance_id, "/nix/store/mock").unwrap();
        activate_execution(&db, "run_alice_1", None).unwrap();

        // Same user (usr_alice) shares alice_1 concurrently.
        let mut alice_req_2 = mk_req("run_alice_2");
        alice_req_2.user_id = Some("usr_alice".into());
        let alice_2 = prepare_execution(&mut db, &alice_req_2, Some("10.247.0.16/29")).unwrap();
        assert_eq!(alice_2.instance_id, alice_1.instance_id);

        // Even after usr_alice finishes both runs and alice_1 is completely idle,
        // usr_bob in the same tenant/workspace/pool_key must get a separate container.
        cancel_execution(&mut db, "run_alice_1").unwrap();
        cancel_execution(&mut db, "run_alice_2").unwrap();
        let mut bob_req = mk_req("run_bob_1");
        bob_req.user_id = Some("usr_bob".into());
        let bob_1 = prepare_execution(&mut db, &bob_req, Some("10.247.0.16/29")).unwrap();
        assert_ne!(bob_1.instance_id, alice_1.instance_id);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
