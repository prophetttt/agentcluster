//! Harness-free leases. Only the controller can allocate, publish or cancel.
//! A worker gets an expiring capability for one environment's stdio only.
use super::*;
use crate::{
    artifact_publish,
    instance_runtime::StdioProcess,
    scheduler::{EnvironmentInput, EnvironmentStatus},
};
use axum::{
    extract::ws::{Message, WebSocket, WebSocketUpgrade},
    response::Response,
};
use futures_util::{SinkExt, StreamExt};
use std::collections::HashMap;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub(super) fn remove_scratch(root: &Path, id: &str) -> std::io::Result<()> {
    let base = root.join("workspace-outputs");
    if !ids::valid_id(id) || !id.starts_with("inst_") || base.is_symlink() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    match std::fs::remove_dir_all(base.join(id)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub(super) fn routes(router: Router<Arc<NodeApp>>) -> Router<Arc<NodeApp>> {
    router
        .route("/internal/v1/environments", post(create))
        .route(
            "/internal/v1/environments/{run_id}",
            get(status).delete(cancel),
        )
        .route(
            "/internal/v1/environments/{run_id}/stdio/{tool}",
            get(stdio),
        )
        .route(
            "/internal/v1/environments/{run_id}/complete",
            post(complete),
        )
        .route(
            "/internal/v1/environments/{run_id}/credential-actions",
            post(credential_action),
        )
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct EnvironmentLease {
    run_id: String,
    instance_id: String,
    container_name: String,
    expires_at: i64,
    /// One-time delivery. Never place this in a model prompt or guest.
    stdio_token: String,
    work_dir: String,
    artifact_dir: String,
    stdio_mcp: Vec<String>,
}

struct Grant {
    digest: String,
    deadline: i64,
    tools: Vec<crate::blueprint::StdioMcp>,
    directory: String,
    container: String,
    instance: String,
    storage_key: String,
}
#[derive(Default)]
pub(super) struct Registry(Mutex<HashMap<String, Arc<Grant>>>);

impl Registry {
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, HashMap<String, Arc<Grant>>>, Problem> {
        self.0.lock().map_err(|_| Problem::internal())
    }
    pub(super) fn reap(&self) {
        if let Ok(mut grants) = self.0.lock() {
            grants.retain(|_, g| g.deadline > ids::now_secs());
        }
    }
}

async fn create(
    State(state): State<Arc<NodeApp>>,
    headers: HeaderMap,
    body: Result<Json<EnvironmentInput>, axum::extract::rejection::JsonRejection>,
) -> Result<
    (
        StatusCode,
        [(header::HeaderName, &'static str); 1],
        Json<EnvironmentLease>,
    ),
    Problem,
> {
    authorize(&headers, &state)?;
    let Json(input) = body.map_err(|_| Problem::validation("无效的环境请求"))?;
    let token = ids::random_hex(32).map_err(|_| Problem::internal())?;
    let prepared = {
        let mut db = lock_db(&state)?;
        scheduler::reap(&db).map_err(|_| Problem::internal())?;
        scheduler::prepare_environment(&mut db, input, state.ip_pool.as_deref())
            .map_err(Problem::from_failure)?
    };
    // Keep ownership through provisioning even if the HTTP client disconnects.
    let task = tokio::spawn(async move {
        let scheduler::Reservation {
            run_id,
            instance_id,
            container_name,
            storage_key,
            revision_id,
            environment,
            network,
            limits,
            deadline,
        } = prepared;
        let mut log = instance_runtime::StartupLog::new(
            format!("run={run_id} scope=environment"),
            "provision",
        );
        let directory = format!("/workspace/out/{container_name}/runs/{run_id}");
        let artifacts = format!("{directory}/artifacts");
        let tools = environment.stdio_mcp.clone();
        let driver = state.driver.clone();
        let req = Provision {
            id: instance_id.clone(),
            name: container_name.clone(),
            environment,
            limits,
            network,
            workspace_key: storage_key.clone(),
        };
        let rid = run_id.clone();
        let provisioned = tokio::task::spawn_blocking(move || driver.provision(req, &rid)).await;
        let result = (|| {
            let db = lock_db(&state)?;
            let system_path = match provisioned {
                Ok(Ok(path)) => path,
                failure => {
                    let reason = match failure {
                        Ok(Err(e)) => e.to_string(),
                        _ => "provisioning task aborted".to_owned(),
                    };
                    eprintln!("environment startup failed run={run_id}: {reason}");
                    scheduler::abort_execution_reservation(&db, &run_id, "failed")
                        .map_err(|_| Problem::internal())?;
                    scheduler::mark_instance_failed(&db, &instance_id, &reason)
                        .map_err(|_| Problem::internal())?;
                    return Err(Problem::unavailable("环境构建或启动失败"));
                }
            };
            log.next("activate");
            scheduler::mark_instance_ready(&db, &instance_id, &system_path)
                .map_err(|_| Problem::internal())?;
            scheduler::record_revision_system_path(&db, &revision_id, &system_path)
                .map_err(|_| Problem::internal())?;
            if let Err(err) = scheduler::activate_environment(&db, &run_id) {
                let _ = scheduler::abort_execution_reservation(
                    &db,
                    &run_id,
                    if deadline <= ids::now_secs() {
                        "expired"
                    } else {
                        "interrupted"
                    },
                );
                return Err(Problem::from_failure(err));
            }
            Ok(())
        })();
        log.finish(result.is_ok());
        if let Err(err) = result {
            state.cleanup.notify_one();
            state.outbox_notify.notify_one();
            return Err(err);
        }
        let stdio_mcp = tools.iter().map(|m| m.name.clone()).collect();
        {
            let mut grants = state.environments.lock()?;
            if !active(&state, &run_id) {
                return Err(Problem::conflict("租约已失效"));
            }
            grants.insert(
                run_id.clone(),
                Arc::new(Grant {
                    digest: ids::sha256_hex(token.as_bytes()),
                    deadline,
                    directory: directory.clone(),
                    tools,
                    container: container_name.clone(),
                    instance: instance_id.clone(),
                    storage_key,
                }),
            );
        }
        Ok((
            StatusCode::CREATED,
            [(header::CACHE_CONTROL, "no-store")],
            Json(EnvironmentLease {
                run_id,
                instance_id,
                container_name,
                expires_at: deadline,
                stdio_token: token,
                work_dir: directory,
                artifact_dir: artifacts,
                stdio_mcp,
            }),
        ))
    });
    task.await.map_err(|_| Problem::internal())?
}

fn active(state: &NodeApp, run: &str) -> bool {
    state
        .db
        .lock()
        .ok()
        .and_then(|db| {
            db.query_row(
                "SELECT e.state='leased' AND e.deadline>unixepoch() AND i.state='running' AND
         w.state='active' AND e.workspace_epoch=w.epoch
         FROM executions e JOIN instances i USING(instance_id)
         JOIN local_workspaces w ON e.workspace_id=w.workspace_id WHERE e.run_id=?1",
                [run],
                |r| r.get::<_, bool>(0),
            )
            .ok()
        })
        .unwrap_or(false)
}

async fn status(
    State(state): State<Arc<NodeApp>>,
    headers: HeaderMap,
    RoutePath(run): RoutePath<String>,
) -> Result<Json<EnvironmentStatus>, Problem> {
    authorize(&headers, &state)?;
    let db = lock_db(&state)?;
    scheduler::get_environment(&db, &run)
        .map(Json)
        .map_err(Problem::from_failure)
}

fn cancel_lease(state: &NodeApp, run: &str) -> Result<(), Problem> {
    let mut grants = state.environments.lock()?;
    let db = lock_db(state)?;
    scheduler::cancel_environment(&db, run).map_err(Problem::from_failure)?;
    grants.remove(run);
    state.cleanup.notify_one();
    state.outbox_notify.notify_one();
    Ok(())
}
async fn cancel(
    State(state): State<Arc<NodeApp>>,
    headers: HeaderMap,
    RoutePath(run): RoutePath<String>,
) -> Result<StatusCode, Problem> {
    authorize(&headers, &state)?;
    cancel_lease(&state, &run)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn complete(
    State(state): State<Arc<NodeApp>>,
    headers: HeaderMap,
    RoutePath(run): RoutePath<String>,
) -> Result<StatusCode, Problem> {
    authorize(&headers, &state)?;
    let grant = {
        let mut grants = state.environments.lock()?;
        let g = grants
            .get(&run)
            .ok_or_else(|| Problem::conflict("租约已关闭或正在发布"))?;
        if Arc::strong_count(g) != 1 || !active(&state, &run) {
            return Err(Problem::conflict("请先关闭所有进程并检查租约"));
        }
        grants.remove(&run).unwrap()
    };
    tokio::task::spawn_blocking(move || {
        let result = publish(&state, &run, &grant);
        if result.is_err()
            && let Ok(db) = state.db.lock()
        {
            let _ = db.execute(
                "UPDATE executions SET state='ended', ended_at=unixepoch(),
                 outcome=CASE WHEN deadline<=unixepoch() THEN 'expired' ELSE 'failed' END
                 WHERE run_id=?1 AND state='leased'",
                [&run],
            );
        }
        state.cleanup.notify_one();
        state.outbox_notify.notify_one();
        result.map(|_| StatusCode::NO_CONTENT)
    })
    .await
    .map_err(|_| Problem::internal())?
}

fn publish(state: &NodeApp, run: &str, g: &Grant) -> Result<(), Problem> {
    let root = state
        .instance_root
        .as_deref()
        .ok_or_else(Problem::internal)?;
    let staged = artifact_publish::stage_run(root, &g.instance, &g.storage_key, &g.container, run)
        .map_err(|_| Problem::unavailable("产物收集失败"))?;
    let mut db = lock_db(state)?;
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|_| Problem::internal())?;
    let n = tx
        .execute(
            "UPDATE executions SET state='ended',outcome='succeeded',ended_at=unixepoch()
        WHERE run_id=?1 AND state='leased' AND deadline>unixepoch() AND EXISTS
        (SELECT 1 FROM local_workspaces w WHERE w.workspace_id=executions.workspace_id
         AND w.epoch=executions.workspace_epoch AND w.state='active')",
            [run],
        )
        .map_err(|_| Problem::internal())?;
    if n != 1 {
        return Err(Problem::conflict("租约或工作区已失效"));
    }
    let artifacts = staged
        .map(|s| s.commit())
        .transpose()
        .map_err(|_| Problem::unavailable("产物发布失败"))?
        .unwrap_or_default();
    tx.execute(
        "UPDATE executions SET artifacts_json=?1 WHERE run_id=?2",
        rusqlite::params![json!(artifacts).to_string(), run],
    )
    .map_err(|_| Problem::internal())?;
    tx.commit().map_err(|_| Problem::internal())
}

async fn stdio(
    State(state): State<Arc<NodeApp>>,
    headers: HeaderMap,
    RoutePath((run, tool)): RoutePath<(String, String)>,
    ws: WebSocketUpgrade,
) -> Result<Response, Problem> {
    if headers.contains_key(header::ORIGIN) {
        return Err(Problem::forbidden("仅允许 Harness 连接"));
    }
    let secret = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    let grants = state.environments.lock()?;
    let g = grants
        .get(&run)
        .filter(|g| g.digest == ids::sha256_hex(secret.as_bytes()))
        .ok_or_else(|| Problem::unauthenticated("无效的执行租约"))?;
    if !active(&state, &run) || Arc::strong_count(g) > 8 {
        return Err(Problem::conflict("租约已失效或进程数已达上限"));
    }
    let (program, args) = if tool == "shell" {
        (
            "bash".to_owned(),
            vec!["--noprofile".into(), "--norc".into(), "-s".into()],
        )
    } else {
        let m = g
            .tools
            .iter()
            .find(|m| m.name == tool)
            .ok_or_else(|| Problem::not_found("未声明的 stdio MCP"))?;
        (format!("ac-mcp-{}", m.name), m.args.clone())
    };
    let spec = StdioProcess {
        container: g.container.clone(),
        unit: format!("ac-tool-{}.service", ids::ulid("p")),
        directory: g.directory.clone(),
        program,
        args,
        seconds: (g.deadline - ids::now_secs()).max(1),
    };
    let grant = g.clone();
    drop(grants);
    Ok(ws
        .max_message_size(1024 * 1024)
        .max_frame_size(1024 * 1024)
        .on_upgrade(move |socket| bridge(socket, state, run, grant, spec)))
}

async fn bridge(
    socket: WebSocket,
    state: Arc<NodeApp>,
    run: String,
    grant: Arc<Grant>,
    spec: StdioProcess,
) {
    let (mut sink, mut source) = socket.split();
    if !active(&state, &run) {
        return;
    }
    let Ok(mut child) = state.driver.spawn_stdio(&spec) else {
        let _ = sink
            .send(Message::Text(r#"{"error":"spawn_failed"}"#.into()))
            .await;
        return;
    };
    let mut stdin = child.stdin.take();
    let (Some(mut stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
        let _ = child.kill().await;
        return;
    };
    let input = async {
        while let Some(Ok(frame)) = source.next().await {
            match frame {
                Message::Binary(bytes) => {
                    if let Some(pipe) = stdin.as_mut() {
                        if pipe.write_all(&bytes).await.is_err() {
                            break;
                        }
                    } else {
                        break;
                    }
                }
                Message::Text(v) if v == "eof" => {
                    drop(stdin.take());
                }
                Message::Ping(_) | Message::Pong(_) => (),
                _ => break,
            }
        }
    };
    let revoked = async {
        while active(&state, &run) {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    };
    let output = async {
        let mut out = [0; 16384];
        let mut err = [0; 16384];
        let (mut stdout_open, mut stderr_open) = (true, true);
        while stdout_open || stderr_open {
            let (stream, chunk) = tokio::select! {
                n = stdout.read(&mut out), if stdout_open => (1, &out[..n.ok()?]),
                n = stderr.read(&mut err), if stderr_open => (2, &err[..n.ok()?]),
            };
            if chunk.is_empty() {
                if stream == 1 {
                    stdout_open = false
                } else {
                    stderr_open = false
                }
                continue;
            }
            let mut bytes = Vec::with_capacity(chunk.len() + 1);
            bytes.push(stream);
            bytes.extend_from_slice(chunk);
            sink.send(Message::Binary(bytes.into())).await.ok()?;
        }
        Some(child.wait().await.ok()?.code().unwrap_or(-1))
    };
    let result = tokio::select! {
        _ = input => None,
        _ = revoked => None,
        result = output => result,
    };
    if result.is_none() {
        let _ = child.kill().await;
        let driver = state.driver.clone();
        let _ =
            tokio::task::spawn_blocking(move || driver.stop_service(&spec.container, &spec.unit))
                .await;
    }
    drop(grant);
    if let Some(code) = result {
        let _ = sink
            .send(Message::Text(json!({"exitCode":code}).to_string().into()))
            .await;
    }
}

// A broker outside the environment owns the authenticated browser / CLI.
// No free-form selector, URL, command, secret, cookie or broker output crosses this API.
#[derive(Deserialize, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CredentialAction {
    grant_id: String,
    action: Action,
}
#[derive(Deserialize, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    BrowserFill,
    BrowserSession,
    CliOperation,
}

async fn credential_action(
    State(state): State<Arc<NodeApp>>,
    headers: HeaderMap,
    RoutePath(run): RoutePath<String>,
    body: Result<Json<CredentialAction>, axum::extract::rejection::JsonRejection>,
) -> Result<StatusCode, Problem> {
    authorize(&headers, &state)?;
    // Axum's deserialization error can contain rejected input. Never reflect it.
    let Json(action) = body.map_err(|_| Problem::validation("无效的凭证操作"))?;
    if !ids::valid_id(&action.grant_id) || !action.grant_id.starts_with("grant_") {
        return Err(Problem::validation("需要独立签发的 grantId"));
    }
    let broker = std::env::var_os("AGENTCLUSTER_CREDENTIAL_BROKER_SOCKET")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| Problem::unavailable("未配置隔离凭证服务"))?;
    let _grant = state
        .environments
        .lock()?
        .get(&run)
        .cloned()
        .ok_or_else(|| Problem::conflict("无活动租约"))?;
    if !active(&state, &run) {
        return Err(Problem::conflict("租约已失效"));
    }
    let payload = lock_db(&state)?
        .query_row(
            "SELECT e.tenant_id, e.user_id, e.workspace_id, e.workspace_epoch, e.deadline
         FROM executions e JOIN local_workspaces w USING(workspace_id)
         WHERE e.run_id=?1 AND e.state='leased' AND e.deadline>unixepoch()
           AND w.epoch=e.workspace_epoch AND w.state='active'",
            [&run],
            |row| {
                Ok(json!({
                    "version": 1,
                    "nodeId": state.node_id,
                    "runId": run,
                    "tenantId": row.get::<_,String>(0)?,
                    "userId": row.get::<_,String>(1)?,
                    "workspaceId": row.get::<_,String>(2)?,
                    "workspaceEpoch": row.get::<_,i64>(3)?,
                    "deadline": row.get::<_,i64>(4)?,
                    "request": action
                }))
            },
        )
        .map_err(|_| Problem::conflict("租约已失效"))?;
    broker_request(&broker, &payload).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn broker_request(path: &Path, payload: &serde_json::Value) -> Result<(), Problem> {
    let result = tokio::time::timeout(Duration::from_secs(10), async {
        let mut stream = tokio::net::UnixStream::connect(path).await?;
        stream.write_all(payload.to_string().as_bytes()).await?;
        stream.shutdown().await?;
        let mut ack = Vec::new();
        stream.take(4).read_to_end(&mut ack).await?;
        Ok::<_, std::io::Error>(ack)
    })
    .await;
    match result {
        Ok(Ok(bytes)) if bytes == b"OK\n" => Ok(()),
        Ok(Ok(_)) => Err(Problem::forbidden("凭证服务未批准操作")),
        _ => Err(Problem::unavailable("凭证操作状态未知，请按 grantId 对账")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scratch_collection_never_follows_a_link_out_of_the_instance() {
        let node = crate::support::SocketDir::create();
        let base = node.0.join("workspace-outputs");
        let tmp = base.join("inst_example");
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(node.0.join("keep"), "published").unwrap();
        std::os::unix::fs::symlink(&node.0, tmp.join("link")).unwrap();
        assert!(remove_scratch(&node.0, "..").is_err());
        remove_scratch(&node.0, "inst_example").unwrap();
        assert!(node.0.join("keep").exists());
        assert!(!tmp.exists());
    }
    #[tokio::test]
    #[ignore = "requires local socket"]
    async fn broker_never_forwards_an_unexpected_secret() {
        let node = crate::support::SocketDir::create();
        let path = node.0.join("test.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let peer = tokio::spawn(async move {
            for reply in ["OK\n", "OK\nprivate-cookie"] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut data = String::new();
                stream.read_to_string(&mut data).await.unwrap();
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&data).unwrap()["grantId"],
                    "grant_ref"
                );
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let msg = json!({"grantId":"grant_ref"});
        broker_request(&path, &msg).await.unwrap();
        let err = broker_request(&path, &msg).await.unwrap_err();
        assert_eq!(err.status, 403);
        assert!(!err.detail.contains("private-cookie"));
        peer.await.unwrap();
    }
}
