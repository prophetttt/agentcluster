//! Only authenticated administrators manage allocation metadata.
use super::{Arc, Control, HeaderMap, Json, RoutePath, State, StatusCode, authorized};
use agentcluster::{credentials::Failure, network, source_store::valid_id};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Assignment {
    cidr: String,
}
#[derive(Serialize)]
pub(super) struct Network {
    cidr: Option<String>,
}

pub(super) async fn get(
    State(state): State<Arc<Control>>,
    RoutePath(user): RoutePath<String>,
    headers: HeaderMap,
) -> Result<Json<Network>, StatusCode> {
    authorized(&headers, &state, false)?;
    if !valid_id(&user) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let db = state
        .db
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let cidr = network::assigned(&db, &user).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(Network { cidr }))
}

fn change(
    state: &Control,
    user: &str,
    headers: &HeaderMap,
    cidr: Option<&str>,
) -> Result<StatusCode, StatusCode> {
    authorized(headers, state, true)?;
    let mut db = state
        .db
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    network::set(&mut db, user, cidr).map_err(|e| match e {
        Failure::Conflict => StatusCode::CONFLICT,
        Failure::Invalid => StatusCode::BAD_REQUEST,
        Failure::Storage => StatusCode::INTERNAL_SERVER_ERROR,
    })?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn put(
    State(state): State<Arc<Control>>,
    RoutePath(user): RoutePath<String>,
    headers: HeaderMap,
    Json(input): Json<Assignment>,
) -> Result<StatusCode, StatusCode> {
    change(&state, &user, &headers, Some(&input.cidr))
}

pub(super) async fn clear(
    State(state): State<Arc<Control>>,
    RoutePath(user): RoutePath<String>,
    headers: HeaderMap,
) -> Result<StatusCode, StatusCode> {
    change(&state, &user, &headers, None)
}
