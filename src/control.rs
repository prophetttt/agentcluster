use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    routing::get,
};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};

struct Control {
    db: Mutex<Connection>,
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
    let db = Connection::open(path)?;
    db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE IF NOT EXISTS projects (id INTEGER PRIMARY KEY, name TEXT NOT NULL, created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);")?;
    let state = Arc::new(Control {
        db: Mutex::new(db),
        token,
    });
    Ok(Router::new()
        .route(
            "/projects",
            get(|| async { axum::response::Html(include_str!("../projects.html")) }),
        )
        .route("/api/v1/projects", get(list).post(create))
        .with_state(state))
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
            token: "secret".into(),
        });
        let items = list(State(reopened), headers).await.unwrap().0;
        assert!(items.iter().any(|p| p.id == created.id && p.name == "Demo"));
        std::fs::remove_file(path).unwrap();
    }
}
