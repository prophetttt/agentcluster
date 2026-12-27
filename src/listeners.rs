//! Resident Listener assignment state machine, monotonic lease supervisor,
//! and per-instance Unix domain socket (`/run/agentcluster/listener.sock`) server.
use crate::{
    blueprint::{ListenerSpec, Package, Settings},
    ids::{self, valid_id},
    instance_runtime::{ListenerRuntimeConfig, Provision, RuntimeDriver},
    network,
    problem::{Failure, Problem},
    resources::{self, Limits},
    scheduler::{self, UserNetwork},
};
use axum::{
    Json,
    body::{Body, Bytes, to_bytes},
    http::{Response, StatusCode, header},
    response::IntoResponse,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::Instant,
};

pub const LISTENER_UNIT: &str = "agentcluster-listener.service";
pub const MAX_EVENT_BODY_BYTES: usize = 256 * 1024;
const MAX_CONSECUTIVE_FAILURES: u32 = 5;

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PutListenerInput {
    pub listener_id: String,
    pub generation: i64,
    pub tenant_id: String,
    pub trigger_id: String,
    pub revision: i64,
    pub workspace_id: String,
    pub workspace_epoch: i64,
    pub revision_id: String,
    pub listener_key: String,
    pub credential_ref: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_credential: Option<String>,
    pub lease_expires_at: String,
    #[serde(default)]
    pub resume_cursor: Option<String>,
    pub limits: Limits,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ListenerStatusView {
    pub listener_id: String,
    pub node_id: String,
    pub generation: i64,
    pub desired_state: String,
    pub state: String,
    pub instance_id: Option<String>,
    pub lease_expires_at: String,
    pub last_heartbeat_at: Option<String>,
    pub last_error_code: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ListenerListView {
    pub listeners: Vec<ListenerStatusView>,
}

#[derive(Debug, Clone, Deserialize, utoipa::IntoParams)]
#[serde(rename_all = "camelCase")]
pub struct ListenerListQuery {
    pub tenant_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RenewListenerLeaseInput {
    pub generation: i64,
    pub workspace_epoch: i64,
    pub lease_expires_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ListenerLeaseView {
    pub listener_id: String,
    pub generation: i64,
    pub lease_expires_at: String,
}

#[derive(Debug, Clone, Deserialize, utoipa::IntoParams)]
#[serde(rename_all = "camelCase")]
pub struct DeleteListenerQuery {
    pub generation: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConnectorEventInput {
    pub r#type: String,
    pub source_event_id: String,
    pub occurred_at: String,
    #[serde(default)]
    pub cursor: Option<String>,
    pub payload: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConnectorEventAckView {
    pub event_id: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ConnectorEventStatusView {
    pub event_id: String,
    pub status: String,
}

/// Computes the host IPC directory that maps to `/run/agentcluster` inside a listener container.
pub fn listener_ipc_dir(instance_root: Option<&Path>, container_name: &str) -> PathBuf {
    match instance_root {
        Some(root) => root.join("ipc").join(container_name),
        None => PathBuf::from(format!("/run/agentcluster-links/{container_name}-ipc")),
    }
}

/// Computes the host Unix domain socket path corresponding to `/run/agentcluster/listener.sock` in the guest.
pub fn listener_socket_path(instance_root: Option<&Path>, container_name: &str) -> PathBuf {
    listener_ipc_dir(instance_root, container_name).join("listener.sock")
}

#[derive(Clone)]
pub struct ListenerLaunchPlan {
    pub listener_id: String,
    pub generation: i64,
    pub tenant_id: String,
    pub trigger_id: String,
    pub revision: i64,
    pub node_id: String,
    pub instance_id: String,
    pub container_name: String,
    pub storage_key: String,
    pub revision_id: String,
    pub package: Package,
    pub settings: Settings,
    pub listener_key: String,
    pub listener_spec: ListenerSpec,
    pub credential_ref: String,
    pub source_credential: Option<String>,
    pub resume_cursor: Option<String>,
    pub limits: Limits,
    pub network: UserNetwork,
    pub remaining_lease: Duration,
    pub prior_container: Option<(String, String)>,
}

pub enum UpsertListenerOutcome {
    Existing {
        view: ListenerStatusView,
        remaining_lease: Duration,
    },
    Spawn {
        view: ListenerStatusView,
        plan: Box<ListenerLaunchPlan>,
    },
}

pub enum RenewLeaseOutcome {
    Extended {
        view: ListenerLeaseView,
        remaining_lease: Duration,
        respawn: Option<Box<ListenerLaunchPlan>>,
    },
}

pub enum StopListenerOutcome {
    AlreadyStopped,
    Stopping {
        view: Box<ListenerStatusView>,
        generation: i64,
        orphan_container: Option<(String, String)>,
    },
}

struct ExistingRow {
    generation: i64,
    tenant_id: String,
    trigger_id: String,
    revision: i64,
    workspace_id: String,
    workspace_epoch: i64,
    revision_id: String,
    listener_key: String,
    credential_ref: String,
    source_credential: Option<String>,
    resume_cursor: Option<String>,
    limits: Limits,
    desired_state: String,
    state: String,
    instance_id: Option<String>,
    lease_expires_at_ms: i64,
    generation_halted: bool,
}

fn read_status_view(
    tx: &Connection,
    node_id: &str,
    listener_id: &str,
) -> Result<ListenerStatusView, Failure> {
    tx.query_row(
        "SELECT listener_id, generation, desired_state, state, instance_id,
                lease_expires_at, last_heartbeat_at, last_error_code
         FROM listeners WHERE listener_id = ?1",
        [listener_id],
        |r| {
            Ok(ListenerStatusView {
                listener_id: r.get(0)?,
                node_id: node_id.to_owned(),
                generation: r.get(1)?,
                desired_state: r.get(2)?,
                state: r.get(3)?,
                instance_id: r.get(4)?,
                lease_expires_at: r.get(5)?,
                last_heartbeat_at: r.get(6)?,
                last_error_code: r.get(7)?,
            })
        },
    )
    .optional()?
    .ok_or(Failure::NotFound)
}

pub fn get_listener(
    db: &Connection,
    node_id: &str,
    listener_id: &str,
) -> Result<ListenerStatusView, Failure> {
    if !valid_id(listener_id) {
        return Err(Failure::Invalid);
    }
    read_status_view(db, node_id, listener_id)
}

pub fn list_listeners(
    db: &Connection,
    node_id: &str,
    tenant_id: Option<&str>,
) -> Result<Vec<ListenerStatusView>, Failure> {
    if let Some(tid) = tenant_id
        && !valid_id(tid)
    {
        return Err(Failure::Invalid);
    }
    let mut stmt = db.prepare(
        "SELECT listener_id, generation, desired_state, state, instance_id,
                lease_expires_at, last_heartbeat_at, last_error_code
         FROM listeners
         WHERE (?1 IS NULL OR tenant_id = ?1)
         ORDER BY updated_at DESC, listener_id ASC",
    )?;
    let rows = stmt
        .query_map([tenant_id], |r| {
            Ok(ListenerStatusView {
                listener_id: r.get(0)?,
                node_id: node_id.to_owned(),
                generation: r.get(1)?,
                desired_state: r.get(2)?,
                state: r.get(3)?,
                instance_id: r.get(4)?,
                lease_expires_at: r.get(5)?,
                last_heartbeat_at: r.get(6)?,
                last_error_code: r.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn load_existing(tx: &Connection, listener_id: &str) -> rusqlite::Result<Option<ExistingRow>> {
    tx.query_row(
        "SELECT generation, tenant_id, trigger_id, revision, workspace_id, workspace_epoch,
                revision_id, listener_key, credential_ref, source_credential, resume_cursor,
                cpu_percent, memory_bytes, tasks_max, desired_state, state, instance_id,
                lease_expires_at_ms, generation_halted
         FROM listeners WHERE listener_id = ?1",
        [listener_id],
        |r| {
            Ok(ExistingRow {
                generation: r.get(0)?,
                tenant_id: r.get(1)?,
                trigger_id: r.get(2)?,
                revision: r.get(3)?,
                workspace_id: r.get(4)?,
                workspace_epoch: r.get(5)?,
                revision_id: r.get(6)?,
                listener_key: r.get(7)?,
                credential_ref: r.get(8)?,
                source_credential: r.get(9)?,
                resume_cursor: r.get(10)?,
                limits: Limits {
                    cpu_percent: r.get(11)?,
                    memory_bytes: r.get(12)?,
                    tasks_max: r.get(13)?,
                },
                desired_state: r.get(14)?,
                state: r.get(15)?,
                instance_id: r.get(16)?,
                lease_expires_at_ms: r.get(17)?,
                generation_halted: r.get::<_, i64>(18)? != 0,
            })
        },
    )
    .optional()
}

struct AllocatedListenerContainer {
    instance_id: String,
    container_name: String,
    package: Package,
    settings: Settings,
    listener_spec: ListenerSpec,
    assigned_cidr: String,
}

#[allow(clippy::too_many_arguments)]
fn create_dedicated_listener_container(
    tx: &Connection,
    tenant_id: &str,
    workspace_id: &str,
    storage_key: &str,
    listener_id: &str,
    generation: i64,
    revision_id: &str,
    listener_key: &str,
    limits: Limits,
    ip_pool: Option<&str>,
) -> Result<AllocatedListenerContainer, Failure> {
    let row: (String, String) = tx
        .query_row(
            "SELECT package_files, default_settings FROM revision_cache WHERE revision_id = ?1",
            [revision_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or(Failure::NotFound)?;
    tx.execute(
        "UPDATE revision_cache SET last_used_at = unixepoch() WHERE revision_id = ?1",
        [revision_id],
    )?;
    let package: Package = serde_json::from_str(&row.0).map_err(|_| Failure::Storage)?;
    let settings: Settings = serde_json::from_str(&row.1).map_err(|_| Failure::Storage)?;
    let preview = package.preview().map_err(|_| Failure::Invalid)?;
    let listener_spec = preview
        .build
        .listeners
        .get(listener_key)
        .cloned()
        .ok_or(Failure::Invalid)?;

    let assigned_cidr = network::allocate(tx, tenant_id, ip_pool)?;
    resources::verify_explicit_limits(tx, tenant_id, limits)?;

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
    let pool_key = format!("listener:{listener_id}:{generation}");
    let config_hash = ids::sha256_hex(
        format!(
            "{}:listener:{}:{}",
            settings.config_hash(),
            listener_key,
            listener_spec.restart_sec
        )
        .as_bytes(),
    );
    let settings_json = serde_json::to_string(&settings).map_err(|_| Failure::Storage)?;
    tx.execute(
        "INSERT INTO instances(
            instance_id, tenant_id, user_id, workspace_id, storage_key, pool_key,
            revision_id, config_hash, runtime_settings, container_name,
            assigned_cidr, cpu_percent, memory_bytes, tasks_max, state, idle_seconds, kind
         ) VALUES (?1, ?2, NULL, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 'preparing', NULL, 'listener')",
        params![
            instance_id,
            tenant_id,
            workspace_id,
            storage_key,
            pool_key,
            revision_id,
            config_hash,
            settings_json,
            container_name,
            assigned_cidr,
            limits.cpu_percent,
            limits.memory_bytes,
            limits.tasks_max,
        ],
    )?;
    network::reserve_ports(tx, tenant_id, &instance_id, &settings)?;
    Ok(AllocatedListenerContainer {
        instance_id,
        container_name,
        package,
        settings,
        listener_spec,
        assigned_cidr,
    })
}

pub fn prepare_upsert_listener(
    db: &mut Connection,
    node_id: &str,
    path_listener_id: &str,
    input: &PutListenerInput,
    ip_pool: Option<&str>,
) -> Result<UpsertListenerOutcome, Failure> {
    if path_listener_id != input.listener_id
        || !valid_id(path_listener_id)
        || !valid_id(&input.tenant_id)
        || !valid_id(&input.trigger_id)
        || !valid_id(&input.workspace_id)
        || !valid_id(&input.revision_id)
        || !valid_id(&input.listener_key)
        || !valid_id(&input.credential_ref)
        || input.generation < 1
        || input.revision < 1
        || input.workspace_epoch < 1
        || input.limits.cpu_percent == 0
        || input.limits.memory_bytes <= 0
        || input.limits.tasks_max == 0
    {
        return Err(Failure::Invalid);
    }
    if let Some(ref cursor) = input.resume_cursor
        && (cursor.len() > 1024 || cursor.chars().any(char::is_control))
    {
        return Err(Failure::Invalid);
    }
    if let Some(ref cred) = input.source_credential
        && (cred.is_empty() || cred.len() > 16 * 1024)
    {
        return Err(Failure::Invalid);
    }
    let (lease_ms, lease_str) =
        ids::parse_rfc3339_millis(&input.lease_expires_at).ok_or(Failure::Invalid)?;
    let now_ms = ids::now_millis() as i64;

    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing = load_existing(&tx, path_listener_id)?;

    if let Some(ref ex) = existing {
        if input.generation < ex.generation {
            return Err(Failure::StaleGeneration);
        }
        if input.generation == ex.generation {
            let same_params = ex.tenant_id == input.tenant_id
                && ex.trigger_id == input.trigger_id
                && ex.revision == input.revision
                && ex.workspace_id == input.workspace_id
                && ex.workspace_epoch == input.workspace_epoch
                && ex.revision_id == input.revision_id
                && ex.listener_key == input.listener_key
                && ex.credential_ref == input.credential_ref
                && ex.resume_cursor == input.resume_cursor
                && ex.limits == input.limits;
            if !same_params {
                return Err(Failure::RevisionConflict);
            }
            if ex.desired_state == "stopped"
                || ex.generation_halted
                || matches!(
                    ex.state.as_str(),
                    "stopping" | "stopped" | "expired" | "failed"
                )
            {
                return Err(Failure::StaleGeneration);
            }
            if lease_ms <= now_ms || ex.lease_expires_at_ms <= now_ms {
                return Err(Failure::LeaseExpired);
            }
            // Validate current workspace epoch hasn't moved forward underneath.
            let ws_epoch: Option<(String, i64, String)> = tx
                .query_row(
                    "SELECT tenant_id, epoch, state FROM local_workspaces WHERE workspace_id = ?1",
                    [&input.workspace_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((ws_tenant, epoch, ws_state)) = ws_epoch else {
                return Err(Failure::NotFound);
            };
            if ws_tenant != input.tenant_id {
                return Err(Failure::Forbidden);
            }
            if ws_state != "active" {
                return Err(Failure::Conflict);
            }
            if epoch != input.workspace_epoch {
                return Err(Failure::StaleEpoch);
            }

            let effective_ms = ex.lease_expires_at_ms.max(lease_ms);
            let effective_str = if effective_ms == ex.lease_expires_at_ms {
                ids::format_rfc3339_millis(effective_ms)
            } else {
                lease_str.clone()
            };
            tx.execute(
                "UPDATE listeners
                 SET lease_expires_at_ms = ?1, lease_expires_at = ?2,
                     source_credential = COALESCE(?3, source_credential),
                     updated_at = unixepoch()
                 WHERE listener_id = ?4",
                params![
                    effective_ms,
                    effective_str,
                    input.source_credential,
                    path_listener_id
                ],
            )?;
            let remaining = Duration::from_millis((effective_ms - now_ms).max(1) as u64);

            // If instance_id is None (e.g., after node restart awaiting Scheduler confirmation),
            // allocate a fresh dedicated container and spawn supervisor now!
            if ex.instance_id.is_none() {
                if scheduler::is_draining(&tx)? {
                    return Err(Failure::Draining);
                }
                let storage_key: String = tx.query_row(
                    "SELECT storage_key FROM local_workspaces WHERE workspace_id = ?1",
                    [&input.workspace_id],
                    |r| r.get(0),
                )?;
                let AllocatedListenerContainer {
                    instance_id,
                    container_name,
                    package,
                    settings,
                    listener_spec,
                    assigned_cidr,
                } = create_dedicated_listener_container(
                    &tx,
                    &input.tenant_id,
                    &input.workspace_id,
                    &storage_key,
                    path_listener_id,
                    input.generation,
                    &input.revision_id,
                    &input.listener_key,
                    input.limits,
                    ip_pool,
                )?;
                tx.execute(
                    "UPDATE listeners SET instance_id = ?1, state = 'pending', updated_at = unixepoch()
                     WHERE listener_id = ?2",
                    params![instance_id, path_listener_id],
                )?;
                let view = read_status_view(&tx, node_id, path_listener_id)?;
                let effective_cred = input
                    .source_credential
                    .clone()
                    .or_else(|| ex.source_credential.clone());
                tx.commit()?;
                return Ok(UpsertListenerOutcome::Spawn {
                    view,
                    plan: Box::new(ListenerLaunchPlan {
                        listener_id: path_listener_id.to_owned(),
                        generation: input.generation,
                        tenant_id: input.tenant_id.clone(),
                        trigger_id: input.trigger_id.clone(),
                        revision: input.revision,
                        node_id: node_id.to_owned(),
                        instance_id,
                        container_name,
                        storage_key,
                        revision_id: input.revision_id.clone(),
                        package,
                        settings,
                        listener_key: input.listener_key.clone(),
                        listener_spec,
                        credential_ref: input.credential_ref.clone(),
                        source_credential: effective_cred,
                        resume_cursor: input.resume_cursor.clone(),
                        limits: input.limits,
                        network: UserNetwork {
                            tenant_id: input.tenant_id.clone(),
                            cidr: assigned_cidr,
                        },
                        remaining_lease: remaining,
                        prior_container: None,
                    }),
                });
            }

            let view = read_status_view(&tx, node_id, path_listener_id)?;
            tx.commit()?;
            return Ok(UpsertListenerOutcome::Existing {
                view,
                remaining_lease: remaining,
            });
        }
    }

    // New listener or higher generation.
    if scheduler::is_draining(&tx)? {
        return Err(Failure::Draining);
    }
    if lease_ms <= now_ms {
        return Err(Failure::LeaseExpired);
    }

    let ws: (String, String, i64, String) = tx
        .query_row(
            "SELECT tenant_id, storage_key, epoch, state FROM local_workspaces WHERE workspace_id = ?1",
            [&input.workspace_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?
        .ok_or(Failure::NotFound)?;
    if ws.0 != input.tenant_id {
        return Err(Failure::Forbidden);
    }
    if ws.3 != "active" {
        return Err(Failure::Conflict);
    }
    if ws.2 != input.workspace_epoch {
        return Err(Failure::StaleEpoch);
    }
    let storage_key = ws.1;

    // If upgrading generation on an existing listener that still holds a container,
    // mark that old container stopped in DB so its quota is released before reserving the new one,
    // and hand the container_name to the caller to destroy before provisioning.
    let mut prior_container = None;
    if let Some(ref ex) = existing {
        if ex.tenant_id != input.tenant_id {
            return Err(Failure::Forbidden);
        }
        if let Some(ref old_inst_id) = ex.instance_id {
            let old_info: Option<(String, String)> = tx
                .query_row(
                    "SELECT container_name, state FROM instances WHERE instance_id = ?1",
                    [old_inst_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if let Some((cname, st)) = old_info
                && matches!(st.as_str(), "preparing" | "running")
            {
                tx.execute(
                    "UPDATE instances SET state = 'stopped', retired_at = COALESCE(retired_at, unixepoch())
                     WHERE instance_id = ?1",
                    [old_inst_id],
                )?;
                prior_container = Some((old_inst_id.clone(), cname));
            }
        }
    }

    let AllocatedListenerContainer {
        instance_id,
        container_name,
        package,
        settings,
        listener_spec,
        assigned_cidr,
    } = create_dedicated_listener_container(
        &tx,
        &input.tenant_id,
        &input.workspace_id,
        &storage_key,
        path_listener_id,
        input.generation,
        &input.revision_id,
        &input.listener_key,
        input.limits,
        ip_pool,
    )?;

    tx.execute(
        "INSERT INTO listeners(
            listener_id, generation, tenant_id, trigger_id, revision,
            workspace_id, workspace_epoch, revision_id, listener_key,
            credential_ref, source_credential, resume_cursor,
            cpu_percent, memory_bytes, tasks_max,
            desired_state, state, instance_id,
            lease_expires_at_ms, lease_expires_at,
            last_heartbeat_at, last_error_code, consecutive_failures, generation_halted
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5,
            ?6, ?7, ?8, ?9,
            ?10, ?11, ?12,
            ?13, ?14, ?15,
            'running', 'pending', ?16,
            ?17, ?18,
            NULL, NULL, 0, 0
         )
         ON CONFLICT(listener_id) DO UPDATE SET
            generation = excluded.generation,
            tenant_id = excluded.tenant_id,
            trigger_id = excluded.trigger_id,
            revision = excluded.revision,
            workspace_id = excluded.workspace_id,
            workspace_epoch = excluded.workspace_epoch,
            revision_id = excluded.revision_id,
            listener_key = excluded.listener_key,
            credential_ref = excluded.credential_ref,
            source_credential = excluded.source_credential,
            resume_cursor = excluded.resume_cursor,
            cpu_percent = excluded.cpu_percent,
            memory_bytes = excluded.memory_bytes,
            tasks_max = excluded.tasks_max,
            desired_state = 'running',
            state = 'pending',
            instance_id = excluded.instance_id,
            lease_expires_at_ms = excluded.lease_expires_at_ms,
            lease_expires_at = excluded.lease_expires_at,
            last_heartbeat_at = NULL,
            last_error_code = NULL,
            consecutive_failures = 0,
            generation_halted = 0,
            updated_at = unixepoch()",
        params![
            path_listener_id,
            input.generation,
            input.tenant_id,
            input.trigger_id,
            input.revision,
            input.workspace_id,
            input.workspace_epoch,
            input.revision_id,
            input.listener_key,
            input.credential_ref,
            input.source_credential,
            input.resume_cursor,
            input.limits.cpu_percent,
            input.limits.memory_bytes,
            input.limits.tasks_max,
            instance_id,
            lease_ms,
            lease_str,
        ],
    )?;
    let view = read_status_view(&tx, node_id, path_listener_id)?;
    tx.commit()?;

    let remaining = Duration::from_millis((lease_ms - now_ms).max(1) as u64);
    Ok(UpsertListenerOutcome::Spawn {
        view,
        plan: Box::new(ListenerLaunchPlan {
            listener_id: path_listener_id.to_owned(),
            generation: input.generation,
            tenant_id: input.tenant_id.clone(),
            trigger_id: input.trigger_id.clone(),
            revision: input.revision,
            node_id: node_id.to_owned(),
            instance_id,
            container_name,
            storage_key,
            revision_id: input.revision_id.clone(),
            package,
            settings,
            listener_key: input.listener_key.clone(),
            listener_spec,
            credential_ref: input.credential_ref.clone(),
            source_credential: input.source_credential.clone(),
            resume_cursor: input.resume_cursor.clone(),
            limits: input.limits,
            network: UserNetwork {
                tenant_id: input.tenant_id.clone(),
                cidr: assigned_cidr,
            },
            remaining_lease: remaining,
            prior_container,
        }),
    })
}

pub fn renew_listener_lease(
    db: &mut Connection,
    node_id: &str,
    listener_id: &str,
    input: &RenewListenerLeaseInput,
    ip_pool: Option<&str>,
) -> Result<RenewLeaseOutcome, Failure> {
    if !valid_id(listener_id) || input.generation < 1 || input.workspace_epoch < 1 {
        return Err(Failure::Invalid);
    }
    let (new_ms, _) = ids::parse_rfc3339_millis(&input.lease_expires_at).ok_or(Failure::Invalid)?;
    let now_ms = ids::now_millis() as i64;

    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let ex = load_existing(&tx, listener_id)?.ok_or(Failure::NotFound)?;
    if input.generation != ex.generation {
        return Err(Failure::StaleGeneration);
    }
    if input.workspace_epoch != ex.workspace_epoch {
        return Err(Failure::StaleEpoch);
    }
    let ws: (String, i64, String) = tx
        .query_row(
            "SELECT storage_key, epoch, state FROM local_workspaces WHERE workspace_id = ?1",
            [&ex.workspace_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .ok_or(Failure::NotFound)?;
    if ws.2 != "active" {
        return Err(Failure::Conflict);
    }
    if ws.1 != input.workspace_epoch {
        return Err(Failure::StaleEpoch);
    }
    if ex.state == "expired" || ex.lease_expires_at_ms <= now_ms || new_ms <= now_ms {
        let _ = tx.execute(
            "UPDATE listeners SET state = CASE WHEN state IN ('stopped', 'failed') THEN state ELSE 'expired' END,
                                  updated_at = unixepoch()
             WHERE listener_id = ?1 AND lease_expires_at_ms <= ?2",
            params![listener_id, now_ms],
        );
        tx.commit()?;
        return Err(Failure::LeaseExpired);
    }
    if ex.desired_state == "stopped"
        || ex.generation_halted
        || matches!(ex.state.as_str(), "stopping" | "stopped" | "failed")
    {
        return Err(Failure::Conflict);
    }

    let effective_ms = ex.lease_expires_at_ms.max(new_ms);
    let effective_str = ids::format_rfc3339_millis(effective_ms);
    tx.execute(
        "UPDATE listeners
         SET lease_expires_at_ms = ?1, lease_expires_at = ?2, updated_at = unixepoch()
         WHERE listener_id = ?3",
        params![effective_ms, effective_str, listener_id],
    )?;

    let remaining = Duration::from_millis((effective_ms - now_ms).max(1) as u64);
    let mut respawn = None;
    if ex.instance_id.is_none() && !scheduler::is_draining(&tx)? {
        let AllocatedListenerContainer {
            instance_id,
            container_name,
            package,
            settings,
            listener_spec,
            assigned_cidr,
        } = create_dedicated_listener_container(
            &tx,
            &ex.tenant_id,
            &ex.workspace_id,
            &ws.0,
            listener_id,
            ex.generation,
            &ex.revision_id,
            &ex.listener_key,
            ex.limits,
            ip_pool,
        )?;
        tx.execute(
            "UPDATE listeners SET instance_id = ?1, state = 'pending', updated_at = unixepoch()
             WHERE listener_id = ?2",
            params![instance_id, listener_id],
        )?;
        respawn = Some(Box::new(ListenerLaunchPlan {
            listener_id: listener_id.to_owned(),
            generation: ex.generation,
            tenant_id: ex.tenant_id,
            trigger_id: ex.trigger_id,
            revision: ex.revision,
            node_id: node_id.to_owned(),
            instance_id,
            container_name,
            storage_key: ws.0,
            revision_id: ex.revision_id,
            package,
            settings,
            listener_key: ex.listener_key,
            listener_spec,
            credential_ref: ex.credential_ref,
            source_credential: ex.source_credential,
            resume_cursor: ex.resume_cursor,
            limits: ex.limits,
            network: UserNetwork {
                tenant_id: tx.query_row(
                    "SELECT tenant_id FROM listeners WHERE listener_id = ?1",
                    [listener_id],
                    |r| r.get(0),
                )?,
                cidr: assigned_cidr,
            },
            remaining_lease: remaining,
            prior_container: None,
        }));
    }

    tx.commit()?;
    Ok(RenewLeaseOutcome::Extended {
        view: ListenerLeaseView {
            listener_id: listener_id.to_owned(),
            generation: input.generation,
            lease_expires_at: effective_str,
        },
        remaining_lease: remaining,
        respawn,
    })
}

pub fn request_stop_listener(
    db: &mut Connection,
    node_id: &str,
    listener_id: &str,
    generation: i64,
) -> Result<StopListenerOutcome, Failure> {
    if !valid_id(listener_id) || generation < 1 {
        return Err(Failure::Invalid);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let ex = load_existing(&tx, listener_id)?.ok_or(Failure::NotFound)?;
    if ex.generation != generation {
        return Err(Failure::StaleGeneration);
    }

    let active_container: Option<(String, String)> = match ex.instance_id {
        Some(ref inst_id) => tx
            .query_row(
                "SELECT instance_id, container_name FROM instances
                 WHERE instance_id = ?1 AND state IN ('preparing', 'running')",
                [inst_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?,
        None => None,
    };

    if matches!(ex.state.as_str(), "stopped" | "expired" | "failed") && active_container.is_none() {
        if ex.desired_state != "stopped" {
            tx.execute(
                "UPDATE listeners SET desired_state = 'stopped', updated_at = unixepoch() WHERE listener_id = ?1",
                [listener_id],
            )?;
        }
        tx.commit()?;
        return Ok(StopListenerOutcome::AlreadyStopped);
    }

    tx.execute(
        "UPDATE listeners
         SET desired_state = 'stopped',
             state = CASE WHEN state IN ('stopped', 'expired', 'failed') THEN state ELSE 'stopping' END,
             updated_at = unixepoch()
         WHERE listener_id = ?1",
        [listener_id],
    )?;
    let view = read_status_view(&tx, node_id, listener_id)?;
    tx.commit()?;
    Ok(StopListenerOutcome::Stopping {
        view: Box::new(view),
        generation,
        orphan_container: active_container,
    })
}

/// Resets pre-restart listener containers so the node re-confirms active assignments with Scheduler
/// before running connectors again, while keeping all outbox rows intact for recovery.
pub fn recover_on_startup(db: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt = db.prepare(
        "SELECT container_name FROM instances WHERE kind = 'listener' AND state IN ('preparing', 'running')",
    )?;
    let stale = stmt
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    drop(stmt);

    db.execute(
        "UPDATE instances
         SET state = 'stopped', retired_at = COALESCE(retired_at, unixepoch())
         WHERE kind = 'listener' AND state IN ('preparing', 'running')",
        [],
    )?;

    let now_ms = ids::now_millis() as i64;
    db.execute(
        "UPDATE listeners
         SET state = 'stopped', instance_id = NULL, updated_at = unixepoch()
         WHERE desired_state = 'stopped' AND state NOT IN ('stopped', 'expired', 'failed')",
        [],
    )?;
    db.execute(
        "UPDATE listeners
         SET state = 'expired', instance_id = NULL, updated_at = unixepoch()
         WHERE desired_state = 'running' AND lease_expires_at_ms <= ?1
           AND state NOT IN ('stopped', 'expired', 'failed')",
        [now_ms],
    )?;
    db.execute(
        "UPDATE listeners
         SET state = 'pending', instance_id = NULL, updated_at = unixepoch()
         WHERE desired_state = 'running' AND lease_expires_at_ms > ?1
           AND state NOT IN ('stopped', 'expired', 'failed')",
        [now_ms],
    )?;
    Ok(stale)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StopReason {
    Running,
    StopRequested,
    StaleGeneration,
}

struct ActiveControl {
    generation: i64,
    lease_tx: tokio::sync::watch::Sender<Instant>,
    stop_tx: tokio::sync::watch::Sender<StopReason>,
    done_rx: tokio::sync::watch::Receiver<bool>,
}

struct ActiveSocket {
    tx: tokio::sync::mpsc::UnboundedSender<tokio::io::DuplexStream>,
}

pub struct ListenerRegistry {
    active: Mutex<HashMap<String, ActiveControl>>,
    sockets: Mutex<HashMap<String, ActiveSocket>>,
    pub health_poll_interval: Duration,
    pub backoff_cap_override: Option<Duration>,
}

impl Default for ListenerRegistry {
    fn default() -> Self {
        Self {
            active: Mutex::new(HashMap::new()),
            sockets: Mutex::new(HashMap::new()),
            health_poll_interval: Duration::from_millis(500),
            backoff_cap_override: None,
        }
    }
}

impl ListenerRegistry {
    pub fn new(health_poll_interval: Duration, backoff_cap_override: Option<Duration>) -> Self {
        Self {
            active: Mutex::new(HashMap::new()),
            sockets: Mutex::new(HashMap::new()),
            health_poll_interval,
            backoff_cap_override,
        }
    }

    /// Opens an in-process stream connected to the same HTTP/1.1 socket handler as `listener.sock`.
    /// Returns `None` once the listener socket has been revoked on stop, stale generation, or lease expiry.
    pub fn connect_stream(&self, listener_id: &str) -> Option<tokio::io::DuplexStream> {
        let guard = self.sockets.lock().ok()?;
        let entry = guard.get(listener_id)?;
        let (client, server) = tokio::io::duplex(MAX_EVENT_BODY_BYTES + 16 * 1024);
        entry.tx.send(server).ok()?;
        Some(client)
    }

    pub fn extend_lease(&self, listener_id: &str, generation: i64, remaining: Duration) -> bool {
        let Ok(guard) = self.active.lock() else {
            return false;
        };
        let Some(ctrl) = guard.get(listener_id) else {
            return false;
        };
        if ctrl.generation != generation || *ctrl.done_rx.borrow() {
            return false;
        }
        let candidate = Instant::now() + remaining;
        ctrl.lease_tx.send_if_modified(|current| {
            if candidate > *current {
                *current = candidate;
                true
            } else {
                false
            }
        });
        true
    }

    pub fn signal_stop(
        &self,
        listener_id: &str,
        generation: i64,
    ) -> Option<tokio::sync::watch::Receiver<bool>> {
        self.signal(listener_id, generation, StopReason::StopRequested)
    }

    pub fn signal_stale_generation(
        &self,
        listener_id: &str,
        generation: i64,
    ) -> Option<tokio::sync::watch::Receiver<bool>> {
        self.signal(listener_id, generation, StopReason::StaleGeneration)
    }

    fn signal(
        &self,
        listener_id: &str,
        generation: i64,
        reason: StopReason,
    ) -> Option<tokio::sync::watch::Receiver<bool>> {
        let Ok(guard) = self.active.lock() else {
            return None;
        };
        let ctrl = guard.get(listener_id)?;
        if ctrl.generation != generation {
            return None;
        }
        let _ = ctrl.stop_tx.send(reason);
        Some(ctrl.done_rx.clone())
    }

    pub async fn spawn_supervisor(
        self: &Arc<Self>,
        plan: ListenerLaunchPlan,
        db: Arc<Mutex<Connection>>,
        driver: Arc<dyn RuntimeDriver>,
        instance_root: Option<PathBuf>,
        outbox_notify: Arc<tokio::sync::Notify>,
    ) {
        // Stop any older supervisor still registered under this listener_id first.
        let prev_done = {
            let mut guard = self.active.lock().unwrap();
            if let Some(prev) = guard.remove(&plan.listener_id) {
                let _ = prev.stop_tx.send(StopReason::StopRequested);
                Some(prev.done_rx)
            } else {
                None
            }
        };
        if let Some(mut rx) = prev_done {
            while !*rx.borrow() {
                if tokio::time::timeout(Duration::from_secs(5), rx.changed())
                    .await
                    .is_err()
                {
                    break;
                }
            }
        }

        let initial_deadline = Instant::now() + plan.remaining_lease;
        let (lease_tx, lease_rx) = tokio::sync::watch::channel(initial_deadline);
        let (stop_tx, stop_rx) = tokio::sync::watch::channel(StopReason::Running);
        let (done_tx, done_rx) = tokio::sync::watch::channel(false);

        {
            let mut guard = self.active.lock().unwrap();
            guard.insert(
                plan.listener_id.clone(),
                ActiveControl {
                    generation: plan.generation,
                    lease_tx,
                    stop_tx,
                    done_rx,
                },
            );
        }

        let registry = self.clone();
        let poll_interval = self.health_poll_interval;
        let backoff_cap = self.backoff_cap_override;
        tokio::spawn(async move {
            run_supervisor(
                registry.clone(),
                plan.clone(),
                db,
                driver,
                instance_root,
                outbox_notify,
                lease_rx,
                stop_rx,
                poll_interval,
                backoff_cap,
            )
            .await;
            let _ = done_tx.send(true);
            if let Ok(mut guard) = registry.active.lock()
                && guard
                    .get(&plan.listener_id)
                    .is_some_and(|c| c.generation == plan.generation)
            {
                guard.remove(&plan.listener_id);
            }
        });
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_supervisor(
    registry: Arc<ListenerRegistry>,
    plan: ListenerLaunchPlan,
    db: Arc<Mutex<Connection>>,
    driver: Arc<dyn RuntimeDriver>,
    instance_root: Option<PathBuf>,
    outbox_notify: Arc<tokio::sync::Notify>,
    mut lease_rx: tokio::sync::watch::Receiver<Instant>,
    mut stop_rx: tokio::sync::watch::Receiver<StopReason>,
    poll_interval: Duration,
    backoff_cap: Option<Duration>,
) {
    if let Some((_, old_cname)) = plan.prior_container.clone() {
        let d = driver.clone();
        let old_ipc = listener_ipc_dir(instance_root.as_deref(), &old_cname);
        let _ = tokio::task::spawn_blocking(move || d.destroy(&old_cname)).await;
        let _ = fs::remove_dir_all(old_ipc);
    }

    let ipc_dir = listener_ipc_dir(instance_root.as_deref(), &plan.container_name);
    let _ = fs::remove_dir_all(&ipc_dir);
    if let Err(err) = fs::create_dir_all(&ipc_dir) {
        fail_listener(
            &db,
            &plan.listener_id,
            plan.generation,
            &plan.instance_id,
            "ipc_setup_failed",
            &err.to_string(),
        );
        return;
    }
    #[cfg(unix)]
    let _ = fs::set_permissions(&ipc_dir, fs::Permissions::from_mode(0o755));

    // Write read-only source credential file and optional resume-cursor before starting service.
    let cred_path = ipc_dir.join("credential");
    let cred_payload = plan
        .source_credential
        .clone()
        .unwrap_or_else(|| format!("credentialRef={}\n", plan.credential_ref));
    if let Err(err) = write_readonly_ipc_file(&cred_path, cred_payload.as_bytes(), 0o444) {
        let _ = fs::remove_dir_all(&ipc_dir);
        fail_listener(
            &db,
            &plan.listener_id,
            plan.generation,
            &plan.instance_id,
            "credential_delivery_failed",
            &err.to_string(),
        );
        return;
    }
    let cursor_path = ipc_dir.join("resume-cursor");
    if let Some(ref cursor) = plan.resume_cursor
        && let Err(err) = write_readonly_ipc_file(&cursor_path, cursor.as_bytes(), 0o444)
    {
        let _ = fs::remove_dir_all(&ipc_dir);
        fail_listener(
            &db,
            &plan.listener_id,
            plan.generation,
            &plan.instance_id,
            "cursor_delivery_failed",
            &err.to_string(),
        );
        return;
    }

    let sock_path = ipc_dir.join("listener.sock");
    let unix_listener = match tokio::net::UnixListener::bind(&sock_path) {
        Ok(l) => {
            #[cfg(unix)]
            let _ = fs::set_permissions(&sock_path, fs::Permissions::from_mode(0o666));
            Some(l)
        }
        #[cfg(not(target_os = "linux"))]
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => None,
        Err(err) => {
            let _ = fs::remove_dir_all(&ipc_dir);
            fail_listener(
                &db,
                &plan.listener_id,
                plan.generation,
                &plan.instance_id,
                "socket_bind_failed",
                &err.to_string(),
            );
            return;
        }
    };

    let (sock_stop_tx, sock_stop_rx) = tokio::sync::watch::channel(false);
    let (mem_tx, mem_rx) = tokio::sync::mpsc::unbounded_channel();
    if let Ok(mut guard) = registry.sockets.lock() {
        guard.insert(plan.listener_id.clone(), ActiveSocket { tx: mem_tx });
    }
    let sock_ctx = Arc::new(SocketContext {
        db: db.clone(),
        outbox_notify,
        lease_rx: lease_rx.clone(),
        stop_rx: stop_rx.clone(),
        listener_id: plan.listener_id.clone(),
        generation: plan.generation,
        tenant_id: plan.tenant_id.clone(),
        trigger_id: plan.trigger_id.clone(),
        revision: plan.revision,
        node_id: plan.node_id.clone(),
        allowed_events: plan.listener_spec.events.iter().cloned().collect(),
    });
    let socket_task = tokio::spawn(serve_listener_socket(
        unix_listener,
        mem_rx,
        sock_ctx,
        sock_stop_rx,
    ));

    // Move state -> starting.
    update_listener_state(&db, &plan.listener_id, plan.generation, "starting", None);

    // Check if stop/expiry happened before provisioning.
    if *stop_rx.borrow() != StopReason::Running || Instant::now() >= *lease_rx.borrow() {
        let terminal = if *stop_rx.borrow() != StopReason::Running {
            "stopped"
        } else {
            "expired"
        };
        revoke_ipc_and_destroy(
            &registry,
            &plan.listener_id,
            sock_stop_tx,
            socket_task,
            &ipc_dir,
            &driver,
            &plan.container_name,
            false,
        )
        .await;
        finalize_listener(
            &db,
            &plan.listener_id,
            plan.generation,
            &plan.instance_id,
            terminal,
            None,
        );
        return;
    }

    let provision_req = Provision {
        id: plan.instance_id.clone(),
        name: plan.container_name.clone(),
        package: plan.package.clone(),
        settings: plan.settings.clone(),
        llm_credential: None,
        service_module: Some(include_str!("listener-service.nix").to_owned()),
        listener: Some(ListenerRuntimeConfig {
            key: plan.listener_key.clone(),
            executable: plan.listener_spec.executable.clone(),
            args: plan.listener_spec.args.clone(),
            restart_sec: plan.listener_spec.restart_sec,
            ipc_host_dir: ipc_dir.clone(),
        }),
        limits: plan.limits,
        network: plan.network.clone(),
        workspace_key: plan.storage_key.clone(),
    };
    let d_prov = driver.clone();
    let cname_start = plan.container_name.clone();
    let started = tokio::task::spawn_blocking(move || {
        let running = d_prov.provision(provision_req)?;
        d_prov.start_service(&cname_start, LISTENER_UNIT)?;
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(running)
    })
    .await;

    match started {
        Ok(Ok(running)) => {
            if let Ok(conn) = db.lock() {
                let _ =
                    scheduler::mark_instance_ready(&conn, &plan.instance_id, &running.system_path);
                let _ = scheduler::record_revision_system_path(
                    &conn,
                    &plan.revision_id,
                    &running.system_path,
                );
                let hb = ids::format_rfc3339_secs(ids::now_secs());
                let _ = conn.execute(
                    "UPDATE listeners
                     SET state = 'running', last_heartbeat_at = ?1, last_error_code = NULL,
                         consecutive_failures = 0, updated_at = unixepoch()
                     WHERE listener_id = ?2 AND generation = ?3 AND desired_state = 'running'",
                    params![hb, plan.listener_id, plan.generation],
                );
            }
        }
        Ok(Err(err)) => {
            revoke_ipc_and_destroy(
                &registry,
                &plan.listener_id,
                sock_stop_tx,
                socket_task,
                &ipc_dir,
                &driver,
                &plan.container_name,
                true,
            )
            .await;
            fail_listener(
                &db,
                &plan.listener_id,
                plan.generation,
                &plan.instance_id,
                "provision_failed",
                &err.to_string(),
            );
            return;
        }
        Err(_) => {
            revoke_ipc_and_destroy(
                &registry,
                &plan.listener_id,
                sock_stop_tx,
                socket_task,
                &ipc_dir,
                &driver,
                &plan.container_name,
                true,
            )
            .await;
            fail_listener(
                &db,
                &plan.listener_id,
                plan.generation,
                &plan.instance_id,
                "provision_panicked",
                "listener provisioning task panicked",
            );
            return;
        }
    }

    // Supervise monotonic lease + systemd process health.
    let mut consecutive_failures = 0u32;
    let mut ticker = tokio::time::interval(poll_interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let (terminal_state, terminal_err) = loop {
        let deadline = *lease_rx.borrow();
        let stop_reason = *stop_rx.borrow();
        if stop_reason != StopReason::Running {
            let err = (stop_reason == StopReason::StaleGeneration).then_some("stale_generation");
            break ("stopped", err);
        }
        if Instant::now() >= deadline {
            break ("expired", None);
        }

        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => {
                if Instant::now() >= *lease_rx.borrow() {
                    break ("expired", None);
                }
            }
            _ = lease_rx.changed() => {}
            _ = stop_rx.changed() => {}
            _ = ticker.tick() => {
                let d_chk = driver.clone();
                let cname = plan.container_name.clone();
                let exited = tokio::task::spawn_blocking(move || {
                    d_chk.service_exit(&cname, LISTENER_UNIT)
                })
                .await
                .ok()
                .flatten();

                if let Some(_reason) = exited {
                    consecutive_failures += 1;
                    if consecutive_failures >= MAX_CONSECUTIVE_FAILURES {
                        eprintln!(
                            "ALERT: resident listener {} (gen {}) exceeded failure threshold ({})",
                            plan.listener_id, plan.generation, consecutive_failures
                        );
                        break ("failed", Some("process_crash_loop"));
                    }
                    if let Ok(conn) = db.lock() {
                        let _ = conn.execute(
                            "UPDATE listeners
                             SET state = 'backoff', last_error_code = 'process_exited',
                                 consecutive_failures = ?1, updated_at = unixepoch()
                             WHERE listener_id = ?2 AND generation = ?3 AND desired_state = 'running'",
                            params![consecutive_failures, plan.listener_id, plan.generation],
                        );
                    }
                    let raw_backoff = Duration::from_secs(u64::from(plan.listener_spec.restart_sec));
                    let wait_dur = backoff_cap.map_or(raw_backoff, |cap| raw_backoff.min(cap));
                    let sleep_deadline = (Instant::now() + wait_dur).min(*lease_rx.borrow());
                    tokio::select! {
                        _ = tokio::time::sleep_until(sleep_deadline) => {}
                        _ = stop_rx.changed() => {}
                    }
                    if *stop_rx.borrow() != StopReason::Running {
                        let err = (*stop_rx.borrow() == StopReason::StaleGeneration)
                            .then_some("stale_generation");
                        break ("stopped", err);
                    }
                    if Instant::now() >= *lease_rx.borrow() {
                        break ("expired", None);
                    }
                    // Restart within valid lease.
                    let d_restart = driver.clone();
                    let cname = plan.container_name.clone();
                    let restarted = tokio::task::spawn_blocking(move || {
                        d_restart.start_service(&cname, LISTENER_UNIT)
                    })
                    .await;
                    if matches!(restarted, Ok(Ok(_))) {
                        consecutive_failures = 0;
                        let hb = ids::format_rfc3339_secs(ids::now_secs());
                        if let Ok(conn) = db.lock() {
                            let _ = conn.execute(
                                "UPDATE listeners
                                 SET state = 'running', last_heartbeat_at = ?1, last_error_code = NULL,
                                     consecutive_failures = 0, updated_at = unixepoch()
                                 WHERE listener_id = ?2 AND generation = ?3 AND desired_state = 'running'",
                                params![hb, plan.listener_id, plan.generation],
                            );
                        }
                    }
                } else {
                    consecutive_failures = 0;
                    let hb = ids::format_rfc3339_secs(ids::now_secs());
                    if let Ok(conn) = db.lock() {
                        let _ = conn.execute(
                            "UPDATE listeners
                             SET state = CASE WHEN desired_state = 'running' THEN 'running' ELSE state END,
                                 last_heartbeat_at = ?1, consecutive_failures = 0, updated_at = unixepoch()
                             WHERE listener_id = ?2 AND generation = ?3 AND desired_state = 'running'",
                            params![hb, plan.listener_id, plan.generation],
                        );
                    }
                }
            }
        }
    };

    update_listener_state(
        &db,
        &plan.listener_id,
        plan.generation,
        "stopping",
        terminal_err,
    );
    revoke_ipc_and_destroy(
        &registry,
        &plan.listener_id,
        sock_stop_tx,
        socket_task,
        &ipc_dir,
        &driver,
        &plan.container_name,
        true,
    )
    .await;
    finalize_listener(
        &db,
        &plan.listener_id,
        plan.generation,
        &plan.instance_id,
        terminal_state,
        terminal_err,
    );
}

fn write_readonly_ipc_file(path: &Path, data: &[u8], mode: u32) -> std::io::Result<()> {
    let _ = fs::remove_file(path);
    fs::write(path, data)?;
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    #[cfg(not(unix))]
    let _ = mode;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn revoke_ipc_and_destroy(
    registry: &ListenerRegistry,
    listener_id: &str,
    sock_stop_tx: tokio::sync::watch::Sender<bool>,
    socket_task: tokio::task::JoinHandle<()>,
    ipc_dir: &Path,
    driver: &Arc<dyn RuntimeDriver>,
    container_name: &str,
    provisioned: bool,
) {
    // 1. Immediately revoke reporting socket and source credential file.
    if let Ok(mut guard) = registry.sockets.lock() {
        guard.remove(listener_id);
    }
    let _ = sock_stop_tx.send(true);
    let _ = fs::remove_file(ipc_dir.join("listener.sock"));
    let _ = fs::remove_file(ipc_dir.join("credential"));
    let _ = fs::remove_file(ipc_dir.join("resume-cursor"));
    let _ = tokio::time::timeout(Duration::from_secs(2), socket_task).await;

    // 2. Confirm guest process exit and destroy dedicated container before releasing quota.
    if provisioned {
        let d = driver.clone();
        let cname = container_name.to_owned();
        let _ = tokio::task::spawn_blocking(move || {
            let _ = d.stop_service(&cname, LISTENER_UNIT);
            let _ = d.destroy(&cname);
        })
        .await;
    }
    let _ = fs::remove_dir_all(ipc_dir);
}

fn update_listener_state(
    db: &Mutex<Connection>,
    listener_id: &str,
    generation: i64,
    state: &str,
    err_code: Option<&str>,
) {
    if let Ok(conn) = db.lock() {
        let _ = conn.execute(
            "UPDATE listeners
             SET state = ?1, last_error_code = COALESCE(?2, last_error_code), updated_at = unixepoch()
             WHERE listener_id = ?3 AND generation = ?4",
            params![state, err_code, listener_id, generation],
        );
    }
}

fn fail_listener(
    db: &Mutex<Connection>,
    listener_id: &str,
    generation: i64,
    instance_id: &str,
    code: &str,
    reason: &str,
) {
    if let Ok(conn) = db.lock() {
        let _ = scheduler::mark_instance_failed(&conn, instance_id, reason);
        let _ = conn.execute(
            "UPDATE listeners
             SET state = 'failed', instance_id = NULL, last_error_code = ?1, updated_at = unixepoch()
             WHERE listener_id = ?2 AND generation = ?3",
            params![code, listener_id, generation],
        );
    }
}

fn finalize_listener(
    db: &Mutex<Connection>,
    listener_id: &str,
    generation: i64,
    instance_id: &str,
    terminal_state: &str,
    err_code: Option<&str>,
) {
    if let Ok(conn) = db.lock() {
        let _ = scheduler::mark_instance_stopped(&conn, instance_id);
        let _ = conn.execute(
            "UPDATE listeners
             SET state = ?1, instance_id = NULL,
                 last_error_code = COALESCE(?2, last_error_code),
                 updated_at = unixepoch()
             WHERE listener_id = ?3 AND generation = ?4",
            params![terminal_state, err_code, listener_id, generation],
        );
    }
}

struct SocketContext {
    db: Arc<Mutex<Connection>>,
    outbox_notify: Arc<tokio::sync::Notify>,
    lease_rx: tokio::sync::watch::Receiver<Instant>,
    stop_rx: tokio::sync::watch::Receiver<StopReason>,
    listener_id: String,
    generation: i64,
    tenant_id: String,
    trigger_id: String,
    revision: i64,
    node_id: String,
    allowed_events: HashSet<String>,
}

async fn serve_listener_socket(
    listener: Option<tokio::net::UnixListener>,
    mut mem_rx: tokio::sync::mpsc::UnboundedReceiver<tokio::io::DuplexStream>,
    ctx: Arc<SocketContext>,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
            Some(stream) = mem_rx.recv() => {
                let c = ctx.clone();
                tokio::spawn(async move {
                    let _ = handle_http_stream(stream, c).await;
                });
            }
            accepted = async {
                match listener.as_ref() {
                    Some(l) => l.accept().await.ok(),
                    None => std::future::pending().await,
                }
            } => {
                let Some((stream, _)) = accepted else { break };
                let c = ctx.clone();
                tokio::spawn(async move {
                    let _ = handle_http_stream(stream, c).await;
                });
            }
        }
    }
}

async fn handle_http_stream<S>(mut stream: S, ctx: Arc<SocketContext>) -> Result<(), ()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > 32 * 1024 {
            write_http_response(
                &mut stream,
                Problem::validation("HTTP 请求头过大").into_response(),
            )
            .await?;
            return Ok(());
        }
    };

    let (method, path, content_length) = {
        let Ok(head) = std::str::from_utf8(&buf[..header_end - 4]) else {
            write_http_response(
                &mut stream,
                Problem::validation("无效的 HTTP 请求头编码").into_response(),
            )
            .await?;
            return Ok(());
        };
        let mut lines = head.split("\r\n");
        let Some(req_line) = lines.next() else {
            return Ok(());
        };
        let mut parts = req_line.split_whitespace();
        let (Some(method), Some(raw_target), Some(_ver)) =
            (parts.next(), parts.next(), parts.next())
        else {
            write_http_response(
                &mut stream,
                Problem::validation("无效的 HTTP 请求行").into_response(),
            )
            .await?;
            return Ok(());
        };
        let path = raw_target
            .split('?')
            .next()
            .unwrap_or(raw_target)
            .to_owned();
        let mut content_length = 0usize;
        for line in lines {
            if let Some((name, val)) = line.split_once(':')
                && name.trim().eq_ignore_ascii_case("content-length")
            {
                let Ok(len) = val.trim().parse::<usize>() else {
                    write_http_response(
                        &mut stream,
                        Problem::validation("无效的 Content-Length").into_response(),
                    )
                    .await?;
                    return Ok(());
                };
                content_length = len;
            }
        }
        (method.to_owned(), path, content_length)
    };

    if content_length > MAX_EVENT_BODY_BYTES {
        write_http_response(
            &mut stream,
            Problem::from_failure(Failure::PayloadTooLarge).into_response(),
        )
        .await?;
        return Ok(());
    }

    while buf.len() - header_end < content_length {
        let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?;
        if n == 0 {
            return Err(());
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.len() - header_end > MAX_EVENT_BODY_BYTES {
            write_http_response(
                &mut stream,
                Problem::from_failure(Failure::PayloadTooLarge).into_response(),
            )
            .await?;
            return Ok(());
        }
    }

    let body_bytes = Bytes::copy_from_slice(&buf[header_end..header_end + content_length]);
    let resp = match (method.as_str(), path.as_str()) {
        ("POST", "/v1/events") => match post_connector_event(&ctx, body_bytes) {
            Ok(res) => res.into_response(),
            Err(prob) => prob.into_response(),
        },
        ("GET", p) if p.starts_with("/v1/events/") => {
            let event_id = &p["/v1/events/".len()..];
            match get_connector_event(&ctx, event_id) {
                Ok(res) => res.into_response(),
                Err(prob) => prob.into_response(),
            }
        }
        _ => Problem::not_found("未知的本地监听接口路径").into_response(),
    };
    write_http_response(&mut stream, resp).await
}

async fn write_http_response<S>(stream: &mut S, resp: Response<Body>) -> Result<(), ()>
where
    S: tokio::io::AsyncWrite + Unpin,
{
    let status = resp.status();
    let reason = status.canonical_reason().unwrap_or("OK");
    let ct = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_owned();
    let body = to_bytes(resp.into_body(), MAX_EVENT_BODY_BYTES + 4096)
        .await
        .map_err(|_| ())?;
    let head = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        status.as_u16(),
        body.len()
    );
    stream.write_all(head.as_bytes()).await.map_err(|_| ())?;
    stream.write_all(&body).await.map_err(|_| ())?;
    stream.flush().await.map_err(|_| ())?;
    Ok(())
}

fn post_connector_event(
    ctx: &SocketContext,
    body: Bytes,
) -> Result<(StatusCode, Json<ConnectorEventAckView>), Problem> {
    if body.len() > MAX_EVENT_BODY_BYTES {
        return Err(Problem::from_failure(Failure::PayloadTooLarge));
    }
    match *ctx.stop_rx.borrow() {
        StopReason::Running => {}
        StopReason::StaleGeneration => {
            return Err(Problem::from_failure(Failure::StaleGeneration));
        }
        StopReason::StopRequested => {
            return Err(Problem::from_failure(Failure::Conflict));
        }
    }
    if Instant::now() >= *ctx.lease_rx.borrow() {
        return Err(Problem::from_failure(Failure::LeaseExpired));
    }

    let input: ConnectorEventInput = serde_json::from_slice(&body)
        .map_err(|e| Problem::validation(format!("事件 JSON 格式无效：{e}")))?;
    if !ctx.allowed_events.contains(&input.r#type) {
        return Err(Problem::validation("事件类型不在角色包允许集合内"));
    }
    let src_id = input.source_event_id.trim();
    if src_id.is_empty() || src_id.len() > 256 || src_id.chars().any(char::is_control) {
        return Err(Problem::validation("sourceEventId 无效"));
    }
    let (_, occurred_at_utc) = ids::parse_rfc3339_millis(&input.occurred_at)
        .ok_or_else(|| Problem::validation("occurredAt 必须为 RFC 3339 时间字符串"))?;
    if let Some(ref c) = input.cursor
        && (c.len() > 1024 || c.chars().any(char::is_control))
    {
        return Err(Problem::validation("cursor 无效"));
    }

    let digest_bytes = serde_json::to_vec(&(
        &input.r#type,
        &occurred_at_utc,
        &input.cursor,
        &input.payload,
    ))
    .map_err(|_| Problem::internal())?;
    let content_hash = ids::sha256_hex(&digest_bytes);

    let (status_code, ack) = {
        let mut conn = ctx.db.lock().map_err(|_| Problem::internal())?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| Problem::internal())?;

        // Re-verify active generation and lease state in SQLite inside the transaction.
        let active_row: Option<(i64, String, String, i64)> = tx
            .query_row(
                "SELECT generation, desired_state, state, generation_halted
                 FROM listeners WHERE listener_id = ?1",
                [&ctx.listener_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(|_| Problem::internal())?;
        let Some((db_gen, desired, st, halted)) = active_row else {
            return Err(Problem::not_found("Listener 不存在"));
        };
        if db_gen != ctx.generation || halted != 0 {
            return Err(Problem::from_failure(Failure::StaleGeneration));
        }
        if st == "expired" {
            return Err(Problem::from_failure(Failure::LeaseExpired));
        }
        if desired != "running" || matches!(st.as_str(), "stopping" | "stopped" | "failed") {
            return Err(Problem::from_failure(Failure::Conflict));
        }

        let existing: Option<(String, String)> = tx
            .query_row(
                "SELECT event_id, content_hash FROM listener_event_outbox
                 WHERE tenant_id = ?1 AND trigger_id = ?2 AND revision = ?3 AND source_event_id = ?4",
                params![ctx.tenant_id, ctx.trigger_id, ctx.revision, src_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|_| Problem::internal())?;

        if let Some((existing_id, existing_hash)) = existing {
            if existing_hash != content_hash {
                return Err(Problem::from_failure(Failure::IdempotencyKeyReused));
            }
            (
                StatusCode::OK,
                ConnectorEventAckView {
                    event_id: existing_id,
                    status: "duplicate".into(),
                },
            )
        } else {
            let event_id = ids::ulid("evt_");
            let outbound = json!({
                "eventId": event_id,
                "tenantId": ctx.tenant_id,
                "triggerId": ctx.trigger_id,
                "revision": ctx.revision,
                "listenerId": ctx.listener_id,
                "nodeId": ctx.node_id,
                "generation": ctx.generation,
                "type": input.r#type,
                "sourceEventId": src_id,
                "occurredAt": occurred_at_utc,
                "cursor": input.cursor,
                "payload": input.payload,
            });
            let payload_json = serde_json::to_string(&outbound).map_err(|_| Problem::internal())?;
            if payload_json.len() > MAX_EVENT_BODY_BYTES + 4096 {
                return Err(Problem::from_failure(Failure::PayloadTooLarge));
            }
            tx.execute(
                "INSERT INTO listener_event_outbox(
                    event_id, tenant_id, trigger_id, revision, listener_id, node_id, generation,
                    event_type, source_event_id, occurred_at, cursor, content_hash, payload_json
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    event_id,
                    ctx.tenant_id,
                    ctx.trigger_id,
                    ctx.revision,
                    ctx.listener_id,
                    ctx.node_id,
                    ctx.generation,
                    input.r#type,
                    src_id,
                    occurred_at_utc,
                    input.cursor,
                    content_hash,
                    payload_json,
                ],
            )
            .map_err(|_| Problem::internal())?;
            let hb = ids::format_rfc3339_secs(ids::now_secs());
            let _ = tx.execute(
                "UPDATE listeners SET last_heartbeat_at = ?1, updated_at = unixepoch()
                 WHERE listener_id = ?2 AND generation = ?3",
                params![hb, ctx.listener_id, ctx.generation],
            );
            tx.commit().map_err(|_| Problem::internal())?;
            (
                StatusCode::ACCEPTED,
                ConnectorEventAckView {
                    event_id,
                    status: "accepted".into(),
                },
            )
        }
    };

    if status_code == StatusCode::ACCEPTED {
        ctx.outbox_notify.notify_one();
    }
    Ok((status_code, Json(ack)))
}

fn get_connector_event(
    ctx: &SocketContext,
    event_id: &str,
) -> Result<Json<ConnectorEventStatusView>, Problem> {
    if !valid_id(event_id) {
        return Err(Problem::validation("eventId 无效"));
    }
    let conn = ctx.db.lock().map_err(|_| Problem::internal())?;
    let status: Option<String> = conn
        .query_row(
            "SELECT status FROM listener_event_outbox
             WHERE event_id = ?1 AND listener_id = ?2",
            params![event_id, ctx.listener_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| Problem::internal())?;
    let Some(status) = status else {
        return Err(Problem::not_found("事件不存在"));
    };
    Ok(Json(ConnectorEventStatusView {
        event_id: event_id.to_owned(),
        status,
    }))
}
