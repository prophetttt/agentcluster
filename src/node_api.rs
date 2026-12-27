//! Internal HTTP API for the NixOS runtime node agent.
pub mod openapi;
mod turns;

use crate::{
    blueprint::{LlmMode, Package, Preview},
    engine::{EngineRegistry, TurnHandle},
    ids,
    instance_runtime::{self, Provision, RuntimeDriver},
    listeners::{
        self, DeleteListenerQuery, ListenerLeaseView, ListenerListQuery, ListenerListView,
        ListenerRegistry, ListenerStatusView, PutListenerInput, RenewLeaseOutcome,
        RenewListenerLeaseInput, StopListenerOutcome, UpsertListenerOutcome,
    },
    migrations, network,
    outbox::{
        self, DefaultOutboxTransport, OutboxEventView, OutboxListView, OutboxQueue, OutboxTransport,
    },
    problem::Problem,
    resources::{self, Limits, Quota, TenantResourcesView},
    run_token::{GATEWAY_AUDIENCE, NodeSigner, RunClaims},
    scheduler::{
        self, CreateExecutionInput, ExecutionLeaseView, ExecutionListView, ExecutionStatusView,
        LlmCredentialListView, LlmCredentialView, NodeStats, PersonalBlueprintListView,
        PersonalBlueprintView, PutLlmCredentialInput, PutPersonalBlueprintInput,
        RevisionDetailView, RevisionListView, RevisionView, UpsertWorkspaceInput,
        WorkspaceListView, WorkspaceView,
    },
};
use axum::{
    Json, Router,
    extract::{Path as RoutePath, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    error::Error,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

struct NodeApp {
    driver: Arc<dyn RuntimeDriver>,
    engines: EngineRegistry,
    listeners: Arc<ListenerRegistry>,
    signer: Arc<NodeSigner>,
    db: Arc<Mutex<Connection>>,
    cleanup: Arc<tokio::sync::Notify>,
    outbox_notify: Arc<tokio::sync::Notify>,
    outbox_transport: Arc<dyn OutboxTransport>,
    scheduler_url: Option<String>,
    trigger_url: Option<String>,
    token: String,
    no_auth: bool,
    instance_root: Option<PathBuf>,
    ip_pool: Option<String>,
}

pub struct NodeRuntimeOptions {
    pub ip_pool: Option<String>,
    pub instance_root: Option<PathBuf>,
    pub scheduler_url: Option<String>,
    pub trigger_url: Option<String>,
    pub outbox_transport: Arc<dyn OutboxTransport>,
    pub listeners: Arc<ListenerRegistry>,
}

impl Default for NodeRuntimeOptions {
    fn default() -> Self {
        Self {
            ip_pool: None,
            instance_root: None,
            scheduler_url: None,
            trigger_url: None,
            outbox_transport: Arc::new(DefaultOutboxTransport::default()),
            listeners: Arc::new(ListenerRegistry::default()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct NodeStatusView {
    pub node_id: String,
    pub draining: bool,
    pub stats: NodeStats,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DrainInput {
    pub draining: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TenantNetworkView {
    pub tenant_id: String,
    pub cidr: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetNetworkInput {
    pub cidr: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PutRevisionInput {
    pub package: Package,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RetireInput {
    pub tenant_id: String,
    #[serde(default)]
    pub pool_key: Option<String>,
    #[serde(default)]
    pub instance_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RetireResultView {
    pub retired_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TurnInput {
    pub goal: String,
    #[serde(default)]
    pub model: Option<String>,
}

#[derive(Debug, Clone, Deserialize, utoipa::IntoParams)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceListQuery {
    pub tenant_id: Option<String>,
    pub include_deleted: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, utoipa::IntoParams)]
#[serde(rename_all = "camelCase")]
pub struct PersonalBlueprintListQuery {
    pub tenant_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, utoipa::IntoParams)]
#[serde(rename_all = "camelCase")]
pub struct LlmCredentialListQuery {
    pub tenant_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize, utoipa::IntoParams)]
#[serde(rename_all = "camelCase")]
pub struct ExecutionListQuery {
    pub tenant_id: Option<String>,
    pub blueprint_key: Option<String>,
    pub instance_id: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Deserialize, utoipa::IntoParams)]
#[serde(rename_all = "camelCase")]
pub struct OutboxListQuery {
    pub queue: Option<OutboxQueue>,
    pub state: Option<String>,
    pub limit: Option<usize>,
}

pub fn router_with_options(
    db_path: &Path,
    token: String,
    no_auth: bool,
) -> Result<Router, Box<dyn Error>> {
    let node_id = std::env::var("AGENTCLUSTER_NODE_ID").unwrap_or_else(|_| "local".into());
    let key_path = std::env::var("AGENTCLUSTER_NODE_KEY_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let mut p = db_path.as_os_str().to_os_string();
            p.push(".node.key");
            PathBuf::from(p)
        });
    let signer = NodeSigner::load_or_generate(node_id, &key_path)?;
    let non_empty = |k: &str| {
        std::env::var(k)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    };
    let opts = NodeRuntimeOptions {
        ip_pool: non_empty("AGENTCLUSTER_IP_POOL"),
        instance_root: non_empty("AGENTCLUSTER_INSTANCE_ROOT").map(PathBuf::from),
        scheduler_url: non_empty("AGENTCLUSTER_SCHEDULER_URL"),
        trigger_url: non_empty("AGENTCLUSTER_TRIGGER_URL"),
        outbox_transport: Arc::new(DefaultOutboxTransport::from_env()),
        ..Default::default()
    };
    router_with_runtime_options(
        db_path,
        signer,
        Arc::new(instance_runtime::LocalNixos),
        EngineRegistry::with_defaults(),
        token,
        no_auth,
        opts,
    )
}

pub fn router_with_driver(
    db_path: &Path,
    signer: NodeSigner,
    driver: Arc<dyn RuntimeDriver>,
    token: String,
    no_auth: bool,
    ip_pool: Option<String>,
    instance_root: Option<PathBuf>,
) -> Result<Router, Box<dyn Error>> {
    router_with_driver_and_engines(
        db_path,
        signer,
        driver,
        EngineRegistry::with_defaults(),
        token,
        no_auth,
        ip_pool,
        instance_root,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn router_with_driver_and_engines(
    db_path: &Path,
    signer: NodeSigner,
    driver: Arc<dyn RuntimeDriver>,
    engines: EngineRegistry,
    token: String,
    no_auth: bool,
    ip_pool: Option<String>,
    instance_root: Option<PathBuf>,
) -> Result<Router, Box<dyn Error>> {
    router_with_runtime_options(
        db_path,
        signer,
        driver,
        engines,
        token,
        no_auth,
        NodeRuntimeOptions {
            ip_pool,
            instance_root,
            ..Default::default()
        },
    )
}

pub fn router_with_runtime_options(
    db_path: &Path,
    signer: NodeSigner,
    driver: Arc<dyn RuntimeDriver>,
    engines: EngineRegistry,
    token: String,
    no_auth: bool,
    opts: NodeRuntimeOptions,
) -> Result<Router, Box<dyn Error>> {
    if !no_auth && token.is_empty() {
        return Err("AGENTCLUSTER_NODE_TOKEN must not be empty (or pass --no-auth)".into());
    }
    let db = migrations::open(db_path)?;
    if no_auth {
        eprintln!(
            "WARNING: running node agent '{}' in NO-AUTH debug mode",
            signer.node_id()
        );
    }
    let state = Arc::new(NodeApp {
        driver,
        engines,
        listeners: opts.listeners,
        signer: Arc::new(signer),
        db: Arc::new(Mutex::new(db)),
        cleanup: Default::default(),
        outbox_notify: Default::default(),
        outbox_transport: opts.outbox_transport,
        scheduler_url: opts.scheduler_url,
        trigger_url: opts.trigger_url,
        token,
        no_auth,
        instance_root: opts.instance_root,
        ip_pool: opts.ip_pool,
    });

    let stale = {
        let db = state.db.lock().map_err(|_| "node database lock poisoned")?;
        scheduler::set_node_id(&db, state.signer.node_id())?;
        turns::recover(&db, state.instance_root.as_deref())?;
        let mut stale = scheduler::recover_on_startup(&db)?;
        stale.extend(listeners::recover_on_startup(&db)?);
        stale
    };
    spawn_maintenance(state.clone(), stale);
    spawn_outbox_worker(state.clone());

    Ok(Router::new()
        .route("/healthz", get(healthz))
        .route("/internal/v1/jwks.json", get(jwks))
        .route("/internal/v1/node", get(get_node))
        .route("/internal/v1/node/drain", put(set_drain))
        .route("/internal/v1/workspaces", get(list_workspaces))
        .route(
            "/internal/v1/workspaces/{workspace_id}",
            get(get_workspace)
                .put(upsert_workspace)
                .delete(delete_workspace),
        )
        .route(
            "/internal/v1/tenants/{tenant_id}/network",
            get(get_network).put(put_network).delete(delete_network),
        )
        .route(
            "/internal/v1/tenants/{tenant_id}/resources",
            get(get_resources).put(put_quota),
        )
        .route(
            "/internal/v1/tenants/{tenant_id}/instances/{instance_id}/resources",
            put(resize_instance),
        )
        .route("/internal/v1/revisions", get(list_revisions))
        .route("/internal/v1/revisions/preview", post(preview_revision))
        .route(
            "/internal/v1/revisions/{revision_id}",
            get(get_revision).put(put_revision).delete(delete_revision),
        )
        .route(
            "/internal/v1/personal-blueprints",
            get(list_personal_blueprints),
        )
        .route(
            "/internal/v1/personal-blueprints/{blueprint_id}",
            get(get_personal_blueprint)
                .put(put_personal_blueprint)
                .delete(delete_personal_blueprint),
        )
        .route("/internal/v1/llm-credentials", get(list_llm_credentials))
        .route(
            "/internal/v1/llm-credentials/{credential_id}",
            get(get_llm_credential)
                .put(put_llm_credential)
                .delete(delete_llm_credential),
        )
        .route("/internal/v1/instances/retire", post(retire_instances))
        .route(
            "/internal/v1/executions",
            get(list_executions).post(create_execution),
        )
        .route(
            "/internal/v1/executions/{run_id}",
            get(get_execution).delete(cancel_execution),
        )
        .route("/internal/v1/executions/{run_id}/turn", post(turns::submit))
        .route("/internal/v1/listeners", get(list_listeners))
        .route(
            "/internal/v1/listeners/{listener_id}",
            get(get_listener).put(put_listener).delete(delete_listener),
        )
        .route(
            "/internal/v1/listeners/{listener_id}/lease",
            put(renew_listener_lease),
        )
        .route("/internal/v1/outbox", get(list_outbox))
        .route(
            "/internal/v1/outbox/{event_id}/replay",
            post(replay_outbox_event),
        )
        .route(
            "/internal/v1/outbox/{event_id}",
            delete(dispose_outbox_event),
        )
        .with_state(state))
}

fn spawn_outbox_worker(state: Arc<NodeApp>) {
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    if state.scheduler_url.is_none() && state.trigger_url.is_none() {
        return;
    }
    let notify = state.outbox_notify.clone();
    let weak = Arc::downgrade(&state);
    tokio::spawn(async move {
        // Kick once immediately on startup to recover persisted outbox records.
        let mut timer = tokio::time::interval(Duration::from_secs(1));
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let Some(app) = weak.upgrade() else { break };
            if let Some(ref url) = app.scheduler_url {
                outbox::flush_run_events(&app.db, &app.outbox_transport, url).await;
            }
            if let Some(ref url) = app.trigger_url {
                let (_, halted) =
                    outbox::flush_listener_events(&app.db, &app.outbox_transport, url).await;
                for (lid, generation) in halted {
                    let _ = app.listeners.signal_stale_generation(&lid, generation);
                }
            }
            drop(app);
            tokio::select! {
                _ = timer.tick() => {}
                _ = notify.notified() => {}
            }
        }
    });
}

fn spawn_maintenance(state: Arc<NodeApp>, stale_containers: Vec<String>) {
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    let cleanup = state.cleanup.clone();
    let weak = Arc::downgrade(&state);
    tokio::spawn(async move {
        if let Some(app) = weak.upgrade() {
            for name in stale_containers {
                let driver = app.driver.clone();
                let ipc = listeners::listener_ipc_dir(app.instance_root.as_deref(), &name);
                let _ = fs::remove_dir_all(ipc);
                let _ = tokio::task::spawn_blocking(move || driver.destroy(&name)).await;
            }
        }
        let mut timer = tokio::time::interval(std::time::Duration::from_secs(15));
        loop {
            tokio::select! {
                _ = timer.tick() => {}
                _ = cleanup.notified() => {}
            }
            let Some(app) = weak.upgrade() else { break };
            let to_remove = app
                .db
                .lock()
                .ok()
                .and_then(|db| scheduler::tokens_to_remove(&db).ok())
                .unwrap_or_default();
            for (run_id, name) in to_remove {
                let driver = app.driver.clone();
                let rid = run_id.clone();
                let removed =
                    tokio::task::spawn_blocking(move || driver.remove_run_token(&name, &rid)).await;
                if matches!(removed, Ok(Ok(())))
                    && let Ok(db) = app.db.lock()
                {
                    let _ = scheduler::mark_token_removed(&db, &run_id);
                }
            }
            let retired = app
                .db
                .lock()
                .ok()
                .and_then(|db| {
                    let _ = scheduler::reap(&db);
                    scheduler::retired_containers(&db).ok()
                })
                .unwrap_or_default();
            app.outbox_notify.notify_one();
            for (instance_id, name) in retired {
                let driver = app.driver.clone();
                let res = tokio::task::spawn_blocking(move || driver.destroy(&name)).await;
                if matches!(res, Ok(Ok(())))
                    && let Ok(db) = app.db.lock()
                {
                    let _ = scheduler::mark_instance_stopped(&db, &instance_id);
                } else {
                    eprintln!("container cleanup failed for {instance_id}");
                }
            }
        }
    });
}

fn authorize(headers: &HeaderMap, state: &NodeApp) -> Result<(), Problem> {
    if state.no_auth {
        return Ok(());
    }
    let presented = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .ok_or_else(|| Problem::unauthenticated("缺少 Bearer 令牌"))?;
    let expected = state.token.as_bytes();
    let actual = presented.as_bytes();
    let mut diff = actual.len() ^ expected.len();
    for (a, b) in actual.iter().zip(expected.iter()) {
        diff |= usize::from(a ^ b);
    }
    if diff != 0 {
        return Err(Problem::unauthenticated("无效的节点令牌"));
    }
    Ok(())
}

fn lock_db(state: &NodeApp) -> Result<std::sync::MutexGuard<'_, Connection>, Problem> {
    state.db.lock().map_err(|_| Problem::internal())
}

async fn healthz() -> Json<serde_json::Value> {
    Json(json!({ "status": "ok" }))
}

async fn jwks(State(state): State<Arc<NodeApp>>) -> impl axum::response::IntoResponse {
    (
        [(header::CACHE_CONTROL, "public, max-age=300")],
        Json(state.signer.jwks()),
    )
}

async fn get_node(
    State(state): State<Arc<NodeApp>>,
    headers: HeaderMap,
) -> Result<Json<NodeStatusView>, Problem> {
    authorize(&headers, &state)?;
    let db = lock_db(&state)?;
    let draining = scheduler::is_draining(&db).map_err(|_| Problem::internal())?;
    let stats = scheduler::node_stats(&db).map_err(|_| Problem::internal())?;
    Ok(Json(NodeStatusView {
        node_id: state.signer.node_id().to_owned(),
        draining,
        stats,
    }))
}

async fn set_drain(
    State(state): State<Arc<NodeApp>>,
    headers: HeaderMap,
    Json(input): Json<DrainInput>,
) -> Result<Json<NodeStatusView>, Problem> {
    authorize(&headers, &state)?;
    let db = lock_db(&state)?;
    scheduler::set_draining(&db, input.draining).map_err(|_| Problem::internal())?;
    let stats = scheduler::node_stats(&db).map_err(|_| Problem::internal())?;
    Ok(Json(NodeStatusView {
        node_id: state.signer.node_id().to_owned(),
        draining: input.draining,
        stats,
    }))
}

async fn list_workspaces(
    State(state): State<Arc<NodeApp>>,
    Query(query): Query<WorkspaceListQuery>,
    headers: HeaderMap,
) -> Result<Json<WorkspaceListView>, Problem> {
    authorize(&headers, &state)?;
    let db = lock_db(&state)?;
    let workspaces = scheduler::list_workspaces(
        &db,
        query.tenant_id.as_deref().filter(|s| !s.trim().is_empty()),
        query.include_deleted.unwrap_or(false),
    )
    .map_err(Problem::from_failure)?;
    Ok(Json(WorkspaceListView { workspaces }))
}

async fn get_workspace(
    State(state): State<Arc<NodeApp>>,
    RoutePath(workspace_id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<Json<WorkspaceView>, Problem> {
    authorize(&headers, &state)?;
    let db = lock_db(&state)?;
    scheduler::get_workspace(&db, &workspace_id)
        .map(Json)
        .map_err(Problem::from_failure)
}

async fn upsert_workspace(
    State(state): State<Arc<NodeApp>>,
    RoutePath(workspace_id): RoutePath<String>,
    headers: HeaderMap,
    Json(input): Json<UpsertWorkspaceInput>,
) -> Result<Json<WorkspaceView>, Problem> {
    authorize(&headers, &state)?;
    let mut db = lock_db(&state)?;
    scheduler::upsert_workspace(&mut db, &workspace_id, input)
        .map(Json)
        .map_err(Problem::from_failure)
}

async fn delete_workspace(
    State(state): State<Arc<NodeApp>>,
    RoutePath(workspace_id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<StatusCode, Problem> {
    authorize(&headers, &state)?;
    let storage_key = {
        let mut db = lock_db(&state)?;
        if state.scheduler_url.is_some()
            && outbox::has_unconfirmed_run_events(&db, &workspace_id)
                .map_err(|_| Problem::internal())?
        {
            return Err(Problem::conflict(
                "仍有未确认的 Run 终态事件，请先完成投递或显式处置",
            ));
        }
        scheduler::delete_workspace(&mut db, &workspace_id).map_err(Problem::from_failure)?
    };
    if let Some(root) = state.instance_root.clone() {
        let res = tokio::task::spawn_blocking(move || {
            instance_runtime::purge_workspace_dir(&root, &storage_key)
        })
        .await;
        match res {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                eprintln!("workspace purge failed for {workspace_id}: {err}");
                return Err(Problem::unavailable("无法清理本地工作区目录"));
            }
            Err(_) => return Err(Problem::internal()),
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn get_network(
    State(state): State<Arc<NodeApp>>,
    RoutePath(tenant_id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<Json<TenantNetworkView>, Problem> {
    authorize(&headers, &state)?;
    if !ids::valid_id(&tenant_id) {
        return Err(Problem::validation("tenantId 无效"));
    }
    let db = lock_db(&state)?;
    let cidr = network::assigned(&db, &tenant_id).map_err(|_| Problem::internal())?;
    Ok(Json(TenantNetworkView { tenant_id, cidr }))
}

async fn put_network(
    State(state): State<Arc<NodeApp>>,
    RoutePath(tenant_id): RoutePath<String>,
    headers: HeaderMap,
    Json(input): Json<SetNetworkInput>,
) -> Result<Json<TenantNetworkView>, Problem> {
    authorize(&headers, &state)?;
    let mut db = lock_db(&state)?;
    let cidr =
        network::set(&mut db, &tenant_id, Some(&input.cidr)).map_err(Problem::from_failure)?;
    Ok(Json(TenantNetworkView { tenant_id, cidr }))
}

async fn delete_network(
    State(state): State<Arc<NodeApp>>,
    RoutePath(tenant_id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<StatusCode, Problem> {
    authorize(&headers, &state)?;
    let mut db = lock_db(&state)?;
    network::set(&mut db, &tenant_id, None).map_err(Problem::from_failure)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_resources(
    State(state): State<Arc<NodeApp>>,
    RoutePath(tenant_id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<Json<TenantResourcesView>, Problem> {
    authorize(&headers, &state)?;
    if !ids::valid_id(&tenant_id) {
        return Err(Problem::validation("tenantId 无效"));
    }
    let db = lock_db(&state)?;
    resources::get_summary(&db, &tenant_id)
        .map(Json)
        .map_err(|_| Problem::internal())
}

async fn put_quota(
    State(state): State<Arc<NodeApp>>,
    RoutePath(tenant_id): RoutePath<String>,
    headers: HeaderMap,
    Json(quota): Json<Quota>,
) -> Result<Json<TenantResourcesView>, Problem> {
    authorize(&headers, &state)?;
    let mut db = lock_db(&state)?;
    resources::set_quota(&mut db, &tenant_id, quota).map_err(Problem::from_failure)?;
    resources::get_summary(&db, &tenant_id)
        .map(Json)
        .map_err(|_| Problem::internal())
}

async fn resize_instance(
    State(state): State<Arc<NodeApp>>,
    RoutePath((tenant_id, instance_id)): RoutePath<(String, String)>,
    headers: HeaderMap,
    Json(next): Json<Limits>,
) -> Result<StatusCode, Problem> {
    authorize(&headers, &state)?;
    let (name, _old, _retry) = {
        let mut db = lock_db(&state)?;
        resources::begin_resize(&mut db, &tenant_id, &instance_id, next)
            .map_err(Problem::from_failure)?
    };
    let driver = state.driver.clone();
    let applied = tokio::task::spawn_blocking(move || driver.set_limits(&name, next)).await;
    let ok = matches!(applied, Ok(Ok(())));
    {
        let db = lock_db(&state)?;
        let _ = resources::finish_resize(&db, &instance_id, ok.then_some(next));
    }
    if ok {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(Problem::unavailable("应用容器 cgroup 资源限额失败"))
    }
}

fn map_detailed_failure((err, detail): (crate::problem::Failure, Option<String>)) -> Problem {
    match (err, detail) {
        (crate::problem::Failure::Invalid, Some(msg)) => Problem::validation(msg),
        (crate::problem::Failure::NotFound, Some(msg)) => Problem::not_found(msg),
        (crate::problem::Failure::Conflict, Some(msg)) => Problem::conflict(msg),
        (other, _) => Problem::from_failure(other),
    }
}

async fn list_revisions(
    State(state): State<Arc<NodeApp>>,
    headers: HeaderMap,
) -> Result<Json<RevisionListView>, Problem> {
    authorize(&headers, &state)?;
    let db = lock_db(&state)?;
    let revisions = scheduler::list_revisions(&db).map_err(Problem::from_failure)?;
    Ok(Json(RevisionListView { revisions }))
}

async fn get_revision(
    State(state): State<Arc<NodeApp>>,
    RoutePath(revision_id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<Json<RevisionDetailView>, Problem> {
    authorize(&headers, &state)?;
    let db = lock_db(&state)?;
    scheduler::get_revision(&db, &revision_id)
        .map(Json)
        .map_err(Problem::from_failure)
}

async fn preview_revision(
    State(state): State<Arc<NodeApp>>,
    headers: HeaderMap,
    Json(package): Json<Package>,
) -> Result<Json<Preview>, Problem> {
    authorize(&headers, &state)?;
    package.preview().map(Json).map_err(Problem::validation)
}

async fn put_revision(
    State(state): State<Arc<NodeApp>>,
    RoutePath(revision_id): RoutePath<String>,
    headers: HeaderMap,
    Json(input): Json<PutRevisionInput>,
) -> Result<Json<RevisionView>, Problem> {
    authorize(&headers, &state)?;
    input.package.preview().map_err(Problem::validation)?;
    let mut db = lock_db(&state)?;
    scheduler::put_revision(&mut db, &revision_id, &input.package)
        .map(Json)
        .map_err(Problem::from_failure)
}

async fn delete_revision(
    State(state): State<Arc<NodeApp>>,
    RoutePath(revision_id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<StatusCode, Problem> {
    authorize(&headers, &state)?;
    let mut db = lock_db(&state)?;
    scheduler::delete_revision(&mut db, &revision_id).map_err(map_detailed_failure)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_personal_blueprints(
    State(state): State<Arc<NodeApp>>,
    Query(query): Query<PersonalBlueprintListQuery>,
    headers: HeaderMap,
) -> Result<Json<PersonalBlueprintListView>, Problem> {
    authorize(&headers, &state)?;
    let db = lock_db(&state)?;
    let blueprints = scheduler::list_personal_blueprints(
        &db,
        query.tenant_id.as_deref().filter(|s| !s.trim().is_empty()),
    )
    .map_err(Problem::from_failure)?;
    Ok(Json(PersonalBlueprintListView { blueprints }))
}

async fn get_personal_blueprint(
    State(state): State<Arc<NodeApp>>,
    RoutePath(blueprint_id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<Json<PersonalBlueprintView>, Problem> {
    authorize(&headers, &state)?;
    let db = lock_db(&state)?;
    scheduler::get_personal_blueprint(&db, &blueprint_id)
        .map(Json)
        .map_err(Problem::from_failure)
}

async fn put_personal_blueprint(
    State(state): State<Arc<NodeApp>>,
    RoutePath(blueprint_id): RoutePath<String>,
    headers: HeaderMap,
    Json(input): Json<PutPersonalBlueprintInput>,
) -> Result<Json<PersonalBlueprintView>, Problem> {
    authorize(&headers, &state)?;
    let mut db = lock_db(&state)?;
    scheduler::upsert_personal_blueprint(&mut db, &blueprint_id, input)
        .map(Json)
        .map_err(map_detailed_failure)
}

async fn delete_personal_blueprint(
    State(state): State<Arc<NodeApp>>,
    RoutePath(blueprint_id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<StatusCode, Problem> {
    authorize(&headers, &state)?;
    let mut db = lock_db(&state)?;
    scheduler::delete_personal_blueprint(&mut db, &blueprint_id).map_err(Problem::from_failure)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_llm_credentials(
    State(state): State<Arc<NodeApp>>,
    Query(query): Query<LlmCredentialListQuery>,
    headers: HeaderMap,
) -> Result<Json<LlmCredentialListView>, Problem> {
    authorize(&headers, &state)?;
    let db = lock_db(&state)?;
    let credentials = scheduler::list_llm_credentials(
        &db,
        query.tenant_id.as_deref().filter(|s| !s.trim().is_empty()),
    )
    .map_err(Problem::from_failure)?;
    Ok(Json(LlmCredentialListView { credentials }))
}

async fn get_llm_credential(
    State(state): State<Arc<NodeApp>>,
    RoutePath(credential_id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<Json<LlmCredentialView>, Problem> {
    authorize(&headers, &state)?;
    let db = lock_db(&state)?;
    scheduler::get_llm_credential(&db, &credential_id)
        .map(Json)
        .map_err(Problem::from_failure)
}

async fn put_llm_credential(
    State(state): State<Arc<NodeApp>>,
    RoutePath(credential_id): RoutePath<String>,
    headers: HeaderMap,
    Json(input): Json<PutLlmCredentialInput>,
) -> Result<Json<LlmCredentialView>, Problem> {
    authorize(&headers, &state)?;
    let mut db = lock_db(&state)?;
    scheduler::upsert_llm_credential(&mut db, &credential_id, input)
        .map(Json)
        .map_err(map_detailed_failure)
}

async fn delete_llm_credential(
    State(state): State<Arc<NodeApp>>,
    RoutePath(credential_id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<StatusCode, Problem> {
    authorize(&headers, &state)?;
    let mut db = lock_db(&state)?;
    scheduler::delete_llm_credential(&mut db, &credential_id).map_err(map_detailed_failure)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_executions(
    State(state): State<Arc<NodeApp>>,
    Query(query): Query<ExecutionListQuery>,
    headers: HeaderMap,
) -> Result<Json<ExecutionListView>, Problem> {
    authorize(&headers, &state)?;
    let db = lock_db(&state)?;
    let executions = scheduler::list_executions(
        &db,
        query.tenant_id.as_deref().filter(|s| !s.trim().is_empty()),
        query
            .blueprint_key
            .as_deref()
            .filter(|s| !s.trim().is_empty()),
        query
            .instance_id
            .as_deref()
            .filter(|s| !s.trim().is_empty()),
        query.limit.unwrap_or(50),
    )
    .map_err(Problem::from_failure)?;
    Ok(Json(ExecutionListView { executions }))
}

async fn retire_instances(
    State(state): State<Arc<NodeApp>>,
    headers: HeaderMap,
    Json(input): Json<RetireInput>,
) -> Result<Json<RetireResultView>, Problem> {
    authorize(&headers, &state)?;
    let targets = {
        let mut db = lock_db(&state)?;
        scheduler::retire_idle_instances(
            &mut db,
            &input.tenant_id,
            input.pool_key.as_deref(),
            input.instance_id.as_deref(),
        )
        .map_err(Problem::from_failure)?
    };
    let mut retired_count = 0usize;
    for (instance_id, name) in targets {
        let driver = state.driver.clone();
        let res = tokio::task::spawn_blocking(move || driver.destroy(&name)).await;
        if matches!(res, Ok(Ok(()))) {
            if let Ok(db) = state.db.lock() {
                let _ = scheduler::mark_instance_stopped(&db, &instance_id);
            }
            retired_count += 1;
        } else {
            eprintln!("retire destroy failed for {instance_id}");
            state.cleanup.notify_one();
            return Err(Problem::unavailable("销毁空闲容器失败"));
        }
    }
    Ok(Json(RetireResultView { retired_count }))
}

async fn create_execution(
    State(state): State<Arc<NodeApp>>,
    headers: HeaderMap,
    Json(input): Json<CreateExecutionInput>,
) -> Result<(StatusCode, Json<ExecutionLeaseView>), Problem> {
    authorize(&headers, &state)?;
    let mut input = input;
    let run_id = input.run_id.get_or_insert_with(|| ids::ulid("run_"));
    let mut log = crate::instance_runtime::StartupLog::new(
        format!(
            "run={} scope=execution",
            if ids::valid_id(run_id) {
                run_id.as_str()
            } else {
                "invalid"
            }
        ),
        "db_lock",
    );
    let prepared = {
        let mut db = lock_db(&state)?;
        log.next("reap");
        let _ = scheduler::reap(&db);
        log.next("reserve");
        scheduler::prepare_execution(&mut db, &input, state.ip_pool.as_deref())
            .map_err(Problem::from_failure)?
    };

    eprintln!(
        "instance_startup run={} instance={} container={} event=reserved mode={} deadline_unix={}",
        prepared.run_id,
        prepared.instance_id,
        prepared.container_name,
        if prepared.initial_limits.is_some() {
            "new"
        } else {
            "reuse"
        },
        prepared.deadline
    );

    // Once reserved, the node owns startup through activation or failure.
    // Dropping the HTTP waiter must not detach only the blocking container
    // creation and skip the database and credential steps that follow it.
    tokio::spawn(finish_execution_startup(state, prepared, log))
        .await
        .map_err(|_| Problem::internal())?
}

async fn finish_execution_startup(
    state: Arc<NodeApp>,
    prepared: scheduler::PreparedExecution,
    mut log: crate::instance_runtime::StartupLog,
) -> Result<(StatusCode, Json<ExecutionLeaseView>), Problem> {
    if let Some(limits) = prepared.initial_limits {
        let driver = state.driver.clone();
        let service_module = state
            .engines
            .get(&prepared.engine_type)
            .and_then(|e| e.nixos_service_module())
            .map(str::to_owned);
        let req = Provision {
            id: prepared.instance_id.clone(),
            name: prepared.container_name.clone(),
            package: prepared.package,
            settings: prepared.settings.clone(),
            llm_credential: prepared.llm_credential.clone(),
            service_module,
            listener: None,
            limits,
            network: prepared.network.clone(),
            workspace_key: prepared.storage_key.clone(),
        };
        log.next("provision");
        let provisioned = tokio::task::spawn_blocking(move || driver.provision(req)).await;
        match provisioned {
            Ok(Ok(running)) => {
                log.next("mark_ready");
                let db = lock_db(&state)?;
                scheduler::mark_instance_ready(&db, &prepared.instance_id, &running.system_path)
                    .map_err(|_| Problem::internal())?;
                let _ = scheduler::record_revision_system_path(
                    &db,
                    &prepared.revision_id,
                    &running.system_path,
                );
            }
            Ok(Err(err)) => {
                log.finish(false);
                let db = lock_db(&state)?;
                let _ =
                    scheduler::mark_instance_failed(&db, &prepared.instance_id, &err.to_string());
                let _ = scheduler::abort_execution_reservation(&db, &prepared.run_id, "failed");
                state.outbox_notify.notify_one();
                return Err(Problem::unavailable(format!("容器构建或启动失败：{err}")));
            }
            Err(_) => {
                log.finish(false);
                let db = lock_db(&state)?;
                let _ = scheduler::mark_instance_failed(
                    &db,
                    &prepared.instance_id,
                    "runtime task panicked",
                );
                let _ = scheduler::abort_execution_reservation(&db, &prepared.run_id, "failed");
                state.outbox_notify.notify_one();
                return Err(Problem::unavailable("容器构建任务异常中止"));
            }
        }
    }

    let lease = match prepared.settings.llm.mode {
        LlmMode::Gateway => {
            log.next("sign_token");
            let jti = ids::ulid("jti_");
            let claims = RunClaims {
                iss: format!("agentcluster-node:{}", state.signer.node_id()),
                aud: GATEWAY_AUDIENCE.into(),
                sub: prepared.run_id.clone(),
                jti: jti.clone(),
                iat: ids::now_secs(),
                exp: prepared.deadline,
                node_id: state.signer.node_id().to_owned(),
                tenant_id: prepared.tenant_id.clone(),
                workspace_id: prepared.workspace_id.clone(),
                workspace_epoch: prepared.workspace_epoch,
                instance_id: prepared.instance_id.clone(),
                run_id: prepared.run_id.clone(),
                user_id: prepared.user_id,
                task_id: prepared.task_id,
                agent_id: prepared.agent_id,
                blueprint_key: prepared.blueprint_key,
                source_id: prepared.source_id,
            };
            let jwt = match state.signer.sign(&claims) {
                Ok(token) => token,
                Err(err) => {
                    if let Ok(db) = state.db.lock() {
                        let _ =
                            scheduler::abort_execution_reservation(&db, &prepared.run_id, "failed");
                    }
                    return Err(Problem::from_failure(err));
                }
            };

            let driver = state.driver.clone();
            let cname = prepared.container_name.clone();
            let rid = prepared.run_id.clone();
            let cidr = prepared.network.cidr.clone();
            log.next("deliver_token");
            let delivered = tokio::task::spawn_blocking(move || {
                driver.deliver_run_token(&cname, &rid, &jwt, &cidr)
            })
            .await;
            match delivered {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    eprintln!(
                        "run token delivery failed for {} ({}): {err}",
                        prepared.run_id, prepared.container_name
                    );
                    let db = lock_db(&state)?;
                    let _ = scheduler::abort_execution_reservation(&db, &prepared.run_id, "failed");
                    state.cleanup.notify_one();
                    return Err(Problem::unavailable(format!(
                        "向容器投递 Run JWT 凭证失败：{err}"
                    )));
                }
                Err(_) => {
                    let db = lock_db(&state)?;
                    let _ = scheduler::abort_execution_reservation(&db, &prepared.run_id, "failed");
                    state.cleanup.notify_one();
                    return Err(Problem::unavailable("向容器投递 Run JWT 凭证任务异常中止"));
                }
            }

            log.next("activate");
            let activated = {
                let db = lock_db(&state)?;
                scheduler::activate_execution(&db, &prepared.run_id, Some(&jti))
            };
            match activated {
                Ok(lease) => lease,
                Err(err) => {
                    let driver = state.driver.clone();
                    let cname = prepared.container_name;
                    let rid = prepared.run_id;
                    let _ =
                        tokio::task::spawn_blocking(move || driver.remove_run_token(&cname, &rid))
                            .await;
                    return Err(Problem::from_failure(err));
                }
            }
        }
        LlmMode::Runtime | LlmMode::Builtin => {
            let driver = state.driver.clone();
            let cname = prepared.container_name.clone();
            let cidr = prepared.network.cidr.clone();
            log.next("prepare_run");
            let ready =
                tokio::task::spawn_blocking(move || driver.prepare_run(&cname, &cidr)).await;
            match ready {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    eprintln!(
                        "run environment preparation failed for {} ({}): {err}",
                        prepared.run_id, prepared.container_name
                    );
                    let db = lock_db(&state)?;
                    let _ = scheduler::abort_execution_reservation(&db, &prepared.run_id, "failed");
                    state.cleanup.notify_one();
                    return Err(Problem::unavailable(format!("准备容器运行环境失败：{err}")));
                }
                Err(_) => {
                    let db = lock_db(&state)?;
                    let _ = scheduler::abort_execution_reservation(&db, &prepared.run_id, "failed");
                    state.cleanup.notify_one();
                    return Err(Problem::unavailable("准备容器运行环境任务异常中止"));
                }
            }
            log.next("activate");
            let db = lock_db(&state)?;
            scheduler::activate_execution(&db, &prepared.run_id, None)
                .map_err(Problem::from_failure)?
        }
    };
    log.finish(true);
    Ok((StatusCode::CREATED, Json(lease)))
}

async fn get_execution(
    State(state): State<Arc<NodeApp>>,
    RoutePath(run_id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<Json<ExecutionStatusView>, Problem> {
    authorize(&headers, &state)?;
    let db = lock_db(&state)?;
    scheduler::get_execution(&db, &run_id)
        .map(Json)
        .map_err(Problem::from_failure)
}

async fn cancel_execution(
    State(state): State<Arc<NodeApp>>,
    RoutePath(run_id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<StatusCode, Problem> {
    authorize(&headers, &state)?;
    let stopping = {
        let mut db = lock_db(&state)?;
        scheduler::cancel_execution(&mut db, &run_id).map_err(Problem::from_failure)?
    };
    state.outbox_notify.notify_one();
    state.cleanup.notify_one();
    if let Some(cancelled) = stopping {
        if !cancelled.shared_instance
            && let Ok(engine) = state
                .engines
                .resolve(&cancelled.engine_type, &cancelled.engine_executable)
        {
            let handle = TurnHandle {
                run_id,
                container_name: cancelled.container_name,
                executable: cancelled.engine_executable,
                shared_instance: false,
            };
            let _ = engine.cleanup_turn(&state.driver, &handle).await;
        }
        return Ok(StatusCode::ACCEPTED);
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn list_listeners(
    State(state): State<Arc<NodeApp>>,
    Query(query): Query<ListenerListQuery>,
    headers: HeaderMap,
) -> Result<Json<ListenerListView>, Problem> {
    authorize(&headers, &state)?;
    let db = lock_db(&state)?;
    let listeners = listeners::list_listeners(
        &db,
        state.signer.node_id(),
        query.tenant_id.as_deref().filter(|s| !s.trim().is_empty()),
    )
    .map_err(Problem::from_failure)?;
    Ok(Json(ListenerListView { listeners }))
}

async fn get_listener(
    State(state): State<Arc<NodeApp>>,
    RoutePath(listener_id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<Json<ListenerStatusView>, Problem> {
    authorize(&headers, &state)?;
    let db = lock_db(&state)?;
    listeners::get_listener(&db, state.signer.node_id(), &listener_id)
        .map(Json)
        .map_err(Problem::from_failure)
}

async fn put_listener(
    State(state): State<Arc<NodeApp>>,
    RoutePath(listener_id): RoutePath<String>,
    headers: HeaderMap,
    Json(input): Json<PutListenerInput>,
) -> Result<Response, Problem> {
    authorize(&headers, &state)?;
    let outcome = {
        let mut db = lock_db(&state)?;
        let _ = scheduler::reap(&db);
        listeners::prepare_upsert_listener(
            &mut db,
            state.signer.node_id(),
            &listener_id,
            &input,
            state.ip_pool.as_deref(),
        )
        .map_err(Problem::from_failure)?
    };
    state.outbox_notify.notify_one();

    let view = match outcome {
        UpsertListenerOutcome::Existing {
            view,
            remaining_lease,
        } => {
            state
                .listeners
                .extend_lease(&listener_id, view.generation, remaining_lease);
            view
        }
        UpsertListenerOutcome::Spawn { view, plan } => {
            state
                .listeners
                .spawn_supervisor(
                    *plan,
                    state.db.clone(),
                    state.driver.clone(),
                    state.instance_root.clone(),
                    state.outbox_notify.clone(),
                )
                .await;
            view
        }
    };

    let location = format!("/internal/v1/listeners/{listener_id}");
    Ok((
        StatusCode::ACCEPTED,
        [(header::LOCATION, location)],
        Json(view),
    )
        .into_response())
}

async fn renew_listener_lease(
    State(state): State<Arc<NodeApp>>,
    RoutePath(listener_id): RoutePath<String>,
    headers: HeaderMap,
    Json(input): Json<RenewListenerLeaseInput>,
) -> Result<Json<ListenerLeaseView>, Problem> {
    authorize(&headers, &state)?;
    let RenewLeaseOutcome::Extended {
        view,
        remaining_lease,
        respawn,
    } = {
        let mut db = lock_db(&state)?;
        listeners::renew_listener_lease(
            &mut db,
            state.signer.node_id(),
            &listener_id,
            &input,
            state.ip_pool.as_deref(),
        )
        .map_err(Problem::from_failure)?
    };
    if let Some(plan) = respawn {
        state
            .listeners
            .spawn_supervisor(
                *plan,
                state.db.clone(),
                state.driver.clone(),
                state.instance_root.clone(),
                state.outbox_notify.clone(),
            )
            .await;
    } else {
        state
            .listeners
            .extend_lease(&listener_id, view.generation, remaining_lease);
    }
    Ok(Json(view))
}

async fn delete_listener(
    State(state): State<Arc<NodeApp>>,
    RoutePath(listener_id): RoutePath<String>,
    Query(query): Query<DeleteListenerQuery>,
    headers: HeaderMap,
) -> Result<Response, Problem> {
    authorize(&headers, &state)?;
    let outcome = {
        let mut db = lock_db(&state)?;
        listeners::request_stop_listener(
            &mut db,
            state.signer.node_id(),
            &listener_id,
            query.generation,
        )
        .map_err(Problem::from_failure)?
    };

    match outcome {
        StopListenerOutcome::AlreadyStopped => Ok(StatusCode::NO_CONTENT.into_response()),
        StopListenerOutcome::Stopping {
            view,
            generation,
            orphan_container,
        } => {
            if state
                .listeners
                .signal_stop(&listener_id, generation)
                .is_none()
            {
                // No live supervisor task (e.g., pending/unspawned); tear down directly.
                if let Some((inst_id, cname)) = orphan_container {
                    let driver = state.driver.clone();
                    let ipc = listeners::listener_ipc_dir(state.instance_root.as_deref(), &cname);
                    let _ = fs::remove_dir_all(ipc);
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = driver.stop_service(&cname, listeners::LISTENER_UNIT);
                        let _ = driver.destroy(&cname);
                    })
                    .await;
                    if let Ok(db) = state.db.lock() {
                        let _ = scheduler::mark_instance_stopped(&db, &inst_id);
                    }
                }
                if let Ok(db) = state.db.lock() {
                    let _ = db.execute(
                        "UPDATE listeners
                         SET state = 'stopped', instance_id = NULL, updated_at = unixepoch()
                         WHERE listener_id = ?1 AND generation = ?2",
                        rusqlite::params![listener_id, generation],
                    );
                }
            }
            let location = format!("/internal/v1/listeners/{listener_id}");
            Ok((
                StatusCode::ACCEPTED,
                [(header::LOCATION, location)],
                Json(*view),
            )
                .into_response())
        }
    }
}

async fn list_outbox(
    State(state): State<Arc<NodeApp>>,
    Query(query): Query<OutboxListQuery>,
    headers: HeaderMap,
) -> Result<Json<OutboxListView>, Problem> {
    authorize(&headers, &state)?;
    let db = lock_db(&state)?;
    let events = outbox::list_events(
        &db,
        query.queue,
        query.state.as_deref().filter(|s| !s.trim().is_empty()),
        query.limit.unwrap_or(50),
    )
    .map_err(Problem::from_failure)?;
    Ok(Json(OutboxListView { events }))
}

async fn replay_outbox_event(
    State(state): State<Arc<NodeApp>>,
    RoutePath(event_id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<Json<OutboxEventView>, Problem> {
    authorize(&headers, &state)?;
    let view = {
        let mut db = lock_db(&state)?;
        outbox::replay_event(&mut db, &event_id).map_err(Problem::from_failure)?
    };
    state.outbox_notify.notify_one();
    Ok(Json(view))
}

async fn dispose_outbox_event(
    State(state): State<Arc<NodeApp>>,
    RoutePath(event_id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<StatusCode, Problem> {
    authorize(&headers, &state)?;
    let mut db = lock_db(&state)?;
    outbox::dispose_event(&mut db, &event_id).map_err(Problem::from_failure)?;
    Ok(StatusCode::NO_CONTENT)
}

pub fn openapi_json() -> String {
    openapi::json()
}
