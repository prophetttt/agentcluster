//! Environment API integration tests, with a mock container driver.
use agentcluster::{
    instance_runtime::{Provision, RuntimeDriver},
    node_api,
    resources::Limits,
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Value, json};
use std::{
    error::Error,
    fs,
    sync::{Arc, Mutex},
};
use tower_service::Service;

type RuntimeError = Box<dyn Error + Send + Sync>;

type Gate = (
    tokio::sync::oneshot::Sender<()>,
    std::sync::mpsc::Receiver<()>,
);
#[derive(Clone, Default)]
struct MockDriver {
    started: Arc<Mutex<Vec<String>>>,
    gate: Arc<Mutex<Option<Gate>>>,
}
impl RuntimeDriver for MockDriver {
    fn provision(&self, req: Provision, run_id: &str) -> Result<String, RuntimeError> {
        if let Some((entered, resume)) = self.gate.lock().unwrap().take() {
            let _ = entered.send(());
            resume.recv_timeout(std::time::Duration::from_secs(5))?;
        }
        self.started.lock().unwrap().push(run_id.to_owned());
        assert_eq!(req.environment.metadata.name, "test");
        Ok("/nix/store/test".into())
    }
    fn destroy(&self, _name: &str) -> Result<(), RuntimeError> {
        Ok(())
    }
    fn stop_service(&self, _name: &str, _unit: &str) -> Result<(), RuntimeError> {
        Ok(())
    }
    fn set_limits(&self, _name: &str, _limits: Limits) -> Result<(), RuntimeError> {
        Ok(())
    }
    fn spawn_stdio(
        &self,
        s: &agentcluster::instance_runtime::StdioProcess,
    ) -> std::io::Result<tokio::process::Child> {
        use std::process::Stdio;
        assert!(
            s.directory
                .starts_with(&format!("/workspace/out/{}/runs/", s.container))
        );
        assert_eq!(s.program, "ac-mcp-echo");
        assert_eq!(s.args, ["--stdio"]);
        // Only the test driver can spawn a local echo process.
        tokio::process::Command::new("cat")
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    }
}
async fn send(
    app: &mut Router,
    method: Method,
    uri: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, String, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = bearer {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    let req = match body {
        Some(v) => builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let resp = app.call(req).await.unwrap();
    let status = resp.status();
    let content_type = resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .unwrap()
        .to_vec();
    (status, content_type, bytes)
}

mod support;
async fn environment_fixture() -> (support::SocketDir, Router, MockDriver) {
    let tmp = support::SocketDir::create();
    let driver = MockDriver::default();
    let mut app = node_api::environment_router(
        &tmp.0.join("env.db"),
        "env-node".into(),
        Arc::new(driver.clone()),
        "manager".into(),
        node_api::NodeRuntimeOptions {
            instance_root: Some(tmp.0.clone()),
            ip_pool: Some("10.247.0.16/28".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let resp = send(
        &mut app,
        Method::PUT,
        "/internal/v1/workspaces/ws",
        Some("manager"),
        Some(json!({"tenantId":"tenant","epoch":1})),
    )
    .await;
    assert!(resp.0.is_success());
    (tmp, app, driver)
}

const ENV: &str = "/internal/v1/environments";
fn env_request(run: &str) -> Value {
    json!({"runId":run,"tenantId":"tenant","userId":"user","workspaceId":"ws","workspaceEpoch":1,"revisionId":"env1","ttlSeconds":120,
        "package":{"files":{"agent.nix":r#"{ pkgs, ... }: {
            schemaVersion = 2;
            metadata = { name = "test"; version = "1"; };
            software = with pkgs; [ jq ];
            stdioMcp = [ { name = "echo"; package = pkgs.coreutils; executable = "cat"; args = [ "--stdio" ]; } ];
        }"#}}})
}
async fn lease_environment(app: &mut Router, run: &str) -> Value {
    let (s, _, b) = send(
        app,
        Method::POST,
        ENV,
        Some("manager"),
        Some(env_request(run)),
    )
    .await;
    assert_eq!(s, StatusCode::CREATED, "{}", String::from_utf8_lossy(&b));
    serde_json::from_slice(&b).unwrap()
}

#[tokio::test]
async fn environment_profile_has_no_harness_or_model_credentials() {
    let (_tmp, mut app, driver) = environment_fixture().await;
    for route in [
        "executions",
        "executions/run/turn",
        "llm-credentials",
        "personal-blueprints",
        "jwks.json",
    ] {
        assert_eq!(
            send(
                &mut app,
                Method::GET,
                &format!("/internal/v1/{route}"),
                Some("manager"),
                None
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
    }
    let mut req = env_request("a");
    assert_eq!(
        send(&mut app, Method::POST, ENV, None, Some(req.clone()))
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    req["sessionId"] = json!("old");
    assert_eq!(
        send(&mut app, Method::POST, ENV, Some("manager"), Some(req))
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    for extra in [
        "skills = [];",
        "engine = {};",
        "llm.mode = \"gateway\";",
        "httpMcp = [];",
        "secrets = {};",
        "environment.API_KEY = \"dummy\";",
        "stdioMcp = [{name=\"x\"; url=\"https://example.org\";}];",
    ] {
        let mut bad = env_request("a");
        bad["package"]["files"]["agent.nix"] = json!(format!(
            "{{ pkgs, ... }}: {{ schemaVersion = 2; metadata = {{ name = \"bad\"; version = \"1\"; }}; {extra} }}"
        ));
        let status = send(&mut app, Method::POST, ENV, Some("manager"), Some(bad))
            .await
            .0;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{extra}");
    }
    let a = lease_environment(&mut app, "a").await;
    assert_eq!(a["stdioMcp"], json!(["echo"]));
    assert_eq!(
        send(
            &mut app,
            Method::POST,
            &format!("{ENV}/a/credential-actions"),
            Some("manager"),
            Some(json!({"action":"browser_fill","grantId":"grant_test","password":"dummy"}))
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let (code, _, bytes) = send(
        &mut app,
        Method::POST,
        &format!("{ENV}/a/credential-actions"),
        Some("manager"),
        Some(json!({"action":"sensitive-invalid-input","grantId":"grant_test"})),
    )
    .await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!String::from_utf8_lossy(&bytes).contains("sensitive-invalid-input"));
    let token = a["stdioToken"].as_str().unwrap();
    assert_eq!(
        send(
            &mut app,
            Method::DELETE,
            &format!("{ENV}/a"),
            Some(token),
            None
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(
            &mut app,
            Method::DELETE,
            &format!("{ENV}/a"),
            Some("manager"),
            None
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    let b = lease_environment(&mut app, "b").await;
    assert_ne!(a["instanceId"], b["instanceId"]);
    assert_ne!(a["stdioToken"], b["stdioToken"]);

    assert_eq!(*driver.started.lock().unwrap(), ["a", "b"]);
}
#[tokio::test]
#[ignore = "requires loopback sockets"]
async fn environment_websocket_scopes_and_roundtrips_stdio() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{
        client_async,
        tungstenite::{Error as WsError, Message, client::IntoClientRequest},
    };
    let (tmp, mut app, _driver) = environment_fixture().await;
    let a = lease_environment(&mut app, "a").await;
    let b = lease_environment(&mut app, "b").await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let service = app.clone();
    let server = tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    let connect = |tool: &str, lease: &Value| {
        let mut req = format!("ws://{addr}{ENV}/a/stdio/{tool}")
            .into_client_request()
            .unwrap();
        req.headers_mut().insert(
            "Authorization",
            format!("Bearer {}", lease["stdioToken"].as_str().unwrap())
                .parse()
                .unwrap(),
        );
        async move { client_async(req, tokio::net::TcpStream::connect(addr).await.unwrap()).await }
    };
    assert!(matches!(connect("echo",&b).await,Err(WsError::Http(r)) if r.status()==401));
    assert!(matches!(connect("missing",&a).await,Err(WsError::Http(r)) if r.status()==404));
    let (mut ws, _) = connect("echo", &a).await.unwrap();
    assert_eq!(
        send(
            &mut app,
            Method::POST,
            &format!("{ENV}/a/complete"),
            Some("manager"),
            None
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let line = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n";
    ws.send(Message::Binary(line.to_vec().into()))
        .await
        .unwrap();
    let frame = ws.next().await.unwrap().unwrap().into_data();
    assert_eq!(frame[0], 1);
    assert_eq!(&frame[1..], line);
    ws.send(Message::Text("eof".into())).await.unwrap();
    assert_eq!(
        ws.next().await.unwrap().unwrap().into_text().unwrap(),
        r#"{"exitCode":0}"#
    );
    // Exercise the actual Harness-side executable with multiple frames of binary data.
    let key = tmp.0.join("stdio.token");
    fs::write(&key, a["stdioToken"].as_str().unwrap()).unwrap();
    let mut cli = tokio::process::Command::new(env!("CARGO_BIN_EXE_agentcluster"))
        .args(["stdio", "a", "echo"])
        .env("AGENTCLUSTER_STDIO_ADDR", addr.to_string())
        .env("AGENTCLUSTER_STDIO_TOKEN_FILE", &key)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut pipe = cli.stdin.take().unwrap();
    let bytes = line.repeat(4096);
    let upload = async {
        use tokio::io::AsyncWriteExt;
        pipe.write_all(&bytes).await.unwrap();
        drop(pipe);
    };
    let (_, res) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(upload, cli.wait_with_output())
    })
    .await
    .unwrap();
    let output = res.unwrap();
    assert!(
        output.status.success(),
        "{:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout.len(), bytes.len());
    assert!(output.stdout == bytes);
    let (mut active, _) = connect("echo", &a).await.unwrap();
    active
        .send(Message::Binary(line.to_vec().into()))
        .await
        .unwrap();
    assert_eq!(
        &active.next().await.unwrap().unwrap().into_data()[1..],
        line
    );
    assert_eq!(
        send(
            &mut app,
            Method::DELETE,
            &format!("{ENV}/a"),
            Some("manager"),
            None
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    let ended = tokio::time::timeout(std::time::Duration::from_secs(3), active.next())
        .await
        .unwrap();
    assert!(matches!(
        ended,
        None | Some(Err(_)) | Some(Ok(Message::Close(_)))
    ));
    assert!(matches!(connect("echo",&a).await,Err(WsError::Http(r)) if r.status()==401));
    server.abort();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn environment_complete_publishes_only_artifacts_and_reclaims_scratch() {
    use std::os::unix::fs::PermissionsExt;
    let (tmp, mut app, _driver) = environment_fixture().await;
    let lease = lease_environment(&mut app, "publish").await;
    let db = rusqlite::Connection::open(tmp.0.join("env.db")).unwrap();
    let storage: String = db
        .query_row(
            "SELECT storage_key FROM local_workspaces WHERE workspace_id='ws'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let workspace = tmp.0.join("workspaces").join(storage);
    let scratch = tmp
        .0
        .join("workspace-outputs")
        .join(lease["instanceId"].as_str().unwrap());
    let out = scratch.join("runs/publish/artifacts");
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&out).unwrap();
    fs::write(out.join("visible.txt"), "published").unwrap();
    fs::write(out.join(".hidden.txt"), "unpublished").unwrap();
    fs::write(scratch.join("local"), "private").unwrap();
    let (code, _, _) = send(
        &mut app,
        Method::POST,
        &format!("{ENV}/publish/complete"),
        Some("manager"),
        None,
    )
    .await;
    assert_eq!(code, StatusCode::NO_CONTENT);
    let (code, _, bytes) = send(
        &mut app,
        Method::GET,
        &format!("{ENV}/publish"),
        Some("manager"),
        None,
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    let status: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status["outcome"], "succeeded");
    assert_eq!(status["artifacts"].as_array().unwrap().len(), 1);
    let relative = status["artifacts"][0]["path"]
        .as_str()
        .unwrap()
        .strip_prefix("/workspace/shared/")
        .unwrap();
    let result = workspace.join(relative);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while scratch.exists() {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(fs::read_to_string(&result).unwrap(), "published");
    assert_eq!(
        fs::metadata(&result).unwrap().permissions().mode() & 0o777,
        0o444
    );
}

#[tokio::test]
async fn reservation_enforces_epoch_immutable_revision_identity_and_drain() {
    let (_tmp, mut app, driver) = environment_fixture().await;
    let first = lease_environment(&mut app, "first").await;
    let second = lease_environment(&mut app, "second").await;
    assert_ne!(first["instanceId"], second["instanceId"]);
    assert_ne!(first["workDir"], second["workDir"]);
    for (key, value) in [
        ("runId", json!("first")),
        ("tenantId", json!("other")),
        ("workspaceEpoch", json!(2)),
    ] {
        let mut input = env_request("bad");
        input[key] = value;
        assert_eq!(
            send(&mut app, Method::POST, ENV, Some("manager"), Some(input))
                .await
                .0,
            StatusCode::CONFLICT
        );
    }
    let mut input = env_request("changed");
    let source = input["package"]["files"]["agent.nix"]
        .as_str()
        .unwrap()
        .replace("jq", "curl");
    input["package"]["files"]["agent.nix"] = json!(source);
    assert_eq!(
        send(&mut app, Method::POST, ENV, Some("manager"), Some(input))
            .await
            .0,
        StatusCode::CONFLICT
    );
    let (code, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/node/drain",
        Some("manager"),
        Some(json!({"draining":true})),
    )
    .await;
    assert!(code.is_success());
    assert_eq!(
        send(
            &mut app,
            Method::POST,
            ENV,
            Some("manager"),
            Some(env_request("next"))
        )
        .await
        .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(driver.started.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn cancel_during_provision_cannot_resurrect_lease() {
    let (tmp, mut app, driver) = environment_fixture().await;
    let (signal, entered) = tokio::sync::oneshot::channel();
    let (resume, gate) = std::sync::mpsc::channel();
    *driver.gate.lock().unwrap() = Some((signal, gate));
    let mut other = app.clone();
    let pending = tokio::spawn(async move {
        send(
            &mut other,
            Method::POST,
            ENV,
            Some("manager"),
            Some(env_request("pending")),
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(4), entered)
        .await
        .unwrap()
        .unwrap();
    let path = format!("{ENV}/pending");
    for _ in 0..2 {
        assert_eq!(
            send(&mut app, Method::DELETE, &path, Some("manager"), None)
                .await
                .0,
            StatusCode::NO_CONTENT
        );
    }
    resume.send(()).unwrap();
    let (code, _, response) = pending.await.unwrap();
    assert_eq!(code, StatusCode::CONFLICT);
    assert!(!String::from_utf8_lossy(&response).contains("stdioToken"));
    let db = rusqlite::Connection::open(tmp.0.join("env.db")).unwrap();
    let outcome: String = db
        .query_row(
            "SELECT outcome FROM executions WHERE run_id='pending'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(outcome, "cancelled");
    assert_eq!(
        db.query_row("SELECT count(*) FROM run_event_outbox", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn expired_and_interrupted_runs_emit_one_terminal_event_without_secrets() {
    use agentcluster::scheduler;
    let (tmp, mut app, _driver) = environment_fixture().await;
    let expired = lease_environment(&mut app, "expired").await;
    let running = lease_environment(&mut app, "running").await;
    drop(app);
    let db = agentcluster::migrations::open(&tmp.0.join("env.db")).unwrap();
    db.execute(
        "UPDATE executions SET deadline=unixepoch()-1 WHERE run_id='expired'",
        [],
    )
    .unwrap();
    scheduler::reap(&db).unwrap();
    scheduler::recover_on_startup(&db).unwrap();
    scheduler::recover_on_startup(&db).unwrap();
    scheduler::reap(&db).unwrap();
    assert_eq!(scheduler::retired_containers(&db).unwrap().len(), 2);
    for (lease, expected) in [(expired, "expired"), (running, "interrupted")] {
        let run = lease["runId"].as_str().unwrap();
        let status = scheduler::get_environment(&db, run).unwrap();
        assert_eq!(status.outcome.as_deref(), Some(expected));
        let (id, body): (String, String) = db
            .query_row(
                "SELECT event_id,payload_json FROM run_event_outbox WHERE run_id=?1",
                [run],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let event: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(event["eventId"], id);
        assert_eq!(event["outcome"], expected);
        assert!(!body.contains(lease["stdioToken"].as_str().unwrap()));
    }
    assert_eq!(
        db.query_row("SELECT count(*) FROM run_event_outbox", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        2
    );
}

#[tokio::test]
async fn callback_retry_preserves_event_identity() {
    use agentcluster::outbox::{OutboxHttpResponse, OutboxTransport, flush_run_events};
    struct Receiver(Arc<Mutex<Vec<Value>>>);
    impl OutboxTransport for Receiver {
        fn post_json<'a>(
            &'a self,
            url: &'a str,
            node: &'a str,
            body: &'a [u8],
        ) -> futures_util::future::BoxFuture<'a, Result<OutboxHttpResponse, String>> {
            Box::pin(async move {
                assert_eq!(url, "http://test/internal/v1/run-events");
                assert_eq!(node, "env-node");
                let mut seen = self.0.lock().unwrap();
                seen.push(serde_json::from_slice(body).unwrap());
                Ok(OutboxHttpResponse {
                    status: if seen.len() == 1 { 503 } else { 202 },
                    retry_after_secs: None,
                    body: vec![],
                })
            })
        }
    }
    let (tmp, mut app, _driver) = environment_fixture().await;
    lease_environment(&mut app, "cb").await;
    assert_eq!(
        send(
            &mut app,
            Method::DELETE,
            &format!("{ENV}/cb"),
            Some("manager"),
            None
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    let db = Mutex::new(rusqlite::Connection::open(tmp.0.join("env.db")).unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let transport: Arc<dyn OutboxTransport> = Arc::new(Receiver(seen.clone()));
    assert_eq!(flush_run_events(&db, &transport, "http://test").await, 0);
    db.lock()
        .unwrap()
        .execute("UPDATE run_event_outbox SET next_attempt_at=0", [])
        .unwrap();
    assert_eq!(flush_run_events(&db, &transport, "http://test").await, 1);
    assert_eq!(flush_run_events(&db, &transport, "http://test").await, 0);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0], seen[1]);
    assert_eq!(seen[0]["runId"], "cb");
}
