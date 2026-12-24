//! One connection, thread and turn per Run. No provider credentials on this channel.
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
use tokio::{
    net::UnixStream,
    time::{Instant, sleep, timeout_at},
};
use tokio_tungstenite::{WebSocketStream, client_async, tungstenite::Message};

type Socket = WebSocketStream<UnixStream>;
type Result<T> = std::result::Result<T, &'static str>;

async fn connect(root: &Path, path: &Path, deadline: Instant) -> Result<Socket> {
    loop {
        match timeout_at(deadline, crate::guest_socket::connect(root, path))
            .await
            .map_err(|_| "Codex socket connect timeout")?
        {
            Ok(stream) => {
                return timeout_at(deadline, client_async("ws://localhost/", stream))
                    .await
                    .map_err(|_| "Codex WebSocket handshake timeout")?
                    .map(|(ws, _)| ws)
                    .map_err(|_| "socket handshake failed");
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) =>
            {
                if Instant::now() >= deadline {
                    return Err(if e.kind() == std::io::ErrorKind::NotFound {
                        "Codex socket not found after 30s"
                    } else {
                        "Codex socket refused connection after 30s"
                    });
                }
                sleep(Duration::from_millis(100)).await
            }
            Err(_) => return Err("cannot connect to Codex socket"),
        }
    }
}

async fn send(ws: &mut Socket, value: Value) -> Result<()> {
    ws.send(Message::Text(value.to_string().into()))
        .await
        .map_err(|_| "Codex write failed")
}

async fn read(ws: &mut Socket) -> Result<Value> {
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(s))) => {
                let msg: Value = serde_json::from_str(&s).map_err(|_| "invalid Codex message")?;
                if msg.get("method").is_some() && msg.get("id").is_some() {
                    return Err("interactive Codex request unsupported");
                }
                return Ok(msg);
            }
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            _ => return Err("Codex connection closed"),
        }
    }
}

async fn request(ws: &mut Socket, id: u64, method: &str, params: Value) -> Result<Value> {
    send(ws, json!({"id":id,"method":method,"params":params})).await?;
    loop {
        let msg = read(ws).await?;
        if msg["id"] == id {
            return msg.get("result").cloned().ok_or("Codex rejected request");
        }
    }
}

// Turn errors may contain credentials or provider bodies. Only persist known categories.
fn turn_failure(turn: &Value) -> &'static str {
    if turn["status"] == "interrupted" {
        return "Codex turn interrupted";
    }
    let info = &turn["error"]["codexErrorInfo"];
    for (key, fallback) in [
        ("httpConnectionFailed", "Codex HTTP connection failed"),
        (
            "responseStreamConnectionFailed",
            "Codex response stream connection failed",
        ),
        (
            "responseStreamDisconnected",
            "Codex response stream disconnected",
        ),
        (
            "responseTooManyFailedAttempts",
            "Codex response retries exhausted",
        ),
    ] {
        if let Some(detail) = info.get(key) {
            return match detail["httpStatusCode"].as_u64() {
                Some(400) => "Codex HTTP 400: bad request",
                Some(401) => "Codex HTTP 401: unauthorized",
                Some(403) => "Codex HTTP 403: forbidden",
                Some(404) => "Codex HTTP 404: not found",
                Some(413) => "Codex HTTP 413: request too large",
                Some(429) => "Codex HTTP 429: rate limited",
                Some(500) => "Codex HTTP 500: server error",
                Some(502) => "Codex HTTP 502: bad gateway",
                Some(503) => "Codex HTTP 503: unavailable",
                Some(504) => "Codex HTTP 504: gateway timeout",
                _ => fallback,
            };
        }
    }
    match info.as_str() {
        Some("unauthorized") => "Codex authorization failed",
        Some("badRequest") => "Codex bad request",
        Some("sandboxError") => "Codex sandbox error",
        Some("modelNotFound") => "Codex model not found",
        Some("rateLimitExceeded") => "Codex rate limit exceeded",
        Some("usageLimitExceeded") => "Codex usage limit exceeded",
        Some("contextWindowExceeded") => "Codex context window exceeded",
        Some("internalServerError") => "Codex internal server error",
        _ => "Codex turn did not complete",
    }
}

fn thread_start_params(cwd: &str, model: Option<&str>, model_provider: Option<&str>) -> Value {
    let mut params = json!({
        "cwd": cwd,
        "approvalPolicy": "never",
        "sandbox": "workspace-write",
        "ephemeral": true
    });
    if let Some(m) = model {
        params["model"] = json!(m);
    }
    if let Some(p) = model_provider {
        params["modelProvider"] = json!(p);
    }
    params
}

pub async fn execute(
    root: &Path,
    path: &Path,
    cwd: &str,
    model: Option<&str>,
    model_provider: Option<&str>,
    goal: &str,
) -> Result<String> {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut ws = connect(root, path, deadline).await?;
    timeout_at(deadline, async {
        request(
            &mut ws,
            1,
            "initialize",
            json!({"clientInfo":{"name":"agentcluster","version":env!("CARGO_PKG_VERSION")}}),
        )
        .await?;
        send(&mut ws, json!({"method":"initialized","params":{}})).await
    })
    .await
    .map_err(|_| "Codex initialize timeout")??;
    let result = timeout_at(
        deadline,
        request(
            &mut ws,
            2,
            "thread/start",
            thread_start_params(cwd, model, model_provider),
        ),
    )
    .await
    .map_err(|_| "Codex thread/start timeout")??;
    let thread = result["thread"]["id"]
        .as_str()
        .ok_or("missing thread id")?
        .to_owned();
    let started = request(
        &mut ws,
        3,
        "turn/start",
        json!({"threadId":thread,"input":[{"type":"text","text":goal}]}),
    )
    .await?;
    let turn = started["turn"]["id"].as_str().ok_or("missing turn id")?;
    let mut output = String::new();
    loop {
        let msg = read(&mut ws).await?;
        let params = &msg["params"];
        if params["threadId"] != thread {
            continue;
        }
        match msg["method"].as_str() {
            Some("item/completed")
                if params["turnId"] == turn && params["item"]["type"] == "agentMessage" =>
            {
                let text = params["item"]["text"]
                    .as_str()
                    .ok_or("invalid agent message")?;
                if text.len() > 1024 * 1024 {
                    return Err("Codex result exceeds 1 MiB");
                }
                output = text.to_owned();
            }
            Some("turn/completed") if params["turn"]["id"] == turn => {
                return if params["turn"]["status"] == "completed" {
                    Ok(output)
                } else {
                    Err(turn_failure(&params["turn"]))
                };
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use tokio::time::timeout;

    #[test]
    fn turn_failures_expose_categories_without_raw_messages() {
        let mut turn = json!({"status":"failed","error":{"message":"private","additionalDetails":"private","codexErrorInfo":{"httpConnectionFailed":{"httpStatusCode":401}}}});
        assert_eq!(turn_failure(&turn), "Codex HTTP 401: unauthorized");
        turn["error"]["codexErrorInfo"] = json!("sandboxError");
        assert_eq!(turn_failure(&turn), "Codex sandbox error");
        turn["error"]["codexErrorInfo"] = json!("private");
        assert_eq!(turn_failure(&turn), "Codex turn did not complete");
        assert_eq!(
            turn_failure(&json!({"status":"interrupted"})),
            "Codex turn interrupted"
        );
    }

    #[test]
    fn thread_start_params_match_llm_mode() {
        let gw = thread_start_params("/workspace", Some("gpt-5.2"), Some("cluster"));
        assert_eq!(gw["model"], "gpt-5.2");
        assert_eq!(gw["modelProvider"], "cluster");

        let rt = thread_start_params("/workspace", Some("gpt-5.2"), Some("runtime"));
        assert_eq!(rt["model"], "gpt-5.2");
        assert_eq!(rt["modelProvider"], "runtime");

        let bi = thread_start_params("/workspace", None, None);
        assert!(bi.get("model").is_none());
        assert!(bi.get("modelProvider").is_none());
        assert_eq!(bi["cwd"], "/workspace");
    }

    #[tokio::test]
    async fn missing_socket_is_distinct_from_protocol_timeout() {
        let path = std::env::temp_dir().join(format!("missing-{}.sock", std::process::id()));
        assert_eq!(
            connect(Path::new("/"), &path, Instant::now())
                .await
                .unwrap_err(),
            "Codex socket not found after 30s"
        );
    }

    use super::*;
    use axum::{Router, http::HeaderMap, routing::post};
    #[tokio::test]
    #[ignore = "requires a local codex executable and loopback"]
    async fn real_app_server_with_mock_responses() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let app=Router::new().route("/v1/responses",post(|h:HeaderMap|async move {
                assert_eq!(h["authorization"],"Bearer local-test");
                let data=[
                    json!({"type":"response.created","response":{"id":"resp_1"}}),
                    json!({"type":"response.output_item.done","item":{"id":"msg_1","type":"message","role":"assistant","content":[{"type":"output_text","text":"agentcluster-ok"}]}}),
                    json!({"type":"response.completed","response":{"id":"resp_1","status":"completed","usage":{"input_tokens":5,"output_tokens":2,"total_tokens":7}}})
                ].iter().map(|v|format!("event: {}\ndata: {v}\n\n",v["type"].as_str().unwrap())).collect::<String>();
                ([("content-type","text/event-stream")],data)
            }));
            axum::serve(listener, app).await.unwrap()
        });
        let home = std::env::temp_dir().join(format!("ac-test-{}", std::process::id()));
        std::fs::create_dir(&home).unwrap();
        let path = home.join("rpc.sock");
        let mut child = std::process::Command::new("codex")
            .current_dir(&home)
            .env("CODEX_HOME", &home)
            .env("HOME", &home)
            .env_remove("OPENAI_API_KEY")
            .env_remove("CODEX_API_KEY")
            .env("AGENTCLUSTER_RUN_TOKEN", "local-test")
            .args([
                "app-server",
                "--listen",
                &format!("unix://{}", path.display()),
                "-c",
                r#"model_provider="cluster""#,
                "-c",
                r#"model_providers.cluster.name="Agentcluster""#,
                "-c",
                &format!("model_providers.cluster.base_url={url:?}"),
                "-c",
                r#"model_providers.cluster.env_key="AGENTCLUSTER_RUN_TOKEN""#,
                "-c",
                r#"model_providers.cluster.wire_api="responses""#,
            ])
            .spawn()
            .unwrap();
        let response = timeout(
            Duration::from_secs(35),
            execute(
                Path::new("/"),
                &path,
                home.to_str().unwrap(),
                Some("gpt-5.2"),
                Some("cluster"),
                "reply agentcluster-ok",
            ),
        )
        .await;
        let _ = child.kill();
        child.wait().unwrap();
        std::fs::remove_dir_all(home).unwrap();
        assert_eq!(response, Ok(Ok("agentcluster-ok".into())));
    }
}
