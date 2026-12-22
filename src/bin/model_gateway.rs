#[path = "../model_gateway.rs"]
mod model_gateway;
use agentcluster::api_config;
use agentcluster::gateway_store::GatewayStore;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let database_path = api_config::database_path();
    let _owner = agentcluster::ownership::acquire(
        std::path::Path::new(&database_path),
        agentcluster::ownership::Service::Gateway,
    )?;
    GatewayStore::open(std::path::Path::new(&database_path))?.recover_incomplete()?;
    let router = model_gateway::router(database_path.into())?;
    let host = std::env::var("MODEL_GATEWAY_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port = std::env::var("MODEL_GATEWAY_PORT").unwrap_or_else(|_| "8787".into());
    let listener = tokio::net::TcpListener::bind(format!("{host}:{port}")).await?;
    axum::serve(listener, router).await?;
    Ok(())
}
