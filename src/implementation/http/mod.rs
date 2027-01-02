//! 节点内部管理 HTTP 路由适配器。所有业务逻辑委派给 `NodeApplication` 用例。
//! 本服务完全语言无关且无持久化工作区，所有用户资产、任务状态与 Profile 由外部微服务管理。

mod environments;
pub mod openapi;
pub mod problem;
mod stdio;

use crate::{
    application::NodeApplication,
    concept::{
        events::{OutboxEventView, OutboxQueue},
        lease::NodeStats,
        resources::{Limits, Quota, TenantResourcesView},
    },
};
use axum::{
    Json, Router,
    extract::{Path as RoutePath, Query, State},
    http::{HeaderMap, StatusCode, header},
    routing::{delete, get, post, put},
};
use problem::Problem;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;

pub(super) struct HttpState {
    pub app: Arc<NodeApplication>,
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboxListView {
    pub events: Vec<OutboxEventView>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboxListQuery {
    pub queue: Option<OutboxQueue>,
    pub state: Option<String>,
    pub limit: Option<usize>,
}

pub fn router(app: Arc<NodeApplication>, token: String) -> Router {
    let state = Arc::new(HttpState { app, token });
    let common = Router::new()
        .route("/healthz", get(healthz))
        .route("/internal/v1/node", get(get_node))
        .route("/internal/v1/node/drain", put(set_drain))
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

    environments::routes(common).with_state(state)
}

pub fn openapi_json() -> String {
    openapi::json()
}

pub(super) fn authorize(headers: &HeaderMap, state: &HttpState) -> Result<(), Problem> {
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

async fn healthz() -> Json<serde_json::Value> {
    Json(json!({ "status": "ok" }))
}

async fn get_node(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
) -> Result<Json<NodeStatusView>, Problem> {
    authorize(&headers, &state)?;
    let (draining, stats) = state.app.lifecycle.status()?;
    Ok(Json(NodeStatusView {
        node_id: state.app.lifecycle.node_id().to_owned(),
        draining,
        stats,
    }))
}

async fn set_drain(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(input): Json<DrainInput>,
) -> Result<Json<NodeStatusView>, Problem> {
    authorize(&headers, &state)?;
    let stats = state.app.lifecycle.set_drain(input.draining)?;
    Ok(Json(NodeStatusView {
        node_id: state.app.lifecycle.node_id().to_owned(),
        draining: input.draining,
        stats,
    }))
}

async fn get_network(
    State(state): State<Arc<HttpState>>,
    RoutePath(tenant_id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<Json<TenantNetworkView>, Problem> {
    authorize(&headers, &state)?;
    let cidr = state.app.tenants.get_network(&tenant_id)?;
    Ok(Json(TenantNetworkView { tenant_id, cidr }))
}

async fn put_network(
    State(state): State<Arc<HttpState>>,
    RoutePath(tenant_id): RoutePath<String>,
    headers: HeaderMap,
    Json(input): Json<SetNetworkInput>,
) -> Result<Json<TenantNetworkView>, Problem> {
    authorize(&headers, &state)?;
    let cidr = state.app.tenants.set_network(&tenant_id, &input.cidr)?;
    Ok(Json(TenantNetworkView { tenant_id, cidr }))
}

async fn delete_network(
    State(state): State<Arc<HttpState>>,
    RoutePath(tenant_id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<StatusCode, Problem> {
    authorize(&headers, &state)?;
    state.app.tenants.delete_network(&tenant_id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_resources(
    State(state): State<Arc<HttpState>>,
    RoutePath(tenant_id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<Json<TenantResourcesView>, Problem> {
    authorize(&headers, &state)?;
    state
        .app
        .tenants
        .get_resources(&tenant_id)
        .map(Json)
        .map_err(Into::into)
}

async fn put_quota(
    State(state): State<Arc<HttpState>>,
    RoutePath(tenant_id): RoutePath<String>,
    headers: HeaderMap,
    Json(quota): Json<Quota>,
) -> Result<Json<TenantResourcesView>, Problem> {
    authorize(&headers, &state)?;
    state
        .app
        .tenants
        .set_quota(&tenant_id, quota)
        .map(Json)
        .map_err(Into::into)
}

async fn resize_instance(
    State(state): State<Arc<HttpState>>,
    RoutePath((tenant_id, instance_id)): RoutePath<(String, String)>,
    headers: HeaderMap,
    Json(next): Json<Limits>,
) -> Result<StatusCode, Problem> {
    authorize(&headers, &state)?;
    state
        .app
        .tenants
        .resize_instance(&tenant_id, &instance_id, next)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn retire_instances(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    Json(input): Json<RetireInput>,
) -> Result<Json<RetireResultView>, Problem> {
    authorize(&headers, &state)?;
    let retired_count = state
        .app
        .lifecycle
        .retire_instances(
            &input.tenant_id,
            input.pool_key.as_deref(),
            input.instance_id.as_deref(),
        )
        .await?;
    Ok(Json(RetireResultView { retired_count }))
}

async fn list_outbox(
    State(state): State<Arc<HttpState>>,
    Query(query): Query<OutboxListQuery>,
    headers: HeaderMap,
) -> Result<Json<OutboxListView>, Problem> {
    authorize(&headers, &state)?;
    let events = state.app.outbox.list(
        query.queue,
        query.state.as_deref().filter(|s| !s.trim().is_empty()),
        query.limit.unwrap_or(50),
    )?;
    Ok(Json(OutboxListView { events }))
}

async fn replay_outbox_event(
    State(state): State<Arc<HttpState>>,
    RoutePath(event_id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<Json<OutboxEventView>, Problem> {
    authorize(&headers, &state)?;
    state
        .app
        .outbox
        .replay(&event_id)
        .map(Json)
        .map_err(Into::into)
}

async fn dispose_outbox_event(
    State(state): State<Arc<HttpState>>,
    RoutePath(event_id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<StatusCode, Problem> {
    authorize(&headers, &state)?;
    state.app.outbox.dispose(&event_id)?;
    Ok(StatusCode::NO_CONTENT)
}
