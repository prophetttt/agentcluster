//! Internal HTTP API for the NixOS runtime node agent.
mod environments;
pub mod openapi;
use crate::{
    ids,
    instance_runtime::{self, Provision, RuntimeDriver},
    migrations, network,
    outbox::{
        self, DefaultOutboxTransport, OutboxEventView, OutboxListView, OutboxQueue, OutboxTransport,
    },
    problem::Problem,
    resources::{self, Limits, Quota, TenantResourcesView},
    scheduler::{self, NodeStats, UpsertWorkspaceInput, WorkspaceListView, WorkspaceView},
};
use axum::{
    Json, Router,
    extract::{Path as RoutePath, Query, State},
    http::{HeaderMap, StatusCode, header},
    routing::{delete, get, post, put},
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    error::Error,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

struct NodeApp {
    environments: environments::Registry,
    driver: Arc<dyn RuntimeDriver>,
    node_id: String,
    db: Arc<Mutex<Connection>>,
    cleanup: Arc<tokio::sync::Notify>,
    outbox_notify: Arc<tokio::sync::Notify>,
    outbox_transport: Arc<dyn OutboxTransport>,
    scheduler_url: Option<String>,
    token: String,
    instance_root: Option<PathBuf>,
    ip_pool: Option<String>,
}

pub struct NodeRuntimeOptions {
    pub ip_pool: Option<String>,
    pub instance_root: Option<PathBuf>,
    pub scheduler_url: Option<String>,
    pub outbox_transport: Arc<dyn OutboxTransport>,
}

impl Default for NodeRuntimeOptions {
    fn default() -> Self {
        Self {
            ip_pool: None,
            instance_root: None,
            scheduler_url: None,
            outbox_transport: Arc::new(DefaultOutboxTransport::default()),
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

#[derive(Debug, Clone, Deserialize, utoipa::IntoParams)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceListQuery {
    pub tenant_id: Option<String>,
    pub include_deleted: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, utoipa::IntoParams)]
#[serde(rename_all = "camelCase")]
pub struct OutboxListQuery {
    pub queue: Option<OutboxQueue>,
    pub state: Option<String>,
    pub limit: Option<usize>,
}

pub fn router_with_options(db_path: &Path, token: String) -> Result<Router, Box<dyn Error>> {
    let node_id = std::env::var("AGENTCLUSTER_NODE_ID").unwrap_or_else(|_| "local".into());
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
        outbox_transport: Arc::new(DefaultOutboxTransport::from_env()),
    };

    environment_router(
        db_path,
        node_id,
        Arc::new(instance_runtime::LocalNixos),
        token,
        opts,
    )
}
pub fn environment_router(
    db_path: &Path,
    node_id: String,
    driver: Arc<dyn RuntimeDriver>,
    token: String,
    opts: NodeRuntimeOptions,
) -> Result<Router, Box<dyn Error>> {
    if !ids::valid_id(&node_id) {
        return Err("invalid AGENTCLUSTER_NODE_ID".into());
    }
    if token.trim().is_empty() || !opts.instance_root.as_ref().is_some_and(|p| p.is_absolute()) {
        return Err(
            "require AGENTCLUSTER_NODE_TOKEN and absolute AGENTCLUSTER_INSTANCE_ROOT".into(),
        );
    }
    let db = migrations::open(db_path)?;
    let state = Arc::new(NodeApp {
        environments: Default::default(),
        driver,
        node_id,
        db: Arc::new(Mutex::new(db)),
        cleanup: Default::default(),
        outbox_notify: Default::default(),
        outbox_transport: opts.outbox_transport,
        scheduler_url: opts.scheduler_url,
        token,
        instance_root: opts.instance_root,
        ip_pool: opts.ip_pool,
    });

    let stale = {
        let db = state.db.lock().map_err(|_| "node database lock poisoned")?;
        scheduler::set_node_id(&db, &state.node_id)?;
        scheduler::recover_on_startup(&db)?
    };
    spawn_maintenance(state.clone(), stale);
    spawn_outbox_worker(state.clone());

    let common = Router::new()
        .route("/healthz", get(healthz))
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
        .route("/internal/v1/instances/retire", post(retire_instances))
        .route("/internal/v1/outbox", get(list_outbox))
        .route(
            "/internal/v1/outbox/{event_id}/replay",
            post(replay_outbox_event),
        )
        .route(
            "/internal/v1/outbox/{event_id}",
            delete(dispose_outbox_event),
        );

    Ok(environments::routes(common).with_state(state))
}
fn spawn_outbox_worker(state: Arc<NodeApp>) {
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    if state.scheduler_url.is_none() {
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
            drop(app);
            tokio::select! {
                _ = timer.tick() => {}
                _ = notify.notified() => {}
            }
        }
    });
}

// Only remove a dedicated instance's scratch tree after successful destruction.
// Publication lives in the separate workspaces/ tree.
async fn destroy_instance(state: &NodeApp, name: String) -> bool {
    let driver = state.driver.clone();
    let scratch = {
        let id = state.db.lock().ok().and_then(|db| {
            db.query_row(
                "SELECT instance_id FROM instances WHERE container_name=?1",
                [&name],
                |row| row.get::<_, String>(0),
            )
            .ok()
        });
        state.instance_root.clone().zip(id)
    };
    tokio::task::spawn_blocking(move || {
        if driver.destroy(&name).is_err() {
            return false;
        }
        if let Some((root, id)) = scratch
            && let Err(err) = environments::remove_scratch(&root, &id)
        {
            eprintln!(
                "environment scratch cleanup failed instance={id} kind={:?}",
                err.kind()
            );
        }
        true
    })
    .await
    .unwrap_or(false)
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
                destroy_instance(&app, name).await;
            }
        }
        let mut timer = tokio::time::interval(std::time::Duration::from_secs(15));
        loop {
            tokio::select! {
                _ = timer.tick() => {}
                _ = cleanup.notified() => {}
            }
            let Some(app) = weak.upgrade() else { break };
            app.environments.reap();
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
                if destroy_instance(&app, name).await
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

async fn get_node(
    State(state): State<Arc<NodeApp>>,
    headers: HeaderMap,
) -> Result<Json<NodeStatusView>, Problem> {
    authorize(&headers, &state)?;
    let db = lock_db(&state)?;
    let draining = scheduler::is_draining(&db).map_err(|_| Problem::internal())?;
    let stats = scheduler::node_stats(&db).map_err(|_| Problem::internal())?;
    Ok(Json(NodeStatusView {
        node_id: state.node_id.to_owned(),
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
        node_id: state.node_id.to_owned(),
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
        if destroy_instance(&state, name).await {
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
