#[path = "../model_gateway.rs"]
mod model_gateway;
use agentcluster::api_config;
use agentcluster::gateway_store::GatewayStore;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let database_path = api_config::database_path();
    GatewayStore::open(std::path::Path::new(&database_path))?.recover_incomplete()?;
    let stored = api_config::load(std::path::Path::new(&database_path), "model-gateway")?
        .ok_or("model-gateway API configuration is missing")?;
    let config = model_gateway::Config {
        upstream_base: stored.upstream_base,
        provider_key: stored.provider_key,
        client_token: stored.client_token,
        database_path: Some(database_path.into()),
    };
    let router = model_gateway::router(config)?;
    let host = std::env::var("MODEL_GATEWAY_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port = std::env::var("MODEL_GATEWAY_PORT").unwrap_or_else(|_| "8787".into());
    let listener = tokio::net::TcpListener::bind(format!("{host}:{port}")).await?;
    axum::serve(listener, router).await?;
    Ok(())
}
