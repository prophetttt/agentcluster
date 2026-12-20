#[path = "../model_gateway.rs"]
mod model_gateway;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = model_gateway::Config {
        upstream_base: std::env::var("MODEL_GATEWAY_UPSTREAM")?,
        provider_key: std::env::var("MODEL_GATEWAY_PROVIDER_KEY").unwrap_or_default(),
        client_token: std::env::var("MODEL_GATEWAY_CLIENT_TOKEN")?,
    };
    let router = model_gateway::router(config)?;
    let host = std::env::var("MODEL_GATEWAY_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port = std::env::var("MODEL_GATEWAY_PORT").unwrap_or_else(|_| "8787".into());
    let listener = tokio::net::TcpListener::bind(format!("{host}:{port}")).await?;
    axum::serve(listener, router).await?;
    Ok(())
}
