//! Administrator-only admission policy and online instance adjustments.
use super::{Arc, Control, HeaderMap, Json, RoutePath, State, StatusCode, authorized};
use agentcluster::{
    credentials::Failure,
    resources::{self, Limits, Quota},
    source_store::valid_id,
};
use rusqlite::OptionalExtension;
use serde_json::{Value, json};

fn status(error: Failure) -> StatusCode {
    match error {
        Failure::Conflict => StatusCode::CONFLICT,
        Failure::Invalid => StatusCode::BAD_REQUEST,
        Failure::Storage => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

fn internal<T>(_: T) -> StatusCode {
    StatusCode::INTERNAL_SERVER_ERROR
}

pub(super) async fn get(
    State(state): State<Arc<Control>>,
    RoutePath(user): RoutePath<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, StatusCode> {
    authorized(&headers, &state, false)?;
    if !valid_id(&user) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let db = state.db.lock().map_err(internal)?;
    let tenant: Option<String> = db
        .query_row(
            "SELECT id FROM tenants WHERE owner_user_id=?",
            [&user],
            |r| r.get(0),
        )
        .optional()
        .map_err(internal)?;
    let Some(tenant) = tenant else {
        return Ok(Json(json!({"quota":Quota::default(),"instances":[]})));
    };
    let quota = resources::quota(&db, &tenant).map_err(internal)?;
    let mut stmt=db.prepare("SELECT instance_id,container_name,state,cpu_percent,memory_bytes,tasks_max,changing,retired_at IS NOT NULL
        FROM tenant_allocations WHERE tenant_id=? ORDER BY instance_id").map_err(internal)?;
    let instances=stmt.query_map([tenant],|r|Ok(json!({
        "instanceId":r.get::<_,String>(0)?, "containerName":r.get::<_,Option<String>>(1)?,
        "state":r.get::<_,String>(2)?, "cpuPercent":r.get::<_,Option<i64>>(3)?,
        "memoryBytes":r.get::<_,Option<i64>>(4)?, "tasksMax":r.get::<_,Option<i64>>(5)?,
        "allocation":match r.get::<_,Option<i64>>(6)? { Some(0)=>"reserved", Some(1)=>"changing",Some(_)=>"retry",None=>"unknown" },
        "retiring":r.get::<_,bool>(7)?
    }))).map_err(internal)?.collect::<rusqlite::Result<Vec<_>>>().map_err(internal)?;
    Ok(Json(json!({"quota":quota,"instances":instances})))
}

pub(super) async fn set_quota(
    State(state): State<Arc<Control>>,
    RoutePath(user): RoutePath<String>,
    headers: HeaderMap,
    Json(q): Json<Quota>,
) -> Result<StatusCode, StatusCode> {
    authorized(&headers, &state, true)?;
    let mut db = state.db.lock().map_err(internal)?;
    resources::set_quota(&mut db, &user, q).map_err(status)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn resize(
    State(state): State<Arc<Control>>,
    RoutePath((user, id)): RoutePath<(String, String)>,
    headers: HeaderMap,
    Json(next): Json<Limits>,
) -> Result<StatusCode, StatusCode> {
    authorized(&headers, &state, true)?;
    // Finish the accounting even when the HTTP client disconnects.
    tokio::task::spawn_blocking(move || {
        let (name, old, retry) = {
            let mut db = state.db.lock().map_err(internal)?;
            resources::begin_resize(&mut db, &user, &id, next).map_err(status)?
        };
        if next.memory_bytes < old.memory_bytes {
            let current = state.runtime.memory_current(&name);
            if !matches!(current,Ok(bytes) if bytes <= next.memory_bytes) {
                let db = state.db.lock().map_err(internal)?;
                resources::finish_resize(&db, &id, (!retry).then_some(old)).map_err(internal)?;
                return Err(if current.is_err() {
                    StatusCode::SERVICE_UNAVAILABLE
                } else {
                    StatusCode::CONFLICT
                });
            }
        }
        let applied = state.runtime.set_limits(&name, next);
        let db = state.db.lock().map_err(internal)?;
        resources::finish_resize(&db, &id, applied.is_ok().then_some(next)).map_err(internal)?;
        applied.map_err(|err| {
            eprintln!("resource adjustment failed for {id}: {err}");
            StatusCode::SERVICE_UNAVAILABLE
        })?;
        Ok(StatusCode::NO_CONTENT)
    })
    .await
    .map_err(internal)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[tokio::test]
    async fn quota_requires_admin_and_can_be_read_back() {
        let path = std::env::temp_dir().join(format!("ac-quota-api-{}.sqlite", std::process::id()));
        agentcluster::migrations::open(&path).unwrap();
        let state = Arc::new(Control {
            cleanup: Default::default(),
            runtime: Arc::new(crate::instance_runtime::LocalNixos),
            db: Mutex::new(rusqlite::Connection::open(&path).unwrap()),
            db_path: path.clone(),
            token: "test".into(),
            no_auth_user_id: None,
        });
        let q = Quota {
            max_instances: 2,
            max_cpu_percent: 150,
            max_memory_bytes: 768 << 20,
        };
        let user = || RoutePath("alice".to_string());
        let mut headers = HeaderMap::new();
        assert_eq!(
            set_quota(State(state.clone()), user(), headers.clone(), Json(q)).await,
            Err(StatusCode::UNAUTHORIZED)
        );
        headers.insert("authorization", "Bearer test".parse().unwrap());
        assert_eq!(
            set_quota(State(state.clone()), user(), headers.clone(), Json(q)).await,
            Ok(StatusCode::NO_CONTENT)
        );
        let Json(data) = get(State(state), user(), headers).await.unwrap();
        assert_eq!(data, json!({"quota":q,"instances":[]}));
        std::fs::remove_file(path).unwrap();
    }
}
