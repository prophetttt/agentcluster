//! 租约级 stdio WebSocket 双向桥接适配器（后端无关，支持 nspawn 与 Firecracker vsock）。
//! 修复了子进程提前关闭 stdin 误杀输出排空的竞态，采用事件驱动租约撤销并附带服务端心跳。

use super::{HttpState, problem::Problem};
use crate::application::{
    leases::Permit,
    runtime::{GuestProcess, StdioProcess},
};
use axum::{
    extract::{
        Path as RoutePath, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, header},
    response::Response,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(30);

pub(super) async fn stdio(
    State(state): State<Arc<HttpState>>,
    headers: HeaderMap,
    RoutePath((run, tool)): RoutePath<(String, String)>,
    ws: WebSocketUpgrade,
) -> Result<Response, Problem> {
    if headers.contains_key(header::ORIGIN) {
        return Err(Problem::forbidden("仅允许可信客户端连接"));
    }
    let secret = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    let (grant, spec) = state.app.leases.stdio(&run, &tool, secret)?;
    Ok(ws
        .max_message_size(1024 * 1024)
        .max_frame_size(1024 * 1024)
        .on_upgrade(move |socket| bridge(socket, state, run, grant, spec)))
}

enum ClientControl {
    Eof,
    Kill,
    Disconnect,
}

fn parse_control_text(text: &str) -> Option<ClientControl> {
    if text == "eof" {
        return Some(ClientControl::Eof);
    }
    let parsed: Value = serde_json::from_str(text).ok()?;
    match parsed.get("type").and_then(|v| v.as_str()) {
        Some("eof") => Some(ClientControl::Eof),
        Some("kill") => Some(ClientControl::Kill),
        _ => None,
    }
}

async fn bridge(
    socket: WebSocket,
    state: Arc<HttpState>,
    run: String,
    mut grant: Permit,
    spec: StdioProcess,
) {
    let (mut sink, mut source) = socket.split();
    if !state.app.leases.active(&run) {
        return;
    }
    let Ok(GuestProcess {
        stdin,
        mut stdout,
        mut stderr,
        wait,
        control,
    }) = state.app.leases.spawn_stdio(&spec)
    else {
        let _ = sink
            .send(Message::Text(r#"{"error":"spawn_failed"}"#.into()))
            .await;
        return;
    };

    let mut stdin = Some(stdin);
    let input = async {
        while let Some(frame) = source.next().await {
            let Ok(frame) = frame else {
                return ClientControl::Disconnect;
            };
            match frame {
                Message::Binary(bytes) => {
                    if let Some(pipe) = stdin.as_mut()
                        && pipe.write_all(&bytes).await.is_err()
                    {
                        // 子进程提前关闭 stdin 不得中断 stdout/stderr 排空，静默关闭写入端即可。
                        stdin = None;
                    }
                }
                Message::Text(v) => match parse_control_text(&v) {
                    Some(ClientControl::Eof) => {
                        stdin = None;
                    }
                    Some(ClientControl::Kill) => return ClientControl::Kill,
                    Some(ClientControl::Disconnect) | None => return ClientControl::Disconnect,
                },
                Message::Ping(_) | Message::Pong(_) => (),
                Message::Close(_) => return ClientControl::Disconnect,
            }
        }
        ClientControl::Disconnect
    };

    let output = async {
        let mut out = [0u8; 16384];
        let mut err = [0u8; 16384];
        let (mut stdout_open, mut stderr_open) = (true, true);
        let mut ping = tokio::time::interval(HEARTBEAT_INTERVAL);
        ping.tick().await;
        while stdout_open || stderr_open {
            tokio::select! {
                _ = ping.tick() => {
                    sink.send(Message::Ping(Vec::new().into())).await.ok()?;
                }
                n = stdout.read(&mut out), if stdout_open => {
                    let n = n.ok()?;
                    if n == 0 {
                        stdout_open = false;
                        continue;
                    }
                    let mut bytes = Vec::with_capacity(n + 1);
                    bytes.push(1);
                    bytes.extend_from_slice(&out[..n]);
                    sink.send(Message::Binary(bytes.into())).await.ok()?;
                }
                n = stderr.read(&mut err), if stderr_open => {
                    let n = n.ok()?;
                    if n == 0 {
                        stderr_open = false;
                        continue;
                    }
                    let mut bytes = Vec::with_capacity(n + 1);
                    bytes.push(2);
                    bytes.extend_from_slice(&err[..n]);
                    sink.send(Message::Binary(bytes.into())).await.ok()?;
                }
            }
        }
        wait.await.ok()
    };

    let result = tokio::select! {
        _ = input => None,
        _ = grant.wait_revoked() => None,
        result = output => result,
    };
    if result.is_none() {
        control.kill().await;
    }
    drop(grant);
    if let Some(code) = result {
        let _ = sink
            .send(Message::Text(json!({"exitCode": code}).to_string().into()))
            .await;
    }
}
