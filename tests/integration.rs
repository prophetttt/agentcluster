use agentcluster::{Config, Profile, Skill, router};
use axum::{Router, body::Body, http::StatusCode, routing::post};
use futures_util::StreamExt;
use serde_json::{Value, json};
use std::{collections::BTreeMap, convert::Infallible, time::Duration};
use tokio::sync::oneshot;

struct Server {
    url: String,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn serve(app: Router) -> Server {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Server { url, task }
}
fn config(role: &str) -> Config {
    Config {
        role: role.into(),
        agents: BTreeMap::new(),
        agent_id: "a".into(),
        upstream: String::new(),
        api_key: String::new(),
        profile: None,
    }
}
fn payload() -> Value {
    json!({"model":"mock", "messages":[], "stream":true})
}
fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

#[tokio::test]
async fn routes_mock_streams_and_validates_requests() {
    let a = serve(router(config("worker")).unwrap()).await;
    let mut bcfg = config("worker");
    bcfg.agent_id = "b".into();
    let b = serve(router(bcfg).unwrap()).await;
    let mut cfg = config("gateway");
    cfg.agents = BTreeMap::from([
        ("a".into(), format!("{}/v1", a.url)),
        ("b".into(), format!("{}/v1", b.url)),
    ]);
    let gateway = serve(router(cfg).unwrap()).await;
    let client = client();
    let url = format!("{}/v1/chat/completions", gateway.url);
    for name in ["a", "b", "a"] {
        let res = client.post(&url).json(&payload()).send().await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()["x-agent-id"], name);
        let text = res.text().await.unwrap();
        assert!(text.contains("data: [DONE]\n\n"));
        assert!(text.contains("Hello "));
    }
    let res = client
        .post(&url)
        .header("x-agent-id", "b")
        .json(&json!({"stream":false}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        res.json::<Value>().await.unwrap()["choices"][0]["message"]["content"],
        "Hello from b"
    );
    assert_eq!(
        client
            .post(&url)
            .header("x-agent-id", "missing")
            .json(&payload())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client.post(&url).body("bad").send().await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        client
            .post(&url)
            .body(vec![b'x'; 4 * 1024 * 1024 + 1])
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[tokio::test]
async fn two_hops_forward_before_upstream_finishes() {
    let (release, wait) = oneshot::channel::<()>();
    let wait = std::sync::Arc::new(tokio::sync::Mutex::new(Some(wait)));
    let upstream = serve(Router::new().route(
        "/v1/chat/completions",
        post(move || {
            let wait = wait.clone();
            async move {
                let receiver = wait.lock().await.take().unwrap();
                let stream =
                    futures_util::stream::once(async { Ok::<_, Infallible>("data: first\n\n") })
                        .chain(futures_util::stream::once(async move {
                            receiver.await.unwrap();
                            Ok::<_, Infallible>("data: [DONE]\n\n")
                        }));
                (
                    [("content-type", "text/event-stream")],
                    Body::from_stream(stream),
                )
            }
        }),
    ))
    .await;
    let mut worker_cfg = config("worker");
    worker_cfg.upstream = format!("{}/v1", upstream.url);
    let worker = serve(router(worker_cfg).unwrap()).await;
    let mut gateway_cfg = config("gateway");
    gateway_cfg
        .agents
        .insert("a".into(), format!("{}/v1", worker.url));
    let gateway = serve(router(gateway_cfg).unwrap()).await;
    let response = client()
        .post(format!("{}/v1/chat/completions", gateway.url))
        .json(&payload())
        .send()
        .await
        .unwrap();
    let mut stream = response.bytes_stream();
    let first = tokio::time::timeout(Duration::from_secs(2), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(&first[..], b"data: first\n\n");
    release.send(()).unwrap();
    let mut rest = Vec::new();
    while let Some(bytes) = stream.next().await {
        rest.extend_from_slice(&bytes.unwrap());
    }
    assert_eq!(rest, b"data: [DONE]\n\n");
}

#[tokio::test]
async fn profiles_load_skills_and_worker_owns_credentials() {
    let upstream = serve(Router::new().route(
        "/v1/chat/completions",
        post(
            |headers: axum::http::HeaderMap, axum::Json(body): axum::Json<Value>| async move {
                assert_eq!(headers["authorization"], "Bearer worker-secret");
                assert_eq!(body["messages"][0]["role"], "system");
                assert!(
                    body["messages"][0]["content"]
                        .as_str()
                        .unwrap()
                        .contains("skill instructions")
                );
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    axum::Json(json!({"error":"rate limited"})),
                )
            },
        ),
    ))
    .await;
    let mut cfg = config("worker");
    cfg.upstream = format!("{}/v1", upstream.url);
    cfg.api_key = "worker-secret".into();
    cfg.profile = Some(Profile {
        name: "demo".into(),
        version: "1".into(),
        system_prompt: "system".into(),
        software: vec!["curl".into()],
        skills: vec![Skill {
            name: "demo".into(),
            instructions: "skill instructions".into(),
        }],
    });
    let worker = serve(router(cfg).unwrap()).await;
    let response = client()
        .post(format!("{}/v1/chat/completions", worker.url))
        .header("authorization", "Bearer untrusted-client-secret")
        .json(&payload())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        response.json::<Value>().await.unwrap()["error"],
        "rate limited"
    );
}

#[tokio::test]
async fn unavailable_upstream_returns_502() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let mut cfg = config("worker");
    cfg.upstream = format!("http://{address}/v1");
    let worker = serve(router(cfg).unwrap()).await;
    assert_eq!(
        client()
            .post(format!("{}/v1/chat/completions", worker.url))
            .json(&payload())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_GATEWAY
    );
}

#[test]
fn reject_invalid_startup_config() {
    assert!(router(config("gateway")).is_err());
    let mut cfg = config("worker");
    cfg.upstream = "https://user:secret@example.com/v1".into();
    assert!(router(cfg).is_err());
}

#[tokio::test]
async fn dashboard_reports_live_profiles_and_unreachable_agents_without_secrets() {
    let mut cfg = config("worker");
    cfg.api_key = "private-key".into();
    cfg.upstream = "https://private-provider.example/v1".into();
    cfg.profile = Some(Profile {
        name: "douyin-agent".into(),
        version: "0.1.0".into(),
        system_prompt: "private-system-prompt".into(),
        skills: vec![Skill {
            name: "douyin-data".into(),
            instructions: "private-skill-content".into(),
        }],
        software: vec!["curl".into(), "jq".into()],
    });
    let worker = serve(router(cfg).unwrap()).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let unavailable = listener.local_addr().unwrap();
    drop(listener);
    let mut gateway_cfg = config("gateway");
    gateway_cfg.agents = BTreeMap::from([
        ("dy-1".into(), format!("{}/v1", worker.url)),
        ("offline".into(), format!("http://{unavailable}/v1")),
    ]);
    let gateway = serve(router(gateway_cfg).unwrap()).await;
    let client = client();
    for (path, mime, needle) in [
        ("/", "text/html", "集群控制台"),
        ("/dashboard.css", "text/css", ".sidebar"),
        ("/dashboard.js", "text/javascript", "/api/status"),
    ] {
        let response = client
            .get(format!("{}{path}", gateway.url))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with(mime)
        );
        assert!(response.text().await.unwrap().contains(needle));
    }
    let response = client
        .get(format!("{}/api/status", gateway.url))
        .send()
        .await
        .unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let text = response.text().await.unwrap();
    for private in [
        "private-key",
        "private-system-prompt",
        "private-skill-content",
        "private-provider",
    ] {
        assert!(!text.contains(private));
    }
    let status: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(status["role"], "gateway");
    assert_eq!(status["requests"], 0); // Probes do not generate LLM requests.
    assert_eq!(status["agents"][0]["id"], "dy-1");
    assert_eq!(status["agents"][0]["online"], true);
    assert_eq!(status["agents"][0]["profile"]["skills"][0], "douyin-data");
    assert_eq!(status["agents"][0]["profile"]["software"][1], "jq");
    assert_eq!(status["agents"][0]["upstreamConfigured"], true);
    assert_eq!(status["agents"][1]["online"], false);
    let worker_status = client
        .get(format!("{}/api/status", worker.url))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(worker_status["role"], "worker");
    assert_eq!(
        worker_status["agents"][0]["profile"]["name"],
        "douyin-agent"
    );
}
