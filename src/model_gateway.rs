use axum::{
    Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::json;
use std::{sync::Arc, time::Duration};

#[derive(Clone)]
pub struct Config {
    pub upstream_base: String,
    pub provider_key: String,
    pub client_token: String,
}

struct App {
    client: reqwest::Client,
    upstream: reqwest::Url,
    provider_key: String,
    client_token: String,
}

pub fn router(config: Config) -> Result<Router, String> {
    if config.client_token.is_empty() {
        return Err("MODEL_GATEWAY_CLIENT_TOKEN is required".into());
    }
    let upstream =
        reqwest::Url::parse(&config.upstream_base).map_err(|_| "invalid MODEL_GATEWAY_UPSTREAM")?;
    if !matches!(upstream.scheme(), "http" | "https")
        || upstream.host_str().is_none()
        || !upstream.username().is_empty()
        || upstream.password().is_some()
        || upstream.query().is_some()
        || upstream.fragment().is_some()
    {
        return Err("upstream must be an HTTP(S) base URL without credentials".into());
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(120))
        .build()
        .map_err(|_| "cannot create HTTP client")?;
    let state = Arc::new(App {
        client,
        upstream,
        provider_key: config.provider_key,
        client_token: config.client_token,
    });
    Ok(Router::new()
        .route(
            "/healthz",
            get(|| async { axum::Json(json!({"status":"ok"})) }),
        )
        .route("/providers/openai/v1/chat/completions", post(chat))
        .layer(DefaultBodyLimit::max(4 * 1024 * 1024))
        .with_state(state))
}

fn error(status: StatusCode, message: &'static str) -> Response {
    (status, axum::Json(json!({"error":message}))).into_response()
}

async fn chat(State(app): State<Arc<App>>, headers: HeaderMap, body: Bytes) -> Response {
    let authorized = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        == Some(app.client_token.as_str());
    if !authorized {
        return error(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let Some(agent_id) = headers.get("x-agent-id").and_then(|v| v.to_str().ok()) else {
        return error(StatusCode::BAD_REQUEST, "X-Agent-Id required");
    };
    if agent_id.is_empty()
        || agent_id.len() > 128
        || !agent_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return error(StatusCode::BAD_REQUEST, "invalid agent ID");
    }
    let mut url = app.upstream.clone();
    let path = format!("{}/chat/completions", url.path().trim_end_matches('/'));
    url.set_path(&path);
    // Construct provider headers from trusted configuration. Incoming attribution and
    // client authorization are deliberately not copied to the upstream request.
    let mut request = app
        .client
        .post(url)
        .header(header::ACCEPT_ENCODING, "identity")
        .header(header::CONTENT_TYPE, "application/json")
        .body(body);
    if !app.provider_key.is_empty() {
        request = request.bearer_auth(&app.provider_key);
    }
    let upstream = match request.send().await {
        Ok(response) => response,
        Err(_) => return error(StatusCode::BAD_GATEWAY, "upstream unavailable"),
    };
    let status = upstream.status();
    let content_type = upstream.headers().get(header::CONTENT_TYPE).cloned();
    let mut response = Response::new(Body::from_stream(upstream.bytes_stream()));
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
                        Some((Ok(Bytes::from_static(b"data: [DONE]\n\n")), 2))
                    }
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
                Router::new().route("/v1/chat/completions", post(provider)),
            )
            .await
            .unwrap();
        });
        let gateway = router(Config {
            upstream_base: format!("http://{provider_addr}/v1"),
            provider_key: "provider-secret".into(),
            client_token: "local-secret".into(),
        })
        .unwrap();
        let gateway_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gateway_addr = gateway_listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(gateway_listener, gateway).await.unwrap() });
        let client = reqwest::Client::new();
        let url = format!("http://{gateway_addr}/providers/openai/v1/chat/completions");
        let unauthorized = client.post(&url).send().await.unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
        let mut response = client
            .post(&url)
            .bearer_auth("local-secret")
            .header("x-agent-id", "agent-1")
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
        assert_eq!(response.text().await.unwrap(), "data: [DONE]\n\n");
    }
}
