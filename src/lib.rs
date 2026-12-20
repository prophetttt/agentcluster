pub mod executor_adapter;

use axum::{
    Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::{StreamExt, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Deserialize)]
pub struct Skill {
    pub name: String,
    pub instructions: String,
}

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub name: String,
    pub version: String,
    pub system_prompt: String,
    #[serde(default)]
    pub skills: Vec<Skill>,
    #[serde(default)]
    pub software: Vec<String>,
}

pub struct Config {
    pub role: String,
    pub agents: BTreeMap<String, String>,
    pub agent_id: String,
    pub upstream: String,
    pub api_key: String,
    pub profile: Option<Profile>,
}

struct App {
    config: Config,
    client: reqwest::Client,
    cursor: AtomicUsize,
    requests: AtomicUsize,
    started: Instant,
}

pub fn router(config: Config) -> Result<Router, String> {
    if !["gateway", "worker"].contains(&config.role.as_str()) {
        return Err("role must be gateway or worker".into());
    }
    if config.role == "gateway" && config.agents.is_empty() {
        return Err("gateway requires at least one agent".into());
    }
    HeaderValue::from_str(&config.agent_id).map_err(|_| "invalid agent ID")?;
    for name in config.agents.keys() {
        HeaderValue::from_str(name).map_err(|_| "invalid agent ID")?;
    }
    for target in config
        .agents
        .values()
        .map(String::as_str)
        .chain((!config.upstream.is_empty()).then_some(config.upstream.as_str()))
    {
        let url = reqwest::Url::parse(target).map_err(|_| "invalid target URL")?;
        if !["http", "https"].contains(&url.scheme())
            || url.host_str().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(
                "target must be an http(s) base URL without credentials/query/fragment".into(),
            );
        }
    }
    let app = Arc::new(App {
        config,
        // Redirects could leak credentials to another endpoint. Disable them.
        client: reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(120))
            .build()
            .map_err(|_| "cannot create HTTP client")?,
        cursor: AtomicUsize::new(0),
        requests: AtomicUsize::new(0),
        started: Instant::now(),
    });
    Ok(Router::new()
        .route("/", get(dashboard))
        .route("/dashboard.css", get(styles))
        .route("/dashboard.js", get(script))
        .route("/api/status", get(cluster_status))
        .route("/status", get(worker_status))
        .route("/healthz", get(health))
        .route("/agents", get(agents))
        .route("/v1/chat/completions", post(chat))
        .layer(DefaultBodyLimit::max(4 * 1024 * 1024))
        .with_state(app))
}

// Fixed embedded assets work in the Nix package without a separate web server.
async fn dashboard() -> axum::response::Html<&'static str> {
    axum::response::Html(include_str!("../index.html"))
}
async fn styles() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("../dashboard.css"),
    )
}
async fn script() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../dashboard.js"),
    )
}
fn local_status(app: &App) -> Value {
    json!({
        "id": app.config.agent_id,
        "online": true,
        "role": app.config.role,
        "upstreamConfigured": !app.config.upstream.is_empty(),
        "profile": app.config.profile.as_ref().map(|p| json!({
            "name": p.name, "version": p.version,
            "skills": p.skills.iter().map(|s| &s.name).collect::<Vec<_>>(),
            "software": p.software,
        })),
    })
}
async fn worker_status(State(app): State<Arc<App>>) -> impl IntoResponse {
    // Do not expose prompts, skill instructions, credentials or the provider URL.
    (
        [(header::CACHE_CONTROL, "no-store")],
        axum::Json(local_status(&app)),
    )
}
async fn probe(app: Arc<App>, id: String, target: String) -> Value {
    let started = Instant::now();
    let mut url = reqwest::Url::parse(&target).expect("validated target");
    // Routes use a /v1 base; metadata lives at the worker's root.
    url.set_path(&format!(
        "{}/status",
        url.path().trim_end_matches('/').trim_end_matches("/v1")
    ));
    let result = tokio::time::timeout(Duration::from_secs(2), async {
        let response = app.client.get(url).send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        let mut chunks = response.bytes_stream();
        let mut bytes = Vec::new();
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk.ok()?;
            if bytes.len() + chunk.len() > 256 * 1024 {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        let status: Value = serde_json::from_slice(&bytes).ok()?;
        if status["role"] != "worker" || status["online"] != true {
            return None;
        }
        Some(status)
    })
    .await
    .ok()
    .flatten();
    match result {
        Some(status) => json!({"id":id, "target":target, "online":true,
            "latencyMs": started.elapsed().as_millis(),
            "upstreamConfigured":status["upstreamConfigured"], "profile":status["profile"]}),
        None => json!({"id":id, "target":target, "online":false,
            "latencyMs":started.elapsed().as_millis(), "profile":null}),
    }
}
async fn cluster_status(State(app): State<Arc<App>>) -> impl IntoResponse {
    let mut agents = if app.config.role == "gateway" {
        let probes = app
            .config
            .agents
            .iter()
            .map(|(id, target)| probe(app.clone(), id.clone(), target.clone()))
            .collect::<Vec<_>>();
        stream::iter(probes)
            .buffer_unordered(8)
            .collect::<Vec<_>>()
            .await
    } else {
        vec![local_status(&app)]
    };
    agents.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    (
        [(header::CACHE_CONTROL, "no-store")],
        axum::Json(json!({
            "role":app.config.role, "requests":app.requests.load(Ordering::Relaxed),
            "uptimeSeconds":app.started.elapsed().as_secs(), "agents":agents,
        })),
    )
}

async fn health(State(app): State<Arc<App>>) -> impl IntoResponse {
    axum::Json(json!({"status":"ok", "role":app.config.role,
        "profile": app.config.profile.as_ref().map(|p| json!({"name":p.name,"version":p.version}))}))
}
async fn agents(State(app): State<Arc<App>>) -> Response {
    if app.config.role != "gateway" {
        return error(StatusCode::NOT_FOUND, "not found");
    }
    axum::Json(json!({"agents":app.config.agents.keys().collect::<Vec<_>>()})).into_response()
}
fn error(status: StatusCode, message: &str) -> Response {
    (status, axum::Json(json!({"error":message}))).into_response()
}
fn tagged(mut response: Response, name: &str) -> Response {
    response.headers_mut().insert(
        "x-agent-id",
        HeaderValue::from_str(name).expect("validated ID"),
    );
    response
}

async fn chat(State(app): State<Arc<App>>, headers: HeaderMap, body: Bytes) -> Response {
    app.requests.fetch_add(1, Ordering::Relaxed);
    let Ok(mut payload) = serde_json::from_slice::<Value>(&body) else {
        return error(StatusCode::BAD_REQUEST, "invalid JSON");
    };
    if !payload.is_object() {
        return error(StatusCode::BAD_REQUEST, "expected JSON object");
    }
    let (name, target) = if app.config.role == "gateway" {
        let name = match headers.get("x-agent-id") {
            Some(value) => match value.to_str() {
                Ok(name) => name.to_owned(),
                Err(_) => return error(StatusCode::BAD_REQUEST, "invalid agent ID"),
            },
            None => {
                let index = app.cursor.fetch_add(1, Ordering::Relaxed) % app.config.agents.len();
                app.config
                    .agents
                    .keys()
                    .nth(index)
                    .expect("nonempty agents")
                    .clone()
            }
        };
        let Some(target) = app.config.agents.get(&name) else {
            return error(StatusCode::NOT_FOUND, "unknown agent");
        };
        (name, target.clone())
    } else {
        if let Some(profile) = &app.config.profile {
            let Some(messages) = payload.get_mut("messages").and_then(Value::as_array_mut) else {
                return error(
                    StatusCode::BAD_REQUEST,
                    "messages array required for profile",
                );
            };
            let mut prompt = profile.system_prompt.clone();
            for skill in &profile.skills {
                prompt.push_str(&format!(
                    "\n\nSkill: {}\n{}",
                    skill.name, skill.instructions
                ));
            }
            messages.insert(0, json!({"role":"system", "content":prompt}));
        }
        (app.config.agent_id.clone(), app.config.upstream.clone())
    };
    if target.is_empty() {
        if payload.get("stream").and_then(Value::as_bool) != Some(true) {
            return tagged(axum::Json(json!({"id":"mock", "object":"chat.completion",
                "choices":[{"index":0,"message":{"role":"assistant","content":format!("Hello from {name}")},"finish_reason":"stop"}]})).into_response(), &name);
        }
        let mut chunks = Vec::<Result<Bytes, std::io::Error>>::new();
        for token in ["Hello ", "from ", &name] {
            chunks.push(Ok(Bytes::from(format!(
                "data: {}\n\n",
                json!({"id":"mock", "object":"chat.completion.chunk",
                "choices":[{"index":0,"delta":{"content":token},"finish_reason":null}]})
            ))));
        }
        chunks.push(Ok(Bytes::from_static(b"data: [DONE]\n\n")));
        return tagged(
            (
                [(header::CONTENT_TYPE, "text/event-stream")],
                Body::from_stream(stream::iter(chunks)),
            )
                .into_response(),
            &name,
        );
    }
    let url = format!("{}/chat/completions", target.trim_end_matches('/'));
    let mut request = app
        .client
        .post(url)
        .header(header::ACCEPT_ENCODING, "identity")
        .header(header::ACCEPT, "text/event-stream")
        .json(&payload);
    if app.config.role == "worker" && !app.config.api_key.is_empty() {
        request = request.bearer_auth(&app.config.api_key);
    }
    let upstream = match request.send().await {
        Ok(response) => response,
        Err(_) => return error(StatusCode::BAD_GATEWAY, "upstream unavailable"),
    };
    let status = upstream.status();
    let content_type = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .cloned()
        .unwrap_or(HeaderValue::from_static("application/json"));
    // Poll-based streaming supplies backpressure; dropping the body drops the upstream.
    // Stream failures terminate the response. Never retry or append JSON to SSE.
    let mut response = Response::new(Body::from_stream(upstream.bytes_stream()));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, content_type);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    tagged(response, &name)
}
