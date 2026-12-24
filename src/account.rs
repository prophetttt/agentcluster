//! ADR 0010: Account module — users, tenants, memberships, service principals,
//! internal JWT tokens, audit log, outbox, and idempotency keys.
use crate::{
    ids,
    problem::Problem,
};
use axum::http::StatusCode;
use ring::hmac;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

pub const INTERNAL_TOKEN_TTL_SECONDS: i64 = 300;
pub const REAUTH_MAX_AGE_SECONDS: i64 = 300;
pub const IDEMPOTENCY_TTL_SECONDS: i64 = 86_400;
pub const ISSUER: &str = "agentcluster-control";
pub const DEFAULT_AUDIENCE: &str = "control";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ActClaim {
    pub sub: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalClaims {
    pub iss: String,
    pub sub: String,
    pub aud: String,
    pub exp: i64,
    pub jti: String,
    pub typ: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub act: Option<ActClaim>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scp: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_time: Option<i64>,
}

pub fn sign_token(secret: &[u8], claims: &InternalClaims) -> Result<String, Problem> {
    let header_json = r#"{"alg":"HS256","typ":"JWT"}"#;
    let payload_json = serde_json::to_string(claims).map_err(|_| Problem::internal())?;
    let header_b64 = ids::base64url_encode(header_json.as_bytes());
    let payload_b64 = ids::base64url_encode(payload_json.as_bytes());
    let signing_input = format!("{header_b64}.{payload_b64}");
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret);
    let sig = hmac::sign(&key, signing_input.as_bytes());
    let sig_b64 = ids::base64url_encode(sig.as_ref());
    Ok(format!("{signing_input}.{sig_b64}"))
}

pub fn verify_token(
    secret: &[u8],
    token: &str,
    expected_aud: &str,
) -> Result<InternalClaims, Problem> {
    let mut parts = token.split('.');
    let (Some(header_b64), Some(payload_b64), Some(sig_b64), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(Problem::unauthenticated("无效的访问令牌格式"));
    };
    let signing_input = format!("{header_b64}.{payload_b64}");
    let sig = ids::base64url_decode(sig_b64)
        .ok_or_else(|| Problem::unauthenticated("无效的访问令牌签名编码"))?;
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret);
    hmac::verify(&key, signing_input.as_bytes(), &sig)
        .map_err(|_| Problem::unauthenticated("访问令牌验签失败"))?;
    let payload_bytes = ids::base64url_decode(payload_b64)
        .ok_or_else(|| Problem::unauthenticated("无效的访问令牌载荷"))?;
    let claims: InternalClaims = serde_json::from_slice(&payload_bytes)
        .map_err(|_| Problem::unauthenticated("无效的访问令牌声明"))?;
    if claims.exp <= ids::now_secs() {
        return Err(Problem::unauthenticated("访问令牌已过期"));
    }
    if claims.aud != expected_aud {
        return Err(Problem::unauthenticated("访问令牌受众不匹配"));
    }
    Ok(claims)
}

#[derive(Debug, Clone)]
pub enum Principal {
    User {
        user_id: String,
        acted_by: Option<String>,
        scopes: Vec<String>,
        roles: Vec<String>,
        auth_time: Option<i64>,
    },
    Service {
        service_id: String,
        scopes: Vec<String>,
    },
    Bootstrap,
}

impl Principal {
    pub fn actor_type(&self) -> &'static str {
        match self {
            Principal::User { acted_by: Some(_), .. } => "service",
            Principal::User { .. } => "user",
            Principal::Service { .. } => "service",
            Principal::Bootstrap => "bootstrap",
        }
    }

    pub fn actor_id(&self) -> &str {
        match self {
            Principal::User { acted_by: Some(svc), .. } => svc,
            Principal::User { user_id, .. } => user_id,
            Principal::Service { service_id, .. } => service_id,
            Principal::Bootstrap => "bootstrap",
        }
    }

    pub fn requested_by(&self) -> &str {
        match self {
            Principal::User { acted_by: Some(svc), .. } => svc,
            Principal::User { user_id, .. } => user_id,
            Principal::Service { service_id, .. } => service_id,
            Principal::Bootstrap => "bootstrap",
        }
    }

    pub fn on_behalf_of(&self) -> Option<&str> {
        match self {
            Principal::User { user_id, .. } => Some(user_id),
            _ => None,
        }
    }

    pub fn is_admin(&self) -> bool {
        match self {
            Principal::Bootstrap => true,
            Principal::User { roles, acted_by: None, .. } => roles.iter().any(|r| r == "admin"),
            _ => false,
        }
    }

    pub fn is_developer_or_admin(&self) -> bool {
        match self {
            Principal::Bootstrap => true,
            Principal::User { roles, acted_by: None, .. } => {
                roles.iter().any(|r| r == "admin" || r == "developer")
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedUser {
    pub user_id: String,
    pub handle: Option<String>,
    pub display_name: Option<String>,
    pub email: Option<String>,
    pub status: String,
    pub personal_tenant_id: String,
    pub platform_roles: Vec<String>,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct MeView {
    pub user_id: String,
    pub handle: String,
    pub display_name: String,
    pub platform_roles: Vec<String>,
    pub personal_tenant_id: String,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct UserView {
    pub user_id: String,
    pub handle: Option<String>,
    pub display_name: Option<String>,
    pub email: Option<String>,
    pub status: String,
    pub purge_state: Option<String>,
    pub personal_tenant_id: String,
    pub platform_roles: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
    pub suspended_at: Option<String>,
    pub deleted_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateUserInput {
    pub handle: String,
    pub display_name: String,
    #[serde(default)]
    pub email: Option<String>,
}

#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PatchUserInput {
    pub handle: Option<String>,
    pub display_name: Option<String>,
    pub expected_email: Option<String>,
}

#[derive(Debug, Clone, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConfirmDeleteInput {
    pub confirm_handle: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct RolesPayload {
    pub roles: Vec<String>,
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct AuditLogEntry {
    pub id: String,
    pub occurred_at: String,
    pub actor_type: String,
    pub actor_id: String,
    pub on_behalf_of_user_id: Option<String>,
    pub tenant_id: Option<String>,
    pub action: String,
    pub target_type: String,
    pub target_id: String,
    pub request_id: Option<String>,
    pub outcome: String,
}

pub fn valid_handle(handle: &str) -> bool {
    !handle.is_empty()
        && handle.len() <= 64
        && handle
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn load_platform_roles(db: &Connection, user_id: &str) -> Result<Vec<String>, Problem> {
    let mut stmt = db
        .prepare(
            "SELECT role FROM user_roles WHERE user_id = ?1 AND role IN ('admin','developer') ORDER BY role",
        )
        .map_err(|_| Problem::internal())?;
    let rows = stmt
        .query_map([user_id], |r| r.get::<_, String>(0))
        .map_err(|_| Problem::internal())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|_| Problem::internal())
}

/// Resolve a user by ID. Returns 404 if missing, 403 if suspended/deleted. Never creates a user.
pub fn resolve_active_user(db: &Connection, user_id: &str) -> Result<ResolvedUser, Problem> {
    let row: Option<(String, Option<String>, Option<String>, Option<String>, String, String)> = db
        .query_row(
            "SELECT id, handle, display_name, email, status, tenant_id FROM users WHERE id = ?1",
            [user_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()
        .map_err(|_| Problem::internal())?;
    let Some((id, handle, display_name, email, status, tenant_id)) = row else {
        return Err(Problem::not_found("用户不存在"));
    };
    if status != "active" {
        return Err(Problem::user_suspended("用户已停用或正在注销"));
    }
    let platform_roles = load_platform_roles(db, &id)?;
    Ok(ResolvedUser {
        user_id: id,
        handle,
        display_name,
        email,
        status,
        personal_tenant_id: tenant_id,
        platform_roles,
    })
}

/// Authorize a principal against a tenant for a user-scoped action.
/// Delegation (`acted_by`) never grants admin privileges and enforces `scope` intersection.
pub fn authorize_tenant(
    db: &Connection,
    principal: &Principal,
    tenant_id: &str,
    required_scope: Option<&str>,
) -> Result<(), Problem> {
    match principal {
        Principal::Bootstrap => Ok(()),
        Principal::Service { .. } => Err(Problem::forbidden("服务主体不能直接访问租户资源")),
        Principal::User {
            user_id,
            acted_by,
            scopes,
            ..
        } => {
            if acted_by.is_some()
                && let Some(scope) = required_scope
                && !scopes.iter().any(|s| s == scope)
            {
                return Err(Problem::forbidden("委托令牌缺少所需 scope"));
            }
            let _ = resolve_active_user(db, user_id)?;
            let member: Option<String> = db
                .query_row(
                    "SELECT role FROM tenant_members WHERE tenant_id = ?1 AND user_id = ?2",
                    params![tenant_id, user_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|_| Problem::internal())?;
            if member.is_none() {
                return Err(Problem::not_found("资源不存在"));
            }
            Ok(())
        }
    }
}

pub fn record_audit(
    db: &Connection,
    principal: &Principal,
    tenant_id: Option<&str>,
    action: &str,
    target_type: &str,
    target_id: &str,
    request_id: Option<&str>,
    outcome: &str,
) -> Result<(), Problem> {
    let id = ids::ulid("aud_");
    db.execute(
        "INSERT INTO audit_log(id, occurred_at, actor_type, actor_id, on_behalf_of_user_id, tenant_id, action, target_type, target_id, request_id, outcome)
         VALUES (?1, unixepoch(), ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            id,
            principal.actor_type(),
            principal.actor_id(),
            principal.on_behalf_of(),
            tenant_id,
            action,
            target_type,
            target_id,
            request_id,
            outcome,
        ],
    )
    .map_err(|_| Problem::internal())?;
    Ok(())
}

fn emit_outbox(tx: &Transaction<'_>, event_type: &str, payload: serde_json::Value) -> Result<(), Problem> {
    let id = ids::ulid("obx_");
    let body = serde_json::to_string(&payload).map_err(|_| Problem::internal())?;
    tx.execute(
        "INSERT INTO account_outbox(id, event_type, payload, created_at) VALUES (?1, ?2, ?3, unixepoch())",
        params![id, event_type, body],
    )
    .map_err(|_| Problem::internal())?;
    Ok(())
}

pub fn create_user(
    db: &mut Connection,
    actor: &Principal,
    input: &CreateUserInput,
) -> Result<UserView, Problem> {
    let handle = input.handle.trim();
    let display_name = input.display_name.trim();
    if !valid_handle(handle) {
        return Err(Problem::validation("handle 必须为 1-64 位小写字母、数字、- 或 _"));
    }
    if display_name.is_empty() || display_name.chars().count() > 128 {
        return Err(Problem::validation("displayName 必须为 1-128 个字符"));
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| Problem::internal())?;
    let existing: Option<String> = tx
        .query_row(
            "SELECT id FROM users WHERE handle = ?1",
            [handle],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| Problem::internal())?;
    if existing.is_some() {
        return Err(Problem::conflict(
            "handle_taken",
            "handle 已被占用",
            format!("handle `{handle}` 已被使用"),
        ));
    }
    let user_id = ids::ulid("usr_");
    let tenant_id = ids::ulid("ten_");
    let workspace_id = ids::ulid("wsp_");
    let now = ids::now_secs();
    tx.execute(
        "INSERT INTO tenants(id, owner_user_id, kind, display_name, status, created_at)
         VALUES (?1, ?2, 'personal', ?3, 'active', ?4)",
        params![tenant_id, user_id, display_name, now],
    )
    .map_err(|_| Problem::internal())?;
    tx.execute(
        "INSERT INTO users(id, tenant_id, handle, display_name, email, status, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, 'active', ?6, ?6)",
        params![user_id, tenant_id, handle, display_name, input.email, now],
    )
    .map_err(|_| Problem::internal())?;
    tx.execute(
        "INSERT INTO tenant_members(tenant_id, user_id, role, created_at)
         VALUES (?1, ?2, 'owner', ?3)",
        params![tenant_id, user_id, now],
    )
    .map_err(|_| Problem::internal())?;
    tx.execute(
        "INSERT INTO workspaces(id, tenant_id) VALUES (?1, ?2)",
        params![workspace_id, tenant_id],
    )
    .map_err(|_| Problem::internal())?;
    emit_outbox(
        &tx,
        "user.created",
        serde_json::json!({ "userId": user_id, "tenantId": tenant_id }),
    )?;
    record_audit(
        &tx,
        actor,
        Some(&tenant_id),
        "user.create",
        "user",
        &user_id,
        None,
        "ok",
    )?;
    tx.commit().map_err(|_| Problem::internal())?;
    get_user(db, &user_id)
}

pub fn get_user(db: &Connection, user_id: &str) -> Result<UserView, Problem> {
    let row: Option<(
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
        Option<String>,
        String,
        i64,
        i64,
        Option<i64>,
        Option<i64>,
    )> = db
        .query_row(
            "SELECT id, handle, display_name, email, status, purge_state, tenant_id, created_at, updated_at, suspended_at, deleted_at
             FROM users WHERE id = ?1",
            [user_id],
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
                    r.get(9)?,
                    r.get(10)?,
                ))
            },
        )
        .optional()
        .map_err(|_| Problem::internal())?;
    let Some((
        id,
        handle,
        display_name,
        email,
        status,
        purge_state,
        tenant_id,
        created_at,
        updated_at,
        suspended_at,
        deleted_at,
    )) = row
    else {
        return Err(Problem::not_found("用户不存在"));
    };
    let platform_roles = load_platform_roles(db, &id)?;
    Ok(UserView {
        user_id: id,
        handle,
        display_name,
        email,
        status,
        purge_state,
        personal_tenant_id: tenant_id,
        platform_roles,
        created_at: ids::format_rfc3339(created_at),
        updated_at: ids::format_rfc3339(updated_at),
        suspended_at: ids::opt_rfc3339(suspended_at),
        deleted_at: ids::opt_rfc3339(deleted_at),
    })
}

pub fn list_users(db: &Connection, handle_filter: Option<&str>) -> Result<Vec<UserView>, Problem> {
    let ids_list: Vec<String> = if let Some(h) = handle_filter {
        let mut stmt = db
            .prepare("SELECT id FROM users WHERE handle = ?1 ORDER BY created_at DESC, id DESC")
            .map_err(|_| Problem::internal())?;
        let rows = stmt
            .query_map([h], |r| r.get::<_, String>(0))
            .map_err(|_| Problem::internal())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|_| Problem::internal())?
    } else {
        let mut stmt = db
            .prepare("SELECT id FROM users ORDER BY created_at DESC, id DESC LIMIT 200")
            .map_err(|_| Problem::internal())?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|_| Problem::internal())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|_| Problem::internal())?
    };
    let mut out = Vec::with_capacity(ids_list.len());
    for uid in ids_list {
        out.push(get_user(db, &uid)?);
    }
    Ok(out)
}

pub fn patch_user(
    db: &mut Connection,
    actor: &Principal,
    user_id: &str,
    input: &PatchUserInput,
) -> Result<UserView, Problem> {
    let current = get_user(db, user_id)?;
    if current.status == "deleted" {
        return Err(Problem::conflict("user_deleted", "用户已注销", "不能修改已注销用户"));
    }
    if let Some(ref h) = input.handle
        && !valid_handle(h.trim())
    {
        return Err(Problem::validation("handle 格式无效"));
    }
    if let Some(ref dn) = input.display_name
        && (dn.trim().is_empty() || dn.trim().chars().count() > 128)
    {
        return Err(Problem::validation("displayName 必须为 1-128 个字符"));
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| Problem::internal())?;
    let new_handle = input.handle.as_deref().map(str::trim).or(current.handle.as_deref());
    let new_display = input
        .display_name
        .as_deref()
        .map(str::trim)
        .or(current.display_name.as_deref());
    let new_email = input.expected_email.as_deref().or(current.email.as_deref());
    let changed = tx
        .execute(
            "UPDATE users SET handle = ?1, display_name = ?2, email = ?3, updated_at = unixepoch() WHERE id = ?4",
            params![new_handle, new_display, new_email, user_id],
        )
        .map_err(|_| Problem::conflict("handle_taken", "handle 已被占用", "更新 handle 冲突"))?;
    if changed != 1 {
        return Err(Problem::not_found("用户不存在"));
    }
    record_audit(
        &tx,
        actor,
        Some(&current.personal_tenant_id),
        "user.update",
        "user",
        user_id,
        None,
        "ok",
    )?;
    tx.commit().map_err(|_| Problem::internal())?;
    get_user(db, user_id)
}

pub fn suspend_user(db: &mut Connection, actor: &Principal, user_id: &str) -> Result<UserView, Problem> {
    let current = get_user(db, user_id)?;
    if current.status == "deleted" {
        return Err(Problem::conflict("user_deleted", "用户已注销", "不能停用已注销用户"));
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| Problem::internal())?;
    tx.execute(
        "UPDATE users SET status = 'suspended', suspended_at = COALESCE(suspended_at, unixepoch()), updated_at = unixepoch() WHERE id = ?1",
        [user_id],
    )
    .map_err(|_| Problem::internal())?;
    tx.execute(
        "UPDATE agent_credentials SET revoked_at = unixepoch() WHERE user_id = ?1 AND revoked_at IS NULL",
        [user_id],
    )
    .map_err(|_| Problem::internal())?;
    emit_outbox(&tx, "user.suspended", serde_json::json!({ "userId": user_id }))?;
    record_audit(
        &tx,
        actor,
        Some(&current.personal_tenant_id),
        "user.suspend",
        "user",
        user_id,
        None,
        "ok",
    )?;
    tx.commit().map_err(|_| Problem::internal())?;
    get_user(db, user_id)
}

pub fn restore_user(db: &mut Connection, actor: &Principal, user_id: &str) -> Result<UserView, Problem> {
    let current = get_user(db, user_id)?;
    if current.status == "deleted" {
        return Err(Problem::conflict("user_deleted", "用户已注销", "不能恢复已注销用户"));
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| Problem::internal())?;
    tx.execute(
        "UPDATE users SET status = 'active', suspended_at = NULL, updated_at = unixepoch() WHERE id = ?1",
        [user_id],
    )
    .map_err(|_| Problem::internal())?;
    emit_outbox(&tx, "user.restored", serde_json::json!({ "userId": user_id }))?;
    record_audit(
        &tx,
        actor,
        Some(&current.personal_tenant_id),
        "user.restore",
        "user",
        user_id,
        None,
        "ok",
    )?;
    tx.commit().map_err(|_| Problem::internal())?;
    get_user(db, user_id)
}

pub fn delete_user(
    db: &mut Connection,
    actor: &Principal,
    user_id: &str,
    confirm_handle: &str,
) -> Result<UserView, Problem> {
    let current = get_user(db, user_id)?;
    if current.status == "deleted" {
        return Ok(current);
    }
    if current.handle.as_deref() != Some(confirm_handle) {
        return Err(Problem::confirmation_mismatch());
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| Problem::internal())?;
    // Prevent deleting the last platform admin.
    let is_target_admin = current.platform_roles.iter().any(|r| r == "admin");
    if is_target_admin {
        let admin_count: i64 = tx
            .query_row(
                "SELECT count(*) FROM user_roles ur JOIN users u ON u.id = ur.user_id
                 WHERE ur.role = 'admin' AND u.status <> 'deleted'",
                [],
                |r| r.get(0),
            )
            .map_err(|_| Problem::internal())?;
        if admin_count <= 1 {
            return Err(Problem::conflict(
                "last_admin",
                "不能删除最后一个平台管理员",
                "系统必须保留至少一个未注销的平台 admin",
            ));
        }
    }
    let now = ids::now_secs();
    // Immediate state transition to deleted + pending purge, release identities and revoke credentials.
    tx.execute(
        "UPDATE users SET status = 'deleted', purge_state = 'pending', deleted_at = ?1, updated_at = ?1 WHERE id = ?2",
        params![now, user_id],
    )
    .map_err(|_| Problem::internal())?;
    tx.execute(
        "UPDATE tenants SET status = 'deleted' WHERE id = ?1 AND kind = 'personal'",
        [&current.personal_tenant_id],
    )
    .map_err(|_| Problem::internal())?;
    tx.execute("DELETE FROM user_identities WHERE user_id = ?1", [user_id])
        .map_err(|_| Problem::internal())?;
    tx.execute(
        "UPDATE agent_credentials SET revoked_at = ?1 WHERE user_id = ?2 AND revoked_at IS NULL",
        params![now, user_id],
    )
    .map_err(|_| Problem::internal())?;
    // Cancel queued/blocked v2 tasks immediately.
    tx.execute(
        "UPDATE tasks_v2 SET state = 'cancelled', cancel_requested_at = ?1, finished_at = ?1, updated_at = ?1, version = version + 1
         WHERE tenant_id = ?2 AND state IN ('queued','blocked')",
        params![now, current.personal_tenant_id],
    )
    .map_err(|_| Problem::internal())?;
    emit_outbox(
        &tx,
        "user.deleted",
        serde_json::json!({ "userId": user_id, "tenantId": current.personal_tenant_id }),
    )?;
    record_audit(
        &tx,
        actor,
        Some(&current.personal_tenant_id),
        "user.delete",
        "user",
        user_id,
        None,
        "accepted",
    )?;
    tx.commit().map_err(|_| Problem::internal())?;
    get_user(db, user_id)
}

pub fn set_roles(
    db: &mut Connection,
    actor: &Principal,
    user_id: &str,
    roles: &[String],
) -> Result<Vec<String>, Problem> {
    let current = get_user(db, user_id)?;
    for r in roles {
        if r != "admin" && r != "developer" {
            return Err(Problem::validation(format!("未知平台角色: {r}")));
        }
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| Problem::internal())?;
    let removing_admin =
        current.platform_roles.iter().any(|r| r == "admin") && !roles.iter().any(|r| r == "admin");
    if removing_admin {
        let admin_count: i64 = tx
            .query_row(
                "SELECT count(*) FROM user_roles ur JOIN users u ON u.id = ur.user_id
                 WHERE ur.role = 'admin' AND u.status <> 'deleted'",
                [],
                |r| r.get(0),
            )
            .map_err(|_| Problem::internal())?;
        if admin_count <= 1 {
            return Err(Problem::conflict(
                "last_admin",
                "不能移除最后一个平台管理员",
                "系统必须保留至少一个平台 admin",
            ));
        }
    }
    tx.execute("DELETE FROM user_roles WHERE user_id = ?1", [user_id])
        .map_err(|_| Problem::internal())?;
    for r in roles {
        tx.execute(
            "INSERT OR IGNORE INTO user_roles(user_id, role) VALUES (?1, ?2)",
            params![user_id, r],
        )
        .map_err(|_| Problem::internal())?;
    }
    record_audit(
        &tx,
        actor,
        Some(&current.personal_tenant_id),
        "user.roles.update",
        "user",
        user_id,
        None,
        "ok",
    )?;
    tx.commit().map_err(|_| Problem::internal())?;
    load_platform_roles(db, user_id)
}

pub fn list_audit_log(db: &Connection, limit: i64) -> Result<Vec<AuditLogEntry>, Problem> {
    let limit = limit.clamp(1, 200);
    let mut stmt = db
        .prepare(
            "SELECT id, occurred_at, actor_type, actor_id, on_behalf_of_user_id, tenant_id, action, target_type, target_id, request_id, outcome
             FROM audit_log ORDER BY occurred_at DESC, id DESC LIMIT ?1",
        )
        .map_err(|_| Problem::internal())?;
    let rows = stmt
        .query_map([limit], |r| {
            Ok(AuditLogEntry {
                id: r.get(0)?,
                occurred_at: ids::format_rfc3339(r.get(1)?),
                actor_type: r.get(2)?,
                actor_id: r.get(3)?,
                on_behalf_of_user_id: r.get(4)?,
                tenant_id: r.get(5)?,
                action: r.get(6)?,
                target_type: r.get(7)?,
                target_id: r.get(8)?,
                request_id: r.get(9)?,
                outcome: r.get(10)?,
            })
        })
        .map_err(|_| Problem::internal())?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|_| Problem::internal())
}

pub struct StoredIdempotentResponse {
    pub status: StatusCode,
    pub body: String,
}

/// Checks an `Idempotency-Key` scoped to `tenant_id`.
/// Returns `Ok(Some(resp))` if already stored with the same request hash,
/// `Err(idempotency_key_reused)` if stored with a different hash,
/// `Ok(None)` if not yet stored or expired.
pub fn check_idempotency(
    db: &Connection,
    tenant_id: &str,
    key: &str,
    request_hash: &str,
) -> Result<Option<StoredIdempotentResponse>, Problem> {
    if key.is_empty() || key.len() > 128 {
        return Err(Problem::validation("Idempotency-Key 长度必须在 1-128 之间"));
    }
    let now = ids::now_secs();
    let row: Option<(String, i64, String, i64)> = db
        .query_row(
            "SELECT request_hash, response_status, response_body, expires_at
             FROM idempotency_keys WHERE tenant_id = ?1 AND key = ?2",
            params![tenant_id, key],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(|_| Problem::internal())?;
    let Some((stored_hash, status, body, expires_at)) = row else {
        return Ok(None);
    };
    if expires_at <= now {
        return Ok(None);
    }
    if stored_hash != request_hash {
        return Err(Problem::idempotency_reused());
    }
    Ok(Some(StoredIdempotentResponse {
        status: StatusCode::from_u16(status as u16).unwrap_or(StatusCode::OK),
        body,
    }))
}

pub fn store_idempotency(
    db: &Connection,
    tenant_id: &str,
    key: &str,
    request_hash: &str,
    status: StatusCode,
    body: &str,
) -> Result<(), Problem> {
    let now = ids::now_secs();
    let expires_at = now + IDEMPOTENCY_TTL_SECONDS;
    db.execute(
        "INSERT OR REPLACE INTO idempotency_keys(tenant_id, key, request_hash, response_status, response_body, created_at, expires_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            tenant_id,
            key,
            request_hash,
            status.as_u16() as i64,
            body,
            now,
            expires_at,
        ],
    )
    .map_err(|_| Problem::internal())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jwt_sign_verify_and_delegation() {
        let secret = b"test-signing-secret";
        let claims = InternalClaims {
            iss: ISSUER.into(),
            sub: "usr_01".into(),
            aud: DEFAULT_AUDIENCE.into(),
            exp: ids::now_secs() + INTERNAL_TOKEN_TTL_SECONDS,
            jti: ids::ulid("jti_"),
            typ: "user".into(),
            act: Some(ActClaim {
                sub: "svc:coordinator".into(),
            }),
            scp: vec!["tasks:write".into()],
            roles: vec![],
            auth_time: Some(ids::now_secs()),
        };
        let token = sign_token(secret, &claims).unwrap();
        let verified = verify_token(secret, &token, DEFAULT_AUDIENCE).unwrap();
        assert_eq!(verified.sub, "usr_01");
        assert_eq!(verified.act.unwrap().sub, "svc:coordinator");
        assert_eq!(verified.scp, vec!["tasks:write"]);
        assert!(verify_token(b"wrong-secret", &token, DEFAULT_AUDIENCE).is_err());
        assert!(verify_token(secret, &token, "workspace").is_err());
    }
}
