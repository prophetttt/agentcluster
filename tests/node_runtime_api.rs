//! In-process integration tests for the NixOS runtime node agent HTTP contract.
//! Exercises `axum::Router` directly via `tower_service::Service` without loopback sockets.
use agentcluster::{
    instance_runtime::{Provision, Running, RuntimeDriver},
    node_api,
    resources::Limits,
    run_token::{Jwks, NodeSigner, verify_with_jwk},
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    error::Error,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tower_service::Service;

type RuntimeError = Box<dyn Error + Send + Sync>;

#[derive(Default)]
struct MockState {
    provisioned: Vec<String>,
    destroyed: Vec<String>,
    delivered_tokens: HashMap<String, (String, String, String)>,
    removed_tokens: Vec<(String, String)>,
    limits_history: Vec<(String, Limits)>,
    fail_next_resize: bool,
}

#[derive(Clone, Default)]
struct MockDriver {
    state: Arc<Mutex<MockState>>,
}

impl RuntimeDriver for MockDriver {
    fn provision(&self, request: Provision) -> Result<Running, RuntimeError> {
        self.state
            .lock()
            .unwrap()
            .provisioned
            .push(request.name.clone());
        Ok(Running {
            name: request.name,
            system_path: "/nix/store/mock-system".into(),
        })
    }

    fn memory_current(&self, _name: &str) -> Result<i64, RuntimeError> {
        Ok(64 << 20)
    }

    fn set_limits(&self, name: &str, limits: Limits) -> Result<(), RuntimeError> {
        let mut st = self.state.lock().unwrap();
        if st.fail_next_resize {
            st.fail_next_resize = false;
            return Err("simulated systemd error".into());
        }
        st.limits_history.push((name.to_owned(), limits));
        Ok(())
    }

    fn destroy(&self, name: &str) -> Result<(), RuntimeError> {
        self.state.lock().unwrap().destroyed.push(name.to_owned());
        Ok(())
    }

    fn is_active(&self, _name: &str) -> bool {
        true
    }

    fn deliver_run_token(
        &self,
        name: &str,
        run_id: &str,
        token: &str,
        assigned_cidr: &str,
    ) -> Result<(), RuntimeError> {
        self.state.lock().unwrap().delivered_tokens.insert(
            run_id.to_owned(),
            (name.to_owned(), token.to_owned(), assigned_cidr.to_owned()),
        );
        Ok(())
    }

    fn remove_run_token(&self, name: &str, run_id: &str) -> Result<(), RuntimeError> {
        self.state
            .lock()
            .unwrap()
            .removed_tokens
            .push((name.to_owned(), run_id.to_owned()));
        Ok(())
    }

    fn start_codex(&self, _name: &str, _run: &str) -> Result<PathBuf, RuntimeError> {
        Err("codex mock not started".into())
    }

    fn codex_exit(&self, _name: &str, _run: &str) -> Option<&'static str> {
        None
    }

    fn stop_codex(&self, _name: &str, _run: &str) -> Result<(), RuntimeError> {
        Ok(())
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

fn sample_package(port: u16) -> Value {
    json!({
        "files": {
            "agent.nix": format!(r#"{{ pkgs, ... }}: {{
  schemaVersion = 1;
  metadata = {{ name = "runtime-agent"; version = "1.0.0"; }};
  engine = {{ type = "codex"; package = pkgs.codex; executable = "codex"; }};
  network = {{ mode = "bridge"; ports = [ {{ name = "web"; default = {port}; protocol = "tcp"; environment = "PORT"; editable = true; }} ]; }};
}}"#)
        }
    })
}

#[tokio::test]
async fn node_agent_workspace_jwt_reuse_resize_drain_and_purge() {
    let dir = std::env::temp_dir().join(format!("ac-node-api-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("node.sqlite3");
    let key_path = dir.join("node.key");
    let signer = NodeSigner::load_or_generate("nixos-01".into(), &key_path).unwrap();
    let driver = MockDriver::default();
    let token = "node-secret-token";
    let mut app = node_api::router_with_driver(
        &db_path,
        signer,
        Arc::new(driver.clone()),
        token.into(),
        false,
        Some("10.247.0.16/28".into()),
        Some(dir.clone()),
    )
    .unwrap();

    // 1. Public healthz & JWKS; protected routes return 401 application/problem+json.
    let (status, _, _) = send(&mut app, Method::GET, "/healthz", None, None).await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, body) = send(&mut app, Method::GET, "/internal/v1/jwks.json", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let jwks: Jwks = serde_json::from_slice(&body).unwrap();
    assert_eq!(jwks.keys.len(), 1);
    assert_eq!(jwks.keys[0].kid, "nixos-01");
    assert_eq!(jwks.keys[0].kty, "OKP");
    assert_eq!(jwks.keys[0].crv, "Ed25519");

    let (status, ct, body) = send(&mut app, Method::GET, "/internal/v1/node", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(ct, "application/problem+json");
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["code"],
        "unauthenticated"
    );

    // 2. Register workspace at epoch 2; stale epoch 1 rejected.
    let (status, _, body) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/workspaces/ws_alice",
        Some(token),
        Some(json!({ "tenantId": "ten_alice", "epoch": 2, "diskQuotaBytes": 1073741824 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ws: Value = serde_json::from_slice(&body).unwrap();
    let storage_key = ws["storageKey"].as_str().unwrap().to_owned();
    let ws_dir = dir.join("workspaces").join(&storage_key);
    fs::create_dir_all(&ws_dir).unwrap();
    fs::write(ws_dir.join("hello.txt"), "persist").unwrap();

    let (status, _, body) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/workspaces/ws_alice",
        Some(token),
        Some(json!({ "tenantId": "ten_alice", "epoch": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["code"],
        "stale_epoch"
    );

    // 3. Cache revision and start execution; verify Ed25519 Run JWT using JWKS.
    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/revisions/rev_dev_1",
        Some(token),
        Some(json!({ "package": sample_package(8080) })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/internal/v1/executions",
        Some(token),
        Some(json!({
            "runId": "run_001",
            "tenantId": "ten_alice",
            "workspaceId": "ws_alice",
            "workspaceEpoch": 2,
            "revisionId": "rev_dev_1",
            "poolKey": "dev",
            "ttlSeconds": 600,
            "userId": "usr_alice",
            "taskId": "tsk_1",
            "agentId": "agt_dev",
            "blueprintKey": "bp_dev",
            "sourceId": "openai-main"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let lease: Value = serde_json::from_slice(&body).unwrap();
    assert!(
        lease.get("token").is_none(),
        "raw JWT must never appear in HTTP response"
    );
    let inst_id = lease["instanceId"].as_str().unwrap().to_owned();
    let cname = lease["containerName"].as_str().unwrap().to_owned();

    let (delivered_name, jwt, cidr) = driver
        .state
        .lock()
        .unwrap()
        .delivered_tokens
        .get("run_001")
        .cloned()
        .expect("token delivered to container");
    assert_eq!(delivered_name, cname);
    assert_eq!(cidr, lease["assignedCidr"].as_str().unwrap());

    let claims = verify_with_jwk(&jwks.keys[0], &jwt, agentcluster::ids::now_secs()).unwrap();
    assert_eq!(claims.node_id, "nixos-01");
    assert_eq!(claims.tenant_id, "ten_alice");
    assert_eq!(claims.workspace_id, "ws_alice");
    assert_eq!(claims.workspace_epoch, 2);
    assert_eq!(claims.instance_id, inst_id);
    assert_eq!(claims.run_id, "run_001");
    assert_eq!(claims.user_id.as_deref(), Some("usr_alice"));
    assert_eq!(claims.source_id.as_deref(), Some("openai-main"));

    // 4. Port conflict on another pool for the same tenant.
    let (status, _, _) = send(
        &mut app,
        Method::POST,
        "/internal/v1/executions",
        Some(token),
        Some(json!({
            "runId": "run_conflict",
            "tenantId": "ten_alice",
            "workspaceId": "ws_alice",
            "workspaceEpoch": 2,
            "revisionId": "rev_dev_1",
            "poolKey": "other-pool",
            "ttlSeconds": 600
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // 5. Resize cgroup limits (simulate one failure then retry cleanly).
    driver.state.lock().unwrap().fail_next_resize = true;
    let resize_uri = format!("/internal/v1/tenants/ten_alice/instances/{inst_id}/resources");
    let new_limits =
        json!({ "cpuPercent": 150, "memoryBytes": 768 * 1024 * 1024, "tasksMax": 256 });
    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        &resize_uri,
        Some(token),
        Some(new_limits.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        &resize_uri,
        Some(token),
        Some(new_limits),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // 6. Drain blocks new executions while allowing reads/cancels.
    let (status, _, body) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/node/drain",
        Some(token),
        Some(json!({ "draining": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["draining"],
        true
    );

    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/internal/v1/executions",
        Some(token),
        Some(json!({
            "runId": "run_while_drain",
            "tenantId": "ten_alice",
            "workspaceId": "ws_alice",
            "workspaceEpoch": 2,
            "revisionId": "rev_dev_1",
            "ttlSeconds": 600
        })),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["code"],
        "node_draining"
    );

    // Cancel execution and verify workspace cannot be deleted while container is running.
    let (status, _, _) = send(
        &mut app,
        Method::DELETE,
        "/internal/v1/executions/run_001",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, _, _) = send(
        &mut app,
        Method::DELETE,
        "/internal/v1/workspaces/ws_alice",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Retire idle instance immediately and confirm workspace deletion purges disk directory.
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/internal/v1/instances/retire",
        Some(token),
        Some(json!({ "tenantId": "ten_alice" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["retiredCount"],
        1
    );
    assert!(driver.state.lock().unwrap().destroyed.contains(&cname));

    let (status, _, _) = send(
        &mut app,
        Method::DELETE,
        "/internal/v1/workspaces/ws_alice",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!ws_dir.exists(), "workspace directory should be purged");

    let _ = fs::remove_dir_all(&dir);
}
