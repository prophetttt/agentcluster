//! ADR 0010 / 0011 / 0012: `/api/v1/me/**`, `/api/v1/admin/**`, and `/agent/v1/**` routes.
use super::Control;
use agentcluster::{
    account::{
        self, ConfirmDeleteInput, CreateUserInput, DEFAULT_AUDIENCE, MeView, PatchUserInput,
        Principal, REAUTH_MAX_AGE_SECONDS, RolesPayload,
    },
    deployment::{self, Edit},
    ids,
    installations::{self, Upgrade},
    network,
    problem::Problem,
    resources,
    tasks::{
        self, AcceptanceInput, CreateTaskInput, HelpRequestInput, RunEventInput, SubmitResultInput,
    },
};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path as RoutePath, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{Event, Sse},
    },
    routing::{get, post},
};
use futures_util::stream;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{convert::Infallible, sync::Arc};

fn jwt_secret(state: &Control) -> Vec<u8> {
    if let Ok(secret) = std::env::var("AGENTCLUSTER_JWT_SECRET")
        && !secret.is_empty()
    {
        return secret.into_bytes();
    }
    // Single-node fallback: deterministically derive signing key from admin token.
    ring::digest::digest(&ring::digest::SHA256, state.token.as_bytes())
        .as_ref()
        .to_vec()
}

fn bootstrap_enabled() -> bool {
    !matches!(
        std::env::var("AGENTCLUSTER_BOOTSTRAP_TOKEN_ENABLED")
            .ok()
            .as_deref(),
        Some("false" | "0")
    )
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn authenticate(headers: &HeaderMap, state: &Control) -> Result<Principal, Problem> {
    let Some(token) = bearer_token(headers) else {
        if let Some(user_id) = &state.no_auth_user_id {
            return Ok(Principal::User {
                user_id: user_id.clone(),
                acted_by: None,
                scopes: Vec::new(),
                roles: vec!["admin".to_owned()],
                auth_time: Some(ids::now_secs()),
            });
        }
        return Err(Problem::unauthenticated("缺少 Bearer 令牌"));
    };
    if bootstrap_enabled() && constant_eq(token.as_bytes(), state.token.as_bytes()) {
        return Ok(Principal::Bootstrap);
    }
    let secret = jwt_secret(state);
    let claims = account::verify_token(&secret, token, DEFAULT_AUDIENCE)?;
    match claims.typ.as_str() {
        "user" => Ok(Principal::User {
            user_id: claims.sub,
            acted_by: claims.act.map(|a| a.sub),
            scopes: claims.scp,
            roles: claims.roles,
            auth_time: claims.auth_time,
        }),
        "service" => Ok(Principal::Service {
            service_id: claims.sub,
            scopes: claims.scp,
        }),
        _ => Err(Problem::unauthenticated("不支持的令牌类型")),
    }
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b.iter()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn require_admin(headers: &HeaderMap, state: &Control) -> Result<Principal, Problem> {
    let principal = authenticate(headers, state)?;
    if !principal.is_admin() {
        return Err(Problem::forbidden("需要平台 admin 权限"));
    }
    Ok(principal)
}

fn require_user(
    headers: &HeaderMap,
    state: &Control,
) -> Result<(Principal, account::ResolvedUser), Problem> {
    let principal = authenticate(headers, state)?;
    let user_id = match &principal {
        Principal::User { user_id, .. } => user_id.clone(),
        Principal::Bootstrap => {
            return Err(Problem::forbidden(
                "引导令牌不能直接调用 /me 接口，请使用用户 JWT 或 /admin 接口",
            ))
        }
        Principal::Service { .. } => {
            return Err(Problem::forbidden("服务主体不能直接调用 /me 接口"))
        }
    };
    let db = state.db.lock().map_err(|_| Problem::internal())?;
    let user = account::resolve_active_user(&db, &user_id)?;
    Ok((principal, user))
}

fn require_run_credential(
    headers: &HeaderMap,
    state: &Control,
    path_run_id: &str,
) -> Result<(), Problem> {
    let token = bearer_token(headers).ok_or_else(|| Problem::unauthenticated("缺少 Run 凭证"))?;
    let token_hash = ring::digest::digest(&ring::digest::SHA256, token.as_bytes());
    let db = state.db.lock().map_err(|_| Problem::internal())?;
    let row: Option<(String, Option<i64>, i64)> = db
        .query_row(
            "SELECT run_id, revoked_at, expires_at FROM agent_credentials WHERE token_hash = ?1",
            [token_hash.as_ref()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(|_| Problem::internal())?;
    let Some((cred_run_id, revoked_at, expires_at)) = row else {
        return Err(Problem::unauthenticated("Run 凭证无效"));
    };
    if revoked_at.is_some() || expires_at <= ids::now_secs() {
        return Err(Problem::unauthenticated("Run 凭证已过期或已撤销"));
    }
    if cred_run_id != path_run_id {
        return Err(Problem::forbidden("Run 凭证不能操作其他 Run"));
    }
    Ok(())
}

fn parse_if_match(headers: &HeaderMap) -> Result<Option<i64>, Problem> {
    let Some(val) = headers.get(header::IF_MATCH) else {
        return Ok(None);
    };
    let s = val
        .to_str()
        .map_err(|_| Problem::validation("If-Match 请求头无效"))?
        .trim()
        .trim_matches('"');
    let v = s
        .parse::<i64>()
        .map_err(|_| Problem::validation("If-Match 版本号无效"))?;
    Ok(Some(v))
}

fn idempotency_key(headers: &HeaderMap) -> Option<String> {
    headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn db_lock(
    state: &Control,
) -> Result<std::sync::MutexGuard<'_, rusqlite::Connection>, Problem> {
    state.db.lock().map_err(|_| Problem::internal())
}

pub(super) fn router() -> Router<Arc<Control>> {
    Router::new()
        // User plane: /api/v1/me/**
        .route("/api/v1/me", get(get_me).delete(delete_me))
        .route(
            "/api/v1/me/projects",
            get(me_list_projects).post(me_create_project),
        )
        .route(
            "/api/v1/me/projects/{project_id}",
            get(me_get_project).patch(me_patch_project),
        )
        .route("/api/v1/me/blueprints", get(me_list_blueprints))
        .route(
            "/api/v1/me/installations",
            get(me_list_installations).post(me_create_installation),
        )
        .route(
            "/api/v1/me/installations/{installation_id}",
            get(me_get_installation).delete(me_delete_installation),
        )
        .route(
            "/api/v1/me/installations/{installation_id}/upgrade",
            post(me_upgrade_installation),
        )
        .route(
            "/api/v1/me/installations/{installation_id}/settings",
            get(me_get_settings).put(me_put_settings),
        )
        .route("/api/v1/me/tasks", get(me_list_tasks).post(me_create_task))
        .route("/api/v1/me/tasks/{task_id}", get(me_get_task))
        .route("/api/v1/me/tasks/{task_id}/cancel", post(me_cancel_task))
        .route("/api/v1/me/tasks/{task_id}/retry", post(me_retry_task))
        .route(
            "/api/v1/me/tasks/{task_id}/acceptance",
            post(me_accept_task),
        )
        .route("/api/v1/me/tasks/{task_id}/runs", get(me_list_task_runs))
        .route(
            "/api/v1/me/tasks/{task_id}/events",
            get(me_list_task_events),
        )
        .route("/api/v1/me/runs/{run_id}", get(me_get_run))
        .route("/api/v1/me/runs/{run_id}/result", get(me_get_run_result))
        .route("/api/v1/me/usage/summary", get(me_usage_summary))
        .route("/api/v1/me/resources", get(me_get_resources))
        .route("/api/v1/me/network", get(me_get_network))
        // Admin plane: /api/v1/admin/**
        .route(
            "/api/v1/admin/users",
            get(admin_list_users).post(admin_create_user),
        )
        .route(
            "/api/v1/admin/users/{user_id}",
            get(admin_get_user)
                .patch(admin_patch_user)
                .delete(admin_delete_user),
        )
        .route(
            "/api/v1/admin/users/{user_id}/suspend",
            post(admin_suspend_user),
        )
        .route(
            "/api/v1/admin/users/{user_id}/restore",
            post(admin_restore_user),
        )
        .route(
            "/api/v1/admin/users/{user_id}/roles",
            get(admin_get_roles).put(admin_put_roles),
        )
        .route(
            "/api/v1/admin/users/{user_id}/tasks",
            get(admin_list_user_tasks),
        )
        .route(
            "/api/v1/admin/users/{user_id}/instances",
            get(admin_list_user_instances),
        )
        .route("/api/v1/admin/runs", get(admin_list_runs))
        .route("/api/v1/admin/runs/{run_id}", get(admin_get_run))
        .route("/api/v1/admin/runs/{run_id}/cancel", post(admin_cancel_run))
        .route("/api/v1/admin/audit-log", get(admin_audit_log))
        // Execution plane: /agent/v1/**
        .route(
            "/agent/v1/runs/{run_id}/result",
            post(agent_submit_result),
        )
        .route(
            "/agent/v1/runs/{run_id}/events",
            post(agent_submit_event),
        )
        .route(
            "/agent/v1/runs/{run_id}/help-requests",
            post(agent_submit_help),
        )
}

// --- /api/v1/me ---

async fn get_me(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
) -> Result<Json<MeView>, Problem> {
    let (_, user) = require_user(&headers, &state)?;
    Ok(Json(MeView {
        user_id: user.user_id,
        handle: user.handle.unwrap_or_default(),
        display_name: user.display_name.unwrap_or_default(),
        platform_roles: user.platform_roles,
        personal_tenant_id: user.personal_tenant_id,
    }))
}

async fn delete_me(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    Json(input): Json<ConfirmDeleteInput>,
) -> Result<(StatusCode, Json<account::UserView>), Problem> {
    let (principal, user) = require_user(&headers, &state)?;
    let auth_time = match &principal {
        Principal::User { auth_time, .. } => *auth_time,
        _ => None,
    };
    let now = ids::now_secs();
    if auth_time.map(|t| now - t > REAUTH_MAX_AGE_SECONDS).unwrap_or(true) {
        return Err(Problem::reauth_required(
            "注销账号要求最近 5 分钟内重新认证过",
        ));
    }
    let mut db = db_lock(&state)?;
    let deleted = account::delete_user(&mut db, &principal, &user.user_id, &input.confirm_handle)?;
    state.cleanup.notify_one();
    Ok((StatusCode::ACCEPTED, Json(deleted)))
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct ProjectView {
    project_id: i64,
    name: String,
    created_at: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ProjectInput {
    name: String,
}

async fn me_list_projects(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
) -> Result<Json<Vec<ProjectView>>, Problem> {
    let (_, user) = require_user(&headers, &state)?;
    let db = db_lock(&state)?;
    let mut stmt = db
        .prepare(
            "SELECT p.id, p.name, p.created_at FROM projects p
             JOIN workspaces w ON w.id = p.workspace_id
             WHERE w.tenant_id = ?1 ORDER BY p.id DESC",
        )
        .map_err(|_| Problem::internal())?;
    let items = stmt
        .query_map([&user.personal_tenant_id], |r| {
            Ok(ProjectView {
                project_id: r.get(0)?,
                name: r.get(1)?,
                created_at: r.get(2)?,
            })
        })
        .map_err(|_| Problem::internal())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| Problem::internal())?;
    Ok(Json(items))
}

async fn me_create_project(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    Json(input): Json<ProjectInput>,
) -> Result<(StatusCode, Json<ProjectView>), Problem> {
    let (_, user) = require_user(&headers, &state)?;
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 128 {
        return Err(Problem::validation("项目名称必须为 1-128 个字符"));
    }
    let db = db_lock(&state)?;
    let workspace_id: String = db
        .query_row(
            "SELECT id FROM workspaces WHERE tenant_id = ?1",
            [&user.personal_tenant_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| Problem::internal())?
        .ok_or_else(|| Problem::not_found("工作区不存在"))?;
    let project = db
        .query_row(
            "INSERT INTO projects(name, workspace_id) VALUES (?1, ?2) RETURNING id, name, created_at",
            params![name, workspace_id],
            |r| {
                Ok(ProjectView {
                    project_id: r.get(0)?,
                    name: r.get(1)?,
                    created_at: r.get(2)?,
                })
            },
        )
        .map_err(|_| Problem::internal())?;
    Ok((StatusCode::CREATED, Json(project)))
}

async fn me_get_project(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(project_id): RoutePath<i64>,
) -> Result<Json<ProjectView>, Problem> {
    let (_, user) = require_user(&headers, &state)?;
    let db = db_lock(&state)?;
    let project = db
        .query_row(
            "SELECT p.id, p.name, p.created_at FROM projects p
             JOIN workspaces w ON w.id = p.workspace_id
             WHERE p.id = ?1 AND w.tenant_id = ?2",
            params![project_id, user.personal_tenant_id],
            |r| {
                Ok(ProjectView {
                    project_id: r.get(0)?,
                    name: r.get(1)?,
                    created_at: r.get(2)?,
                })
            },
        )
        .optional()
        .map_err(|_| Problem::internal())?
        .ok_or_else(|| Problem::not_found("项目不存在"))?;
    Ok(Json(project))
}

async fn me_patch_project(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(project_id): RoutePath<i64>,
    Json(input): Json<ProjectInput>,
) -> Result<Json<ProjectView>, Problem> {
    let (_, user) = require_user(&headers, &state)?;
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 128 {
        return Err(Problem::validation("项目名称必须为 1-128 个字符"));
    }
    let db = db_lock(&state)?;
    let changed = db
        .execute(
            "UPDATE projects SET name = ?1 WHERE id = ?2 AND workspace_id IN (SELECT id FROM workspaces WHERE tenant_id = ?3)",
            params![name, project_id, user.personal_tenant_id],
        )
        .map_err(|_| Problem::internal())?;
    if changed != 1 {
        return Err(Problem::not_found("项目不存在"));
    }
    let project = db
        .query_row(
            "SELECT p.id, p.name, p.created_at FROM projects p
             JOIN workspaces w ON w.id = p.workspace_id
             WHERE p.id = ?1 AND w.tenant_id = ?2",
            params![project_id, user.personal_tenant_id],
            |r| {
                Ok(ProjectView {
                    project_id: r.get(0)?,
                    name: r.get(1)?,
                    created_at: r.get(2)?,
                })
            },
        )
        .optional()
        .map_err(|_| Problem::internal())?
        .ok_or_else(|| Problem::not_found("项目不存在"))?;
    Ok(Json(project))
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct PublicBlueprintView {
    blueprint_key: String,
    id: i64,
    name: String,
    latest_revision_id: Option<i64>,
}

async fn me_list_blueprints(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
) -> Result<Json<Vec<PublicBlueprintView>>, Problem> {
    let _ = require_user(&headers, &state)?;
    let db = db_lock(&state)?;
    let mut stmt = db
        .prepare(
            "SELECT b.agent_key, b.id, b.name, (SELECT max(r.id) FROM blueprint_revisions r WHERE r.blueprint_key = b.agent_key)
             FROM agent_blueprints b ORDER BY b.id DESC",
        )
        .map_err(|_| Problem::internal())?;
    let items = stmt
        .query_map([], |r| {
            Ok(PublicBlueprintView {
                blueprint_key: r.get(0)?,
                id: r.get(1)?,
                name: r.get(2)?,
                latest_revision_id: r.get(3)?,
            })
        })
        .map_err(|_| Problem::internal())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| Problem::internal())?;
    Ok(Json(items))
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct InstallationView {
    installation_id: String,
    display_name: String,
    blueprint_key: String,
    blueprint_id: i64,
    installed_revision_id: i64,
    latest_revision_id: i64,
    config_revision: i64,
    installed_at: String,
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct CreateInstallationInput {
    blueprint_key: Option<String>,
    blueprint_id: Option<i64>,
    display_name: String,
    revision_id: Option<i64>,
}

fn load_installation(
    db: &rusqlite::Connection,
    tenant_id: &str,
    inst_id: &str,
) -> Result<InstallationView, Problem> {
    db.query_row(
        "SELECT a.id, a.display_name, a.blueprint_key, b.id, a.installed_revision_id,
                (SELECT max(id) FROM blueprint_revisions WHERE blueprint_key = a.blueprint_key),
                a.config_revision, a.installed_at
         FROM user_agents a JOIN agent_blueprints b ON b.agent_key = a.blueprint_key
         WHERE a.tenant_id = ?1 AND a.id = ?2 AND a.status = 'active'",
        params![tenant_id, inst_id],
        |r| {
            Ok(InstallationView {
                installation_id: r.get(0)?,
                display_name: r.get(1)?,
                blueprint_key: r.get(2)?,
                blueprint_id: r.get(3)?,
                installed_revision_id: r.get(4)?,
                latest_revision_id: r.get(5)?,
                config_revision: r.get(6)?,
                installed_at: ids::format_rfc3339(r.get(7)?),
            })
        },
    )
    .optional()
    .map_err(|_| Problem::internal())?
    .ok_or_else(|| Problem::not_found("安装不存在"))
}

async fn me_list_installations(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
) -> Result<Json<Vec<InstallationView>>, Problem> {
    let (_, user) = require_user(&headers, &state)?;
    let db = db_lock(&state)?;
    let mut stmt = db
        .prepare(
            "SELECT a.id FROM user_agents a WHERE a.tenant_id = ?1 AND a.status = 'active'
             ORDER BY a.installed_at DESC, a.id DESC",
        )
        .map_err(|_| Problem::internal())?;
    let ids_list: Vec<String> = stmt
        .query_map([&user.personal_tenant_id], |r| r.get(0))
        .map_err(|_| Problem::internal())?
        .collect::<Result<_, _>>()
        .map_err(|_| Problem::internal())?;
    let mut out = Vec::with_capacity(ids_list.len());
    for iid in ids_list {
        out.push(load_installation(&db, &user.personal_tenant_id, &iid)?);
    }
    Ok(Json(out))
}

async fn me_create_installation(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Problem> {
    let (_, user) = require_user(&headers, &state)?;
    let input: CreateInstallationInput =
        serde_json::from_slice(&body).map_err(|e| Problem::validation(e.to_string()))?;
    let idem_key = idempotency_key(&headers);
    let body_hash = ids::sha256_hex(&body);
    let mut db = db_lock(&state)?;
    if let Some(ref key) = idem_key
        && let Some(cached) =
            account::check_idempotency(&db, &user.personal_tenant_id, key, &body_hash)?
    {
        return Ok((
            cached.status,
            [(header::CONTENT_TYPE, "application/json")],
            cached.body,
        )
            .into_response());
    }
    let bp_id = if let Some(id) = input.blueprint_id {
        id
    } else if let Some(ref key) = input.blueprint_key {
        db.query_row(
            "SELECT id FROM agent_blueprints WHERE agent_key = ?1",
            [key],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| Problem::internal())?
        .ok_or_else(|| Problem::not_found("蓝图不存在"))?
    } else {
        return Err(Problem::validation("必须提供 blueprintKey 或 blueprintId"));
    };
    let installed = installations::install(
        &mut db,
        &user.user_id,
        installations::Install {
            blueprint_id: bp_id,
            display_name: input.display_name,
            revision_id: input.revision_id,
        },
    )
    .map_err(Problem::from_failure)?;
    let view = load_installation(&db, &user.personal_tenant_id, &installed.user_agent_id)?;
    let json = serde_json::to_string(&view).map_err(|_| Problem::internal())?;
    if let Some(ref key) = idem_key {
        account::store_idempotency(
            &db,
            &user.personal_tenant_id,
            key,
            &body_hash,
            StatusCode::CREATED,
            &json,
        )?;
    }
    Ok((
        StatusCode::CREATED,
        [(header::CONTENT_TYPE, "application/json")],
        json,
    )
        .into_response())
}

async fn me_get_installation(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(installation_id): RoutePath<String>,
) -> Result<Json<InstallationView>, Problem> {
    let (_, user) = require_user(&headers, &state)?;
    let db = db_lock(&state)?;
    load_installation(&db, &user.personal_tenant_id, &installation_id).map(Json)
}

async fn me_delete_installation(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(installation_id): RoutePath<String>,
) -> Result<StatusCode, Problem> {
    let (_, user) = require_user(&headers, &state)?;
    let mut db = db_lock(&state)?;
    let _ = load_installation(&db, &user.personal_tenant_id, &installation_id)?;
    installations::remove(&mut db, &user.user_id, &installation_id).map_err(Problem::from_failure)?;
    state.cleanup.notify_one();
    Ok(StatusCode::NO_CONTENT)
}

async fn me_upgrade_installation(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(installation_id): RoutePath<String>,
    Json(input): Json<Upgrade>,
) -> Result<StatusCode, Problem> {
    let (_, user) = require_user(&headers, &state)?;
    let mut db = db_lock(&state)?;
    let _ = load_installation(&db, &user.personal_tenant_id, &installation_id)?;
    installations::upgrade(&mut db, &user.user_id, &installation_id, input)
        .map_err(Problem::from_failure)?;
    state.cleanup.notify_one();
    Ok(StatusCode::NO_CONTENT)
}

async fn me_get_settings(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(installation_id): RoutePath<String>,
) -> Result<Json<deployment::Deployment>, Problem> {
    let (_, user) = require_user(&headers, &state)?;
    let mut db = db_lock(&state)?;
    let _ = load_installation(&db, &user.personal_tenant_id, &installation_id)?;
    deployment::configure(&mut db, &user.user_id, &installation_id, None)
        .map(Json)
        .map_err(Problem::from_failure)
}

async fn me_put_settings(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(installation_id): RoutePath<String>,
    Json(edit): Json<Edit>,
) -> Result<Json<deployment::Deployment>, Problem> {
    let (_, user) = require_user(&headers, &state)?;
    let mut db = db_lock(&state)?;
    let _ = load_installation(&db, &user.personal_tenant_id, &installation_id)?;
    let result = deployment::configure(&mut db, &user.user_id, &installation_id, Some(edit))
        .map_err(Problem::from_failure)?;
    state.cleanup.notify_one();
    Ok(Json(result))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskListQuery {
    project_id: Option<i64>,
    state: Option<String>,
    installation_id: Option<String>,
    cursor: Option<String>,
    limit: Option<i64>,
}

async fn me_list_tasks(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    Query(q): Query<TaskListQuery>,
) -> Result<Json<tasks::Page<tasks::TaskView>>, Problem> {
    let (_, user) = require_user(&headers, &state)?;
    let db = db_lock(&state)?;
    tasks::list_tasks(
        &db,
        &user.personal_tenant_id,
        q.project_id,
        q.state.as_deref(),
        q.installation_id.as_deref(),
        q.cursor.as_deref(),
        q.limit.unwrap_or(50),
    )
    .map(Json)
}

fn with_etag(status: StatusCode, view: tasks::TaskView, location: Option<&str>) -> Response {
    let mut resp = (status, Json(&view)).into_response();
    if let Ok(etag) = HeaderValue::from_str(&format!("\"{}\"", view.version)) {
        resp.headers_mut().insert(header::ETAG, etag);
    }
    if let Some(loc) = location
        && let Ok(val) = HeaderValue::from_str(loc)
    {
        resp.headers_mut().insert(header::LOCATION, val);
    }
    resp
}

async fn me_create_task(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, Problem> {
    let (principal, user) = require_user(&headers, &state)?;
    let input: CreateTaskInput =
        serde_json::from_slice(&body).map_err(|e| Problem::validation(e.to_string()))?;
    let idem_key = idempotency_key(&headers);
    let body_hash = idem_key.as_ref().map(|_| ids::sha256_hex(&body));
    let mut db = db_lock(&state)?;
    let (status, view) = tasks::create_task(
        &mut db,
        &principal,
        &user.personal_tenant_id,
        &user.user_id,
        &input,
        idem_key.as_deref(),
        body_hash.as_deref(),
    )?;
    state.cleanup.notify_one();
    let loc = format!("/api/v1/me/tasks/{}", view.task_id);
    Ok(with_etag(status, view, Some(&loc)))
}

async fn me_get_task(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(task_id): RoutePath<String>,
) -> Result<Response, Problem> {
    let (_, user) = require_user(&headers, &state)?;
    let db = db_lock(&state)?;
    let view = tasks::get_task(&db, &user.personal_tenant_id, &task_id)?;
    Ok(with_etag(StatusCode::OK, view, None))
}

async fn me_cancel_task(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(task_id): RoutePath<String>,
) -> Result<Response, Problem> {
    let (_, user) = require_user(&headers, &state)?;
    let if_match = parse_if_match(&headers)?;
    let mut db = db_lock(&state)?;
    let view = tasks::cancel_task(&mut db, &user.personal_tenant_id, &task_id, if_match)?;
    state.cleanup.notify_one();
    Ok(with_etag(StatusCode::ACCEPTED, view, None))
}

async fn me_retry_task(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(task_id): RoutePath<String>,
) -> Result<Response, Problem> {
    let (_, user) = require_user(&headers, &state)?;
    let if_match = parse_if_match(&headers)?;
    let mut db = db_lock(&state)?;
    let view = tasks::retry_task(&mut db, &user.personal_tenant_id, &task_id, if_match)?;
    state.cleanup.notify_one();
    Ok(with_etag(StatusCode::ACCEPTED, view, None))
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct AcceptanceResponse {
    task: tasks::TaskView,
    rework_task: Option<tasks::TaskView>,
}

async fn me_accept_task(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(task_id): RoutePath<String>,
    Json(input): Json<AcceptanceInput>,
) -> Result<Json<AcceptanceResponse>, Problem> {
    let (principal, user) = require_user(&headers, &state)?;
    let mut db = db_lock(&state)?;
    let (task, rework_task) = tasks::accept_task(
        &mut db,
        &principal,
        &user.personal_tenant_id,
        &user.user_id,
        &task_id,
        &input,
    )?;
    if rework_task.is_some() {
        state.cleanup.notify_one();
    }
    Ok(Json(AcceptanceResponse { task, rework_task }))
}

async fn me_list_task_runs(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(task_id): RoutePath<String>,
) -> Result<Json<Vec<tasks::RunView>>, Problem> {
    let (_, user) = require_user(&headers, &state)?;
    let db = db_lock(&state)?;
    tasks::list_task_runs(&db, &user.personal_tenant_id, &task_id).map(Json)
}

#[derive(Deserialize)]
struct EventsQuery {
    after: Option<i64>,
    limit: Option<i64>,
}

async fn me_list_task_events(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(task_id): RoutePath<String>,
    Query(q): Query<EventsQuery>,
) -> Result<Response, Problem> {
    let (_, user) = require_user(&headers, &state)?;
    let last_event_id = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<i64>().ok());
    let after = q.after.or(last_event_id).unwrap_or(0);
    let wants_sse = headers
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.contains("text/event-stream"))
        .unwrap_or(false);
    let db = db_lock(&state)?;
    let events = tasks::list_task_events(
        &db,
        &user.personal_tenant_id,
        &task_id,
        after,
        q.limit.unwrap_or(100),
    )?;
    if wants_sse {
        let sse_items: Vec<Result<Event, Infallible>> = events
            .into_iter()
            .map(|ev| {
                let data = serde_json::to_string(&ev).unwrap_or_default();
                Ok(Event::default()
                    .id(ev.seq.to_string())
                    .event(ev.event_type)
                    .data(data))
            })
            .collect();
        Ok(Sse::new(stream::iter(sse_items)).into_response())
    } else {
        Ok(Json(events).into_response())
    }
}

async fn me_get_run(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(run_id): RoutePath<String>,
) -> Result<Json<tasks::RunView>, Problem> {
    let (_, user) = require_user(&headers, &state)?;
    let db = db_lock(&state)?;
    tasks::get_run(&db, &run_id, Some(&user.personal_tenant_id), false).map(Json)
}

async fn me_get_run_result(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(run_id): RoutePath<String>,
) -> Result<Json<tasks::TaskResultView>, Problem> {
    let (_, user) = require_user(&headers, &state)?;
    let db = db_lock(&state)?;
    tasks::get_run_result(&db, Some(&user.personal_tenant_id), &run_id).map(Json)
}

async fn me_usage_summary(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
) -> Result<Json<agentcluster::gateway_store::UsageSummary>, Problem> {
    let (_, user) = require_user(&headers, &state)?;
    let mut store = agentcluster::gateway_store::GatewayStore::open(&state.db_path)
        .map_err(|_| Problem::internal())?;
    store
        .usage_summary(Some(&user.user_id), None, None)
        .map(Json)
        .map_err(|_| Problem::internal())
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct MeResourcesView {
    quota: resources::Quota,
    allocated_instances: i64,
    allocated_cpu_percent: i64,
    allocated_memory_bytes: i64,
}

async fn me_get_resources(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
) -> Result<Json<MeResourcesView>, Problem> {
    let (_, user) = require_user(&headers, &state)?;
    let db = db_lock(&state)?;
    let quota = resources::quota(&db, &user.personal_tenant_id).map_err(|_| Problem::internal())?;
    let (allocated_instances, allocated_cpu_percent, allocated_memory_bytes): (i64, i64, i64) = db
        .query_row(
            "SELECT count(*), COALESCE(sum(cpu_percent), 0), COALESCE(sum(memory_bytes), 0)
             FROM tenant_allocations WHERE tenant_id = ?1",
            [&user.personal_tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(|_| Problem::internal())?;
    Ok(Json(MeResourcesView {
        quota,
        allocated_instances,
        allocated_cpu_percent,
        allocated_memory_bytes,
    }))
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReservedPortView {
    protocol: String,
    port: i64,
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct MeNetworkView {
    cidr: Option<String>,
    reserved_ports: Vec<ReservedPortView>,
}

async fn me_get_network(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
) -> Result<Json<MeNetworkView>, Problem> {
    let (_, user) = require_user(&headers, &state)?;
    let db = db_lock(&state)?;
    let cidr = network::assigned(&db, &user.user_id).map_err(|_| Problem::internal())?;
    let mut stmt = db
        .prepare(
            "SELECT p.protocol, p.host_port FROM instance_ports p
             JOIN user_instances u ON u.instance_id = p.instance_id
             WHERE u.user_id = ?1 ORDER BY p.protocol, p.host_port",
        )
        .map_err(|_| Problem::internal())?;
    let reserved_ports = stmt
        .query_map([&user.user_id], |r| {
            Ok(ReservedPortView {
                protocol: r.get(0)?,
                port: r.get(1)?,
            })
        })
        .map_err(|_| Problem::internal())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| Problem::internal())?;
    Ok(Json(MeNetworkView {
        cidr,
        reserved_ports,
    }))
}

// --- /api/v1/admin ---

#[derive(Deserialize)]
struct UserListQuery {
    handle: Option<String>,
}

async fn admin_list_users(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    Query(q): Query<UserListQuery>,
) -> Result<Json<Vec<account::UserView>>, Problem> {
    let _ = require_admin(&headers, &state)?;
    let db = db_lock(&state)?;
    account::list_users(&db, q.handle.as_deref()).map(Json)
}

async fn admin_create_user(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    Json(input): Json<CreateUserInput>,
) -> Result<(StatusCode, Json<account::UserView>), Problem> {
    let actor = require_admin(&headers, &state)?;
    let mut db = db_lock(&state)?;
    let user = account::create_user(&mut db, &actor, &input)?;
    Ok((StatusCode::CREATED, Json(user)))
}

async fn admin_get_user(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(user_id): RoutePath<String>,
) -> Result<Json<account::UserView>, Problem> {
    let _ = require_admin(&headers, &state)?;
    let db = db_lock(&state)?;
    account::get_user(&db, &user_id).map(Json)
}

async fn admin_patch_user(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(user_id): RoutePath<String>,
    Json(input): Json<PatchUserInput>,
) -> Result<Json<account::UserView>, Problem> {
    let actor = require_admin(&headers, &state)?;
    let mut db = db_lock(&state)?;
    account::patch_user(&mut db, &actor, &user_id, &input).map(Json)
}

async fn admin_delete_user(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(user_id): RoutePath<String>,
    Json(input): Json<ConfirmDeleteInput>,
) -> Result<(StatusCode, Json<account::UserView>), Problem> {
    let actor = require_admin(&headers, &state)?;
    let mut db = db_lock(&state)?;
    let deleted = account::delete_user(&mut db, &actor, &user_id, &input.confirm_handle)?;
    state.cleanup.notify_one();
    Ok((StatusCode::ACCEPTED, Json(deleted)))
}

async fn admin_suspend_user(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(user_id): RoutePath<String>,
) -> Result<Json<account::UserView>, Problem> {
    let actor = require_admin(&headers, &state)?;
    let mut db = db_lock(&state)?;
    let user = account::suspend_user(&mut db, &actor, &user_id)?;
    state.cleanup.notify_one();
    Ok(Json(user))
}

async fn admin_restore_user(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(user_id): RoutePath<String>,
) -> Result<Json<account::UserView>, Problem> {
    let actor = require_admin(&headers, &state)?;
    let mut db = db_lock(&state)?;
    account::restore_user(&mut db, &actor, &user_id).map(Json)
}

async fn admin_get_roles(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(user_id): RoutePath<String>,
) -> Result<Json<RolesPayload>, Problem> {
    let _ = require_admin(&headers, &state)?;
    let db = db_lock(&state)?;
    let user = account::get_user(&db, &user_id)?;
    Ok(Json(RolesPayload {
        roles: user.platform_roles,
    }))
}

async fn admin_put_roles(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(user_id): RoutePath<String>,
    Json(input): Json<RolesPayload>,
) -> Result<Json<RolesPayload>, Problem> {
    let actor = require_admin(&headers, &state)?;
    let mut db = db_lock(&state)?;
    let roles = account::set_roles(&mut db, &actor, &user_id, &input.roles)?;
    Ok(Json(RolesPayload { roles }))
}

async fn admin_list_user_tasks(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(user_id): RoutePath<String>,
    Query(q): Query<TaskListQuery>,
) -> Result<Json<tasks::Page<tasks::TaskView>>, Problem> {
    let _ = require_admin(&headers, &state)?;
    let db = db_lock(&state)?;
    let user = account::get_user(&db, &user_id)?;
    tasks::list_tasks(
        &db,
        &user.personal_tenant_id,
        q.project_id,
        q.state.as_deref(),
        q.installation_id.as_deref(),
        q.cursor.as_deref(),
        q.limit.unwrap_or(50),
    )
    .map(Json)
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct UserInstanceView {
    instance_id: String,
    installation_id: String,
    state: String,
    assigned_cidr: Option<String>,
    container_name: Option<String>,
}

async fn admin_list_user_instances(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(user_id): RoutePath<String>,
) -> Result<Json<Vec<UserInstanceView>>, Problem> {
    let _ = require_admin(&headers, &state)?;
    let db = db_lock(&state)?;
    let mut stmt = db
        .prepare(
            "SELECT instance_id, user_agent_id, state, assigned_cidr, container_name
             FROM user_instances WHERE user_id = ?1 ORDER BY instance_id",
        )
        .map_err(|_| Problem::internal())?;
    let items = stmt
        .query_map([&user_id], |r| {
            Ok(UserInstanceView {
                instance_id: r.get(0)?,
                installation_id: r.get(1)?,
                state: r.get(2)?,
                assigned_cidr: r.get(3)?,
                container_name: r.get(4)?,
            })
        })
        .map_err(|_| Problem::internal())?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| Problem::internal())?;
    Ok(Json(items))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunListQuery {
    user_id: Option<String>,
    state: Option<String>,
    installation_id: Option<String>,
    limit: Option<i64>,
}

async fn admin_list_runs(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    Query(q): Query<RunListQuery>,
) -> Result<Json<Vec<tasks::RunView>>, Problem> {
    let _ = require_admin(&headers, &state)?;
    let db = db_lock(&state)?;
    tasks::list_runs_admin(
        &db,
        q.user_id.as_deref(),
        q.state.as_deref(),
        q.installation_id.as_deref(),
        q.limit.unwrap_or(50),
    )
    .map(Json)
}

async fn admin_get_run(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(run_id): RoutePath<String>,
) -> Result<Json<tasks::RunView>, Problem> {
    let _ = require_admin(&headers, &state)?;
    let db = db_lock(&state)?;
    tasks::get_run(&db, &run_id, None, true).map(Json)
}

async fn admin_cancel_run(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(run_id): RoutePath<String>,
) -> Result<StatusCode, Problem> {
    let actor = require_admin(&headers, &state)?;
    let db = db_lock(&state)?;
    let cred_ids: Vec<i64> = db
        .prepare("SELECT id FROM agent_credentials WHERE run_id = ?1 AND revoked_at IS NULL")
        .map_err(|_| Problem::internal())?
        .query_map([&run_id], |r| r.get(0))
        .map_err(|_| Problem::internal())?
        .collect::<Result<_, _>>()
        .map_err(|_| Problem::internal())?;
    for cid in cred_ids {
        let _ = agentcluster::scheduler::cancel(&db, cid);
    }
    account::record_audit(&db, &actor, None, "run.cancel", "run", &run_id, None, "ok")?;
    state.cleanup.notify_one();
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct AuditQuery {
    limit: Option<i64>,
}

async fn admin_audit_log(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    Query(q): Query<AuditQuery>,
) -> Result<Json<Vec<account::AuditLogEntry>>, Problem> {
    let _ = require_admin(&headers, &state)?;
    let db = db_lock(&state)?;
    account::list_audit_log(&db, q.limit.unwrap_or(50)).map(Json)
}

// --- /agent/v1 ---

async fn agent_submit_result(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(run_id): RoutePath<String>,
    Json(input): Json<SubmitResultInput>,
) -> Result<Json<tasks::TaskResultView>, Problem> {
    require_run_credential(&headers, &state, &run_id)?;
    let mut db = db_lock(&state)?;
    let result = tasks::submit_run_result(&mut db, &run_id, &input)?;
    state.cleanup.notify_one();
    Ok(Json(result))
}

#[derive(Serialize, utoipa::ToSchema)]
pub(super) struct EventSeqResponse {
    seq: i64,
}

async fn agent_submit_event(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(run_id): RoutePath<String>,
    Json(input): Json<RunEventInput>,
) -> Result<(StatusCode, Json<EventSeqResponse>), Problem> {
    require_run_credential(&headers, &state, &run_id)?;
    let mut db = db_lock(&state)?;
    let seq = tasks::append_run_event(&mut db, &run_id, &input)?;
    Ok((StatusCode::CREATED, Json(EventSeqResponse { seq })))
}

async fn agent_submit_help(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(run_id): RoutePath<String>,
    Json(input): Json<HelpRequestInput>,
) -> Result<(StatusCode, Json<EventSeqResponse>), Problem> {
    require_run_credential(&headers, &state, &run_id)?;
    let mut db = db_lock(&state)?;
    let seq = tasks::submit_help_request(&mut db, &run_id, &input)?;
    Ok((StatusCode::ACCEPTED, Json(EventSeqResponse { seq })))
}
