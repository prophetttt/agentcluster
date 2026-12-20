use agentcluster::api_config::{self, ApiConfig};
use std::{env, error::Error};
mod control;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let command = args
        .next()
        .ok_or("usage: agentcluster control|api-config [options]")?;
    if command == "api-config" {
        return configure_api(args.collect());
    }
    if command != "control" {
        return Err("usage: agentcluster control|api-config [options]".into());
    }
    let mut host = "0.0.0.0".to_owned();
    let mut port = 8080u16;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--host" => host = args.next().ok_or("missing host")?,
            "--port" => port = args.next().ok_or("missing port")?.parse()?,
            _ => return Err(format!("unknown argument: {arg}").into()),
        }
    }
    let token = env::var("AGENTCLUSTER_ADMIN_TOKEN")
        .map_err(|_| "control mode requires AGENTCLUSTER_ADMIN_TOKEN")?;
    let app = control::router(std::path::Path::new(&api_config::database_path()), token)?;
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
            if !api_config::delete(db_path, &id)? {
                return Err(format!("API configuration not found: {id}").into());
            }
            eprintln!("deleted API configuration for {id}");
        } else {
            let config = api_config::load(db_path, &id)?
                .ok_or_else(|| format!("API configuration not found: {id}"))?;
            println!(
                "{}",
                serde_json::to_string_pretty(&config_metadata(&config))?
            );
        }
        return Ok(());
    }
    let config = match args.as_slice() {
        [action, kind, upstream, key_file, token_file]
            if action == "set" && kind == "model-gateway" =>
        {
            ApiConfig {
                id: "model-gateway".into(),
                upstream_base: upstream.clone(),
                provider_key: std::fs::read_to_string(key_file)?
                    .trim_end_matches(['\r', '\n'])
                    .into(),
                client_token: std::fs::read_to_string(token_file)?
                    .trim_end_matches(['\r', '\n'])
                    .into(),
            }
        }
        _ => return Err(api_config_usage().into()),
    };
    if config.upstream_base.is_empty()
        || (config.id == "model-gateway" && config.client_token.is_empty())
    {
        return Err("invalid API configuration".into());
    }
    api_config::save(db_path, &config)?;
    eprintln!("saved API configuration for {}", config.id);
    Ok(())
}

fn config_metadata(config: &ApiConfig) -> serde_json::Value {
    serde_json::json!({
        "id": config.id,
        "upstreamBase": config.upstream_base,
        "hasProviderKey": !config.provider_key.is_empty(),
        "hasClientToken": !config.client_token.is_empty(),
    })
}

fn api_config_usage() -> &'static str {
    "usage: agentcluster api-config list | get|delete model-gateway | set model-gateway UPSTREAM KEY_FILE TOKEN_FILE"
}
