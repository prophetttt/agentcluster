use agentcluster::{
    gateway_store::{ExchangeStart, GatewayStore},
    source_store,
    stream_usage::{TrackedStream, Tracking},
};
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::json;
use std::{path::PathBuf, sync::Arc, time::Duration};

struct App {
    client: reqwest::Client,
    database_path: PathBuf,
}
pub fn router(database_path: PathBuf) -> Result<Router, String> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(120))
        .build()
        .map_err(|_| "cannot create HTTP client")?;
    let state = Arc::new(App {
        client,
        database_path,
    });
    Ok(Router::new()
        .route(
            "/healthz",
            get(|| async { axum::Json(json!({"status":"ok"})) }),
        )
        .route("/providers/openai/v1/chat/completions", post(proxy))
        .route("/providers/openai/v1/responses", post(proxy))
        .layer(DefaultBodyLimit::max(4 * 1024 * 1024))
        .with_state(state))
}

fn error(status: StatusCode, message: &'static str) -> Response {
    (status, axum::Json(json!({"error":message}))).into_response()
}

fn context_header<'a>(
    headers: &'a HeaderMap,
    name: &'static str,
) -> Result<Option<&'a str>, Response> {
    let Some(value) = headers.get(name) else {
        return Ok(None);
    };
    let value = value
        .to_str()
        .map_err(|_| error(StatusCode::BAD_REQUEST, "invalid context ID"))?;
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(error(StatusCode::BAD_REQUEST, "invalid context ID"));
    }
    Ok(Some(value))
}

async fn proxy(
    State(app): State<Arc<App>>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (protocol, endpoint) = if uri.path().ends_with("/responses") {
        ("openai-responses", "responses")
    } else {
        ("openai-chat", "chat/completions")
    };
    let Some(token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|t| t.len() == 64)
    else {
        return error(StatusCode::UNAUTHORIZED, "unauthorized");
    };
    let path = app.database_path.clone();
    let token = token.to_owned();
    let identity = match tokio::task::spawn_blocking(move || {
        agentcluster::credentials::authenticate(&path, &token)
    })
    .await
    {
        Ok(Ok(Some(identity))) => identity,
        Ok(Ok(None)) => return error(StatusCode::UNAUTHORIZED, "unauthorized"),
        _ => {
            return error(
                StatusCode::SERVICE_UNAVAILABLE,
                "credential store unavailable",
            );
        }
    };
    let agent_id = identity.agent.as_str();
    let instance_id = Some(identity.instance.as_str());
    let source_id = identity.source.as_deref();
    let task_id = identity.task.as_deref();
    let run_id = identity.run.as_deref();
    for (key, expected) in [
        ("x-user-id", identity.user.as_deref()),
        ("x-agent-id", Some(agent_id)),
        ("x-instance-id", instance_id),
        ("x-llm-source-id", source_id),
        ("x-task-id", task_id),
        ("x-run-id", run_id),
    ] {
        if headers
            .get_all(key)
            .iter()
            .any(|v| Some(v.as_bytes()) != expected.map(str::as_bytes))
        {
            return error(StatusCode::FORBIDDEN, "credential scope mismatch");
        }
    }
    let client_request_id = match context_header(&headers, "x-client-request-id") {
        Ok(value) => value,
        Err(response) => return response,
    };
    let db_path = &app.database_path;
    let (config, revision) = match source_id {
        Some(id) => match source_store::resolve(db_path, id) {
            Ok(Some(source)) if source.protocol == protocol => {
                (source.config, Some(source.config_revision))
            }
            Ok(Some(_)) => return error(StatusCode::BAD_REQUEST, "source protocol mismatch"),
            Ok(None) => return error(StatusCode::FORBIDDEN, "source unavailable"),
            Err(_) => return error(StatusCode::SERVICE_UNAVAILABLE, "source unavailable"),
        },
        None => match agentcluster::api_config::load(db_path, "model-gateway") {
            Ok(Some(config)) => (config, None),
            _ => {
                return error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "default source unavailable",
                );
            }
        },
    };
    let Ok(mut url) = reqwest::Url::parse(&config.upstream_base) else {
        return error(StatusCode::SERVICE_UNAVAILABLE, "invalid source");
    };
    let provider_key = config.provider_key.as_str();
    let path = format!("{}/{endpoint}", url.path().trim_end_matches('/'));
    url.set_path(&path);
    let body_json = serde_json::from_slice::<serde_json::Value>(&body).ok();
    let requested_model = body_json
        .as_ref()
        .and_then(|value| value.get("model"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let is_stream = body_json
        .as_ref()
        .and_then(|value| value.get("stream"))
        .and_then(serde_json::Value::as_bool)
        == Some(true);
    let mut tracking = {
        let mut store = match GatewayStore::open(db_path) {
            Ok(store) => store,
            Err(_) => return error(StatusCode::SERVICE_UNAVAILABLE, "usage storage unavailable"),
        };
        let profile_id = source_id.map(|id| format!("source:{id}"));
        let ids = match store.start_exchange(ExchangeStart {
            protocol,
            agent_id,
            instance_id,
            run_id,
            task_id,
            client_request_id,
            requested_model,
            provider_profile_id: profile_id.as_deref(),
            provider_config_revision: revision,
        }) {
            Ok(ids) => ids,
            Err(_) => return error(StatusCode::SERVICE_UNAVAILABLE, "usage storage unavailable"),
        };
        Some(Tracking::new(db_path.clone(), ids.0, ids.1))
    };
    // Construct provider headers from trusted configuration. Incoming attribution and
    // client authorization are deliberately not copied to the upstream request.
    let mut request = app
        .client
        .post(url)
        .header(header::ACCEPT_ENCODING, "identity")
        .header(header::CONTENT_TYPE, "application/json")
        .body(body);
    if !provider_key.is_empty() {
        request = request.bearer_auth(provider_key);
    }
    let upstream = match request.send().await {
        Ok(response) => response,
        Err(_) => {
            if let Some(tracking) = tracking.take() {
                tracking.transport_error();
            }
            return error(StatusCode::BAD_GATEWAY, "upstream unavailable");
        }
    };
    let status = upstream.status();
    let content_type = upstream.headers().get(header::CONTENT_TYPE).cloned();
    if let Some(tracking) = tracking.as_mut() {
        tracking.set_http_status(status.as_u16());
    }
    let mut response = Response::new(Body::from_stream(TrackedStream::new(
        upstream.bytes_stream(),
        tracking,
        status.is_success(),
        is_stream,
        protocol == "openai-responses",
    )));
    *response.status_mut() = status;
    if let Some(value) = content_type {
        response.headers_mut().insert(header::CONTENT_TYPE, value);
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    // This is attribution on the gateway response, never an upstream header.
    response.headers_mut().insert(
        "x-agent-id",
        HeaderValue::from_str(agent_id).expect("validated ID"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::post;
    use futures_util::stream;

    #[tokio::test]
    async fn routes_a_stream_without_forwarding_local_headers() {
        async fn provider(headers: HeaderMap) -> Response {
            assert!(headers.get("x-agent-id").is_none());
            assert_eq!(
                headers.get(header::AUTHORIZATION).unwrap(),
                "Bearer provider-secret"
            );
            let chunks = stream::unfold(0, |step| async move {
                match step {
                    0 => Some((
                        Ok::<_, std::io::Error>(Bytes::from_static(b"data: first\n\n")),
                        1,
                    )),
                    1 => {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                        Some((Ok(Bytes::from_static(b"data: {\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":4,\"prompt_tokens_details\":{\"cached_tokens\":3}}}\n\n")), 2))
                    }
                    2 => Some((Ok(Bytes::from_static(b"data: [DONE]\n\n")), 3)),
                    _ => None,
                }
            });
            (
                [(header::CONTENT_TYPE, "text/event-stream")],
                Body::from_stream(chunks),
            )
                .into_response()
        }
        let provider_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider_addr = provider_listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                provider_listener,
                Router::new().route("/v1/chat/completions", post(provider))
                    .route("/v1/responses",post(|headers:HeaderMap|async move{
                        assert_eq!(headers[header::AUTHORIZATION],"Bearer provider-secret");
                        ([(header::CONTENT_TYPE,"text/event-stream")],
                        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"usage\":{\"input_tokens\":19,\"input_tokens_details\":{\"cached_tokens\":5},\"output_tokens\":7,\"output_tokens_details\":{\"reasoning_tokens\":2}}}}\n\n")
                    })),
            )
            .await
            .unwrap();
        });
        let dir =
            std::env::temp_dir().join(format!("agentcluster-model-gateway-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("gateway.sqlite3");
        source_store::save(
            &db_path,
            source_store::SourceInput {
                id: "primary".into(),
                name: "Primary".into(),
                protocol: "openai-chat".into(),
                upstream_base: format!("http://{provider_addr}/v1"),
                provider_key: Some("provider-secret".into()),
            },
        )
        .unwrap();
        use agentcluster::credentials::*;
        let mut admin = rusqlite::Connection::open(&db_path).unwrap();
        let issued = issue(
            &mut admin,
            Issue {
                agent_id: "agent-1".into(),
                instance_id: "instance-1".into(),
                task_id: Some("task-1".into()),
                run_id: Some("run-1".into()),
                source_id: Some("primary".into()),
                ttl_seconds: 600,
            },
        )
        .ok()
        .unwrap();
        let gateway = router(db_path.clone()).unwrap();
        let gateway_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway_addr = gateway_listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(gateway_listener, gateway).await.unwrap() });
        let client = reqwest::Client::new();
        let url = format!("http://{gateway_addr}/providers/openai/v1/chat/completions");
        let unauthorized = client.post(&url).send().await.unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
        for key in [
            "x-agent-id",
            "x-task-id",
            "x-instance-id",
            "x-run-id",
            "x-llm-source-id",
        ] {
            assert_eq!(
                client
                    .post(&url)
                    .bearer_auth(&issued.token)
                    .header(key, "other")
                    .send()
                    .await
                    .unwrap()
                    .status(),
                StatusCode::FORBIDDEN
            );
        }
        let mut response = client
            .post(&url)
            .bearer_auth(&issued.token)
            .body(r#"{"model":"test","stream":true}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["x-agent-id"], "agent-1");
        let first = tokio::time::timeout(Duration::from_millis(150), response.chunk())
            .await
            .expect("first chunk was buffered")
            .unwrap()
            .unwrap();
        assert_eq!(first, Bytes::from_static(b"data: first\n\n"));
        assert_eq!(
            response.text().await.unwrap(),
            "data: {\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":4,\"prompt_tokens_details\":{\"cached_tokens\":3}}}\n\ndata: [DONE]\n\n"
        );
        let db = rusqlite::Connection::open(&db_path).unwrap();
        let request: (String, String, String) = db
            .query_row(
                "SELECT agent_id, task_id, status FROM llm_requests",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(
            request,
            ("agent-1".into(), "task-1".into(), "succeeded".into())
        );
        let attempt: (String, i64, i64, i64) = db.query_row("SELECT provider_profile_id, input_tokens, cache_read_tokens, output_tokens FROM llm_attempts", [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))).unwrap();
        assert_eq!(attempt, ("source:primary".into(), 12, 3, 4));
        let responses = format!("http://{gateway_addr}/providers/openai/v1/responses");
        assert_eq!(
            client
                .post(&responses)
                .bearer_auth(&issued.token)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        source_store::save(
            &db_path,
            source_store::SourceInput {
                id: "primary".into(),
                name: "Primary".into(),
                protocol: "openai-responses".into(),
                upstream_base: format!("http://{provider_addr}/v1"),
                provider_key: None,
            },
        )
        .unwrap();
        let response = client
            .post(responses)
            .bearer_auth(&issued.token)
            .json(&json!({"model":"test","stream":true,"input":"hello"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response
                .text()
                .await
                .unwrap()
                .contains("response.completed")
        );
        let usage:(i64,i64,i64,i64)=db.query_row("SELECT input_tokens,cache_read_tokens,output_tokens,reasoning_tokens
            FROM llm_attempts JOIN llm_requests USING(request_id) WHERE protocol='openai-responses' AND llm_requests.status='succeeded'",
            [],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
        assert_eq!(usage, (19, 5, 7, 2));
        revoke(&admin, issued.id).unwrap();
        assert_eq!(
            client
                .post(&url)
                .bearer_auth(&issued.token)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        drop(db);
        assert!(source_store::delete(&db_path, "primary").unwrap());
        assert!(
            source_store::resolve(&db_path, "primary")
                .unwrap()
                .is_none()
        );
        assert_eq!(
            agentcluster::api_config::load(&db_path, "source:primary")
                .unwrap()
                .unwrap()
                .provider_key,
            ""
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
