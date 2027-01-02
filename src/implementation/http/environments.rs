//! `/internal/v1/environments` HTTP 端点适配器：租约生命周期、动态 Profile 挂载、S3 最终产物发布与 WebSocket stdio。

use super::{HttpState, authorize, problem::Problem, stdio::stdio};
use crate::concept::{
    lease::{
        CompleteEnvironmentInput, CompleteEnvironmentResult, CredentialAction, EnvironmentInput,
        EnvironmentLease, EnvironmentStatus,
    },
    profile::{MountedProfileView, ProfileMountInput},
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path as RoutePath, State},
    http::{HeaderMap, StatusCode, header},
    routing::{get, post, put},
};
use serde::Serialize;
use std::sync::Arc;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct MountedProfileListView {
    profiles: Vec<MountedProfileView>,
}

pub(super) fn routes(router: Router<Arc<HttpState>>) -> Router<Arc<HttpState>> {
    router
        .route("/internal/v1/environments", post(create))
        .route(
            "/internal/v1/environments/{run_id}",
            get(status).delete(cancel),
        )
        .route(
            "/internal/v1/environments/{run_id}/stdio/{tool}",
            get(stdio),
        )
        .route(
            "/internal/v1/environments/{run_id}/complete",
            post(complete),
        )
        .route(
            "/internal/v1/environments/{run_id}/profiles",
            get(list_profiles),
        )
        .route(
            "/internal/v1/environments/{run_id}/profiles/{name}",
            put(mount_profile).delete(unmount_profile),
        )
        .route(
            "/internal/v1/environments/{run_id}/credential-actions",
            post(credential_action),
        )
}

async fn create(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    body: Result<Json<EnvironmentInput>, axum::extract::rejection::JsonRejection>,
) -> Result<
    (
        StatusCode,
        [(header::HeaderName, &'static str); 1],
        Json<EnvironmentLease>,
    ),
    Problem,
> {
    authorize(&headers, &state)?;
    // 绝不把反序列化报错里的敏感输入（如预签名 URL 或 Profile 凭据）回显给调用方。
    let Json(input) = body.map_err(|_| Problem::validation("无效的环境请求"))?;
    let lease = state.app.leases.clone().create(input).await?;
    Ok((
        StatusCode::CREATED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(lease),
    ))
}

async fn status(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    RoutePath(run): RoutePath<String>,
) -> Result<Json<EnvironmentStatus>, Problem> {
    authorize(&headers, &state)?;
    state.app.leases.status(&run).map(Json).map_err(Into::into)
}

async fn cancel(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    RoutePath(run): RoutePath<String>,
) -> Result<StatusCode, Problem> {
    authorize(&headers, &state)?;
    state.app.leases.cancel(&run)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn complete(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    RoutePath(run): RoutePath<String>,
    body: Bytes,
) -> Result<Json<CompleteEnvironmentResult>, Problem> {
    authorize(&headers, &state)?;
    let input = if body.is_empty() {
        CompleteEnvironmentInput::default()
    } else {
        serde_json::from_slice::<CompleteEnvironmentInput>(&body)
            .map_err(|_| Problem::validation("无效的完成上传参数"))?
    };
    let result = state.app.leases.clone().complete(run, input).await?;
    Ok(Json(result))
}

async fn list_profiles(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    RoutePath(run): RoutePath<String>,
) -> Result<Json<MountedProfileListView>, Problem> {
    authorize(&headers, &state)?;
    let profiles = state.app.leases.list_profiles(&run)?;
    Ok(Json(MountedProfileListView { profiles }))
}

async fn mount_profile(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    RoutePath((run, name)): RoutePath<(String, String)>,
    body: Result<Json<ProfileMountInput>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<MountedProfileView>, Problem> {
    authorize(&headers, &state)?;
    let Json(input) = body.map_err(|_| Problem::validation("无效的 Profile 挂载请求"))?;
    let view = state
        .app
        .leases
        .clone()
        .mount_profile(run, name, input)
        .await?;
    Ok(Json(view))
}

async fn unmount_profile(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    RoutePath((run, name)): RoutePath<(String, String)>,
) -> Result<StatusCode, Problem> {
    authorize(&headers, &state)?;
    state.app.leases.clone().unmount_profile(run, name).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn credential_action(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    RoutePath(run): RoutePath<String>,
    body: Result<Json<CredentialAction>, axum::extract::rejection::JsonRejection>,
) -> Result<StatusCode, Problem> {
    authorize(&headers, &state)?;
    // Axum 反序列化报错可能携带被拒绝的输入片段，绝不直接回显给调用方。
    let Json(action) = body.map_err(|_| Problem::validation("无效的凭证操作"))?;
    state.app.leases.authorize_credential(&run, action).await?;
    Ok(StatusCode::NO_CONTENT)
}
