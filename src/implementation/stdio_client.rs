//! Harness-side transport. Read the per-lease token from a private file.
//! Never accept a node management credential or expose an unauthenticated listener.
use futures_util::{SinkExt, StreamExt};
use std::{env, error::Error, io::Write, net::SocketAddr};
use tokio_tungstenite::{
    client_async,
    tungstenite::{Message, client::IntoClientRequest},
};

pub async fn run(run: &str, tool: &str) -> Result<i32, Box<dyn Error>> {
    if !crate::concept::ids::valid_run_id(run) || !crate::concept::ids::valid_id(tool) {
        return Err("invalid run or tool".into());
    }
    let addr: SocketAddr = env::var("AGENTCLUSTER_STDIO_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:8080".into())
        .parse()?;
    if !addr.ip().is_loopback() {
        return Err("use a local trusted tunnel for remote nodes".into());
    }
    let token = std::fs::read_to_string(
        env::var_os("AGENTCLUSTER_STDIO_TOKEN_FILE")
            .ok_or("missing AGENTCLUSTER_STDIO_TOKEN_FILE")?,
    )?;
    let token = token.trim();
    if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid stdio token".into());
    }
    let mut request =
        format!("ws://{addr}/internal/v1/environments/{run}/stdio/{tool}").into_client_request()?;
    let mut bearer: axum::http::HeaderValue = format!("Bearer {token}").parse()?;
    bearer.set_sensitive(true);
    request.headers_mut().insert("Authorization", bearer);
    let stream = tokio::net::TcpStream::connect(addr).await?;
    let (socket, _) = client_async(request, stream)
        .await
        .map_err(|_| "stdio upgrade rejected")?;
    let (mut sink, mut source) = socket.split();
    // A subprocess may exit before the parent closes stdin. Don't block Tokio shutdown.
    let (sender, mut input) = tokio::sync::mpsc::channel(4);
    std::thread::spawn(move || {
        use std::io::Read;
        let mut stdin = std::io::stdin().lock();
        let mut buffer = [0; 16384];
        loop {
            match stdin.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => {
                    if sender.blocking_send(Ok(buffer[..n].to_vec())).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    let _ = sender.blocking_send(Err(e));
                    break;
                }
            }
        }
    });
    let upload = async {
        while let Some(bytes) = input.recv().await {
            sink.send(Message::Binary(bytes?.into())).await?;
        }
        sink.send(Message::Text("eof".into())).await?;
        std::future::pending::<Result<i32, Box<dyn Error>>>().await
    };
    let download = async {
        while let Some(frame) = source.next().await {
            match frame? {
                Message::Binary(data) => {
                    let writer: &mut dyn Write = match data.first() {
                        Some(1) => &mut std::io::stdout(),
                        Some(2) => &mut std::io::stderr(),
                        _ => return Err("invalid stdio stream".into()),
                    };
                    writer.write_all(&data[1..])?;
                    writer.flush()?;
                }
                Message::Text(text) => {
                    let result: serde_json::Value = serde_json::from_str(&text)?;
                    let code = result["exitCode"]
                        .as_i64()
                        .ok_or("guest process failed to start")?;
                    return Ok(if (0..=255).contains(&code) {
                        code as i32
                    } else {
                        1
                    });
                }
                Message::Close(_) => break,
                _ => (),
            }
        }
        Err("stdio closed before exit status".into())
    };
    tokio::select! {res=upload=>res,res=download=>res}
}
