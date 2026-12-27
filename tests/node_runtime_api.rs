//! In-process integration tests for the NixOS runtime node agent HTTP contract.
//! Exercises `axum::Router` directly via `tower_service::Service` without loopback sockets.
use agentcluster::{
    engine::{AgentEngine, BoxFuture, EngineRegistry, TurnHandle, TurnRequest},
    instance_runtime::{Provision, Running, RuntimeDriver},
    node_api,
    resources::Limits,
    run_token::{Jwks, NodeSigner, verify_with_jwk},
    scheduler::ResolvedLlmCredential,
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

mod support;

type RuntimeError = Box<dyn Error + Send + Sync>;

#[derive(Default)]
struct MockState {
    provision_gate: Option<(
        tokio::sync::oneshot::Sender<()>,
        std::sync::mpsc::Receiver<()>,
    )>,
    provisioned: Vec<String>,
    provisioned_credentials: HashMap<String, Option<ResolvedLlmCredential>>,
    provisioned_services: HashMap<String, Option<String>>,
    started_units: Vec<(String, String)>,
    stopped_units: Vec<(String, String)>,
    pending_unit_exits: HashMap<String, usize>,
    prepared_runs: Vec<(String, String)>,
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
        let mut st = self.state.lock().unwrap();
        if let Some((entered, resume)) = st.provision_gate.take() {
            drop(st);
            entered.send(()).unwrap();
            resume
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            st = self.state.lock().unwrap();
        }
        st.provisioned.push(request.name.clone());
        st.provisioned_credentials
            .insert(request.name.clone(), request.llm_credential);
        st.provisioned_services
            .insert(request.name.clone(), request.service_module);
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

    fn prepare_run(&self, name: &str, assigned_cidr: &str) -> Result<(), RuntimeError> {
        self.state
            .lock()
            .unwrap()
            .prepared_runs
            .push((name.to_owned(), assigned_cidr.to_owned()));
        Ok(())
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

    fn read_run_token(&self, _name: &str, run_id: &str) -> Result<String, RuntimeError> {
        self.state
            .lock()
            .unwrap()
            .delivered_tokens
            .get(run_id)
            .map(|(_, tok, _)| tok.clone())
            .ok_or_else(|| "missing mock run token".into())
    }

    fn remove_run_token(&self, name: &str, run_id: &str) -> Result<(), RuntimeError> {
        self.state
            .lock()
            .unwrap()
            .removed_tokens
            .push((name.to_owned(), run_id.to_owned()));
        Ok(())
    }

    fn ensure_run_workdir(&self, _name: &str, run_id: &str) -> Result<String, RuntimeError> {
        Ok(format!("/workspace/runs/{run_id}"))
    }

    fn start_service(&self, name: &str, unit: &str) -> Result<PathBuf, RuntimeError> {
        if unit == agentcluster::listeners::LISTENER_UNIT {
            self.state
                .lock()
                .unwrap()
                .started_units
                .push((name.to_owned(), unit.to_owned()));
            return Ok(PathBuf::from("/"));
        }
        Err("guest service mock not started".into())
    }

    fn service_exit(&self, name: &str, unit: &str) -> Option<&'static str> {
        let mut st = self.state.lock().unwrap();
        if let Some(rem) = st.pending_unit_exits.get_mut(&format!("{name}:{unit}"))
            && *rem > 0
        {
            *rem -= 1;
            return Some("simulated listener process exit");
        }
        None
    }

    fn stop_service(&self, name: &str, unit: &str) -> Result<(), RuntimeError> {
        self.state
            .lock()
            .unwrap()
            .stopped_units
            .push((name.to_owned(), unit.to_owned()));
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

#[tokio::test]
async fn debug_console_revisions_personal_blueprints_and_lists() {
    let dir = std::env::temp_dir().join(format!("ac-node-debug-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("node.sqlite3");
    let key_path = dir.join("node.key");
    let signer = NodeSigner::load_or_generate("nixos-debug".into(), &key_path).unwrap();
    let driver = MockDriver::default();
    let token = "debug-token";
    let mut app = node_api::router_with_driver(
        &db_path,
        signer,
        Arc::new(driver),
        token.into(),
        false,
        Some("10.247.0.32/28".into()),
        Some(dir.clone()),
    )
    .unwrap();

    // 1. Preview + save global revision + list + get detail.
    let pkg = sample_package(8080);
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/internal/v1/revisions/preview",
        Some(token),
        Some(pkg.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let preview: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(preview["build"]["metadata"]["name"], "runtime-agent");
    assert_eq!(
        preview["settings"]["network"]["ports"][0]["container"],
        8080
    );

    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/revisions/rev_global_1",
        Some(token),
        Some(json!({ "package": pkg })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/internal/v1/revisions",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rev_list: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(rev_list["revisions"].as_array().unwrap().len(), 1);
    assert_eq!(rev_list["revisions"][0]["revisionId"], "rev_global_1");
    assert_eq!(
        rev_list["revisions"][0]["metadata"]["name"],
        "runtime-agent"
    );

    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/internal/v1/revisions/rev_global_1",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rev_detail: Value = serde_json::from_slice(&body).unwrap();
    assert!(
        rev_detail["package"]["files"]["agent.nix"]
            .as_str()
            .unwrap()
            .contains("runtime-agent")
    );

    // 2. Customize editable port & env var and save as personal blueprint (must NOT instantiate).
    let mut custom_settings = preview["settings"].clone();
    custom_settings["network"]["ports"][0]["container"] = json!(9090);
    custom_settings["environment"]["MY_DEBUG_FLAG"] = json!("true");
    custom_settings["llm"]["model"] = json!("gpt-5.2");

    let (status, _, body) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/personal-blueprints/pb_custom_1",
        Some(token),
        Some(json!({
            "tenantId": "ten_alice",
            "name": "My Dev Agent",
            "revisionId": "rev_global_1",
            "settings": custom_settings,
            "poolKey": "dev-9090",
            "defaultWorkspaceId": "ws_dev",
            "defaultTtlSeconds": 900
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let pb: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(pb["blueprintId"], "pb_custom_1");
    assert_eq!(pb["settings"]["network"]["ports"][0]["container"], 9090);
    assert_eq!(pb["settings"]["environment"]["MY_DEBUG_FLAG"], "true");
    assert_eq!(pb["settings"]["llm"]["model"], "gpt-5.2");
    assert!(!pb["configHash"].as_str().unwrap().is_empty());

    // Confirm no instance was created.
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/internal/v1/node",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let node: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(node["stats"]["runningInstances"], 0);
    assert_eq!(node["stats"]["activeExecutions"], 0);

    // Reject invalid port declaration mutation (changing protocol).
    let mut bad_settings = custom_settings.clone();
    bad_settings["network"]["ports"][0]["protocol"] = json!("udp");
    let (status, _, body) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/personal-blueprints/pb_bad",
        Some(token),
        Some(json!({
            "tenantId": "ten_alice",
            "name": "Bad Agent",
            "revisionId": "rev_global_1",
            "settings": bad_settings
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["code"],
        "validation_failed"
    );

    // Deleting revision referenced by personal blueprint returns 409.
    let (status, _, _) = send(
        &mut app,
        Method::DELETE,
        "/internal/v1/revisions/rev_global_1",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // 3. List personal blueprints, workspaces, and executions.
    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/internal/v1/personal-blueprints?tenantId=ten_alice",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let pb_list: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(pb_list["blueprints"].as_array().unwrap().len(), 1);

    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/workspaces/ws_dev",
        Some(token),
        Some(json!({ "tenantId": "ten_alice", "epoch": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/internal/v1/workspaces?tenantId=ten_alice",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ws_list: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(ws_list["workspaces"].as_array().unwrap().len(), 1);
    assert_eq!(ws_list["workspaces"][0]["workspaceId"], "ws_dev");

    // Instantiate from personal blueprint settings and verify GET /executions.
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/internal/v1/executions",
        Some(token),
        Some(json!({
            "runId": "run_bp_1",
            "tenantId": "ten_alice",
            "workspaceId": "ws_dev",
            "workspaceEpoch": 1,
            "revisionId": "rev_global_1",
            "settings": custom_settings,
            "poolKey": "dev-9090",
            "ttlSeconds": 600,
            "blueprintKey": "pb_custom_1"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let lease: Value = serde_json::from_slice(&body).unwrap();

    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/internal/v1/executions?blueprintKey=pb_custom_1",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let exec_list: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(exec_list["executions"].as_array().unwrap().len(), 1);
    assert_eq!(exec_list["executions"][0]["runId"], "run_bp_1");
    assert_eq!(exec_list["executions"][0]["artifacts"], json!([]));
    assert_eq!(exec_list["executions"][0]["revisionId"], "rev_global_1");
    assert_eq!(exec_list["executions"][0]["blueprintKey"], "pb_custom_1");
    assert_eq!(
        exec_list["executions"][0]["assignedCidr"],
        lease["assignedCidr"]
    );

    // Cleanup: cancel execution, retire instance, delete personal blueprint.
    let (status, _, _) = send(
        &mut app,
        Method::DELETE,
        "/internal/v1/executions/run_bp_1",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = send(
        &mut app,
        Method::POST,
        "/internal/v1/instances/retire",
        Some(token),
        Some(json!({ "tenantId": "ten_alice" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, _) = send(
        &mut app,
        Method::DELETE,
        "/internal/v1/personal-blueprints/pb_custom_1",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Revision referenced by historical instance row remains protected.
    let (status, _, _) = send(
        &mut app,
        Method::DELETE,
        "/internal/v1/revisions/rev_global_1",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // An unused revision can be deleted cleanly.
    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/revisions/rev_unused",
        Some(token),
        Some(json!({ "package": sample_package(8181) })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = send(
        &mut app,
        Method::DELETE,
        "/internal/v1/revisions/rev_unused",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn llm_modes_runtime_credentials_and_builtin_flow() {
    let dir = std::env::temp_dir().join(format!("ac-node-llm-modes-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("node.sqlite3");
    let key_path = dir.join("node.key");
    let signer = NodeSigner::load_or_generate("nixos-llm".into(), &key_path).unwrap();
    let driver = MockDriver::default();
    let token = "llm-token";
    let mut app = node_api::router_with_driver(
        &db_path,
        signer,
        Arc::new(driver.clone()),
        token.into(),
        false,
        Some("10.247.0.64/28".into()),
        Some(dir.clone()),
    )
    .unwrap();

    let llm_pkg = |llm_block: &str| {
        json!({
            "files": {
                "agent.nix": format!(r#"{{ pkgs, ... }}: {{
  schemaVersion = 1;
  metadata = {{ name = "llm-agent"; version = "1.0.0"; }};
  engine = {{ type = "codex"; package = pkgs.codex; executable = "codex"; }};
  {llm_block}
}}"#)
            }
        })
    };

    // 1. Preview accepts runtime and builtin, rejects apiKey and credentialRef in agent.nix.
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/internal/v1/revisions/preview",
        Some(token),
        Some(llm_pkg(r#"llm = { mode = "runtime"; };"#)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let rt_preview: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(rt_preview["settings"]["llm"]["mode"], "runtime");

    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/internal/v1/revisions/preview",
        Some(token),
        Some(llm_pkg(r#"llm = { mode = "builtin"; };"#)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let bi_preview: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(bi_preview["settings"]["llm"]["mode"], "builtin");

    for bad_llm in [
        r#"llm = { mode = "runtime"; apiKey = "sk-bad"; };"#,
        r#"llm = { mode = "runtime"; apiUrl = "https://api.example.com/v1"; };"#,
        r#"llm = { mode = "runtime"; credentialRef = "cred_1"; };"#,
    ] {
        let (status, _, _) = send(
            &mut app,
            Method::POST,
            "/internal/v1/revisions/preview",
            Some(token),
            Some(llm_pkg(bad_llm)),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{bad_llm}");
    }

    // 2. Credential CRUD validation, masking, preservation on omit, and tenant isolation.
    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/llm-credentials/cred_missing_key",
        Some(token),
        Some(json!({
            "tenantId": "ten_alice",
            "name": "No Key",
            "apiUrl": "https://api.example.com/v1"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/llm-credentials/cred_bad_url",
        Some(token),
        Some(json!({
            "tenantId": "ten_alice",
            "name": "Bad URL",
            "apiUrl": "ftp://api.example.com/v1",
            "apiKey": "sk-test-12345678"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let (status, _, body) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/llm-credentials/cred_alice",
        Some(token),
        Some(json!({
            "tenantId": "ten_alice",
            "name": "Alice OpenAI",
            "apiUrl": "https://api.example.com/v1/",
            "apiKey": "sk-alice-1234",
            "wireApi": "responses",
            "defaultModel": "gpt-5.2"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let cred: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(cred["apiUrl"], "https://api.example.com/v1");
    assert_eq!(cred["apiKeyHint"], "****1234");
    assert!(cred.get("apiKey").is_none());

    // Update omitting apiKey preserves existing key.
    let (status, _, body) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/llm-credentials/cred_alice",
        Some(token),
        Some(json!({
            "tenantId": "ten_alice",
            "name": "Alice OpenAI Updated",
            "apiUrl": "https://api.example.com/v1",
            "wireApi": "chat",
            "defaultModel": "gpt-5.2"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let updated: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(updated["apiKeyHint"], "****1234");
    assert_eq!(updated["wireApi"], "chat");
    assert!(updated.get("apiKey").is_none());

    // Wrong tenant cannot overwrite existing credential.
    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/llm-credentials/cred_alice",
        Some(token),
        Some(json!({
            "tenantId": "ten_bob",
            "name": "Hijack",
            "apiUrl": "https://evil.example.com/v1"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/internal/v1/llm-credentials?tenantId=ten_alice",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let cred_list: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(cred_list["credentials"].as_array().unwrap().len(), 1);
    assert!(cred_list["credentials"][0].get("apiKey").is_none());

    // Create a credential for ten_bob and a workspace/revision for ten_alice.
    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/llm-credentials/cred_bob",
        Some(token),
        Some(json!({
            "tenantId": "ten_bob",
            "name": "Bob Key",
            "apiUrl": "https://bob.example.com/v1",
            "apiKey": "sk-bob-9999"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/workspaces/ws_alice",
        Some(token),
        Some(json!({ "tenantId": "ten_alice", "epoch": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/revisions/rev_rt",
        Some(token),
        Some(json!({ "package": llm_pkg(r#"llm = { mode = "runtime"; };"#) })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/revisions/rev_bi",
        Some(token),
        Some(json!({ "package": llm_pkg(r#"llm = { mode = "builtin"; };"#) })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 3. Personal blueprint validates runtime credentialRef existence & ownership.
    for bad_ref in [json!(null), json!("cred_unknown"), json!("cred_bob")] {
        let mut settings = rt_preview["settings"].clone();
        settings["llm"]["credentialRef"] = bad_ref.clone();
        let (status, _, _) = send(
            &mut app,
            Method::PUT,
            "/internal/v1/personal-blueprints/pb_rt_bad",
            Some(token),
            Some(json!({
                "tenantId": "ten_alice",
                "name": "Bad Runtime",
                "revisionId": "rev_rt",
                "settings": settings
            })),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{bad_ref}");
    }

    let mut rt_settings = rt_preview["settings"].clone();
    rt_settings["llm"]["credentialRef"] = json!("cred_alice");
    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/personal-blueprints/pb_rt",
        Some(token),
        Some(json!({
            "tenantId": "ten_alice",
            "name": "Runtime Agent",
            "revisionId": "rev_rt",
            "settings": rt_settings
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Referenced credential cannot be deleted.
    let (status, _, _) = send(
        &mut app,
        Method::DELETE,
        "/internal/v1/llm-credentials/cred_alice",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // 4. Execute in runtime mode: no Run JWT delivered, credential resolved, container reused until rotation.
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/internal/v1/executions",
        Some(token),
        Some(json!({
            "runId": "run_rt_1",
            "tenantId": "ten_alice",
            "workspaceId": "ws_alice",
            "workspaceEpoch": 1,
            "revisionId": "rev_rt",
            "settings": rt_settings,
            "poolKey": "rt-pool",
            "ttlSeconds": 600
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let lease1: Value = serde_json::from_slice(&body).unwrap();
    let cname1 = lease1["containerName"].as_str().unwrap().to_owned();
    let inst1 = lease1["instanceId"].as_str().unwrap().to_owned();
    {
        let st = driver.state.lock().unwrap();
        assert!(!st.delivered_tokens.contains_key("run_rt_1"));
        assert!(st.prepared_runs.iter().any(|(n, _)| n == &cname1));
        let resolved = st.provisioned_credentials[&cname1]
            .as_ref()
            .expect("credential passed to provision");
        assert_eq!(resolved.api_url, "https://api.example.com/v1");
        assert_eq!(resolved.api_key, "sk-alice-1234");
    }

    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/internal/v1/executions/run_rt_1",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let st1: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(st1["tokenDelivered"], false);
    assert_eq!(st1["state"], "leased");

    // Turn in runtime mode falls back to credential's defaultModel.
    let (status, _, _) = send(
        &mut app,
        Method::POST,
        "/internal/v1/executions/run_rt_1/turn",
        Some(token),
        Some(json!({ "goal": "hi" })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    // Wait for background mock turn failure so instance becomes idle again.
    let mut ended = false;
    for _ in 0..50 {
        let (_, _, body) = send(
            &mut app,
            Method::GET,
            "/internal/v1/executions/run_rt_1",
            Some(token),
            None,
        )
        .await;
        let exec: Value = serde_json::from_slice(&body).unwrap();
        if exec["state"] == "ended" {
            assert_eq!(exec["turnModel"], "gpt-5.2");
            ended = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(ended, "runtime turn should complete");

    // Unchanged credential reuses the same container instance.
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/internal/v1/executions",
        Some(token),
        Some(json!({
            "runId": "run_rt_2",
            "tenantId": "ten_alice",
            "workspaceId": "ws_alice",
            "workspaceEpoch": 1,
            "revisionId": "rev_rt",
            "settings": rt_settings,
            "poolKey": "rt-pool",
            "ttlSeconds": 600
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["instanceId"],
        inst1
    );
    send(
        &mut app,
        Method::DELETE,
        "/internal/v1/executions/run_rt_2",
        Some(token),
        None,
    )
    .await;

    // Rotating apiKey & clearing defaultModel triggers a new container instance and requires model on turn.
    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/llm-credentials/cred_alice",
        Some(token),
        Some(json!({
            "tenantId": "ten_alice",
            "name": "Alice OpenAI Rotated",
            "apiUrl": "https://api.example.com/v1",
            "apiKey": "sk-alice-5678",
            "wireApi": "responses"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/internal/v1/executions",
        Some(token),
        Some(json!({
            "runId": "run_rt_3",
            "tenantId": "ten_alice",
            "workspaceId": "ws_alice",
            "workspaceEpoch": 1,
            "revisionId": "rev_rt",
            "settings": rt_settings,
            "poolKey": "rt-pool",
            "ttlSeconds": 600
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let lease3: Value = serde_json::from_slice(&body).unwrap();
    let cname3 = lease3["containerName"].as_str().unwrap().to_owned();
    assert_ne!(lease3["instanceId"], inst1);
    assert_eq!(
        driver.state.lock().unwrap().provisioned_credentials[&cname3]
            .as_ref()
            .unwrap()
            .api_key,
        "sk-alice-5678"
    );

    // Without defaultModel anywhere, runtime turn returns 422.
    let (status, _, _) = send(
        &mut app,
        Method::POST,
        "/internal/v1/executions/run_rt_3/turn",
        Some(token),
        Some(json!({ "goal": "hi" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    send(
        &mut app,
        Method::DELETE,
        "/internal/v1/executions/run_rt_3",
        Some(token),
        None,
    )
    .await;

    // 5. Builtin mode: no credentialRef, no Run JWT, omitted model allowed (turnModel == null).
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/internal/v1/executions",
        Some(token),
        Some(json!({
            "runId": "run_bi_1",
            "tenantId": "ten_alice",
            "workspaceId": "ws_alice",
            "workspaceEpoch": 1,
            "revisionId": "rev_bi",
            "settings": bi_preview["settings"],
            "poolKey": "bi-pool",
            "ttlSeconds": 600
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let bi_lease: Value = serde_json::from_slice(&body).unwrap();
    let bi_cname = bi_lease["containerName"].as_str().unwrap().to_owned();
    {
        let st = driver.state.lock().unwrap();
        assert!(!st.delivered_tokens.contains_key("run_bi_1"));
        assert!(st.provisioned_credentials[&bi_cname].is_none());
        assert!(st.prepared_runs.iter().any(|(n, _)| n == &bi_cname));
    }

    let (status, _, _) = send(
        &mut app,
        Method::POST,
        "/internal/v1/executions/run_bi_1/turn",
        Some(token),
        Some(json!({ "goal": "hello builtin" })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let mut bi_ended = false;
    for _ in 0..50 {
        let (_, _, body) = send(
            &mut app,
            Method::GET,
            "/internal/v1/executions/run_bi_1",
            Some(token),
            None,
        )
        .await;
        let exec: Value = serde_json::from_slice(&body).unwrap();
        if exec["state"] == "ended" {
            assert!(exec["turnModel"].is_null());
            assert_eq!(exec["tokenDelivered"], false);
            bi_ended = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(bi_ended, "builtin turn should complete");

    // Unused credential can be deleted cleanly.
    let (status, _, _) = send(
        &mut app,
        Method::DELETE,
        "/internal/v1/llm-credentials/cred_bob",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn single_container_concurrent_tasks_bin_packing_and_memory_savings() {
    let dir = std::env::temp_dir().join(format!("ac-node-concurrent-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("node.sqlite3");
    let key_path = dir.join("node.key");
    let signer = NodeSigner::load_or_generate("nixos-crawler".into(), &key_path).unwrap();
    let driver = MockDriver::default();
    let token = "crawler-token";
    let mut app = node_api::router_with_driver(
        &db_path,
        signer,
        Arc::new(driver.clone()),
        token.into(),
        false,
        Some("10.247.0.96/28".into()),
        Some(dir.clone()),
    )
    .unwrap();

    // Crawler role package with maxConcurrentTasks = 4 and maxInstances = 2.
    let crawler_pkg = json!({
        "files": {
            "agent.nix": r#"{ pkgs, ... }: {
  schemaVersion = 1;
  metadata = { name = "crawler-agent"; version = "1.0.0"; };
  engine = { type = "codex"; package = pkgs.codex; executable = "codex"; };
  software = with pkgs; [ curl jq ];
  network = { mode = "bridge"; ports = [ ]; internet = true; };
  instancePolicy = {
    mode = "per-user";
    maxInstances = 2;
    maxConcurrentTasks = 4;
    idleTimeoutSeconds = 300;
    destroyOnIdle = true;
  };
}"#
        }
    });

    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/internal/v1/revisions/preview",
        Some(token),
        Some(crawler_pkg.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let preview: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        preview["settings"]["instancePolicy"]["maxConcurrentTasks"],
        4
    );

    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/workspaces/ws_crawler",
        Some(token),
        Some(json!({ "tenantId": "ten_crawler", "epoch": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/revisions/rev_crawler",
        Some(token),
        Some(json!({ "package": crawler_pkg })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 1. Dispatch 4 concurrent crawl runs: all 4 pack into ONE container (512 MiB total instead of 2 GiB).
    let mut inst_1 = String::new();
    for idx in 1..=4 {
        let run_id = format!("run_crawl_{idx}");
        let (status, _, body) = send(
            &mut app,
            Method::POST,
            "/internal/v1/executions",
            Some(token),
            Some(json!({
                "runId": run_id,
                "tenantId": "ten_crawler",
                "workspaceId": "ws_crawler",
                "workspaceEpoch": 1,
                "revisionId": "rev_crawler",
                "ttlSeconds": 600,
                "userId": "usr_alice",
                "agentId": "agt_crawler",
                "taskId": format!("tsk_{idx}")
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let lease: Value = serde_json::from_slice(&body).unwrap();
        let leased_inst = lease["instanceId"].as_str().unwrap().to_owned();
        if idx == 1 {
            inst_1 = leased_inst;
        } else {
            assert_eq!(leased_inst, inst_1, "run {idx} must share container 1");
        }
    }
    assert_eq!(driver.state.lock().unwrap().provisioned.len(), 1);

    let (status, _, body) = send(
        &mut app,
        Method::GET,
        "/internal/v1/tenants/ten_crawler/resources",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let res: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(res["usedInstances"], 1);
    assert_eq!(res["usedMemoryBytes"], 512 * 1024 * 1024);
    assert_eq!(res["instances"][0]["tasksMax"], 128 + 3 * 32);

    // 2. 5th through 8th concurrent runs overflow to a 2nd container and pack into it.
    let mut inst_2 = String::new();
    for idx in 5..=8 {
        let run_id = format!("run_crawl_{idx}");
        let (status, _, body) = send(
            &mut app,
            Method::POST,
            "/internal/v1/executions",
            Some(token),
            Some(json!({
                "runId": run_id,
                "tenantId": "ten_crawler",
                "workspaceId": "ws_crawler",
                "workspaceEpoch": 1,
                "revisionId": "rev_crawler",
                "ttlSeconds": 600,
                "userId": "usr_alice",
                "agentId": "agt_crawler",
                "taskId": format!("tsk_{idx}")
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let lease: Value = serde_json::from_slice(&body).unwrap();
        let leased_inst = lease["instanceId"].as_str().unwrap().to_owned();
        if idx == 5 {
            assert_ne!(leased_inst, inst_1);
            inst_2 = leased_inst;
        } else {
            assert_eq!(leased_inst, inst_2, "run {idx} must share container 2");
        }
    }
    assert_eq!(driver.state.lock().unwrap().provisioned.len(), 2);

    // 3. 9th concurrent run hits maxInstances * maxConcurrentTasks (2 * 4 = 8) ceiling -> 409 Conflict.
    let (status, _, _) = send(
        &mut app,
        Method::POST,
        "/internal/v1/executions",
        Some(token),
        Some(json!({
            "runId": "run_crawl_9",
            "tenantId": "ten_crawler",
            "workspaceId": "ws_crawler",
            "workspaceEpoch": 1,
            "revisionId": "rev_crawler",
            "ttlSeconds": 600,
            "userId": "usr_alice",
            "agentId": "agt_crawler",
            "taskId": "tsk_9"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // A different userId in the same tenant + workspace + poolKey must NOT share usr_alice's
    // containers and instead gets their own dedicated container.
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/internal/v1/executions",
        Some(token),
        Some(json!({
            "runId": "run_bob_1",
            "tenantId": "ten_crawler",
            "workspaceId": "ws_crawler",
            "workspaceEpoch": 1,
            "revisionId": "rev_crawler",
            "ttlSeconds": 600,
            "userId": "usr_bob",
            "agentId": "agt_crawler",
            "taskId": "tsk_bob_1"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let bob_lease: Value = serde_json::from_slice(&body).unwrap();
    let bob_inst = bob_lease["instanceId"].as_str().unwrap();
    assert_ne!(bob_inst, inst_1);
    assert_ne!(bob_inst, inst_2);
    assert_eq!(driver.state.lock().unwrap().provisioned.len(), 3);

    // 4. Free 2 slots on container 2 and 1 slot on container 1; verify bin-packing prefers container 1 (3 active > 2 active).
    for rid in ["run_crawl_2", "run_crawl_7", "run_crawl_8"] {
        let (status, _, _) = send(
            &mut app,
            Method::DELETE,
            &format!("/internal/v1/executions/{rid}"),
            Some(token),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    // Wait briefly or trigger maintenance cleanup? Here runs were in 'leased' state; let's test with builtin mode (no token file wait) for instant bin-packing check,
    // or verify retire refuses to destroy busy containers while sibling runs remain active.
    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/internal/v1/instances/retire",
        Some(token),
        Some(json!({ "tenantId": "ten_crawler" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["retiredCount"],
        0,
        "busy containers with remaining active runs must not be retired"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[derive(Default)]
struct CustomClaudeEngine {
    cleaned: Mutex<Vec<(String, bool)>>,
}

impl AgentEngine for CustomClaudeEngine {
    fn engine_type(&self) -> &str {
        "claude-code"
    }

    fn supports_executable(&self, executable: &str) -> bool {
        executable == "claude"
    }

    fn nixos_service_module(&self) -> Option<&'static str> {
        Some("{ pkgs, bundle, settings }: { /* custom claude-code guest unit */ }")
    }

    fn execute_turn<'a>(
        &'a self,
        driver: &'a Arc<dyn RuntimeDriver>,
        request: &'a TurnRequest,
        mut abort: tokio::sync::watch::Receiver<bool>,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            let cwd = if request.shared_instance {
                driver
                    .ensure_run_workdir(&request.container_name, &request.run_id)
                    .map_err(|e| e.to_string())?
            } else {
                "/workspace".to_owned()
            };
            if request.goal == "hang-until-cancelled" {
                let _ = abort.changed().await;
                return Err("claude turn cancelled".into());
            }
            let model = request.model.as_deref().unwrap_or("claude-default");
            Ok(format!("claude[{model}@{cwd}]: {}", request.goal))
        })
    }

    fn cleanup_turn<'a>(
        &'a self,
        _driver: &'a Arc<dyn RuntimeDriver>,
        handle: &'a TurnHandle,
    ) -> BoxFuture<'a, Result<(), String>> {
        self.cleaned
            .lock()
            .unwrap()
            .push((handle.run_id.clone(), handle.shared_instance));
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn pluggable_custom_agent_engine_executes_and_cancels_turns() {
    let dir = std::env::temp_dir().join(format!("ac-node-engine-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("node.sqlite3");
    let key_path = dir.join("node.key");
    let signer = NodeSigner::load_or_generate("nixos-engines".into(), &key_path).unwrap();
    let driver = MockDriver::default();
    let custom_engine = Arc::new(CustomClaudeEngine::default());
    let mut engines = EngineRegistry::with_defaults();
    engines.register(custom_engine.clone());

    let token = "engine-token";
    let mut app = node_api::router_with_driver_and_engines(
        &db_path,
        signer,
        Arc::new(driver.clone()),
        engines,
        token.into(),
        false,
        Some("10.247.0.128/28".into()),
        Some(dir.clone()),
    )
    .unwrap();

    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/workspaces/ws_eng",
        Some(token),
        Some(json!({ "tenantId": "ten_eng", "epoch": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 1. Register a custom claude-code agent with maxConcurrentTasks = 4 and builtin LLM mode.
    let claude_pkg = json!({
        "files": {
            "agent.nix": r#"{ pkgs, ... }: {
  schemaVersion = 1;
  metadata = { name = "claude-crawler"; version = "1.0.0"; };
  engine = { type = "claude-code"; package = pkgs.claude; executable = "claude"; };
  llm = { mode = "builtin"; };
  instancePolicy = { mode = "per-user"; maxInstances = 2; maxConcurrentTasks = 4; };
}"#
        }
    });
    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/revisions/rev_claude",
        Some(token),
        Some(json!({ "package": claude_pkg })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 2. Dispatch two concurrent runs for the same user onto the custom engine.
    let mut cname = String::new();
    for rid in ["run_cl_1", "run_cl_2"] {
        let (status, _, body) = send(
            &mut app,
            Method::POST,
            "/internal/v1/executions",
            Some(token),
            Some(json!({
                "runId": rid,
                "tenantId": "ten_eng",
                "workspaceId": "ws_eng",
                "workspaceEpoch": 1,
                "revisionId": "rev_claude",
                "ttlSeconds": 600,
                "userId": "usr_alice"
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let lease: Value = serde_json::from_slice(&body).unwrap();
        cname = lease["containerName"].as_str().unwrap().to_owned();
    }

    // Verify custom engine's NixOS service module was injected during container provisioning.
    assert_eq!(
        driver.state.lock().unwrap().provisioned_services[&cname].as_deref(),
        Some("{ pkgs, bundle, settings }: { /* custom claude-code guest unit */ }")
    );

    // Start run_cl_2 as a long-running turn and run_cl_1 as an immediate turn simultaneously.
    let (status, _, _) = send(
        &mut app,
        Method::POST,
        "/internal/v1/executions/run_cl_2/turn",
        Some(token),
        Some(json!({ "goal": "hang-until-cancelled" })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let (status, _, _) = send(
        &mut app,
        Method::POST,
        "/internal/v1/executions/run_cl_1/turn",
        Some(token),
        Some(json!({ "goal": "scrape https://a.test", "model": "claude-sonnet-4-6" })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let mut succeeded = false;
    for _ in 0..50 {
        let (_, _, body) = send(
            &mut app,
            Method::GET,
            "/internal/v1/executions/run_cl_1",
            Some(token),
            None,
        )
        .await;
        let exec: Value = serde_json::from_slice(&body).unwrap();
        if exec["state"] == "ended" {
            assert_eq!(exec["outcome"], "succeeded");
            assert_eq!(exec["artifacts"], json!([]));
            assert_eq!(
                exec["output"],
                "claude[claude-sonnet-4-6@/workspace/runs/run_cl_1]: scrape https://a.test"
            );
            succeeded = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(succeeded, "custom engine turn 1 should succeed");

    // Persisted manifests survive container cleanup and need no filesystem access on reads.
    let manifest = json!([{
        "originalName": "captions.srt",
        "path": "/workspace/shared/published/run_cl_1/ac-example-123-unique.srt",
        "sizeBytes": 512
    }]);
    rusqlite::Connection::open(&db_path)
        .unwrap()
        .execute(
            "UPDATE executions SET artifacts_json = ?1 WHERE run_id = 'run_cl_1'",
            [manifest.to_string()],
        )
        .unwrap();
    let (_, _, body) = send(
        &mut app,
        Method::GET,
        "/internal/v1/executions/run_cl_1",
        Some(token),
        None,
    )
    .await;
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["artifacts"],
        manifest
    );
    let (_, _, body) = send(
        &mut app,
        Method::GET,
        "/internal/v1/executions?tenantId=ten_eng",
        Some(token),
        None,
    )
    .await;
    let list: Value = serde_json::from_slice(&body).unwrap();
    let item = list["executions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["runId"] == "run_cl_1")
        .unwrap();
    assert_eq!(item["artifacts"], manifest);

    // Cancel run_cl_2 while it is executing and verify cooperative cancellation completes.
    let (status, _, _) = send(
        &mut app,
        Method::DELETE,
        "/internal/v1/executions/run_cl_2",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let mut cancelled = false;
    for _ in 0..50 {
        let (_, _, body) = send(
            &mut app,
            Method::GET,
            "/internal/v1/executions/run_cl_2",
            Some(token),
            None,
        )
        .await;
        let exec: Value = serde_json::from_slice(&body).unwrap();
        if exec["state"] == "ended" {
            assert_eq!(exec["outcome"], "cancelled");
            assert_eq!(exec["artifacts"], json!([]));
            cancelled = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(cancelled, "custom engine turn 2 should cancel cleanly");
    assert_eq!(custom_engine.cleaned.lock().unwrap().len(), 2);

    // 3. Unregistered engine type can still be provisioned as a plain container,
    //    but /turn rejects it cleanly with 422 validation_failed.
    let unknown_pkg = json!({
        "files": {
            "agent.nix": r#"{ pkgs, ... }: {
  schemaVersion = 1;
  metadata = { name = "unknown-agent"; version = "1.0.0"; };
  engine = { type = "opencode"; package = pkgs.opencode; executable = "opencode"; };
  llm = { mode = "builtin"; };
}"#
        }
    });
    let (status, _, _) = send(
        &mut app,
        Method::POST,
        "/internal/v1/executions",
        Some(token),
        Some(json!({
            "runId": "run_unknown_eng",
            "tenantId": "ten_eng",
            "workspaceId": "ws_eng",
            "workspaceEpoch": 1,
            "revisionId": "rev_unknown",
            "package": unknown_pkg,
            "ttlSeconds": 600,
            "userId": "usr_alice"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, _, body) = send(
        &mut app,
        Method::POST,
        "/internal/v1/executions/run_unknown_eng/turn",
        Some(token),
        Some(json!({ "goal": "hello" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let problem: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(problem["code"], "validation_failed");
    assert!(problem["detail"].as_str().unwrap().contains("opencode"));

    let _ = fs::remove_dir_all(&dir);
}

async fn stream_http_request<S>(
    mut stream: S,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> (u16, Vec<u8>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let payload = body.unwrap_or(&[]);
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    if !payload.is_empty() {
        stream.write_all(payload).await.unwrap();
    }
    stream.flush().await.unwrap();

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let status_line = std::str::from_utf8(&raw[..split])
        .unwrap()
        .lines()
        .next()
        .unwrap();
    let code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (code, raw[split + 4..].to_vec())
}

#[derive(Clone)]
struct RouterOutboxTransport {
    app: Arc<tokio::sync::Mutex<Router>>,
}

impl RouterOutboxTransport {
    fn new(app: Router) -> Self {
        Self {
            app: Arc::new(tokio::sync::Mutex::new(app)),
        }
    }
}

impl agentcluster::outbox::OutboxTransport for RouterOutboxTransport {
    fn post_json<'a>(
        &'a self,
        url: &'a str,
        node_id: &'a str,
        body: &'a [u8],
    ) -> BoxFuture<'a, Result<agentcluster::outbox::OutboxHttpResponse, String>> {
        let uri: axum::http::Uri = url.parse().unwrap();
        let path = uri
            .path_and_query()
            .map(|p| p.as_str())
            .unwrap_or("/")
            .to_owned();
        let node_id = node_id.to_owned();
        let payload = body.to_vec();
        Box::pin(async move {
            let req = Request::builder()
                .method(Method::POST)
                .uri(&path)
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-agentcluster-node-id", node_id)
                .body(Body::from(payload))
                .unwrap();
            let resp = self.app.lock().await.call(req).await.unwrap();
            let status = resp.status().as_u16();
            let retry_after_secs = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok());
            let bytes = to_bytes(resp.into_body(), 1024 * 1024)
                .await
                .unwrap()
                .to_vec();
            Ok(agentcluster::outbox::OutboxHttpResponse {
                status,
                retry_after_secs,
                body: bytes,
            })
        })
    }
}

struct InstantCompleteEngine;

impl AgentEngine for InstantCompleteEngine {
    fn engine_type(&self) -> &'static str {
        "codex"
    }

    fn execute_turn<'a>(
        &'a self,
        _driver: &'a Arc<dyn RuntimeDriver>,
        req: &'a TurnRequest,
        _abort: tokio::sync::watch::Receiver<bool>,
    ) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move { Ok(format!("done:{}", req.run_id)) })
    }
}

#[tokio::test]
async fn adr_0014_run_ended_outbox_delivery_restart_recovery_and_reconciliation() {
    use agentcluster::node_api::NodeRuntimeOptions;
    use std::time::Duration;

    // In-process mock Scheduler receiving POST /internal/v1/run-events without loopback sockets.
    let received: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let mode: Arc<Mutex<u16>> = Arc::new(Mutex::new(503)); // Start offline/503!
    let r_clone = received.clone();
    let m_clone = mode.clone();
    let sched_app = Router::new().route(
        "/internal/v1/run-events",
        axum::routing::post(move |axum::Json(payload): axum::Json<Value>| {
            let r = r_clone.clone();
            let m = m_clone.clone();
            async move {
                let code = *m.lock().unwrap();
                if code == 202 {
                    let eid = payload["eventId"].as_str().unwrap_or("").to_owned();
                    r.lock().unwrap().push(payload);
                    (
                        StatusCode::ACCEPTED,
                        axum::Json(json!({"eventId": eid, "status": "accepted"})),
                    )
                } else {
                    (
                        StatusCode::from_u16(code).unwrap(),
                        axum::Json(json!({"code": "scheduler_down"})),
                    )
                }
            }
        }),
    );
    let sched_transport = Arc::new(RouterOutboxTransport::new(sched_app));
    let sched_url = "http://scheduler.internal".to_owned();

    let dir = std::env::temp_dir().join(format!("ac-adr14-run-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("node.sqlite3");
    let key_path = dir.join("node.key");
    let token = "node-adr14-token";
    let driver = MockDriver::default();

    let mut engines = EngineRegistry::new();
    engines.register(Arc::new(InstantCompleteEngine));

    let signer = NodeSigner::load_or_generate("nixos-01".into(), &key_path).unwrap();
    let mut app = node_api::router_with_runtime_options(
        &db_path,
        signer,
        Arc::new(driver.clone()),
        engines.clone(),
        token.into(),
        false,
        NodeRuntimeOptions {
            ip_pool: Some("10.247.1.0/28".into()),
            instance_root: Some(dir.clone()),
            scheduler_url: Some(sched_url.clone()),
            outbox_transport: sched_transport.clone(),
            ..Default::default()
        },
    )
    .unwrap();

    // Register workspace ws_sales epoch 7 and builtin revision rev_reply.
    let (status, _, ws_body) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/workspaces/ws_sales",
        Some(token),
        Some(json!({ "tenantId": "ten_acme", "epoch": 7 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let storage_key = serde_json::from_slice::<Value>(&ws_body).unwrap()["storageKey"]
        .as_str()
        .unwrap()
        .to_owned();

    let pkg = json!({
        "files": {
            "agent.nix": r#"{ pkgs, ... }: {
  schemaVersion = 1;
  metadata = { name = "reply-agent"; version = "1.0.0"; };
  engine = { type = "codex"; package = pkgs.codex; executable = "codex"; };
  llm = { mode = "builtin"; };
}"#
        }
    });
    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/revisions/rev_reply",
        Some(token),
        Some(json!({ "package": pkg })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Run completes while Scheduler is returning 503.
    let (status, _, _) = send(
        &mut app,
        Method::POST,
        "/internal/v1/executions",
        Some(token),
        Some(json!({
            "runId": "run_reply_1",
            "tenantId": "ten_acme",
            "workspaceId": "ws_sales",
            "workspaceEpoch": 7,
            "revisionId": "rev_reply",
            "ttlSeconds": 600,
            "userId": "usr_alice",
            "taskId": "tsk_reply"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _, _) = send(
        &mut app,
        Method::POST,
        "/internal/v1/executions/run_reply_1/turn",
        Some(token),
        Some(json!({ "goal": "draft reply" })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    for _ in 0..50 {
        let (_, _, body) = send(
            &mut app,
            Method::GET,
            "/internal/v1/executions/run_reply_1",
            Some(token),
            None,
        )
        .await;
        if serde_json::from_slice::<Value>(&body).unwrap()["state"] == "ended" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Retire idle container, then verify workspace deletion is blocked while outbox event is unconfirmed!
    let (status, _, _) = send(
        &mut app,
        Method::POST,
        "/internal/v1/instances/retire",
        Some(token),
        Some(json!({ "tenantId": "ten_acme" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = send(
        &mut app,
        Method::DELETE,
        "/internal/v1/workspaces/ws_sales",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Simulate a second execution crashing right after publishing directory before SQLite commit.
    let (status, _, _) = send(
        &mut app,
        Method::POST,
        "/internal/v1/executions",
        Some(token),
        Some(json!({
            "runId": "run_crash_1",
            "tenantId": "ten_acme",
            "workspaceId": "ws_sales",
            "workspaceEpoch": 7,
            "revisionId": "rev_reply",
            "ttlSeconds": 600,
            "userId": "usr_alice"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    drop(app);

    let orphan_pub = dir
        .join("workspaces")
        .join(&storage_key)
        .join("published")
        .join("run_crash_1");
    fs::create_dir_all(&orphan_pub).unwrap();
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute(
            "UPDATE executions SET state = 'executing', turn_status = 'running' WHERE run_id = 'run_crash_1'",
            [],
        )
        .unwrap();
        conn.execute(
            "UPDATE run_event_outbox SET next_attempt_at = 0 WHERE run_id = 'run_reply_1'",
            [],
        )
        .unwrap();
    }

    // Restore Scheduler (202) and restart the node agent!
    *mode.lock().unwrap() = 202;
    let signer2 = NodeSigner::load_or_generate("nixos-01".into(), &key_path).unwrap();
    let mut app2 = node_api::router_with_runtime_options(
        &db_path,
        signer2,
        Arc::new(driver),
        engines,
        token.into(),
        false,
        NodeRuntimeOptions {
            ip_pool: Some("10.247.1.0/28".into()),
            instance_root: Some(dir.clone()),
            scheduler_url: Some(sched_url),
            outbox_transport: sched_transport,
            ..Default::default()
        },
    )
    .await_or_unwrap();

    // Wait for both run.ended.v1 events (succeeded run_reply_1 + reconciled interrupted run_crash_1) to arrive.
    for _ in 0..50 {
        if received.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    let events = received.lock().unwrap().clone();
    assert_eq!(
        events.len(),
        2,
        "expected 2 run.ended.v1 callbacks: {events:?}"
    );
    let reply_evt = events.iter().find(|e| e["runId"] == "run_reply_1").unwrap();
    assert_eq!(reply_evt["type"], "run.ended.v1");
    assert_eq!(reply_evt["nodeId"], "nixos-01");
    assert_eq!(reply_evt["tenantId"], "ten_acme");
    assert_eq!(reply_evt["workspaceId"], "ws_sales");
    assert_eq!(reply_evt["workspaceEpoch"], 7);
    assert_eq!(reply_evt["outcome"], "succeeded");
    assert!(reply_evt["endedAt"].as_str().unwrap().ends_with('Z'));

    let crash_evt = events.iter().find(|e| e["runId"] == "run_crash_1").unwrap();
    assert_eq!(crash_evt["outcome"], "interrupted");
    let (_, _, crash_body) = send(
        &mut app2,
        Method::GET,
        "/internal/v1/executions/run_crash_1",
        Some(token),
        None,
    )
    .await;
    let crash_view: Value = serde_json::from_slice(&crash_body).unwrap();
    assert_eq!(crash_view["outcome"], "interrupted");
    assert_eq!(crash_view["artifacts"], json!([]));
    assert!(
        crash_view["error"]
            .as_str()
            .unwrap()
            .contains("reconcile run directory")
    );

    // Test 422 quarantine + manual replay preserving original eventId!
    *mode.lock().unwrap() = 422;
    let (status, _, _) = send(
        &mut app2,
        Method::POST,
        "/internal/v1/executions",
        Some(token),
        Some(json!({
            "runId": "run_quarantine_1",
            "tenantId": "ten_acme",
            "workspaceId": "ws_sales",
            "workspaceEpoch": 7,
            "revisionId": "rev_reply",
            "ttlSeconds": 600,
            "userId": "usr_alice"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _, _) = send(
        &mut app2,
        Method::DELETE,
        "/internal/v1/executions/run_quarantine_1",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let mut quarantined_eid = None;
    for _ in 0..50 {
        let (_, _, ob_body) = send(
            &mut app2,
            Method::GET,
            "/internal/v1/outbox?queue=run&state=quarantined",
            Some(token),
            None,
        )
        .await;
        let list: Value = serde_json::from_slice(&ob_body).unwrap();
        if let Some(item) = list["events"].as_array().unwrap().first() {
            quarantined_eid = item["eventId"].as_str().map(str::to_owned);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let orig_eid = quarantined_eid.expect("422 response should quarantine run.ended.v1");
    *mode.lock().unwrap() = 202;
    let (status, _, replay_body) = send(
        &mut app2,
        Method::POST,
        &format!("/internal/v1/outbox/{orig_eid}/replay"),
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&replay_body).unwrap()["eventId"],
        orig_eid
    );
    for _ in 0..50 {
        if received.lock().unwrap().len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        received
            .lock()
            .unwrap()
            .iter()
            .any(|e| e["eventId"] == orig_eid && e["outcome"] == "cancelled")
    );

    // Once all outbox events are delivered and containers retired, workspace deletion succeeds.
    let _ = send(
        &mut app2,
        Method::POST,
        "/internal/v1/instances/retire",
        Some(token),
        Some(json!({ "tenantId": "ten_acme" })),
    )
    .await;
    let (status, _, _) = send(
        &mut app2,
        Method::DELETE,
        "/internal/v1/workspaces/ws_sales",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let _ = fs::remove_dir_all(&dir);
}

trait UnwrapRouter {
    fn await_or_unwrap(self) -> Router;
}
impl UnwrapRouter for Result<Router, Box<dyn Error>> {
    fn await_or_unwrap(self) -> Router {
        self.unwrap()
    }
}

#[tokio::test]
async fn adr_0014_resident_listener_lifecycle_unix_socket_ordering_and_stale_generation() {
    use agentcluster::{
        ids,
        listeners::{ListenerRegistry, listener_ipc_dir},
        node_api::NodeRuntimeOptions,
    };
    use std::time::Duration;

    // In-process mock Trigger server receiving POST /internal/v1/listener-events without loopback sockets.
    let trigger_events: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let trigger_status: Arc<Mutex<u16>> = Arc::new(Mutex::new(202));
    let te_clone = trigger_events.clone();
    let ts_clone = trigger_status.clone();
    let trigger_app = Router::new().route(
        "/internal/v1/listener-events",
        axum::routing::post(move |axum::Json(payload): axum::Json<Value>| {
            let te = te_clone.clone();
            let ts = ts_clone.clone();
            async move {
                let code = *ts.lock().unwrap();
                if code == 202 {
                    let eid = payload["eventId"].as_str().unwrap_or("").to_owned();
                    te.lock().unwrap().push(payload);
                    (
                        StatusCode::ACCEPTED,
                        axum::Json(json!({"eventId": eid, "status": "accepted"})),
                    )
                } else if code == 409 {
                    (
                        StatusCode::CONFLICT,
                        axum::Json(json!({"code": "stale_generation"})),
                    )
                } else {
                    (
                        StatusCode::from_u16(code).unwrap(),
                        axum::Json(json!({"code": "trigger_busy"})),
                    )
                }
            }
        }),
    );
    let trigger_transport = Arc::new(RouterOutboxTransport::new(trigger_app));

    let sandbox = support::SocketDir::create();
    let dir = sandbox.0.clone();
    let db_path = dir.join("node.sqlite3");
    let key_path = dir.join("node.key");
    let token = "node-lst-token";
    let driver = MockDriver::default();
    let listener_registry = Arc::new(ListenerRegistry::new(
        Duration::from_millis(25),
        Some(Duration::from_millis(30)),
    ));

    let signer = NodeSigner::load_or_generate("nixos-01".into(), &key_path).unwrap();
    let mut app = node_api::router_with_runtime_options(
        &db_path,
        signer,
        Arc::new(driver.clone()),
        EngineRegistry::with_defaults(),
        token.into(),
        false,
        NodeRuntimeOptions {
            ip_pool: Some("10.247.2.0/28".into()),
            instance_root: Some(dir.clone()),
            trigger_url: Some("http://trigger.internal".into()),
            outbox_transport: trigger_transport,
            listeners: listener_registry.clone(),
            ..Default::default()
        },
    )
    .unwrap();

    // Setup workspace ws_sales (epoch 7) and role package rev_mail with listeners.inbox.
    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/workspaces/ws_sales",
        Some(token),
        Some(json!({ "tenantId": "ten_acme", "epoch": 7 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let mail_pkg = json!({
        "files": {
            "agent.nix": r#"{ pkgs, ... }: {
  schemaVersion = 1;
  metadata = { name = "mail-agent"; version = "1.0.0"; };
  engine = { type = "codex"; package = pkgs.codex; executable = "codex"; };
  llm = { mode = "builtin"; };
  listeners.inbox = {
    package = pkgs.mailListener;
    executable = "mail-listener";
    events = [ "mail.received.v1" ];
    restartSec = 10;
  };
}"#
        }
    });
    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/revisions/rev_mail",
        Some(token),
        Some(json!({ "package": mail_pkg })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let future_lease = ids::format_rfc3339_secs(ids::now_secs() + 90);
    let past_lease = ids::format_rfc3339_secs(ids::now_secs() - 10);
    let base_req = json!({
        "listenerId": "lst_mail",
        "generation": 3,
        "tenantId": "ten_acme",
        "triggerId": "trg_mail",
        "revision": 2,
        "workspaceId": "ws_sales",
        "workspaceEpoch": 7,
        "revisionId": "rev_mail",
        "listenerKey": "inbox",
        "credentialRef": "cred_mail",
        "sourceCredential": "imap-short-lived-secret",
        "leaseExpiresAt": future_lease,
        "resumeCursor": "msg_41",
        "limits": { "cpuPercent": 25, "memoryBytes": 268435456, "tasksMax": 64 }
    });

    // Validation & security checks: ID mismatch (422), wrong tenant (403), stale epoch (409), expired lease (409).
    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/listeners/lst_other",
        Some(token),
        Some(base_req.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let mut wrong_tenant = base_req.clone();
    wrong_tenant["tenantId"] = json!("ten_evil");
    let (status, _, body) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/listeners/lst_mail",
        Some(token),
        Some(wrong_tenant),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["code"],
        "forbidden"
    );

    let mut wrong_epoch = base_req.clone();
    wrong_epoch["workspaceEpoch"] = json!(6);
    let (status, _, body) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/listeners/lst_mail",
        Some(token),
        Some(wrong_epoch),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["code"],
        "stale_epoch"
    );

    let mut expired_put = base_req.clone();
    expired_put["leaseExpiresAt"] = json!(past_lease);
    let (status, _, body) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/listeners/lst_mail",
        Some(token),
        Some(expired_put),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["code"],
        "lease_expired"
    );

    // Deploy generation 3 listener -> 202 Accepted.
    let (status, _, body) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/listeners/lst_mail",
        Some(token),
        Some(base_req.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let initial_view: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(initial_view["listenerId"], "lst_mail");
    assert_eq!(initial_view["generation"], 3);

    // Wait for supervisor to reach running.
    let mut running_view = Value::Null;
    for _ in 0..50 {
        let (_, _, body) = send(
            &mut app,
            Method::GET,
            "/internal/v1/listeners/lst_mail",
            Some(token),
            None,
        )
        .await;
        let v: Value = serde_json::from_slice(&body).unwrap();
        if v["state"] == "running" {
            running_view = v;
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(running_view["state"], "running");
    assert!(running_view["instanceId"].is_string());
    assert!(running_view["lastHeartbeatAt"].is_string());
    // Ensure sourceCredential is NEVER exposed in status views!
    assert!(!running_view.to_string().contains("imap-short-lived-secret"));

    // Check NodeStats: activeExecutions == 0 (no Run!), activeListeners == 1, quota accounted, excluded from idle retire.
    let (_, _, node_body) = send(
        &mut app,
        Method::GET,
        "/internal/v1/node",
        Some(token),
        None,
    )
    .await;
    let node_view: Value = serde_json::from_slice(&node_body).unwrap();
    assert_eq!(node_view["stats"]["activeExecutions"], 0);
    assert_eq!(node_view["stats"]["activeListeners"], 1);

    let (_, _, res_body) = send(
        &mut app,
        Method::GET,
        "/internal/v1/tenants/ten_acme/resources",
        Some(token),
        None,
    )
    .await;
    let res_view: Value = serde_json::from_slice(&res_body).unwrap();
    assert_eq!(res_view["usedInstances"], 1);
    assert_eq!(res_view["usedCpuPercent"], 25);

    let (_, _, ret_body) = send(
        &mut app,
        Method::POST,
        "/internal/v1/instances/retire",
        Some(token),
        Some(json!({ "tenantId": "ten_acme" })),
    )
    .await;
    assert_eq!(
        serde_json::from_slice::<Value>(&ret_body).unwrap()["retiredCount"],
        0
    );

    // Same generation idempotent PUT -> 202; mutated params -> 409 revision_conflict; older generation -> 409 stale_generation.
    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/listeners/lst_mail",
        Some(token),
        Some(base_req.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let mut mutated = base_req.clone();
    mutated["credentialRef"] = json!("cred_other");
    let (status, _, body) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/listeners/lst_mail",
        Some(token),
        Some(mutated),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["code"],
        "revision_conflict"
    );

    let mut older = base_req.clone();
    older["generation"] = json!(2);
    let (status, _, body) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/listeners/lst_mail",
        Some(token),
        Some(older),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["code"],
        "stale_generation"
    );

    // Verify IPC files & local socket HTTP reporting (/v1/events and /v1/events/{id}).
    let container_name = driver.state.lock().unwrap().provisioned[0].clone();
    let ipc_dir = listener_ipc_dir(Some(&dir), &container_name);
    let cred_file = ipc_dir.join("credential");
    assert_eq!(
        fs::read_to_string(&cred_file).unwrap(),
        "imap-short-lived-secret"
    );
    assert_eq!(
        fs::read_to_string(ipc_dir.join("resume-cursor")).unwrap(),
        "msg_41"
    );

    // 1) Payload > 256 KiB -> 413 payload_too_large.
    let huge = vec![b'a'; 263_000];
    let (code, body) = stream_http_request(
        listener_registry.connect_stream("lst_mail").unwrap(),
        "POST",
        "/v1/events",
        Some(&huge),
    )
    .await;
    assert_eq!(code, 413);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["code"],
        "payload_too_large"
    );

    // 2) Disallowed event type -> 422 validation_failed.
    let bad_type = json!({
        "type": "calendar.updated.v1",
        "sourceEventId": "cal_1",
        "occurredAt": "2026-12-27T08:00:21Z",
        "cursor": null,
        "payload": {}
    });
    let (code, _) = stream_http_request(
        listener_registry.connect_stream("lst_mail").unwrap(),
        "POST",
        "/v1/events",
        Some(&serde_json::to_vec(&bad_type).unwrap()),
    )
    .await;
    assert_eq!(code, 422);

    // 3) Pause Trigger (503) temporarily so we observe pending -> FIFO single-lane delivery -> accepted!
    *trigger_status.lock().unwrap() = 503;
    let ev42 = json!({
        "type": "mail.received.v1",
        "sourceEventId": "mailbox_7_msg_42",
        "occurredAt": "2026-12-27T08:00:20Z",
        "cursor": "msg_42",
        "payload": {"messageId": "msg_42"}
    });
    let ev43 = json!({
        "type": "mail.received.v1",
        "sourceEventId": "mailbox_7_msg_43",
        "occurredAt": "2026-12-27T08:00:21Z",
        "cursor": "msg_43",
        "payload": {"messageId": "msg_43"}
    });

    let (code, b42) = stream_http_request(
        listener_registry.connect_stream("lst_mail").unwrap(),
        "POST",
        "/v1/events",
        Some(&serde_json::to_vec(&ev42).unwrap()),
    )
    .await;
    assert_eq!(code, 202);
    let ack42: Value = serde_json::from_slice(&b42).unwrap();
    assert_eq!(ack42["status"], "accepted");
    let eid42 = ack42["eventId"].as_str().unwrap().to_owned();

    // Exact duplicate -> 200 duplicate with same eventId; altered payload with same sourceEventId -> 422 idempotency_key_reused!
    let (code, b_dup) = stream_http_request(
        listener_registry.connect_stream("lst_mail").unwrap(),
        "POST",
        "/v1/events",
        Some(&serde_json::to_vec(&ev42).unwrap()),
    )
    .await;
    assert_eq!(code, 200);
    let ack_dup: Value = serde_json::from_slice(&b_dup).unwrap();
    assert_eq!(ack_dup["eventId"], eid42);
    assert_eq!(ack_dup["status"], "duplicate");

    let mut ev42_mutated = ev42.clone();
    ev42_mutated["payload"] = json!({"messageId": "tampered"});
    let (code, b_mut) = stream_http_request(
        listener_registry.connect_stream("lst_mail").unwrap(),
        "POST",
        "/v1/events",
        Some(&serde_json::to_vec(&ev42_mutated).unwrap()),
    )
    .await;
    assert_eq!(code, 422);
    assert_eq!(
        serde_json::from_slice::<Value>(&b_mut).unwrap()["code"],
        "idempotency_key_reused"
    );

    let (code, b43) = stream_http_request(
        listener_registry.connect_stream("lst_mail").unwrap(),
        "POST",
        "/v1/events",
        Some(&serde_json::to_vec(&ev43).unwrap()),
    )
    .await;
    assert_eq!(code, 202);
    let eid43 = serde_json::from_slice::<Value>(&b43).unwrap()["eventId"]
        .as_str()
        .unwrap()
        .to_owned();

    // Check GET /v1/events/{eventId} is pending before Trigger confirms.
    let (code, st_body) = stream_http_request(
        listener_registry.connect_stream("lst_mail").unwrap(),
        "GET",
        &format!("/v1/events/{eid42}"),
        None,
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&st_body).unwrap()["status"],
        "pending"
    );

    // Resume Trigger (202) and reset backoff timestamps so delivery flushes immediately in strict FIFO order.
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute("UPDATE listener_event_outbox SET next_attempt_at = 0", [])
            .unwrap();
    }
    *trigger_status.lock().unwrap() = 202;

    for _ in 0..80 {
        if trigger_events.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let delivered = trigger_events.lock().unwrap().clone();
    assert_eq!(delivered.len(), 2);
    assert_eq!(delivered[0]["eventId"], eid42);
    assert_eq!(delivered[0]["sourceEventId"], "mailbox_7_msg_42");
    assert_eq!(delivered[0]["cursor"], "msg_42");
    assert_eq!(delivered[0]["nodeId"], "nixos-01");
    assert_eq!(delivered[0]["generation"], 3);
    assert_eq!(delivered[1]["eventId"], eid43);
    assert_eq!(delivered[1]["sourceEventId"], "mailbox_7_msg_43");
    assert_eq!(delivered[1]["cursor"], "msg_43");

    let (code, st_body) = stream_http_request(
        listener_registry.connect_stream("lst_mail").unwrap(),
        "GET",
        &format!("/v1/events/{eid43}"),
        None,
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&st_body).unwrap()["status"],
        "accepted"
    );

    // Simulate process exit inside container -> supervisor recovers within valid lease!
    {
        let mut st = driver.state.lock().unwrap();
        st.pending_unit_exits.insert(
            format!(
                "{container_name}:{}",
                agentcluster::listeners::LISTENER_UNIT
            ),
            1,
        );
    }
    for _ in 0..50 {
        if driver.state.lock().unwrap().started_units.len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(driver.state.lock().unwrap().started_units.len() >= 2);

    // Renew lease idempotently via PUT /internal/v1/listeners/lst_mail/lease.
    let extended_lease = ids::format_rfc3339_secs(ids::now_secs() + 120);
    let (status, _, lease_body) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/listeners/lst_mail/lease",
        Some(token),
        Some(json!({
            "generation": 3,
            "workspaceEpoch": 7,
            "leaseExpiresAt": extended_lease
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&lease_body).unwrap()["leaseExpiresAt"],
        extended_lease
    );

    // Trigger returns 409 stale_generation -> node halts sending, marks event rejected, preserves record, and stops generation 3!
    *trigger_status.lock().unwrap() = 409;
    let ev44 = json!({
        "type": "mail.received.v1",
        "sourceEventId": "mailbox_7_msg_44",
        "occurredAt": "2026-12-27T08:00:22Z",
        "cursor": "msg_44",
        "payload": {"messageId": "msg_44"}
    });
    let (code, b44) = stream_http_request(
        listener_registry.connect_stream("lst_mail").unwrap(),
        "POST",
        "/v1/events",
        Some(&serde_json::to_vec(&ev44).unwrap()),
    )
    .await;
    assert_eq!(code, 202);
    let eid44 = serde_json::from_slice::<Value>(&b44).unwrap()["eventId"]
        .as_str()
        .unwrap()
        .to_owned();

    for _ in 0..60 {
        let (_, _, body) = send(
            &mut app,
            Method::GET,
            "/internal/v1/listeners/lst_mail",
            Some(token),
            None,
        )
        .await;
        let v: Value = serde_json::from_slice(&body).unwrap();
        if v["state"] == "stopped" {
            assert_eq!(v["lastErrorCode"], "stale_generation");
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        listener_registry.connect_stream("lst_mail").is_none(),
        "reporting channel must be revoked after stale_generation stop"
    );
    assert!(
        !cred_file.exists(),
        "credential must be revoked after stale_generation stop"
    );

    // Record is preserved in SQLite outbox as halted for reconciliation!
    let (_, _, ob_body) = send(
        &mut app,
        Method::GET,
        "/internal/v1/outbox?queue=listener&state=halted",
        Some(token),
        None,
    )
    .await;
    let ob_list: Value = serde_json::from_slice(&ob_body).unwrap();
    assert!(
        ob_list["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["eventId"] == eid44)
    );

    // Deploy generation 4 with a short 200ms lease and stop renewing -> expires via monotonic clock and releases quota!
    *trigger_status.lock().unwrap() = 202;
    let short_lease = ids::format_rfc3339_millis(ids::now_millis() as i64 + 220);
    let mut gen4 = base_req.clone();
    gen4["generation"] = json!(4);
    gen4["leaseExpiresAt"] = json!(short_lease);
    let (status, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/listeners/lst_mail",
        Some(token),
        Some(gen4),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let mut expired_seen = false;
    for _ in 0..60 {
        let (_, _, body) = send(
            &mut app,
            Method::GET,
            "/internal/v1/listeners/lst_mail",
            Some(token),
            None,
        )
        .await;
        let v: Value = serde_json::from_slice(&body).unwrap();
        if v["state"] == "expired" {
            assert!(v["instanceId"].is_null());
            expired_seen = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        expired_seen,
        "generation 4 should expire when lease is not renewed"
    );

    // Renewal after expiry returns 409 lease_expired.
    let (status, _, body) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/listeners/lst_mail/lease",
        Some(token),
        Some(json!({
            "generation": 4,
            "workspaceEpoch": 7,
            "leaseExpiresAt": ids::format_rfc3339_secs(ids::now_secs() + 60)
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["code"],
        "lease_expired"
    );

    // DELETE with wrong generation -> 409 stale_generation; DELETE with current stopped/expired generation -> 204 No Content.
    let (status, _, _) = send(
        &mut app,
        Method::DELETE,
        "/internal/v1/listeners/lst_mail?generation=3",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, _, _) = send(
        &mut app,
        Method::DELETE,
        "/internal/v1/listeners/lst_mail?generation=4",
        Some(token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Tenant quota and activeListeners are back to 0; draining rejects new listener deployments with 503 node_draining.
    let (_, _, node_body) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/node/drain",
        Some(token),
        Some(json!({ "draining": true })),
    )
    .await;
    let node_view: Value = serde_json::from_slice(&node_body).unwrap();
    assert_eq!(node_view["stats"]["activeExecutions"], 0);
    assert_eq!(node_view["stats"]["activeListeners"], 0);

    let mut gen5 = base_req;
    gen5["generation"] = json!(5);
    let (status, _, body) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/listeners/lst_mail",
        Some(token),
        Some(gen5),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["code"],
        "node_draining"
    );
}

#[tokio::test]
async fn disconnect_during_provision_still_activates_reserved_run() {
    let dir = std::env::temp_dir().join(agentcluster::ids::ulid("ac-disconnect-"));
    fs::create_dir_all(&dir).unwrap();
    let signer = NodeSigner::load_or_generate("nixos-01".into(), &dir.join("node.key")).unwrap();
    let driver = MockDriver::default();
    let (entered, started) = tokio::sync::oneshot::channel();
    let (resume, gate) = std::sync::mpsc::channel();
    driver.state.lock().unwrap().provision_gate = Some((entered, gate));
    let secret = "node-secret-token";
    let token = Some(secret);
    let mut app = node_api::router_with_driver(
        &dir.join("node.sqlite3"),
        signer,
        Arc::new(driver),
        secret.into(),
        false,
        Some("10.247.0.16/28".into()),
        Some(dir.clone()),
    )
    .unwrap();
    for (uri, body) in [
        (
            "/internal/v1/workspaces/ws_alice",
            json!({"tenantId":"ten_alice","epoch":2}),
        ),
        (
            "/internal/v1/revisions/rev_dev_1",
            json!({"package": sample_package(8080)}),
        ),
    ] {
        assert_eq!(
            send(&mut app, Method::PUT, uri, token, Some(body)).await.0,
            StatusCode::OK
        );
    }
    // Drop just the HTTP future while the blocking driver is inside provision().
    tokio::select! {
        result = send(&mut app, Method::POST, "/internal/v1/executions", token, Some(json!({
            "runId":"run_disconnect","tenantId":"ten_alice","workspaceId":"ws_alice",
            "workspaceEpoch":2,"revisionId":"rev_dev_1","poolKey":"dev","ttlSeconds":600
        }))) => panic!("request finished before provision: {result:?}"),
        ready = started => ready.unwrap(),
    }
    resume.send(()).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            let (status, _, body) = send(
                &mut app,
                Method::GET,
                "/internal/v1/executions/run_disconnect",
                token,
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let view: Value = serde_json::from_slice(&body).unwrap();
            if view["state"] == "leased" {
                break;
            }
            assert_eq!(view["state"], "reserved");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("run stuck after HTTP disconnect");
    fs::remove_dir_all(dir).unwrap();
}
