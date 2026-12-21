use crate::blueprint::{Package, Preview, Settings};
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
    db: Mutex<Connection>,
    db_path: PathBuf,
    token: String,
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
    if token.is_empty() {
        return Err("AGENTCLUSTER_ADMIN_TOKEN must not be empty".into());
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    GatewayStore::open(path)?;
    let db = Connection::open(path)?;
    db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000; PRAGMA journal_mode=WAL;
        CREATE TABLE IF NOT EXISTS projects (id INTEGER PRIMARY KEY, name TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);")?;
    let state = Arc::new(Control {
        db: Mutex::new(db),
        db_path: path.to_path_buf(),
        token,
    });
    let weak = Arc::downgrade(&state);
    tokio::spawn(async move {
        let mut timer = tokio::time::interval(std::time::Duration::from_secs(15));
        loop {
            timer.tick().await;
            let Some(state) = weak.upgrade() else { break };
            if let Ok(db) = state.db.lock() {
                if scheduler::reap(&db).is_err() {
                    eprintln!("instance cleanup failed")
                }
            }
        }
    });
    Ok(Router::new()
        .route(
            "/api/v1/agent-blueprints/preview",
            axum::routing::post(preview_blueprint),
        )
        .route("/api/v1/runs", axum::routing::post(start_run))
        .route(
            "/projects",
            get(|| async { axum::response::Html(include_str!("../projects.html")) }),
        )
        .route("/api/v1/projects", get(list).post(create))
        .route(
            "/sources",
            get(|| async { axum::response::Html(include_str!("../sources.html")) }),
        )
        .route(
            "/agent-import",
            get(|| async { axum::response::Html(include_str!("../agent-import.html")) }),
        )
        .route(
            "/manage.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css")],
                    include_str!("../manage.css"),
                )
            }),
        )
        .route(
            "/manage.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript")],
                    include_str!("../manage.js"),
                )
            }),
        )
        .route("/api/v1/llm-sources", get(list_sources).post(save_source))
        .route(
            "/api/v1/llm-sources/{id}",
            axum::routing::delete(delete_source),
        )
        .route("/api/v1/usage/summary", get(usage_summary))
        .route(
            "/api/v1/database-assets",
            get(list_assets).post(create_asset),
        )
        .route(
            "/api/v1/database-assets/{id}",
            axum::routing::delete(delete_asset),
        )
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
            "/api/v1/agent-credentials",
            axum::routing::post(issue_credential),
        )
        .route(
            "/api/v1/agent-credentials/{id}",
            axum::routing::delete(revoke_credential),
        )
        .with_state(state))
}

use agentcluster::{credentials, scheduler};
async fn start_run(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    Json(input): Json<scheduler::Start>,
) -> Result<impl axum::response::IntoResponse, StatusCode> {
    authorized(&headers, &state, true)?;
    let mut db = state
        .db
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let lease = scheduler::start(&mut db, input).map_err(|e| match e {
        credentials::Failure::Invalid => StatusCode::BAD_REQUEST,
        credentials::Failure::Conflict => StatusCode::CONFLICT,
        credentials::Failure::Storage => StatusCode::INTERNAL_SERVER_ERROR,
    })?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(lease)))
}
async fn issue_credential(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
    Json(input): Json<credentials::Issue>,
) -> Result<impl axum::response::IntoResponse, StatusCode> {
    authorized(&headers, &state, true)?;
    let mut db = state
        .db
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let issued = credentials::issue(&mut db, input).map_err(|e| match e {
        credentials::Failure::Invalid => StatusCode::BAD_REQUEST,
        credentials::Failure::Conflict => StatusCode::CONFLICT,
        credentials::Failure::Storage => StatusCode::INTERNAL_SERVER_ERROR,
    })?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(issued)))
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
    match credentials::revoke(&db, id) {
        Ok(0) => Err(StatusCode::NOT_FOUND),
        Ok(_) => Ok(StatusCode::NO_CONTENT),
        Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
    }
}

fn authorized(headers: &HeaderMap, state: &Control, writing: bool) -> Result<(), StatusCode> {
    let supplied = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    if supplied != Some(format!("Bearer {}", state.token).as_str()) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    if writing {
        if let Some(origin) = headers.get(header::ORIGIN) {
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
    }
    Ok(())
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
        .prepare("SELECT id, name FROM projects ORDER BY id DESC")
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let rows = query
        .query_map([], |row| {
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
    db.execute("INSERT INTO projects (name) VALUES (?1)", params![name])
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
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
        || input.protocol != "openai-chat"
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
struct DatabaseAsset {
    id: i64,
    name: String,
    kind: String,
    connection_ref: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewDatabaseAsset {
    name: String,
    kind: String,
    connection_ref: String,
}

async fn list_assets(
    State(state): State<Arc<Control>>,
    headers: HeaderMap,
) -> Result<Json<Vec<DatabaseAsset>>, StatusCode> {
    authorized(&headers, &state, false)?;
    let db = state
        .db
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut query = db
        .prepare("SELECT id, name, kind, connection_ref FROM database_assets ORDER BY name")
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let rows = query
        .query_map([], |row| {
            Ok(DatabaseAsset {
                id: row.get(0)?,
                name: row.get(1)?,
                kind: row.get(2)?,
                connection_ref: row.get(3)?,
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
    Json(input): Json<NewDatabaseAsset>,
) -> Result<(StatusCode, Json<DatabaseAsset>), StatusCode> {
    authorized(&headers, &state, true)?;
    if input.name.trim().is_empty()
        || input.name.chars().count() > 100
        || !["sqlite", "postgres", "mysql"].contains(&input.kind.as_str())
        || !source_store::valid_id(&input.connection_ref)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let db = state
        .db
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    db.execute(
        "INSERT INTO database_assets (name, kind, connection_ref) VALUES (?1, ?2, ?3)",
        params![input.name.trim(), input.kind, input.connection_ref],
    )
    .map_err(|_| StatusCode::CONFLICT)?;
    Ok((
        StatusCode::CREATED,
        Json(DatabaseAsset {
            id: db.last_insert_rowid(),
            name: input.name.trim().to_owned(),
            kind: input.kind,
            connection_ref: input.connection_ref,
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
    match db.execute("DELETE FROM database_assets WHERE id = ?1", params![id]) {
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
    database_asset_id: Option<i64>,
    created_at: String,
}

fn blueprint_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Blueprint> {
    let profile_id: Option<String> = row.get(5)?;
    let files: Option<String> = row.get(13)?;
    let settings: Option<String> = row.get(14)?;
    Ok(Blueprint {
        package: files
            .map(|v| serde_json::from_str(&v))
            .transpose()
            .map_err(|_| rusqlite::Error::InvalidQuery)?,
        settings: settings
            .map(|v| serde_json::from_str(&v))
            .transpose()
            .map_err(|_| rusqlite::Error::InvalidQuery)?,
        agent_id: row.get(12)?,
        instance_policy: serde_json::from_str(&row.get::<_, String>(11)?)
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
        database_asset_id: row.get(9)?,
        created_at: row.get(10)?,
    })
}

const BLUEPRINT_COLUMNS: &str = "id, name, nix_file_name, nix_source, stream_loop_engine, llm_source_id, network_mode, filesystem_mode, filesystem_ref, database_asset_id, created_at,instance_policy,agent_key,package_files,runtime_settings";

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
        .prepare(&format!(
            "SELECT id,name,nix_file_name,'',stream_loop_engine,llm_source_id,network_mode,filesystem_mode,filesystem_ref,database_asset_id,created_at,instance_policy,agent_key,NULL,NULL FROM agent_blueprints ORDER BY id DESC"
        ))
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
    let agent: String = tx
        .query_row(
            "SELECT agent_key FROM agent_blueprints WHERE id=?1 AND package_files IS NOT NULL",
            [id],
            |row| row.get(0),
        )
        .map_err(|_| (StatusCode::NOT_FOUND, "请先导入 v1 包".into()))?;
    let active: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM active_runs r JOIN agent_instances i ON i.id=r.instance_id WHERE i.agent_id=?1)",
        [&agent],|r|r.get(0)
    ).map_err(storage_error)?;
    if active {
        return Err((
            StatusCode::CONFLICT,
            "请等待当前 Run 结束后再更新配置".into(),
        ));
    }
    tx.execute("UPDATE agent_instances SET retired_at=unixepoch() WHERE agent_id=?1 AND retired_at IS NULL",[agent]).map_err(storage_error)?;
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
    tx.execute("DELETE FROM blueprint_assets WHERE blueprint_id=?1", [id])
        .map_err(storage_error)?;
    let mut first_asset = None;
    for binding in &settings.databases {
        use rusqlite::OptionalExtension;
        let asset: i64 = tx
            .query_row(
                "SELECT id FROM database_assets WHERE connection_ref=?1",
                [&binding.asset_ref],
                |r| r.get(0),
            )
            .optional()
            .map_err(storage_error)?
            .ok_or_else(|| bad_definition(format!("未登记数据库资产 {}", binding.asset_ref)))?;
        tx.execute(
            "INSERT OR IGNORE INTO blueprint_assets VALUES (?1,?2)",
            params![id, asset],
        )
        .map_err(storage_error)?;
        first_asset.get_or_insert(asset);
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
    tx.execute("UPDATE agent_blueprints SET llm_source_id=?2,network_mode=?3,filesystem_mode=?4,filesystem_ref=?5,database_asset_id=?6,instance_policy=?7,runtime_settings=?8 WHERE id=?1",
        params![id,profile,settings.network.mode,mode,mount.map(|m|&m.source_ref),first_asset,policy,runtime]).map_err(storage_error)?;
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
    let db = state
        .db
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    match db.execute("DELETE FROM agent_blueprints WHERE id = ?1", params![id]) {
        Ok(0) => Err(StatusCode::NOT_FOUND),
        Ok(_) => Ok(StatusCode::NO_CONTENT),
        Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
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
            db: Mutex::new(Connection::open(&path).unwrap()),
            db_path: path.clone(),
            token: "secret".into(),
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
            db: Mutex::new(Connection::open(&path).unwrap()),
            db_path: path.clone(),
            token: "secret".into(),
        });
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
            db: Mutex::new(db),
            db_path: path.clone(),
            token: "secret".into(),
        });
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer secret"),
        );
        let asset = create_asset(
            State(state.clone()),
            headers.clone(),
            Json(NewDatabaseAsset {
                name: "Project DB".into(),
                kind: "postgres".into(),
                connection_ref: "project-db".into(),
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
