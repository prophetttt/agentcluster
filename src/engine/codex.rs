//! Codex App Server [`AgentEngine`] adapter over guest Unix domain WebSocket JSON-RPC.
use super::{AgentEngine, BoxFuture, TurnHandle, TurnRequest};
use crate::session::Continuity;
use crate::{blueprint::LlmMode, instance_runtime::RuntimeDriver};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::UnixStream,
    sync::watch,
    time::{Instant, sleep, timeout_at},
};
use tokio_tungstenite::{WebSocketStream, client_async, tungstenite::Message};

type Result<T> = std::result::Result<T, &'static str>;

/// Built-in adapter for `engine.type = "codex"`.
pub struct CodexEngine;

impl CodexEngine {
    fn unit_name(run_id: &str, shared: bool) -> String {
        if shared {
            "codex-shared.service".to_owned()
        } else {
            format!("codex-agent@{run_id}.service")
        }
    }

    fn model_provider(mode: LlmMode) -> Option<&'static str> {
        match mode {
            LlmMode::Gateway => Some("cluster"),
            LlmMode::Runtime => Some("runtime"),
            LlmMode::Builtin => None,
        }
    }
}

impl AgentEngine for CodexEngine {
    fn engine_type(&self) -> &str {
        "codex"
    }

    fn supports_executable(&self, executable: &str) -> bool {
        executable == "codex"
    }

    fn nixos_service_module(&self) -> Option<&'static str> {
        Some(include_str!("../codex-service.nix"))
    }

    fn execute_turn<'a>(
        &'a self,
        driver: &'a Arc<dyn RuntimeDriver>,
        request: &'a TurnRequest,
        abort: watch::Receiver<bool>,
    ) -> BoxFuture<'a, std::result::Result<String, String>> {
        Box::pin(async move {
            let shared = request.shared_instance;
            let unit = Self::unit_name(&request.run_id, shared);
            let cwd = if shared {
                let d = driver.clone();
                let cname = request.container_name.clone();
                let rid = request.run_id.clone();
                tokio::task::spawn_blocking(move || d.ensure_run_workdir(&cname, &rid))
                    .await
                    .map_err(|_| "failed to prepare run workdir".to_owned())?
                    .map_err(|_| "failed to prepare run workdir".to_owned())?
            } else {
                "/workspace".to_owned()
            };
            eprintln!(
                "codex_turn run={} container={} stage=service_start mode={:?}",
                request.run_id, request.container_name, request.llm_mode
            );
            let root = {
                let d = driver.clone();
                let cname = request.container_name.clone();
                let u = unit.clone();
                tokio::task::spawn_blocking(move || d.start_service(&cname, &u))
                    .await
                    .map_err(|_| "Codex service start failed".to_owned())?
                    .map_err(|_| "Codex service start failed".to_owned())?
            };
            let bearer_token = if shared && request.llm_mode == LlmMode::Gateway {
                let d = driver.clone();
                let cname = request.container_name.clone();
                let rid = request.run_id.clone();
                Some(
                    tokio::task::spawn_blocking(move || d.read_run_token(&cname, &rid))
                        .await
                        .map_err(|_| "failed to read Run JWT".to_owned())?
                        .map_err(|_| "failed to read Run JWT".to_owned())?,
                )
            } else {
                None
            };
            let sock = if shared {
                PathBuf::from("run/ac-shared/rpc.sock")
            } else {
                PathBuf::from(format!("run/ac-{}/rpc.sock", request.run_id))
            };
            let provider = Self::model_provider(request.llm_mode);
            let mut abort_poll = abort.clone();
            let work = persistent_session(
                Session {
                    root: &root,
                    path: &sock,
                    cwd: &cwd,
                    model: request.model.as_deref(),
                    model_provider: provider,
                    bearer_token: bearer_token.as_deref(),
                    shared,
                    goal: &request.goal,
                },
                abort,
                request.continuity.clone(),
                &request.run_id,
            );
            tokio::pin!(work);
            let mut health = tokio::time::interval(Duration::from_millis(250));
            loop {
                tokio::select! {
                    res = &mut work => return res.map_err(str::to_owned),
                    _ = health.tick(), if !*abort_poll.borrow() => {
                        let d = driver.clone();
                        let cname = request.container_name.clone();
                        let u = unit.clone();
                        if let Ok(Some(reason)) =
                            tokio::task::spawn_blocking(move || d.service_exit(&cname, &u)).await
                        {
                            return Err(reason.to_owned());
                        }
                    }
                    _ = abort_poll.changed(), if !shared => {
                        if *abort_poll.borrow() {
                            return Err("Codex turn interrupted".to_owned());
                        }
                    }
                }
            }
        })
    }

    fn cleanup_turn<'a>(
        &'a self,
        driver: &'a Arc<dyn RuntimeDriver>,
        handle: &'a TurnHandle,
    ) -> BoxFuture<'a, std::result::Result<(), String>> {
        Box::pin(async move {
            if handle.shared_instance {
                return Ok(());
            }
            let unit = Self::unit_name(&handle.run_id, false);
            let d = driver.clone();
            let cname = handle.container_name.clone();
            tokio::task::spawn_blocking(move || d.stop_service(&cname, &unit))
                .await
                .map_err(|_| "Codex service stop task panicked".to_owned())?
                .map_err(|e| e.to_string())
        })
    }
}

pub struct Session<'a> {
    pub root: &'a Path,
    pub path: &'a Path,
    pub cwd: &'a str,
    pub model: Option<&'a str>,
    pub model_provider: Option<&'a str>,
    pub bearer_token: Option<&'a str>,
    pub shared: bool,
    pub goal: &'a str,
}

async fn connect(
    root: &Path,
    path: &Path,
    deadline: Instant,
) -> Result<WebSocketStream<UnixStream>> {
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

async fn send<S: AsyncRead + AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<S>,
    value: Value,
) -> Result<()> {
    ws.send(Message::Text(value.to_string().into()))
        .await
        .map_err(|_| "Codex write failed")
}

async fn read<S: AsyncRead + AsyncWrite + Unpin>(ws: &mut WebSocketStream<S>) -> Result<Value> {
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

async fn request<S: AsyncRead + AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<S>,
    id: u64,
    method: &str,
    params: Value,
) -> Result<Value> {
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

fn thread_start_params(
    cwd: &str,
    model: Option<&str>,
    model_provider: Option<&str>,
    bearer_token: Option<&str>,
) -> Value {
    let mut params = json!({
        "cwd": cwd,
        "approvalPolicy": "never",
        "sandbox": "danger-full-access",
        "ephemeral": true
    });
    if let Some(m) = model {
        params["model"] = json!(m);
    }
    if let Some(p) = model_provider {
        params["modelProvider"] = json!(p);
        if let Some(tok) = bearer_token {
            params["config"] = json!({
                format!("model_providers.{p}.experimental_bearer_token"): tok
            });
        }
    }
    params
}

async fn cleanup_shared_thread<S: AsyncRead + AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<S>,
    thread: &str,
    turn_to_interrupt: Option<&str>,
) {
    let _ = tokio::time::timeout(Duration::from_secs(3), async {
        if let Some(turn) = turn_to_interrupt {
            let _ = send(
                ws,
                json!({
                    "id": 9001,
                    "method": "turn/interrupt",
                    "params": { "threadId": thread, "turnId": turn }
                }),
            )
            .await;
            while let Ok(msg) = read(ws).await {
                if msg["method"] == "turn/completed" && msg["params"]["turn"]["id"] == turn {
                    break;
                }
            }
        }
        let _ = request(
            ws,
            9002,
            "thread/unsubscribe",
            json!({ "threadId": thread }),
        )
        .await;
        let _ = ws.close(None).await;
    })
    .await;
}

pub async fn execute(
    root: &Path,
    path: &Path,
    cwd: &str,
    model: Option<&str>,
    model_provider: Option<&str>,
    goal: &str,
) -> Result<String> {
    let (_tx, rx) = watch::channel(false);
    execute_session(
        Session {
            root,
            path,
            cwd,
            model,
            model_provider,
            bearer_token: None,
            shared: false,
            goal,
        },
        rx,
    )
    .await
}

pub async fn execute_session(session: Session<'_>, abort: watch::Receiver<bool>) -> Result<String> {
    persistent_session(session, abort, None, "standalone").await
}

async fn persistent_session(
    session: Session<'_>,
    abort: watch::Receiver<bool>,
    continuity: Option<Arc<Continuity>>,
    run: &str,
) -> Result<String> {
    if *abort.borrow() {
        return Err("Codex turn interrupted");
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    eprintln!("codex_turn run={run} stage=socket_connect");
    let ws = connect(session.root, session.path, deadline).await?;
    run_session(ws, session, deadline, abort, continuity, run).await
}

async fn run_session<S: AsyncRead + AsyncWrite + Unpin>(
    mut ws: WebSocketStream<S>,
    session: Session<'_>,
    deadline: Instant,
    mut abort: watch::Receiver<bool>,
    continuity: Option<Arc<Continuity>>,
    run: &str,
) -> Result<String> {
    eprintln!("codex_turn run={run} stage=initialize");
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
    let mut options = thread_start_params(
        session.cwd,
        session.model,
        session.model_provider,
        session.bearer_token,
    );
    let mut method = "thread/start";
    if let Some(c) = &continuity {
        if session.shared {
            return Err("session requires exclusive instance");
        }
        if let Some(thread) = c.thread() {
            eprintln!("codex_turn run={run} stage=checkpoint_restore");
            let saved = c.clone();
            tokio::task::spawn_blocking(move || saved.restore())
                .await
                .map_err(|_| "session restore interrupted")??;
            method = "thread/resume";
            options.as_object_mut().unwrap().remove("ephemeral");
            options["threadId"] = json!(thread);
        } else {
            options["ephemeral"] = json!(false);
        }
    }
    eprintln!("codex_turn run={run} stage={method}");
    let result = timeout_at(deadline, request(&mut ws, 2, method, options))
        .await
        .map_err(|_| "Codex thread setup timeout")??;
    if let Some(c) = &continuity {
        c.verify_resume(&result["thread"])?;
    }
    let thread = result["thread"]["id"]
        .as_str()
        .ok_or("missing thread id")?
        .to_owned();
    if *abort.borrow() {
        if session.shared {
            cleanup_shared_thread(&mut ws, &thread, None).await;
        }
        return Err("Codex turn interrupted");
    }
    eprintln!("codex_turn run={run} stage=turn/start");
    let started = request(
        &mut ws,
        3,
        "turn/start",
        json!({"threadId":thread,"input":[{"type":"text","text":session.goal}]}),
    )
    .await?;
    let turn = started["turn"]["id"]
        .as_str()
        .ok_or("missing turn id")?
        .to_owned();
    // These events come from app-server, not the upstream HTTP transport.
    eprintln!("codex_turn run={run} stage=turn_accepted");
    let accepted = Instant::now();
    let mut last_event = accepted;
    let mut first_text = false;
    let period = Duration::from_secs(15);
    let mut heartbeat = tokio::time::interval_at(accepted + period, period);
    heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut output = String::new();
    loop {
        if *abort.borrow() {
            if session.shared {
                cleanup_shared_thread(&mut ws, &thread, Some(&turn)).await;
            }
            return Err("Codex turn interrupted");
        }
        let msg = tokio::select! {
            biased;
            changed = abort.changed() => {
                if changed.is_ok() && *abort.borrow() {
                    if session.shared {
                        cleanup_shared_thread(&mut ws, &thread, Some(&turn)).await;
                    }
                    return Err("Codex turn interrupted");
                }
                continue;
            }
            _ = heartbeat.tick() => {
                eprintln!("codex_turn run={run} stage=waiting elapsed_s={} last_event_s_ago={} received_text={first_text}",accepted.elapsed().as_secs(),last_event.elapsed().as_secs());
                continue;
            }
            res = read(&mut ws) => res?,
        };
        let params = &msg["params"];
        if params["threadId"] != thread {
            continue;
        }
        if params["turnId"].as_str().is_some_and(|id| id != turn) {
            continue;
        }
        last_event = Instant::now();
        match msg["method"].as_str() {
            Some("error") => {
                eprintln!(
                    "codex_turn run={run} stage=app_server_error will_retry={:?} category={}",
                    params["willRetry"].as_bool(),
                    turn_failure(params)
                );
            }
            Some("item/agentMessage/delta")
                if !first_text && params["delta"].as_str().is_some_and(|d| !d.is_empty()) =>
            {
                first_text = true;
                eprintln!(
                    "codex_turn run={run} stage=first_text elapsed_ms={}",
                    accepted.elapsed().as_millis()
                );
            }
            Some("item/completed")
                if params["turnId"] == turn && params["item"]["type"] == "agentMessage" =>
            {
                let text = params["item"]["text"]
                    .as_str()
                    .ok_or("invalid agent message")?;
                if text.len() > 1024 * 1024 {
                    if session.shared {
                        cleanup_shared_thread(&mut ws, &thread, None).await;
                    }
                    return Err("Codex result exceeds 1 MiB");
                }
                first_text |= !text.is_empty();
                eprintln!(
                    "codex_turn run={run} stage=message_completed bytes={}",
                    text.len()
                );
                output = text.to_owned();
            }
            Some("turn/completed") if params["turn"]["id"] == turn => {
                let err = if params["turn"]["status"] == "completed" {
                    None
                } else {
                    Some(turn_failure(&params["turn"]))
                };
                if session.shared {
                    cleanup_shared_thread(&mut ws, &thread, None).await;
                }
                eprintln!(
                    "codex_turn run={run} stage=turn_completed result={}",
                    err.unwrap_or("ok")
                );
                if err.is_none()
                    && let Some(c) = continuity
                {
                    eprintln!("codex_turn run={run} stage=checkpoint_capture");
                    let path = result["thread"]["path"]
                        .as_str()
                        .ok_or("missing Codex rollout path")?
                        .to_owned();
                    tokio::task::spawn_blocking(move || c.capture(&path, &thread, &turn))
                        .await
                        .map_err(|_| "session capture interrupted")??;
                    eprintln!("codex_turn run={run} stage=checkpoint_captured");
                }
                return match err {
                    None => Ok(output),
                    Some(e) => Err(e),
                };
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, http::HeaderMap, routing::post};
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
        let gw = thread_start_params("/workspace", Some("gpt-5.2"), Some("cluster"), None);
        assert_eq!(gw["model"], "gpt-5.2");
        assert_eq!(gw["modelProvider"], "cluster");
        assert!(gw.get("config").is_none());

        let gw_shared = thread_start_params(
            "/workspace/runs/run_1",
            Some("gpt-5.2"),
            Some("cluster"),
            Some("jwt-run-1"),
        );
        assert_eq!(gw_shared["cwd"], "/workspace/runs/run_1");
        assert_eq!(
            gw_shared["config"]["model_providers.cluster.experimental_bearer_token"],
            "jwt-run-1"
        );

        let rt = thread_start_params("/workspace", Some("gpt-5.2"), Some("runtime"), None);
        assert_eq!(rt["model"], "gpt-5.2");
        assert_eq!(rt["modelProvider"], "runtime");

        let bi = thread_start_params("/workspace", None, None, None);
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

    #[tokio::test]
    async fn shared_session_unsubscribes_on_completion_and_interrupts_on_abort() {
        use tokio_tungstenite::accept_async;

        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let server = tokio::spawn(async move {
            let mut ws = accept_async(server_io).await.unwrap();
            let mut methods = Vec::new();
            while let Some(Ok(Message::Text(raw))) = ws.next().await {
                let msg: Value = serde_json::from_str(&raw).unwrap();
                let Some(method) = msg["method"].as_str() else {
                    continue;
                };
                methods.push(method.to_owned());
                match method {
                    "initialize" => {
                        ws.send(Message::Text(
                            json!({"id": msg["id"], "result": {}}).to_string().into(),
                        ))
                        .await
                        .unwrap();
                    }
                    "thread/start" => {
                        assert_eq!(msg["params"]["cwd"], "/workspace/runs/run_1");
                        assert_eq!(msg["params"]["sandbox"], "danger-full-access");
                        assert_eq!(msg["params"]["approvalPolicy"], "never");
                        assert_eq!(
                            msg["params"]["config"]["model_providers.cluster.experimental_bearer_token"],
                            "jwt-1"
                        );
                        ws.send(Message::Text(
                            json!({"id": msg["id"], "result": {"thread": {"id": "thr_1"}}})
                                .to_string()
                                .into(),
                        ))
                        .await
                        .unwrap();
                    }
                    "turn/start" => {
                        ws.send(Message::Text(
                            json!({"id": msg["id"], "result": {"turn": {"id": "trn_1"}}})
                                .to_string()
                                .into(),
                        ))
                        .await
                        .unwrap();
                        ws.send(Message::Text(
                            json!({"method":"item/completed","params":{"threadId":"thr_other","turnId":"trn_9","item":{"type":"agentMessage","text":"wrong"}}})
                                .to_string()
                                .into(),
                        ))
                        .await
                        .unwrap();
                        ws.send(Message::Text(
                            json!({"method":"item/completed","params":{"threadId":"thr_1","turnId":"trn_1","item":{"type":"agentMessage","text":"crawl-ok"}}})
                                .to_string()
                                .into(),
                        ))
                        .await
                        .unwrap();
                        ws.send(Message::Text(
                            json!({"method":"turn/completed","params":{"threadId":"thr_1","turn":{"id":"trn_1","status":"completed"}}})
                                .to_string()
                                .into(),
                        ))
                        .await
                        .unwrap();
                    }
                    "thread/unsubscribe" => {
                        assert_eq!(msg["params"]["threadId"], "thr_1");
                        ws.send(Message::Text(
                            json!({"id": msg["id"], "result": {"status": "unsubscribed"}})
                                .to_string()
                                .into(),
                        ))
                        .await
                        .unwrap();
                        break;
                    }
                    _ => {}
                }
            }
            methods
        });

        let (ws_client, _) = client_async("ws://localhost/", client_io).await.unwrap();
        let (_tx, rx) = watch::channel(false);
        let out = run_session(
            ws_client,
            Session {
                root: Path::new("/"),
                path: Path::new("rpc.sock"),
                cwd: "/workspace/runs/run_1",
                model: Some("gpt-5.2"),
                model_provider: Some("cluster"),
                bearer_token: Some("jwt-1"),
                shared: true,
                goal: "crawl url A",
            },
            Instant::now() + Duration::from_secs(5),
            rx,
            None,
            "test",
        )
        .await
        .unwrap();
        assert_eq!(out, "crawl-ok");
        assert_eq!(
            server.await.unwrap(),
            vec![
                "initialize",
                "initialized",
                "thread/start",
                "turn/start",
                "thread/unsubscribe"
            ]
        );

        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (abort_tx, abort_rx) = watch::channel(false);
        let server = tokio::spawn(async move {
            let mut ws = accept_async(server_io).await.unwrap();
            let mut methods = Vec::new();
            while let Some(Ok(Message::Text(raw))) = ws.next().await {
                let msg: Value = serde_json::from_str(&raw).unwrap();
                let Some(method) = msg["method"].as_str() else {
                    continue;
                };
                methods.push(method.to_owned());
                match method {
                    "initialize" => {
                        ws.send(Message::Text(
                            json!({"id": msg["id"], "result": {}}).to_string().into(),
                        ))
                        .await
                        .unwrap();
                    }
                    "thread/start" => {
                        ws.send(Message::Text(
                            json!({"id": msg["id"], "result": {"thread": {"id": "thr_2"}}})
                                .to_string()
                                .into(),
                        ))
                        .await
                        .unwrap();
                    }
                    "turn/start" => {
                        ws.send(Message::Text(
                            json!({"id": msg["id"], "result": {"turn": {"id": "trn_2"}}})
                                .to_string()
                                .into(),
                        ))
                        .await
                        .unwrap();
                        let _ = abort_tx.send(true);
                    }
                    "turn/interrupt" => {
                        assert_eq!(msg["params"]["threadId"], "thr_2");
                        assert_eq!(msg["params"]["turnId"], "trn_2");
                        ws.send(Message::Text(
                            json!({"id": msg["id"], "result": {}}).to_string().into(),
                        ))
                        .await
                        .unwrap();
                        ws.send(Message::Text(
                            json!({"method":"turn/completed","params":{"threadId":"thr_2","turn":{"id":"trn_2","status":"interrupted"}}})
                                .to_string()
                                .into(),
                        ))
                        .await
                        .unwrap();
                    }
                    "thread/unsubscribe" => {
                        assert_eq!(msg["params"]["threadId"], "thr_2");
                        ws.send(Message::Text(
                            json!({"id": msg["id"], "result": {"status": "unsubscribed"}})
                                .to_string()
                                .into(),
                        ))
                        .await
                        .unwrap();
                        break;
                    }
                    _ => {}
                }
            }
            methods
        });

        let (ws_client, _) = client_async("ws://localhost/", client_io).await.unwrap();
        let res = run_session(
            ws_client,
            Session {
                root: Path::new("/"),
                path: Path::new("rpc.sock"),
                cwd: "/workspace/runs/run_2",
                model: None,
                model_provider: None,
                bearer_token: None,
                shared: true,
                goal: "crawl url B",
            },
            Instant::now() + Duration::from_secs(5),
            abort_rx,
            None,
            "test",
        )
        .await;
        assert_eq!(res, Err("Codex turn interrupted"));
        assert_eq!(
            server.await.unwrap(),
            vec![
                "initialize",
                "initialized",
                "thread/start",
                "turn/start",
                "turn/interrupt",
                "thread/unsubscribe"
            ]
        );
    }

    #[tokio::test]
    #[ignore = "requires a local codex executable and loopback"]
    async fn real_app_server_with_mock_responses() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let app = Router::new().route(
                "/v1/responses",
                post(|h: HeaderMap, body:axum::body::Bytes| async move {
                    let body = String::from_utf8(body.to_vec()).unwrap();
                    let reply = if body.contains("third-question") && body.contains("resumed-ok") && body.contains("first-question") {
                        "third-ok"
                    } else if body.contains("second-question") && body.contains("first-question") && body.contains("agentcluster-ok") {
                        "resumed-ok"
                    } else {
                        "agentcluster-ok"
                    };
                    assert_eq!(h["authorization"], "Bearer local-test");
                    let data = [
                        json!({"type":"response.created","response":{"id":"resp_1"}}),
                        json!({"type":"response.output_item.done","item":{"id":"msg_1","type":"message","role":"assistant","content":[{"type":"output_text","text":reply}]}}),
                        json!({"type":"response.completed","response":{"id":"resp_1","status":"completed","usage":{"input_tokens":5,"output_tokens":2,"total_tokens":7}}}),
                    ]
                    .iter()
                    .map(|v| format!("event: {}\ndata: {v}\n\n", v["type"].as_str().unwrap()))
                    .collect::<String>();
                    ([("content-type", "text/event-stream")], data)
                }),
            );
            axum::serve(listener, app).await.unwrap()
        });
        let node = crate::support::SocketDir::create();
        let mut previous = None;
        for pass in 0..3 {
            let sandbox = crate::support::SocketDir::create();
            let home = sandbox.0.join("home");
            let tmp = sandbox.0.join("tmp");
            std::fs::create_dir(&home).unwrap();
            std::fs::create_dir(&tmp).unwrap();
            let home = home.canonicalize().unwrap();
            let path = home.join("rpc.sock");
            let (_sender, receiver) = watch::channel(false);
            let saved = Arc::new(Continuity::local(&node.0, &home, previous.as_deref()));
            let mut child = std::process::Command::new("codex")
                .current_dir(&home)
                .env("CODEX_HOME", &home)
                .env("TMPDIR", &tmp)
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
                persistent_session(
                    Session {
                        root: Path::new("/"),
                        path: &path,
                        cwd: home.to_str().unwrap(),
                        model: Some("gpt-5.2"),
                        model_provider: Some("cluster"),
                        bearer_token: None,
                        shared: false,
                        goal: ["first-question", "second-question", "third-question"][pass],
                    },
                    receiver,
                    Some(saved.clone()),
                    "test",
                ),
            )
            .await;
            let _ = child.kill();
            child.wait().unwrap();
            assert_eq!(
                response,
                Ok(Ok(
                    ["agentcluster-ok", "resumed-ok", "third-ok"][pass].into()
                ))
            );
            previous = Some(saved);
        }
    }
}
