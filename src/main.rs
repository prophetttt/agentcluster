use agentcluster::api_config::{self, ApiConfig};
use std::{env, error::Error};
mod blueprint;
mod codex;
mod control;
mod guest_socket;
mod instance_runtime;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let command = args
        .next()
        .ok_or("usage: agentcluster control|api-config|pack|assign-project|openapi [options]")?;
    if command == "openapi" {
        if args.next().is_some() {
            return Err("usage: agentcluster openapi".into());
        }
        println!("{}", control::openapi::json());
        return Ok(());
    }
    if command == "assign-project" {
        let usage = "usage: agentcluster assign-project PROJECT_ID USER_ID";
        let id = args.next().ok_or(usage)?.parse::<i64>()?;
        let user = args.next().ok_or(usage)?;
        if args.next().is_some() || !agentcluster::source_store::valid_id(&user) {
            return Err(usage.into());
        }
        let path = std::path::PathBuf::from(api_config::database_path());
        let _owner =
            agentcluster::ownership::acquire(&path, agentcluster::ownership::Service::Control)?;
        agentcluster::migrations::open(&path)?;
        let mut db = rusqlite::Connection::open(path)?;
        agentcluster::workspace::assign_legacy_project(&mut db, id, &user)?;
        return Ok(());
    }
    if command == "pack" {
        let dir = args.next().ok_or("usage: agentcluster pack DIRECTORY")?;
        if args.next().is_some() {
            return Err("usage: agentcluster pack DIRECTORY".into());
        }
        return blueprint::pack(std::path::Path::new(&dir));
    }
    if command == "api-config" {
        return configure_api(args.collect());
    }
    if command != "control" {
        return Err("usage: agentcluster control|api-config|pack|assign-project [options]".into());
    }
    let mut host = "0.0.0.0".to_owned();
    let mut port = 8080u16;
    let mut no_auth = matches!(
        env::var("AGENTCLUSTER_NO_AUTH").ok().as_deref(),
        Some("true" | "1")
    );
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--host" => host = args.next().ok_or("missing host")?,
            "--port" => port = args.next().ok_or("missing port")?.parse()?,
            "--no-auth" => no_auth = true,
            _ => return Err(format!("unknown argument: {arg}").into()),
        }
    }
    let token = match env::var("AGENTCLUSTER_ADMIN_TOKEN") {
        Ok(t) => t,
        Err(_) if no_auth => String::new(),
        Err(_) => return Err("control mode requires AGENTCLUSTER_ADMIN_TOKEN (or --no-auth for debug)".into()),
    };
    let _owner = agentcluster::ownership::acquire(
        std::path::Path::new(&api_config::database_path()),
        agentcluster::ownership::Service::Control,
    )?;
    let app = control::router_with_options(
        std::path::Path::new(&api_config::database_path()),
        token,
        no_auth,
    )?;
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

fn configure_api(args: Vec<String>) -> Result<(), Box<dyn Error>> {
    let db_path = api_config::database_path();
    let db_path = std::path::Path::new(&db_path);
    if args.as_slice() == ["list"] {
        let items = api_config::list(db_path)?;
        let metadata: Vec<_> = items.iter().map(config_metadata).collect();
        println!("{}", serde_json::to_string_pretty(&metadata)?);
        return Ok(());
    }
    if matches!(args.first().map(String::as_str), Some("get" | "delete")) {
        let id = match args.as_slice() {
            [_, kind] if kind == "model-gateway" => "model-gateway",
            _ => return Err(api_config_usage().into()),
        };
        if args[0] == "delete" {
            if !api_config::delete(db_path, id)? {
                return Err(format!("API configuration not found: {id}").into());
            }
            eprintln!("deleted API configuration for {id}");
        } else {
            let config = api_config::load(db_path, id)?
                .ok_or_else(|| format!("API configuration not found: {id}"))?;
            println!(
                "{}",
                serde_json::to_string_pretty(&config_metadata(&config))?
            );
        }
        return Ok(());
    }
    let config = match args.as_slice() {
        [action, kind, upstream, key_file] if action == "set" && kind == "model-gateway" => {
            ApiConfig {
                id: "model-gateway".into(),
                upstream_base: upstream.clone(),
                provider_key: std::fs::read_to_string(key_file)?
                    .trim_end_matches(['\r', '\n'])
                    .into(),
                client_token: String::new(),
            }
        }
        _ => return Err(api_config_usage().into()),
    };
    api_config::save(db_path, &config)?;
    eprintln!("saved API configuration for {}", config.id);
    Ok(())
}

fn config_metadata(config: &ApiConfig) -> serde_json::Value {
    serde_json::json!({
        "id": config.id,
        "upstreamBase": config.upstream_base,
        "hasProviderKey": !config.provider_key.is_empty(),
    })
}

fn api_config_usage() -> &'static str {
    "usage: agentcluster api-config list | get|delete model-gateway | set model-gateway UPSTREAM KEY_FILE"
}
