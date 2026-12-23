use super::{Arc, Control, HeaderMap, Json, RoutePath, State, StatusCode, authorized};
use agentcluster::{
    credentials::Failure,
    deployment::{self, Deployment, Edit},
    installations::{self, Install, Installation, Upgrade},
};

fn status(error: Failure) -> StatusCode {
    match error {
        Failure::Conflict => StatusCode::CONFLICT,
        Failure::Invalid => StatusCode::UNPROCESSABLE_ENTITY,
        Failure::Storage => StatusCode::INTERNAL_SERVER_ERROR,
    }
}
fn connection(
    state: &Control,
) -> Result<std::sync::MutexGuard<'_, rusqlite::Connection>, StatusCode> {
    state
        .db
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}
pub(super) async fn list(
    State(state): State<Arc<Control>>,
    RoutePath(user): RoutePath<String>,
    headers: HeaderMap,
) -> Result<Json<Vec<Installation>>, StatusCode> {
    authorized(&headers, &state, false)?;
    let db = connection(&state)?;
    installations::list(&db, &user).map(Json).map_err(status)
}
pub(super) async fn install(
    State(state): State<Arc<Control>>,
    RoutePath(user): RoutePath<String>,
    headers: HeaderMap,
    Json(input): Json<Install>,
) -> Result<(StatusCode, Json<Installation>), StatusCode> {
    authorized(&headers, &state, true)?;
    let mut db = connection(&state)?;
    let installation = installations::install(&mut db, &user, input).map_err(status)?;
    Ok((StatusCode::CREATED, Json(installation)))
}
pub(super) async fn upgrade(
    State(state): State<Arc<Control>>,
    RoutePath((user, id)): RoutePath<(String, String)>,
    headers: HeaderMap,
    Json(input): Json<Upgrade>,
) -> Result<StatusCode, StatusCode> {
    authorized(&headers, &state, true)?;
    let mut db = connection(&state)?;
    installations::upgrade(&mut db, &user, &id, input).map_err(status)?;
    state.cleanup.notify_one();
    Ok(StatusCode::NO_CONTENT)
}
pub(super) async fn remove(
    State(state): State<Arc<Control>>,
    RoutePath((user, id)): RoutePath<(String, String)>,
    headers: HeaderMap,
) -> Result<StatusCode, StatusCode> {
    authorized(&headers, &state, true)?;
    let mut db = connection(&state)?;
    installations::remove(&mut db, &user, &id).map_err(status)?;
    state.cleanup.notify_one();
    Ok(StatusCode::NO_CONTENT)
}
pub(super) async fn get(
    State(state): State<Arc<Control>>,
    RoutePath((user, id)): RoutePath<(String, String)>,
    headers: HeaderMap,
) -> Result<Json<Deployment>, StatusCode> {
    authorized(&headers, &state, false)?;
    let mut db = connection(&state)?;
    deployment::configure(&mut db, &user, &id, None)
        .map(Json)
        .map_err(status)
}
pub(super) async fn put(
    State(state): State<Arc<Control>>,
    RoutePath((user, id)): RoutePath<(String, String)>,
    headers: HeaderMap,
    Json(edit): Json<Edit>,
) -> Result<Json<Deployment>, StatusCode> {
    authorized(&headers, &state, true)?;
    let mut db = connection(&state)?;
    let result = deployment::configure(&mut db, &user, &id, Some(edit)).map_err(status)?;
    state.cleanup.notify_one();
    Ok(Json(result))
}
