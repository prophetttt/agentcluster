//! Stateless Execution Node API integration tests with a Firecracker-ready mock driver.

use agentcluster::{
    application::runtime::{
        CollectedArtifact, GuestProcess, GuestProcessControl, InstanceHandle, MaterializedProfile,
        ObjectTransfer, Provision, ProvisionedRun, RuntimeDriver, RuntimeError, StdioProcess,
    },
    concept::{ids, resources::Limits},
    implementation::{NodeRuntimeOptions, environment_router},
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    sync::{Arc, Mutex},
};
use tower_service::Service;

type Gate = (
    tokio::sync::oneshot::Sender<()>,
    std::sync::mpsc::Receiver<()>,
);

type UploadedRecord = (String, String, String, Vec<u8>);
type HydratedMap = HashMap<String, Vec<(String, Vec<u8>)>>;

#[derive(Clone, Default)]
struct MockTransfer {
    downloads: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    uploads: Arc<Mutex<Vec<UploadedRecord>>>,
}

impl ObjectTransfer for MockTransfer {
    fn get_bytes<'a>(
        &'a self,
        url: &'a str,
        _headers: &'a BTreeMap<String, String>,
        max_bytes: u64,
    ) -> BoxFuture<'a, Result<Vec<u8>, RuntimeError>> {
        let store = self.downloads.clone();
        let url = url.to_owned();
        Box::pin(async move {
            let bytes = store
                .lock()
                .unwrap()
                .get(&url)
                .cloned()
                .ok_or_else(|| -> RuntimeError { format!("missing mock object {url}").into() })?;
            if bytes.len() as u64 > max_bytes {
                return Err("mock object exceeds limit".into());
            }
            Ok(bytes)
        })
    }

    fn put_bytes<'a>(
        &'a self,
        url: &'a str,
        _headers: &'a BTreeMap<String, String>,
        content_type: &'a str,
        sha256: &'a str,
        body: &'a [u8],
    ) -> BoxFuture<'a, Result<(), RuntimeError>> {
        let uploads = self.uploads.clone();
        let url = url.to_owned();
        let content_type = content_type.to_owned();
        let sha256 = sha256.to_owned();
        let body = body.to_vec();
        Box::pin(async move {
            uploads
                .lock()
                .unwrap()
                .push((url, content_type, sha256, body));
            Ok(())
        })
    }
}

struct ChildControl(Arc<tokio::sync::Mutex<Option<u32>>>);

impl GuestProcessControl for ChildControl {
    fn kill(&self) -> BoxFuture<'_, ()> {
        let pid_slot = self.0.clone();
        Box::pin(async move {
            if let Some(pid) = pid_slot.lock().await.take() {
                let _ = tokio::process::Command::new("kill")
                    .args(["-9", &pid.to_string()])
                    .status()
                    .await;
            }
        })
    }
}

#[derive(Clone, Default)]
struct MockDriver {
    started: Arc<Mutex<Vec<String>>>,
    destroyed: Arc<Mutex<Vec<String>>>,
    hydrated_inputs: Arc<Mutex<HydratedMap>>,
    profiles: Arc<Mutex<HashMap<String, BTreeMap<String, MaterializedProfile>>>>,
    final_artifacts: Arc<Mutex<HashMap<String, Vec<CollectedArtifact>>>>,
    gate: Arc<Mutex<Option<Gate>>>,
}

impl RuntimeDriver for MockDriver {
    fn driver_kind(&self) -> &'static str {
        "mock-vm"
    }

    fn provision(&self, req: Provision) -> Result<ProvisionedRun, RuntimeError> {
        if let Some((entered, resume)) = self.gate.lock().unwrap().take() {
            let _ = entered.send(());
            resume.recv_timeout(std::time::Duration::from_secs(5))?;
        }
        self.started.lock().unwrap().push(req.run_id.clone());
        assert_eq!(req.environment.metadata.name, "test");
        self.hydrated_inputs.lock().unwrap().insert(
            req.run_id.clone(),
            req.inputs
                .iter()
                .map(|i| (i.mount_name.clone(), i.bytes.clone()))
                .collect(),
        );
        let mut mounted = BTreeMap::new();
        for p in req.profiles {
            mounted.insert(p.name.clone(), p);
        }
        self.profiles
            .lock()
            .unwrap()
            .insert(req.instance.instance_id.clone(), mounted);
        let work_dir = format!(
            "/workspace/out/{}/runs/{}",
            req.instance.container_name, req.run_id
        );
        Ok(ProvisionedRun {
            system_path: "/nix/store/test".into(),
            artifact_dir: format!("{work_dir}/artifacts"),
            work_dir,
            input_dir: "/workspace/inputs".into(),
            profile_dir: "/run/profiles".into(),
        })
    }

    fn destroy(&self, instance: &InstanceHandle) -> Result<(), RuntimeError> {
        self.destroyed
            .lock()
            .unwrap()
            .push(instance.instance_id.clone());
        self.profiles.lock().unwrap().remove(&instance.instance_id);
        Ok(())
    }

    fn set_limits(&self, _instance: &InstanceHandle, _limits: Limits) -> Result<(), RuntimeError> {
        Ok(())
    }

    fn mount_profile(
        &self,
        instance: &InstanceHandle,
        profile: &MaterializedProfile,
    ) -> Result<String, RuntimeError> {
        self.profiles
            .lock()
            .unwrap()
            .entry(instance.instance_id.clone())
            .or_default()
            .insert(profile.name.clone(), profile.clone());
        Ok(format!("/run/profiles/{}", profile.name))
    }

    fn unmount_profile(&self, instance: &InstanceHandle, name: &str) -> Result<(), RuntimeError> {
        if let Some(map) = self.profiles.lock().unwrap().get_mut(&instance.instance_id) {
            map.remove(name);
        }
        Ok(())
    }

    fn collect_artifacts(
        &self,
        _instance: &InstanceHandle,
        run_id: &str,
    ) -> Result<Vec<CollectedArtifact>, RuntimeError> {
        Ok(self
            .final_artifacts
            .lock()
            .unwrap()
            .get(run_id)
            .cloned()
            .unwrap_or_default())
    }

    fn spawn_stdio(&self, s: &StdioProcess) -> std::io::Result<GuestProcess> {
        use std::process::Stdio;
        assert!(s.directory.starts_with(&format!(
            "/workspace/out/{}/runs/",
            s.instance.container_name
        )));
        let mut child = if s.program == "ac-mcp-echo" {
            assert_eq!(s.args, ["--stdio"]);
            tokio::process::Command::new("cat")
                .kill_on_drop(true)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?
        } else {
            // 模拟子进程不读 stdin 立刻写 stdout 并退出，用于验证 stdin 提前关闭竞态修复。
            tokio::process::Command::new("sh")
                .args(["-c", "echo fast-exit-output"])
                .kill_on_drop(true)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()?
        };
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let pid = Arc::new(tokio::sync::Mutex::new(child.id()));
        let control = Arc::new(ChildControl(pid.clone()));
        let wait = Box::pin(async move {
            let status = child.wait().await?;
            *pid.lock().await = None;
            Ok(status.code().unwrap_or(-1))
        });
        Ok(GuestProcess {
            stdin: Box::pin(stdin),
            stdout: Box::pin(stdout),
            stderr: Box::pin(stderr),
            wait,
            control,
        })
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

async fn environment_fixture() -> (support::SocketDir, Router, MockDriver, MockTransfer) {
    let tmp = support::SocketDir::create();
    let driver = MockDriver::default();
    let transfer = MockTransfer::default();
    let app = environment_router(
        &tmp.0.join("env.db"),
        "env-node".into(),
        Arc::new(driver.clone()),
        "manager".into(),
        NodeRuntimeOptions {
            instance_root: Some(tmp.0.clone()),
            ip_pool: Some("10.247.0.16/28".into()),
            object_transfer: Arc::new(transfer.clone()),
            ..Default::default()
        },
    )
    .unwrap();
    (tmp, app, driver, transfer)
}

const ENV: &str = "/internal/v1/environments";

fn env_request(run: &str) -> Value {
    json!({
        "runId": run,
        "tenantId": "tenant",
        "userId": "user",
        "revisionId": "env1",
        "ttlSeconds": 120,
        "package": {
            "files": {
                "agent.nix": r#"{ pkgs, ... }: {
                    schemaVersion = 2;
                    metadata = { name = "test"; version = "1"; };
                    software = with pkgs; [ jq ];
                    stdioMcp = [ { name = "echo"; package = pkgs.coreutils; executable = "cat"; args = [ "--stdio" ]; } ];
                }"#
            }
        }
    })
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
async fn environment_profile_is_stateless_and_rejects_workspaces_and_secrets_in_nix() {
    let (_tmp, mut app, driver, _transfer) = environment_fixture().await;
    for route in [
        "workspaces",
        "workspaces/ws",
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
    req["workspaceId"] = json!("legacy-ws");
    assert_eq!(
        send(&mut app, Method::POST, ENV, Some("manager"), Some(req))
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    for extra in [
        "s3Bucket = \"s3://user-private\";",
        "harness = {};",
        "pydanticAI = {};",
        "instructions = \"role\";",
        "memoryUri = \"mem\";",
        "profile = {};",
        "skills = [];",
        "software = [ pkgs.codex ];",
        "software = with pkgs; [ pydantic-ai ];",
        "stdioMcp = [{name=\"x\"; package=pkgs.codex; executable=\"codex\";}];",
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
    assert_eq!(a["driver"], "mock-vm");
    assert_eq!(a["inputDir"], "/workspace/inputs");
    assert_eq!(a["profileDir"], "/run/profiles");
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
async fn hydrates_verified_inputs_and_uploads_only_final_artifacts_to_user_s3() {
    let (tmp, mut app, driver, transfer) = environment_fixture().await;
    let input_bytes = b"version 3 spec content".to_vec();
    let input_sha = ids::sha256_hex(&input_bytes);
    let input_url = "https://user-s3.example.com/inputs/spec-v3.md?X-Amz-Signature=secret123";
    transfer
        .downloads
        .lock()
        .unwrap()
        .insert(input_url.into(), input_bytes.clone());

    // 错误 SHA-256 必须被拒绝且不保留租约。
    let mut bad_input = env_request("bad_sha");
    bad_input["inputs"] = json!([{
        "artifactId": "art_spec",
        "version": 3,
        "mountName": "docs/spec.md",
        "sha256": ids::sha256_hex(b"wrong"),
        "downloadUrl": input_url
    }]);
    assert_eq!(
        send(
            &mut app,
            Method::POST,
            ENV,
            Some("manager"),
            Some(bad_input)
        )
        .await
        .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );

    // 正确输入拉取并校验通过。
    let mut good = env_request("publish_s3");
    good["inputs"] = json!([{
        "artifactId": "art_spec",
        "version": 3,
        "mountName": "docs/spec.md",
        "sha256": input_sha,
        "sizeBytes": input_bytes.len(),
        "downloadUrl": input_url
    }]);
    let (code, _, body) = send(&mut app, Method::POST, ENV, Some("manager"), Some(good)).await;
    assert_eq!(
        code,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let hydrated = driver
        .hydrated_inputs
        .lock()
        .unwrap()
        .get("publish_s3")
        .cloned()
        .unwrap();
    assert_eq!(hydrated, vec![("docs/spec.md".to_owned(), input_bytes)]);

    // 模拟最终产物出现在 $ARTIFACT_DIR。
    let final_bytes = b"final report body".to_vec();
    let final_sha = ids::sha256_hex(&final_bytes);
    driver.final_artifacts.lock().unwrap().insert(
        "publish_s3".into(),
        vec![CollectedArtifact {
            original_name: "report.md".into(),
            sha256: final_sha.clone(),
            media_type: "text/markdown; charset=utf-8".into(),
            size_bytes: final_bytes.len() as u64,
            bytes: final_bytes.clone(),
        }],
    );

    // 使用预签名 PUT 上传最终产物。
    let put_url = "https://user-s3.example.com/final/report.md?X-Amz-Signature=putsig999";
    let (code, _, body) = send(
        &mut app,
        Method::POST,
        &format!("{ENV}/publish_s3/complete"),
        Some("manager"),
        Some(json!({
            "outputUpload": {
                "mode": "presigned_put",
                "files": [{
                    "fileName": "report.md",
                    "objectKey": "projects/p1/runs/publish_s3/report.md",
                    "uploadUrl": put_url
                }]
            }
        })),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let completed: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(completed["outcome"], "succeeded");
    assert_eq!(completed["artifacts"][0]["originalName"], "report.md");
    assert_eq!(
        completed["artifacts"][0]["objectKey"],
        "projects/p1/runs/publish_s3/report.md"
    );
    assert_eq!(completed["artifacts"][0]["sha256"], final_sha);
    assert_eq!(completed["artifacts"][0]["producerRunId"], "publish_s3");

    let uploaded = transfer.uploads.lock().unwrap();
    assert_eq!(uploaded.len(), 1);
    assert_eq!(uploaded[0].0, put_url);
    assert_eq!(uploaded[0].1, "text/markdown; charset=utf-8");
    assert_eq!(uploaded[0].2, final_sha);
    assert_eq!(uploaded[0].3, final_bytes);

    // 确认 S3 预签名参数绝不会写入节点 SQLite。
    let raw_db = fs::read(tmp.0.join("env.db")).unwrap();
    assert!(!raw_db.windows(9).any(|w| w == b"secret123"));
    assert!(!raw_db.windows(9).any(|w| w == b"putsig999"));
}

#[tokio::test]
async fn complete_rejects_missing_upload_target_when_final_artifacts_exist() {
    let (_tmp, mut app, driver, _transfer) = environment_fixture().await;
    lease_environment(&mut app, "needs_s3").await;
    driver.final_artifacts.lock().unwrap().insert(
        "needs_s3".into(),
        vec![CollectedArtifact {
            original_name: "video.mp4".into(),
            sha256: ids::sha256_hex(b"mp4"),
            media_type: "video/mp4".into(),
            size_bytes: 3,
            bytes: b"mp4".to_vec(),
        }],
    );
    let (code, _, _) = send(
        &mut app,
        Method::POST,
        &format!("{ENV}/needs_s3/complete"),
        Some("manager"),
        None,
    )
    .await;
    assert_eq!(code, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn dynamic_profile_mount_list_and_revoke_never_persists_or_echoes_secrets() {
    let (tmp, mut app, driver, transfer) = environment_fixture().await;
    let cookie_secret = "sessionid=super-secret-cookie-value";
    let token_secret = "ghp_super_secret_auth_token_12345";
    let profile_url = "https://profiles.internal/grants/g1";
    transfer
        .downloads
        .lock()
        .unwrap()
        .insert(profile_url.into(), cookie_secret.as_bytes().to_vec());

    // 启动时附带一个通过 HTTP 拉取的 Profile。
    let mut req = env_request("prof_run");
    req["profiles"] = json!([{
        "name": "douyin-cookies",
        "readOnly": true,
        "source": {
            "mode": "http_get",
            "url": profile_url,
            "sha256": ids::sha256_hex(cookie_secret.as_bytes()),
            "fileName": "cookies.txt"
        }
    }]);
    let (code, _, body) = send(&mut app, Method::POST, ENV, Some("manager"), Some(req)).await;
    assert_eq!(
        code,
        StatusCode::CREATED,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let lease: Value = serde_json::from_slice(&body).unwrap();
    let instance_id = lease["instanceId"].as_str().unwrap().to_owned();
    assert_eq!(lease["mountedProfiles"].as_array().unwrap().len(), 1);
    assert_eq!(
        lease["mountedProfiles"][0]["mountPath"],
        "/run/profiles/douyin-cookies"
    );
    assert!(!String::from_utf8_lossy(&body).contains(cookie_secret));

    // 运行中动态挂载另一个用户批准的 authToken Profile。
    let (code, _, body) = send(
        &mut app,
        Method::PUT,
        &format!("{ENV}/prof_run/profiles/github-auth"),
        Some("manager"),
        Some(json!({
            "name": "github-auth",
            "readOnly": true,
            "source": {
                "mode": "inline_files",
                "files": {
                    "token": token_secret
                }
            }
        })),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    assert!(!String::from_utf8_lossy(&body).contains(token_secret));
    assert_eq!(
        driver.profiles.lock().unwrap()[&instance_id]["github-auth"].files["token"],
        token_secret.as_bytes()
    );

    // 列表只返回元信息，不泄露凭据正文。
    let (code, _, body) = send(
        &mut app,
        Method::GET,
        &format!("{ENV}/prof_run/profiles"),
        Some("manager"),
        None,
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    let listed: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(listed["profiles"].as_array().unwrap().len(), 2);
    assert!(!String::from_utf8_lossy(&body).contains(token_secret));
    assert!(!String::from_utf8_lossy(&body).contains(cookie_secret));

    // 运行中即时撤销 Profile。
    let (code, _, _) = send(
        &mut app,
        Method::DELETE,
        &format!("{ENV}/prof_run/profiles/github-auth"),
        Some("manager"),
        None,
    )
    .await;
    assert_eq!(code, StatusCode::NO_CONTENT);
    assert!(!driver.profiles.lock().unwrap()[&instance_id].contains_key("github-auth"));

    // 确认 SQLite 磁盘文件中绝不包含任何 Profile 凭据或拉取链接。
    let raw_db = fs::read(tmp.0.join("env.db")).unwrap();
    assert!(
        !raw_db
            .windows(token_secret.len())
            .any(|w| w == token_secret.as_bytes())
    );
    assert!(
        !raw_db
            .windows(cookie_secret.len())
            .any(|w| w == cookie_secret.as_bytes())
    );
}

#[tokio::test]
#[ignore = "requires loopback sockets"]
async fn environment_websocket_scopes_roundtrips_and_handles_early_stdin_close() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{
        client_async,
        tungstenite::{Error as WsError, Message, client::IntoClientRequest},
    };
    let (tmp, mut app, _driver, _transfer) = environment_fixture().await;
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
    // 验证结构化 JSON 控制帧 `{"type":"eof"}`。
    ws.send(Message::Text(r#"{"type":"eof"}"#.into()))
        .await
        .unwrap();
    assert_eq!(
        ws.next().await.unwrap().unwrap().into_text().unwrap(),
        r#"{"exitCode":0}"#
    );

    // 验证子进程不读 stdin 提前退出时，向 stdin 写入不会误杀输出排空。
    let (mut fast_ws, _) = connect("shell", &a).await.unwrap();
    let _ = fast_ws.send(Message::Binary(vec![b'x'; 4096].into())).await;
    let mut collected_out = Vec::new();
    let mut exit_code = None;
    while let Some(Ok(msg)) = fast_ws.next().await {
        match msg {
            Message::Binary(data) if data.first() == Some(&1) => {
                collected_out.extend_from_slice(&data[1..]);
            }
            Message::Text(t) => {
                let v: Value = serde_json::from_str(&t).unwrap();
                exit_code = v["exitCode"].as_i64();
                break;
            }
            _ => {}
        }
    }
    assert_eq!(collected_out, b"fast-exit-output\n");
    assert_eq!(exit_code, Some(0));

    // 验证事件驱动撤销在取消租约后立即断开活跃 WebSocket。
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
    let ended = tokio::time::timeout(std::time::Duration::from_secs(2), active.next())
        .await
        .unwrap();
    assert!(matches!(
        ended,
        None | Some(Err(_)) | Some(Ok(Message::Close(_)))
    ));
    assert!(matches!(connect("echo",&a).await,Err(WsError::Http(r)) if r.status()==401));
    let _ = tmp;
    server.abort();
}

#[tokio::test]
async fn reservation_enforces_immutable_revision_limits_and_drain() {
    let (_tmp, mut app, driver, _transfer) = environment_fixture().await;
    let first = lease_environment(&mut app, "first").await;
    let second = lease_environment(&mut app, "second").await;
    assert_ne!(first["instanceId"], second["instanceId"]);
    assert_ne!(first["workDir"], second["workDir"]);

    // 重复 runId 冲突。
    assert_eq!(
        send(
            &mut app,
            Method::POST,
            ENV,
            Some("manager"),
            Some(env_request("first"))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );

    // 同 revisionId 修改 Nix 包体冲突。
    let mut changed = env_request("changed");
    let source = changed["package"]["files"]["agent.nix"]
        .as_str()
        .unwrap()
        .replace("jq", "curl");
    changed["package"]["files"]["agent.nix"] = json!(source);
    assert_eq!(
        send(&mut app, Method::POST, ENV, Some("manager"), Some(changed))
            .await
            .0,
        StatusCode::CONFLICT
    );

    // 启动时自定义 limits 超过租户配额返回 409。
    let mut oversized = env_request("oversized");
    oversized["limits"] = json!({
        "cpuPercent": 99999,
        "memoryBytes": 536870912,
        "tasksMax": 128
    });
    assert_eq!(
        send(
            &mut app,
            Method::POST,
            ENV,
            Some("manager"),
            Some(oversized)
        )
        .await
        .0,
        StatusCode::CONFLICT
    );

    // 排空后拒绝新租约。
    let (code, _, _) = send(
        &mut app,
        Method::PUT,
        "/internal/v1/node/drain",
        Some("manager"),
        Some(json!({"draining": true})),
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
    let (tmp, mut app, driver, _transfer) = environment_fixture().await;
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
    use agentcluster::implementation::sqlite::{instances, leases, migrations};
    let (tmp, mut app, _driver, _transfer) = environment_fixture().await;
    let expired = lease_environment(&mut app, "expired").await;
    let running = lease_environment(&mut app, "running").await;
    drop(app);
    let db = migrations::open(&tmp.0.join("env.db")).unwrap();
    db.execute(
        "UPDATE executions SET deadline=unixepoch()-1 WHERE run_id='expired'",
        [],
    )
    .unwrap();
    instances::reap(&db).unwrap();
    instances::recover_on_startup(&db).unwrap();
    instances::recover_on_startup(&db).unwrap();
    instances::reap(&db).unwrap();
    assert_eq!(instances::retired_containers(&db).unwrap().len(), 2);
    for (lease, expected) in [(expired, "expired"), (running, "interrupted")] {
        let run = lease["runId"].as_str().unwrap();
        let status = leases::get_environment(&db, run).unwrap();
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
    use agentcluster::{
        application::outbox::{OutboxHttpResponse, OutboxTransport, flush_run_events},
        implementation::sqlite::SqliteStore,
    };
    struct Receiver(Arc<Mutex<Vec<Value>>>);
    impl OutboxTransport for Receiver {
        fn post_json<'a>(
            &'a self,
            url: &'a str,
            node: &'a str,
            body: &'a [u8],
        ) -> BoxFuture<'a, Result<OutboxHttpResponse, String>> {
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
    let (tmp, mut app, _driver, _transfer) = environment_fixture().await;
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
    let store = SqliteStore::open(&tmp.0.join("env.db"), None).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let transport: Arc<dyn OutboxTransport> = Arc::new(Receiver(seen.clone()));
    assert_eq!(flush_run_events(&store, &transport, "http://test").await, 0);
    rusqlite::Connection::open(tmp.0.join("env.db"))
        .unwrap()
        .execute("UPDATE run_event_outbox SET next_attempt_at=0", [])
        .unwrap();
    assert_eq!(flush_run_events(&store, &transport, "http://test").await, 1);
    assert_eq!(flush_run_events(&store, &transport, "http://test").await, 0);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0], seen[1]);
    assert_eq!(seen[0]["runId"], "cb");
}
