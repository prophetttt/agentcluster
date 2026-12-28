mod stdio_client;
use agentcluster::{artifact_publish, blueprint, node_api, ownership};
use std::{env, error::Error, path::Path};

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args().skip(1);
    let command = args
        .next()
        .ok_or("usage: agentcluster serve|control|pack|openapi|publish|stdio [options]")?;

    if command == "stdio" {
        let (Some(run), Some(tool), None) = (args.next(), args.next(), args.next()) else {
            return Err("usage: agentcluster stdio RUN_ID shell|MCP_NAME".into());
        };
        std::process::exit(stdio_client::run(&run, &tool).await?);
    }

    if command == "publish" {
        const USAGE: &str = "usage: agentcluster publish DIRECTORY CONTAINER_ID EXTENSION < input";
        let directory = args.next().ok_or(USAGE)?;
        let container_id = args.next().ok_or(USAGE)?;
        let extension = args.next().ok_or(USAGE)?;
        if args.next().is_some() {
            return Err(USAGE.into());
        }
        let path = artifact_publish::publish_readonly(
            Path::new(&directory),
            &container_id,
            &extension,
            std::io::stdin().lock(),
        )?;
        println!("{}", path.display());
        return Ok(());
    }

    if command == "openapi" {
        if args.next().is_some() {
            return Err("usage: agentcluster openapi".into());
        }
        println!("{}", node_api::openapi_json());
        return Ok(());
    }

    if command == "pack" {
        let dir = args.next().ok_or("usage: agentcluster pack DIRECTORY")?;
        if args.next().is_some() {
            return Err("usage: agentcluster pack DIRECTORY".into());
        }
        return blueprint::pack(Path::new(&dir));
    }

    if !matches!(command.as_str(), "serve" | "control") {
        return Err(
            "usage: agentcluster serve|control|pack|openapi|publish|stdio [options]".into(),
        );
    }

    let mut host = "127.0.0.1".to_owned();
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

    if no_auth {
        return Err("environment mode requires authentication, unset AGENTCLUSTER_NO_AUTH".into());
    }
    let token = match env::var("AGENTCLUSTER_NODE_TOKEN")
        .or_else(|_| env::var("AGENTCLUSTER_ADMIN_TOKEN"))
    {
        Ok(t) => t,
        Err(_) => {
            return Err(
                "serve mode requires AGENTCLUSTER_NODE_TOKEN (or AGENTCLUSTER_ADMIN_TOKEN)".into(),
            );
        }
    };

    let db_path = ownership::database_path();
    let _owner = ownership::acquire(Path::new(&db_path), ownership::Service::Node)?;
    let app = node_api::router_with_options(Path::new(&db_path), token)?;

    let listener = tokio::net::TcpListener::bind((host.as_str(), port)).await?;
    eprintln!("agentcluster node listening on {}", listener.local_addr()?);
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
