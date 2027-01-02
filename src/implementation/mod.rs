//! 实现层：宿主机、持久化存储、对象传输与网络协议适配器，以及顶层依赖装配根。
//! 各子适配器仅实现应用层端口，彼此之间不发生横向交叉引用。

pub mod artifacts;
pub mod blueprint;
pub mod broker;
pub mod http;
pub mod nixos;
pub mod object_transfer;
pub mod ownership;
pub mod sqlite;
pub mod stdio_client;
pub mod transport;

use crate::application::{
    ApplicationPorts, NodeApplication,
    outbox::OutboxTransport,
    runtime::{ObjectTransfer, RuntimeDriver},
};
use axum::Router;
use std::{
    error::Error,
    path::{Path, PathBuf},
    sync::Arc,
};

pub struct NodeRuntimeOptions {
    pub ip_pool: Option<String>,
    pub instance_root: Option<PathBuf>,
    pub webhook_url: Option<String>,
    pub outbox_transport: Arc<dyn OutboxTransport>,
    pub object_transfer: Arc<dyn ObjectTransfer>,
}

impl Default for NodeRuntimeOptions {
    fn default() -> Self {
        Self {
            ip_pool: None,
            instance_root: None,
            webhook_url: None,
            outbox_transport: Arc::new(transport::DefaultOutboxTransport::default()),
            object_transfer: Arc::new(object_transfer::HttpObjectTransfer),
        }
    }
}

pub fn router_with_options(db_path: &Path, token: String) -> Result<Router, Box<dyn Error>> {
    let node_id = std::env::var("AGENTCLUSTER_NODE_ID").unwrap_or_else(|_| "local".into());
    let non_empty = |k: &str| {
        std::env::var(k)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    };
    let root = non_empty("AGENTCLUSTER_INSTANCE_ROOT").map(PathBuf::from);
    let Some(root_path) = root.clone().filter(|p| p.is_absolute()) else {
        return Err(
            "require AGENTCLUSTER_NODE_TOKEN and absolute AGENTCLUSTER_INSTANCE_ROOT".into(),
        );
    };
    let opts = NodeRuntimeOptions {
        ip_pool: non_empty("AGENTCLUSTER_IP_POOL"),
        instance_root: Some(root_path.clone()),
        webhook_url: non_empty("AGENTCLUSTER_WEBHOOK_URL")
            .or_else(|| non_empty("AGENTCLUSTER_SCHEDULER_URL")),
        outbox_transport: Arc::new(transport::DefaultOutboxTransport::from_env()),
        object_transfer: Arc::new(object_transfer::HttpObjectTransfer),
    };
    environment_router(
        db_path,
        node_id,
        Arc::new(nixos::LocalNixos::new(root_path)),
        token,
        opts,
    )
}

pub fn environment_router(
    db_path: &Path,
    node_id: String,
    driver: Arc<dyn RuntimeDriver>,
    token: String,
    opts: NodeRuntimeOptions,
) -> Result<Router, Box<dyn Error>> {
    if opts.instance_root.filter(|p| p.is_absolute()).is_none() || token.trim().is_empty() {
        return Err(
            "require AGENTCLUSTER_NODE_TOKEN and absolute AGENTCLUSTER_INSTANCE_ROOT".into(),
        );
    }
    let store = Arc::new(sqlite::SqliteStore::open(db_path, opts.ip_pool)?);
    let ports = ApplicationPorts {
        leases: store.clone(),
        tenants: store.clone(),
        outbox: store.clone(),
        lifecycle: store,
        parser: Arc::new(blueprint::NixPackageParser),
        driver,
        transfer: opts.object_transfer,
        broker: Arc::new(broker::UnixCredentialBroker),
        outbox_transport: opts.outbox_transport,
    };
    let app = NodeApplication::start(node_id, opts.webhook_url, ports)?;
    Ok(http::router(app, token))
}
