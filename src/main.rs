use agentcluster::{Config, Profile, router};
use std::{collections::BTreeMap, env, error::Error};
mod control;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let role = args
        .next()
        .ok_or("usage: agentcluster gateway|worker|control [--host IP] [--port PORT]")?;
    let mut host = "0.0.0.0".to_owned();
    let mut port = 8080u16;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--host" => host = args.next().ok_or("missing host")?,
            "--port" => port = args.next().ok_or("missing port")?.parse()?,
            _ => return Err(format!("unknown argument: {arg}").into()),
        }
    }
    let profile = match env::var("AGENT_PROFILE") {
        Ok(path) => Some(serde_json::from_str::<Profile>(&std::fs::read_to_string(
            path,
        )?)?),
        Err(_) => None,
    };
    let app = if role == "control" {
        axum::Router::new()
    } else {
        router(Config {
            role: role.clone(),
            profile,
            agents: serde_json::from_str::<BTreeMap<String, String>>(
                &env::var("AGENTCLUSTER_AGENTS").unwrap_or("{}".into()),
            )?,
            agent_id: env::var("AGENT_ID").unwrap_or("agent-1".into()),
            upstream: env::var("LLM_BASE_URL").unwrap_or_default(),
            api_key: env::var("LLM_API_KEY").unwrap_or_default(),
        })
        .map_err(std::io::Error::other)?
    };
    let app = match env::var("AGENTCLUSTER_ADMIN_TOKEN") {
        Ok(token) => app.merge(control::router(
            std::path::Path::new(
                &env::var("AGENTCLUSTER_DB").unwrap_or_else(|_| "agentcluster.sqlite3".into()),
            ),
            token,
        )?),
        Err(_) if role == "control" => {
            return Err("control mode requires AGENTCLUSTER_ADMIN_TOKEN".into());
        }
        Err(_) => app,
    };
    let listener = tokio::net::TcpListener::bind((host.as_str(), port)).await?;
    eprintln!("agentcluster listening on {}", listener.local_addr()?);
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            #[cfg(unix)]
            {
                let mut term =
                    tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                        .expect("SIGTERM handler");
                tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = term.recv() => {} }
            }
            #[cfg(not(unix))]
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
