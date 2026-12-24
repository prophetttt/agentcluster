mod api_v1;
mod deployments;
mod limits;
mod networks;
pub mod openapi;
mod turns;
use crate::blueprint::{Package, Preview, Settings};
use crate::instance_runtime;
use agentcluster::{
    gateway_store::{GatewayStore, UsageSummary},
    source_store::{self, SourceInput, SourceSummary},
};
use axum::{
    Json, Router,
    extract::{Path as RoutePath, Query, State},
    http::{HeaderMap, StatusCode, header},
    routing::get,
};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

struct Control {
    cleanup: Arc<tokio::sync::Notify>,
    runtime: Arc<dyn instance_runtime::RuntimeDriver>,
    db: Mutex<Connection>,
    db_path: PathBuf,
    token: String,
    no_auth_user_id: Option<String>,
}

#[derive(Serialize)]
struct Project {
    id: i64,
    name: String,
}

#[derive(Deserialize)]
struct NewProject {
    name: String,
}

pub fn router(path: &Path, token: String) -> Result<Router, Box<dyn std::error::Error>> {
    let no_auth = matches!(
        std::env::var("AGENTCLUSTER_NO_AUTH").ok().as_deref(),
        Some("true" | "1")
    );
    router_with_options(path, token, no_auth)
}

pub fn router_with_options(
    path: &Path,
    token: String,
    no_auth: bool,
) -> Result<Router, Box<dyn std::error::Error>> {
    if !no_auth && token.is_empty() {
        return Err("AGENTCLUSTER_ADMIN_TOKEN must not be empty".into());
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    agentcluster::migrations::open(path)?;
    let mut db = Connection::open(path)?;
    db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000; PRAGMA journal_mode=WAL;")?;
    let no_auth_user_id = if no_auth {
        let user_id = ensure_default_admin_user(&mut db)?;
        eprintln!(
            "WARNING: running in NO-AUTH debug mode; unauthenticated requests act as default admin user ({user_id})"
        );
        Some(user_id)
    } else {
        None
    };
    let state = Arc::new(Control {
        cleanup: Default::default(),
        runtime: Arc::new(instance_runtime::LocalNixos),
        db: Mutex::new(db),
        db_path: path.to_path_buf(),
        token,
        no_auth_user_id,
    });
    let stale = {
        let db = state
            .db
            .lock()
            .map_err(|_| "control database lock poisoned")?;
        db.execute("UPDATE instance_limits SET changing=2 WHERE changing=1", [])?;
        scheduler::recover_undelivered(&db)?;
        turns::recover(&state, &db)?;
        scheduler::recover_preparing(&db)?
    };
    let cleanup = state.cleanup.clone();
    let cleanup_driver = state.runtime.clone();
    let weak = Arc::downgrade(&state);
    tokio::spawn(async move {
        for name in stale {
            let driver = cleanup_driver.clone();
            let _ = tokio::task::spawn_blocking(move || driver.destroy(&name)).await;
        }
        let mut timer = tokio::time::interval(std::time::Duration::from_secs(15));
        loop {
            tokio::select! { _ = timer.tick()=>{}, _=cleanup.notified()=>{} }
            let Some(state) = weak.upgrade() else { break };
            let expired = if let Ok(db) = state.db.lock() {
                scheduler::credentials_to_remove(&db).unwrap_or_default()
            } else {
                Vec::new()
            };
            for (credential_id, name, run_id) in expired {
                let driver = state.runtime.clone();
                let removed =
                    tokio::task::spawn_blocking(move || driver.remove_run_token(&name, &run_id))
                        .await;
                if matches!(removed, Ok(Ok(())))
                    && let Ok(db) = state.db.lock()
                {
                    let _ = scheduler::credential_file_removed(&db, credential_id);
                }
            }
            let retired = if let Ok(db) = state.db.lock() {
                if scheduler::reap(&db).is_err() {
                    eprintln!("instance cleanup failed");
                }
                scheduler::retired_containers(&db).unwrap_or_default()
            } else {
                Vec::new()
            };
            for (id, name) in retired {
                let driver = state.runtime.clone();
                let result = tokio::task::spawn_blocking(move || driver.destroy(&name)).await;
                if matches!(result, Ok(Ok(()))) {
                    if let Ok(db) = state.db.lock() {
                        let _ = scheduler::stopped(&db, &id);
                    }
                } else {
                    eprintln!("container cleanup failed for {id}");
                }
            }
        }
    });
    let app = Router::new()
        .route(
            "/api/v1/agent-blueprints/preview",
            axum::routing::post(preview_blueprint),
        )
        .route(
            "/api/v1/users/{user}/resources",
            get(limits::get).put(limits::set_quota),
        )
        .route(
            "/api/v1/users/{user}/instances/{id}/resources",
            axum::routing::put(limits::resize),
        )
        .route(
            "/api/v1/users/{user}/network",
            get(networks::get)
                .put(networks::put)
                .delete(networks::clear),
        )
        .route(
            "/api/v1/users/{user}/agents/{user_agent_id}/settings",
            get(deployments::get).put(deployments::put),
        )
        .route(
            "/api/v1/users/{user}/agents",
            get(deployments::list).post(deployments::install),
        )
        .route(
            "/api/v1/users/{user}/agents/{user_agent_id}",
            axum::routing::delete(deployments::remove),
        )
        .route(
            "/api/v1/users/{user}/agents/{user_agent_id}/upgrade",
            axum::routing::post(deployments::upgrade),
        )
        .route("/api/v1/runs", axum::routing::post(start_run))
        .route(
            "/api/v1/runs/{id}/turn",
            get(turns::result).post(turns::submit),
        )
        .route("/api/v1/projects", get(list).post(create))
        .route("/api/v1/llm-sources", get(list_sources).post(save_source))
        .route(
            "/api/v1/llm-sources/{id}",
            axum::routing::delete(delete_source),
        )
        .route("/api/v1/usage/summary", get(usage_summary))
        .route("/api/v1/assets", get(list_assets).post(create_asset))
        .route("/api/v1/assets/{id}", axum::routing::delete(delete_asset))
        .route(
            "/api/v1/agent-blueprints",
            get(list_blueprints).post(create_blueprint),
        )
        .route(
            "/api/v1/agent-blueprints/{id}",
            get(get_blueprint)
                .delete(delete_blueprint)
                .put(update_settings),
        )
        .route(
            "/api/v1/agent-credentials/{id}",
            axum::routing::delete(revoke_credential),
        )
        .merge(api_v1::router())
        .with_state(state);
    if no_auth {
        Ok(app.layer(axum::middleware::from_fn(cors_debug_middleware)))
    } else {
        Ok(app)
    }
}

async fn cors_debug_middleware(
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::http::{HeaderValue, Method};
    let mut resp = if req.method() == Method::OPTIONS {
        axum::response::Response::builder()
            .status(StatusCode::NO_CONTENT)
            .body(axum::body::Body::empty())
            .unwrap()
    } else {
        next.run(req).await
    };
    let headers = resp.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(
            "authorization, content-type, idempotency-key, if-match, last-event-id",
        ),
    );
    resp
}

use agentcluster::{credentials, scheduler};
async fn start_run(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    Json(input): Json<scheduler::Start>,
) -> Result<impl axum::response::IntoResponse, StatusCode> {
    authorized(&headers, &state, true)?;
    let lease = tokio::spawn(async move {
        let preparation = {
            let mut db = state
                .db
                .lock()
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            let pool = std::env::var("AGENTCLUSTER_IP_POOL").ok();
            scheduler::prepare(&mut db, &input, pool.as_deref()).map_err(|e| match e {
                credentials::Failure::Invalid => StatusCode::BAD_REQUEST,
                credentials::Failure::Conflict => StatusCode::CONFLICT,
                credentials::Failure::Storage => StatusCode::INTERNAL_SERVER_ERROR,
            })?
        };
        let run_id = preparation.run_id.clone();
        let result = launch(state.clone(), preparation, input.ttl_seconds).await;
        if result.is_err() {
            let db = state
                .db
                .lock()
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            state.cleanup.notify_one();
            scheduler::abort_reservation(&db, &run_id)
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        }
        result
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(lease)))
}

async fn launch(
    state: Arc<Control>,
    preparation: scheduler::Preparation,
    ttl_seconds: i64,
) -> Result<scheduler::Lease, StatusCode> {
    if let Some(limits) = preparation.initial_limits {
        let decoded = serde_json::from_str::<Package>(&preparation.package).and_then(|package| {
            Settings::decode(preparation.schema_version, &preparation.settings)
                .map(|settings| (package, settings))
        });
        let (package, settings) = match decoded {
            Ok(value) => value,
            Err(error) => {
                if let Ok(db) = state.db.lock() {
                    let _ = scheduler::failed(&db, &preparation.instance_id, &error.to_string());
                }
                return Err(StatusCode::INTERNAL_SERVER_ERROR);
            }
        };
        let request = instance_runtime::Provision {
            id: preparation.instance_id,
            name: preparation.container_name,
            package,
            settings,
            limits,
            network: preparation.network,
            workspace_key: preparation.workspace_key,
        };
        provision_instance(state.clone(), request).await?;
    } else {
        let name = preparation.container_name;
        let checked_name = name.clone();
        let driver = state.runtime.clone();
        let active = tokio::task::spawn_blocking(move || driver.is_active(&checked_name))
            .await
            .unwrap_or(false);
        if !active {
            let mut db = state
                .db
                .lock()
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            scheduler::lost(&mut db, &preparation.instance_id)
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
    }
    let lease = {
        let mut db = state
            .db
            .lock()
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        scheduler::start(&mut db, &preparation.run_id, ttl_seconds).map_err(|e| match e {
            credentials::Failure::Invalid => StatusCode::BAD_REQUEST,
            credentials::Failure::Conflict => StatusCode::CONFLICT,
            credentials::Failure::Storage => StatusCode::INTERNAL_SERVER_ERROR,
        })?
    };
    deliver_credential(state, lease).await
}

async fn deliver_credential(
    state: Arc<Control>,
    mut lease: scheduler::Lease,
) -> Result<scheduler::Lease, StatusCode> {
    let credential_id = lease.credential.id;
    let name = lease.container_name.clone();
    let run_id = lease.run_id.clone();
    let token = std::mem::take(&mut lease.credential.token);
    let cidr = lease.assigned_cidr.clone();
    let driver = state.runtime.clone();
    let delivered = tokio::task::spawn_blocking(move || {
        driver.deliver_run_token(&name, &run_id, &token, &cidr)
    })
    .await;
    if !matches!(delivered, Ok(Ok(()))) {
        if let Ok(db) = state.db.lock() {
            let _ = scheduler::cancel(&db, credential_id);
        }
        eprintln!("gateway credential delivery failed for {credential_id}: {delivered:?}");
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let marked = state
        .db
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
        .and_then(|db| {
            scheduler::delivered(&db, credential_id).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
        });
    if marked.is_err() {
        if let Ok(db) = state.db.lock() {
            let _ = scheduler::cancel(&db, credential_id);
        }
        let name = lease.container_name.clone();
        let run_id = lease.run_id.clone();
        let driver = state.runtime.clone();
        let _ = tokio::task::spawn_blocking(move || driver.remove_run_token(&name, &run_id)).await;
        return Err(StatusCode::INTERNAL_SERVER_ERROR);
    }
    Ok(lease)
}

async fn provision_instance(
    state: Arc<Control>,
    request: instance_runtime::Provision,
) -> Result<(), StatusCode> {
    let id = request.id.clone();
    let driver = state.runtime.clone();
    let started = match tokio::task::spawn_blocking(move || driver.provision(request)).await {
        Ok(value) => value,
        Err(error) => {
            if let Ok(db) = state.db.lock() {
                let _ = scheduler::failed(&db, &id, &error.to_string());
            }
            return Err(StatusCode::INTERNAL_SERVER_ERROR);
        }
    };
    match started {
        Ok(runtime) => {
            let ready = {
                let db = state
                    .db
                    .lock()
                    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
                scheduler::ready(&db, &id, &runtime.name, &runtime.system_path)
            };
            if ready.is_err() {
                let driver = state.runtime.clone();
                let _ = tokio::task::spawn_blocking(move || driver.destroy(&runtime.name)).await;
                return Err(StatusCode::INTERNAL_SERVER_ERROR);
            }
            Ok(())
        }
        Err(error) => {
            let db = state
                .db
                .lock()
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            scheduler::failed(&db, &id, &error.to_string())
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            Err(StatusCode::SERVICE_UNAVAILABLE)
        }
    }
}
async fn revoke_credential(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    RoutePath(id): RoutePath<i64>,
) -> Result<StatusCode, StatusCode> {
    authorized(&headers, &state, true)?;
    let db = state
        .db
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    match scheduler::cancel(&db, id) {
        Ok(0) => Err(StatusCode::NOT_FOUND),
        Ok(_) => {
            state.cleanup.notify_one();
            Ok(StatusCode::NO_CONTENT)
        }
        Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

fn ensure_default_admin_user(db: &mut Connection) -> Result<String, Box<dyn std::error::Error>> {
    use agentcluster::account::{self, CreateUserInput, Principal};
    use rusqlite::OptionalExtension;

    let existing: Option<String> = db
        .query_row(
            "SELECT id FROM users WHERE handle = 'admin' AND status <> 'deleted'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let user_id = if let Some(id) = existing {
        id
    } else {
        let created = account::create_user(
            db,
            &Principal::Bootstrap,
            &CreateUserInput {
                handle: "admin".to_owned(),
                display_name: "Default Admin".to_owned(),
                email: None,
            },
        )
        .map_err(|p| format!("failed to create default admin user: {}", p.detail))?;
        created.user_id
    };
    let _ = account::set_roles(db, &Principal::Bootstrap, &user_id, &["admin".to_owned()])
        .map_err(|p| format!("failed to assign admin role to default user: {}", p.detail))?;
    Ok(user_id)
}

fn authorized(headers: &HeaderMap, state: &Control, writing: bool) -> Result<(), StatusCode> {
    if state.no_auth_user_id.is_some() {
        return Ok(());
    }
    let supplied = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    let valid = supplied.is_some_and(|token| {
        let a = ring::digest::digest(&ring::digest::SHA256, token.as_bytes());
        let b = ring::digest::digest(&ring::digest::SHA256, state.token.as_bytes());
        let diff = a
            .as_ref()
            .iter()
            .zip(b.as_ref().iter())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y));
        diff == 0
    });
    if !valid {
        return Err(StatusCode::UNAUTHORIZED);
    }
    if writing && let Some(origin) = headers.get(header::ORIGIN) {
        let origin = origin.to_str().map_err(|_| StatusCode::FORBIDDEN)?;
        let host = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .ok_or(StatusCode::FORBIDDEN)?;
        let url = reqwest::Url::parse(origin).map_err(|_| StatusCode::FORBIDDEN)?;
        let origin_host = match url.port() {
            Some(port) => format!("{}:{port}", url.host_str().unwrap_or("")),
            None => url.host_str().unwrap_or("").to_string(),
        };
        if !matches!(url.scheme(), "http" | "https")
            || origin_host != host
            || url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    Ok(())
}

// Only accepted after administrator authentication. No end-user identity is inferred from an untrusted request.
fn project_user(headers: &HeaderMap) -> Result<&str, StatusCode> {
    let user = match headers.get("x-agentcluster-user") {
        Some(value) => value.to_str().map_err(|_| StatusCode::BAD_REQUEST)?,
        None => "admin",
    };
    source_store::valid_id(user)
        .then_some(user)
        .ok_or(StatusCode::BAD_REQUEST)
}
async fn list(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
) -> Result<Json<Vec<Project>>, StatusCode> {
    authorized(&headers, &state, false)?;
    let db = state
        .db
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut query = db
        .prepare("SELECT p.id,p.name FROM projects p JOIN workspaces w ON p.workspace_id=w.id JOIN tenants t ON t.id=w.tenant_id WHERE t.owner_user_id=? ORDER BY p.id DESC")
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let rows = query
        .query_map([project_user(&headers)?], |row| {
            Ok(Project {
                id: row.get(0)?,
                name: row.get(1)?,
            })
        })
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let projects = rows
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(projects))
}

async fn create(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    Json(input): Json<NewProject>,
) -> Result<(StatusCode, Json<Project>), StatusCode> {
    authorized(&headers, &state, true)?;
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 100 || name.chars().any(char::is_control) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let db = state
        .db
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let tx = db
        .unchecked_transaction()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let space = agentcluster::workspace::personal(&tx, project_user(&headers)?)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    tx.execute(
        "INSERT INTO projects(name,workspace_id) VALUES (?,?)",
        params![name, space.workspace_id],
    )
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    tx.commit().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok((
        StatusCode::CREATED,
        Json(Project {
            id: db.last_insert_rowid(),
            name: name.to_owned(),
        }),
    ))
}

async fn list_sources(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
) -> Result<Json<Vec<SourceSummary>>, StatusCode> {
    authorized(&headers, &state, false)?;
    source_store::list(&state.db_path)
        .map(Json)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

async fn save_source(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    Json(input): Json<SourceInput>,
) -> Result<Json<SourceSummary>, StatusCode> {
    authorized(&headers, &state, true)?;
    if !source_store::valid_id(&input.id)
        || input.name.trim().is_empty()
        || input.name.chars().count() > 100
        || input
            .provider_key
            .as_ref()
            .is_some_and(|key| key.len() > 8192)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    source_store::save(&state.db_path, input)
        .map(Json)
        .map_err(|_| StatusCode::BAD_REQUEST)
}

async fn delete_source(
    State(state): State<Arc<Control>>,
    RoutePath(id): RoutePath<String>,
    headers: HeaderMap,
) -> Result<StatusCode, StatusCode> {
    authorized(&headers, &state, true)?;
    if !source_store::valid_id(&id) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let db = state
        .db
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let bindings: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM agent_blueprints WHERE llm_source_id = ?1",
            params![format!("source:{id}")],
            |row| row.get(0),
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    drop(db);
    if bindings > 0 {
        return Err(StatusCode::CONFLICT);
    }
    match source_store::delete(&state.db_path, &id) {
        Ok(true) => Ok(StatusCode::NO_CONTENT),
        Ok(false) => Err(StatusCode::NOT_FOUND),
        Err(_) => Err(StatusCode::CONFLICT),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UsageFilter {
    user_id: Option<String>,
    agent_id: Option<String>,
    task_id: Option<String>,
}

async fn usage_summary(
    State(state): State<Arc<Control>>,
    Query(filter): Query<UsageFilter>,
    headers: HeaderMap,
) -> Result<Json<UsageSummary>, StatusCode> {
    authorized(&headers, &state, false)?;
    if filter
        .agent_id
        .as_deref()
        .is_some_and(|id| !valid_context_id(id))
        || filter
            .task_id
            .as_deref()
            .is_some_and(|id| !valid_context_id(id))
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    GatewayStore::open(&state.db_path)
        .and_then(|mut store| {
            Ok(store.usage_summary(
                filter.agent_id.as_deref(),
                filter.task_id.as_deref(),
                filter.user_id.as_deref(),
            )?)
        })
        .map(Json)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

fn valid_context_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Asset {
    id: i64,
    name: String,
    kind: String,
    resource_ref: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewAsset {
    name: String,
    kind: String,
    resource_ref: String,
}

async fn list_assets(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
) -> Result<Json<Vec<Asset>>, StatusCode> {
    authorized(&headers, &state, false)?;
    let db = state
        .db
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut query = db
        .prepare("SELECT id, name, kind, resource_ref FROM assets ORDER BY name")
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let rows = query
        .query_map([], |row| {
            Ok(Asset {
                id: row.get(0)?,
                name: row.get(1)?,
                kind: row.get(2)?,
                resource_ref: row.get(3)?,
            })
        })
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
    ))
}

async fn create_asset(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    Json(input): Json<NewAsset>,
) -> Result<(StatusCode, Json<Asset>), StatusCode> {
    authorized(&headers, &state, true)?;
    if input.name.trim().is_empty()
        || input.name.chars().count() > 100
        || !source_store::valid_id(&input.kind)
        || !source_store::valid_id(&input.resource_ref)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let db = state
        .db
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    db.execute(
        "INSERT INTO assets (name, kind, resource_ref) VALUES (?1, ?2, ?3)",
        params![input.name.trim(), input.kind, input.resource_ref],
    )
    .map_err(|_| StatusCode::CONFLICT)?;
    Ok((
        StatusCode::CREATED,
        Json(Asset {
            id: db.last_insert_rowid(),
            name: input.name.trim().to_owned(),
            kind: input.kind,
            resource_ref: input.resource_ref,
        }),
    ))
}

async fn delete_asset(
    State(state): State<Arc<Control>>,
    RoutePath(id): RoutePath<i64>,
    headers: HeaderMap,
) -> Result<StatusCode, StatusCode> {
    authorized(&headers, &state, true)?;
    let db = state
        .db
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    match db.execute("DELETE FROM assets WHERE id = ?1", params![id]) {
        Ok(0) => Err(StatusCode::NOT_FOUND),
        Ok(_) => Ok(StatusCode::NO_CONTENT),
        Err(_) => Err(StatusCode::CONFLICT),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewBlueprint {
    package: Package,
    settings: Option<Settings>,
}
type ImportError = (StatusCode, String);
fn bad_definition(message: String) -> ImportError {
    (StatusCode::UNPROCESSABLE_ENTITY, message)
}
fn storage_error(_: impl std::fmt::Display) -> ImportError {
    (StatusCode::INTERNAL_SERVER_ERROR, "保存配置失败".into())
}
fn import_auth(headers: &HeaderMap, state: &Control) -> Result<(), ImportError> {
    authorized(headers, state, true).map_err(|status| (status, "请检查管理员令牌".into()))
}
async fn preview_blueprint(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    Json(package): Json<Package>,
) -> Result<Json<Preview>, ImportError> {
    import_auth(&headers, &state)?;
    package.preview().map(Json).map_err(bad_definition)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Blueprint {
    revision_id: Option<i64>,
    package: Option<Package>,
    settings: Option<Settings>,
    instance_policy: scheduler::Policy,
    agent_id: String,
    id: i64,
    name: String,
    nix_file_name: String,
    nix_source: String,
    stream_loop_engine: String,
    llm_source_id: Option<String>,
    network_mode: String,
    filesystem_mode: String,
    filesystem_ref: Option<String>,
    created_at: String,
}

fn blueprint_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Blueprint> {
    let profile_id: Option<String> = row.get(5)?;
    let files: Option<String> = row.get(12)?;
    let settings: Option<String> = row.get(13)?;
    Ok(Blueprint {
        revision_id: row.get(14)?,
        package: files
            .map(|v| serde_json::from_str(&v))
            .transpose()
            .map_err(|_| rusqlite::Error::InvalidQuery)?,
        settings: settings
            .map(|v| serde_json::from_str(&v))
            .transpose()
            .map_err(|_| rusqlite::Error::InvalidQuery)?,
        agent_id: row.get(11)?,
        instance_policy: serde_json::from_str(&row.get::<_, String>(10)?)
            .map_err(|_| rusqlite::Error::InvalidQuery)?,
        id: row.get(0)?,
        name: row.get(1)?,
        nix_file_name: row.get(2)?,
        nix_source: row.get(3)?,
        stream_loop_engine: row.get(4)?,
        llm_source_id: profile_id.map(|id| id.trim_start_matches("source:").to_owned()),
        network_mode: row.get(6)?,
        filesystem_mode: row.get(7)?,
        filesystem_ref: row.get(8)?,
        created_at: row.get(9)?,
    })
}

const BLUEPRINT_COLUMNS: &str = "id, name, nix_file_name, nix_source, stream_loop_engine, llm_source_id, network_mode, filesystem_mode, filesystem_ref, created_at,instance_policy,agent_key,package_files,runtime_settings,(SELECT max(id) FROM blueprint_revisions WHERE blueprint_key=agent_blueprints.agent_key)";

async fn list_blueprints(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
) -> Result<Json<Vec<Blueprint>>, StatusCode> {
    authorized(&headers, &state, false)?;
    let db = state
        .db
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut query = db
        .prepare(
            "SELECT id,name,nix_file_name,'',stream_loop_engine,llm_source_id,network_mode,filesystem_mode,filesystem_ref,created_at,instance_policy,agent_key,NULL,NULL,(SELECT max(id) FROM blueprint_revisions WHERE blueprint_key=agent_blueprints.agent_key) FROM agent_blueprints ORDER BY id DESC"
        )
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let rows = query
        .query_map([], blueprint_row)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
    ))
}

async fn get_blueprint(
    State(state): State<Arc<Control>>,
    RoutePath(id): RoutePath<i64>,
    headers: HeaderMap,
) -> Result<Json<Blueprint>, StatusCode> {
    authorized(&headers, &state, false)?;
    let db = state
        .db
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    db.query_row(
        &format!("SELECT {BLUEPRINT_COLUMNS} FROM agent_blueprints WHERE id = ?1"),
        params![id],
        blueprint_row,
    )
    .map(Json)
    .map_err(|err| {
        if matches!(err, rusqlite::Error::QueryReturnedNoRows) {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    })
}

async fn create_blueprint(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    Json(input): Json<NewBlueprint>,
) -> Result<(StatusCode, Json<Blueprint>), ImportError> {
    import_auth(&headers, &state)?;
    let preview = input.package.preview().map_err(bad_definition)?;
    let settings = input.settings.unwrap_or(preview.settings);
    let mut db = state.db.lock().map_err(storage_error)?;
    let tx = db.transaction().map_err(storage_error)?;
    let package =
        serde_json::to_string(&input.package).map_err(|e| bad_definition(e.to_string()))?;
    tx.execute("INSERT INTO agent_blueprints(name,nix_file_name,nix_source,stream_loop_engine,network_mode,filesystem_mode,package_files)
        VALUES (?1,'agent.nix',?2,?3,'bridge','isolated',?4)",
        params![preview.build.metadata.name,input.package.files["agent.nix"],preview.build.engine.executable,package]).map_err(storage_error)?;
    let id = tx.last_insert_rowid();
    let saved = save_settings(&tx, id, &settings)?;
    tx.commit().map_err(storage_error)?;
    Ok((StatusCode::CREATED, Json(saved)))
}

async fn update_settings(
    State(state): State<Arc<Control>>,
    RoutePath(id): RoutePath<i64>,
    headers: HeaderMap,
    Json(settings): Json<Settings>,
) -> Result<Json<Blueprint>, ImportError> {
    import_auth(&headers, &state)?;
    let mut db = state.db.lock().map_err(storage_error)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(storage_error)?;
    let exists:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM agent_blueprints WHERE id=? AND package_files IS NOT NULL)",[id],|row|row.get(0)).map_err(storage_error)?;
    if !exists {
        return Err((StatusCode::NOT_FOUND, "请先导入 v1 包".into()));
    }
    let saved = save_settings(&tx, id, &settings)?;
    tx.commit().map_err(storage_error)?;
    Ok(Json(saved))
}

fn save_settings(
    tx: &rusqlite::Transaction<'_>,
    id: i64,
    settings: &Settings,
) -> Result<Blueprint, ImportError> {
    settings.validate().map_err(bad_definition)?;
    let raw: String = tx
        .query_row(
            "SELECT package_files FROM agent_blueprints WHERE id=?",
            [id],
            |row| row.get(0),
        )
        .map_err(storage_error)?;
    let package: Package = serde_json::from_str(&raw).map_err(storage_error)?;
    if settings.network.ports
        != package
            .preview()
            .map_err(bad_definition)?
            .settings
            .network
            .ports
    {
        return Err(bad_definition("监听端口只能在 agent.nix 中声明".into()));
    }
    let profile = settings
        .llm
        .source_ref
        .as_ref()
        .map(|name| format!("source:{name}"));
    if let Some(key) = &profile {
        let active: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM provider_profiles WHERE id=?1 AND status='active')",
                [key],
                |row| row.get(0),
            )
            .map_err(storage_error)?;
        if !active {
            return Err(bad_definition("请选择已启用的 LLM Source".into()));
        }
    }
    tx.execute(
        "DELETE FROM blueprint_asset_requirements WHERE blueprint_id=?1",
        [id],
    )
    .map_err(storage_error)?;
    let require = |reference: &str, role: &str, access: &str| -> Result<(), ImportError> {
        use rusqlite::OptionalExtension;
        let asset: (i64, String) = tx
            .query_row(
                "SELECT id,kind FROM assets WHERE resource_ref=?1",
                [reference],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(storage_error)?
            .ok_or_else(|| bad_definition(format!("未登记资产 {reference}")))?;
        let kind_valid = match role {
            "database" => matches!(asset.1.as_str(), "sqlite" | "postgres" | "mysql"),
            "directory" => asset.1 == "directory",
            "secret" => asset.1 == "secret",
            _ => false,
        };
        if !kind_valid {
            return Err(bad_definition(format!(
                "资产类型与 {role} 不匹配：{reference}"
            )));
        }
        tx.execute(
            "INSERT OR IGNORE INTO blueprint_asset_requirements(blueprint_id,asset_id,role,access) VALUES (?1,?2,?3,?4)",
            params![id, asset.0,role,access],
        )
        .map_err(storage_error)?;
        Ok(())
    };
    for binding in &settings.databases {
        require(&binding.asset_ref, "database", &binding.access)?;
    }
    for mount in &settings.filesystem.mounts {
        require(
            &mount.source_ref,
            "directory",
            if mount.mode == "rw" {
                "read-write"
            } else {
                "read-only"
            },
        )?;
    }
    for secret in settings.secrets.values() {
        require(&secret.secret_ref, "secret", "read-only")?;
    }
    let mount = settings.filesystem.mounts.first();
    let mode = match mount.map(|m| m.mode.as_str()) {
        Some("rw") => "read-write",
        Some(_) => "read-only",
        None => "isolated",
    };
    let policy = serde_json::to_string(&settings.instance_policy)
        .map_err(|e| bad_definition(e.to_string()))?;
    let runtime = serde_json::to_string(settings).map_err(|e| bad_definition(e.to_string()))?;
    tx.execute("UPDATE agent_blueprints SET llm_source_id=?2,network_mode=?3,filesystem_mode=?4,filesystem_ref=?5,instance_policy=?6,runtime_settings=?7 WHERE id=?1",
        params![id,profile,settings.network.mode,mode,mount.map(|m|&m.source_ref),policy,runtime]).map_err(storage_error)?;
    agentcluster::revisions::publish(tx, id).map_err(storage_error)?;
    tx.query_row(
        &format!("SELECT {BLUEPRINT_COLUMNS} FROM agent_blueprints WHERE id=?1"),
        [id],
        blueprint_row,
    )
    .map_err(storage_error)
}

async fn delete_blueprint(
    State(state): State<Arc<Control>>,
    RoutePath(id): RoutePath<i64>,
    headers: HeaderMap,
) -> Result<StatusCode, StatusCode> {
    authorized(&headers, &state, true)?;
    let mut db = state
        .db
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let tx = db
        .transaction()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let active:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM user_agents a JOIN agent_blueprints b ON b.agent_key=a.blueprint_key WHERE b.id=?1 AND a.status='active' UNION ALL SELECT 1 FROM agent_instances WHERE blueprint_id=?1 AND (state='preparing' OR id IN (SELECT instance_id FROM instance_limits WHERE changing=1)) UNION ALL SELECT 1 FROM active_runs r JOIN agent_instances i ON i.id=r.instance_id WHERE i.blueprint_id=?1)",[id],|r|r.get(0)).map_err(|_|StatusCode::INTERNAL_SERVER_ERROR)?;
    if active {
        return Err(StatusCode::CONFLICT);
    }
    tx.execute("UPDATE agent_instances SET retired_at=unixepoch() WHERE blueprint_id=?1 AND state='running' AND retired_at IS NULL",[id]).map_err(|_|StatusCode::INTERNAL_SERVER_ERROR)?;
    let changed = tx
        .execute("DELETE FROM agent_blueprints WHERE id=?1", [id])
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    tx.commit().map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if changed == 0 {
        Err(StatusCode::NOT_FOUND)
    } else {
        Ok(StatusCode::NO_CONTENT)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderValue, header};

    #[tokio::test]
    async fn project_create_requires_auth_and_survives_reopen() {
        let path = std::env::temp_dir().join(format!(
            "agentcluster-control-{}.sqlite3",
            std::process::id()
        ));
        let _app = router(&path, "secret".into()).unwrap();
        let state = Arc::new(Control {
            cleanup: Default::default(),
            runtime: Arc::new(instance_runtime::LocalNixos),
            db: Mutex::new(Connection::open(&path).unwrap()),
            db_path: path.clone(),
            token: "secret".into(),
            no_auth_user_id: None,
        });
        assert_eq!(
            create(
                State(state.clone()),
                HeaderMap::new(),
                Json(NewProject {
                    name: "Demo".into()
                })
            )
            .await
            .err(),
            Some(StatusCode::UNAUTHORIZED)
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer secret"),
        );
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://evil.example"),
        );
        headers.insert(header::HOST, HeaderValue::from_static("localhost:8080"));
        assert_eq!(
            create(
                State(state.clone()),
                headers.clone(),
                Json(NewProject {
                    name: "Demo".into()
                })
            )
            .await
            .err(),
            Some(StatusCode::FORBIDDEN)
        );
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://localhost:8080"),
        );
        let created = create(
            State(state),
            headers.clone(),
            Json(NewProject {
                name: "Demo".into(),
            }),
        )
        .await
        .unwrap()
        .1
        .0;
        let reopened = Arc::new(Control {
            cleanup: Default::default(),
            runtime: Arc::new(instance_runtime::LocalNixos),
            db: Mutex::new(Connection::open(&path).unwrap()),
            db_path: path.clone(),
            token: "secret".into(),
            no_auth_user_id: None,
        });
        let mut other = headers.clone();
        other.insert("x-agentcluster-user", HeaderValue::from_static("bob"));
        assert!(
            list(State(reopened.clone()), other)
                .await
                .unwrap()
                .0
                .is_empty()
        );
        let items = list(State(reopened), headers).await.unwrap().0;
        assert!(items.iter().any(|p| p.id == created.id && p.name == "Demo"));
        std::fs::remove_file(path).unwrap();
    }

    #[tokio::test]
    async fn blueprint_import_keeps_source_and_asset_bindings() {
        let dir =
            std::env::temp_dir().join(format!("agentcluster-blueprint-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("db.sqlite3");
        let _app = router(&path, "secret".into()).unwrap();
        source_store::save(
            &path,
            SourceInput {
                id: "primary".into(),
                name: "Primary".into(),
                protocol: "openai-chat".into(),
                upstream_base: "https://provider.example/v1".into(),
                provider_key: Some("private".into()),
            },
        )
        .unwrap();
        let db = Connection::open(&path).unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        let state = Arc::new(Control {
            cleanup: Default::default(),
            runtime: Arc::new(instance_runtime::LocalNixos),
            db: Mutex::new(db),
            db_path: path.clone(),
            token: "secret".into(),
            no_auth_user_id: None,
        });
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer secret"),
        );
        let asset = create_asset(
            State(state.clone()),
            headers.clone(),
            Json(NewAsset {
                name: "Project DB".into(),
                kind: "postgres".into(),
                resource_ref: "project-db".into(),
            }),
        )
        .await
        .unwrap()
        .1
        .0;
        let created = create_blueprint(
            State(state.clone()),
            headers.clone(),
            Json(NewBlueprint {
                package: Package {
                    files: [(
                        "agent.nix".into(),
                        r#"{ pkgs, ... }: {
                    schemaVersion = 1;
                    metadata = { name = "Research"; version = "1"; };
                    engine = { type = "codex"; package = pkgs.codex; executable = "codex"; };
                    llm = { sourceRef = "primary"; };
                    databases = [ { assetRef = "project-db"; env = "PROJECT_DB"; } ];
                }"#
                        .into(),
                    )]
                    .into(),
                },
                settings: None,
            }),
        )
        .await
        .unwrap()
        .1
        .0;
        assert_eq!(created.llm_source_id.as_deref(), Some("primary"));
        let first = created.revision_id.unwrap();
        let updated = update_settings(
            State(state.clone()),
            RoutePath(created.id),
            headers.clone(),
            Json(created.settings.unwrap()),
        )
        .await
        .unwrap()
        .0;
        assert!(updated.revision_id.unwrap() > first);
        assert_eq!(
            list_blueprints(State(state.clone()), headers.clone())
                .await
                .unwrap()
                .0[0]
                .revision_id,
            updated.revision_id
        );
        #[cfg(not(target_os = "linux"))]
        {
            agentcluster::network::set(
                &mut state.db.lock().unwrap(),
                "alice",
                Some("10.247.0.16/32"),
            )
            .unwrap();
            let installation = agentcluster::installations::install(
                &mut state.db.lock().unwrap(),
                "alice",
                agentcluster::installations::Install {
                    blueprint_id: created.id,
                    display_name: "test".into(),
                    revision_id: None,
                },
            )
            .unwrap();
            let result = start_run(
                State(state.clone()),
                headers.clone(),
                Json(scheduler::Start {
                    user_agent_id: installation.user_agent_id.clone(),
                    project_id: None,
                    user_id: "alice".into(),
                    task_id: "task-1".into(),
                    ttl_seconds: 60,
                }),
            )
            .await;
            assert_eq!(result.err(), Some(StatusCode::SERVICE_UNAVAILABLE));
            let db = state.db.lock().unwrap();
            let count: i64 = db
                .query_row(
                    "SELECT count(*) FROM agent_credentials WHERE user_id='alice'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(count, 0);
            drop(db);
            agentcluster::installations::remove(
                &mut state.db.lock().unwrap(),
                "alice",
                &installation.user_agent_id,
            )
            .unwrap();
        }
        assert_eq!(
            get_blueprint(State(state.clone()), RoutePath(created.id), headers.clone())
                .await
                .unwrap()
                .0
                .nix_source,
            created.nix_source
        );
        assert_eq!(
            delete_asset(State(state.clone()), RoutePath(asset.id), headers.clone())
                .await
                .err(),
            Some(StatusCode::CONFLICT)
        );
        assert_eq!(
            delete_source(
                State(state.clone()),
                RoutePath("primary".into()),
                headers.clone()
            )
            .await
            .err(),
            Some(StatusCode::CONFLICT)
        );
        delete_blueprint(State(state.clone()), RoutePath(created.id), headers.clone())
            .await
            .unwrap();
        delete_asset(State(state.clone()), RoutePath(asset.id), headers.clone())
            .await
            .unwrap();
        delete_source(State(state.clone()), RoutePath("primary".into()), headers)
            .await
            .unwrap();
        drop(state);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
