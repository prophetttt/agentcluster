//! 应用层：运行时用例编排、后台维护循环与抽象端口（Trait）。
//! 仅依赖概念层，不引入具体数据库驱动、HTTP/OpenAPI 框架、Nix 解析器或宿主命令。

pub mod leases;
pub mod lifecycle;
pub mod outbox;
pub mod runtime;
pub mod startup;
pub mod tenants;

use crate::concept::ids;
use leases::{CredentialBroker, LeaseStore, Leases};
use lifecycle::{LifecycleStore, NodeLifecycle};
use outbox::{OutboxService, OutboxStore, OutboxTransport};
use runtime::{ObjectTransfer, PackageParser, RuntimeDriver};
use std::{error::Error, sync::Arc};
use tenants::{TenantStore, Tenants};
use tokio::sync::Notify;

pub struct ApplicationPorts {
    pub leases: Arc<dyn LeaseStore>,
    pub tenants: Arc<dyn TenantStore>,
    pub outbox: Arc<dyn OutboxStore>,
    pub lifecycle: Arc<dyn LifecycleStore>,
    pub parser: Arc<dyn PackageParser>,
    pub driver: Arc<dyn RuntimeDriver>,
    pub transfer: Arc<dyn ObjectTransfer>,
    pub broker: Arc<dyn CredentialBroker>,
    pub outbox_transport: Arc<dyn OutboxTransport>,
}

pub struct NodeApplication {
    pub leases: Arc<Leases>,
    pub tenants: Tenants,
    pub outbox: OutboxService,
    pub lifecycle: NodeLifecycle,
}

impl NodeApplication {
    pub fn start(
        node_id: String,
        webhook_url: Option<String>,
        ports: ApplicationPorts,
    ) -> Result<Arc<Self>, Box<dyn Error>> {
        if !ids::valid_id(&node_id) {
            return Err("invalid AGENTCLUSTER_NODE_ID".into());
        }
        let stale = ports
            .lifecycle
            .init_and_recover(&node_id)
            .map_err(|_| "failed to initialize and recover node state")?;

        let cleanup = Arc::new(Notify::new());
        let outbox_notify = Arc::new(Notify::new());

        let leases = Arc::new(Leases::new(
            node_id.clone(),
            ports.leases,
            ports.parser,
            ports.driver.clone(),
            ports.transfer,
            ports.broker,
            cleanup.clone(),
            outbox_notify.clone(),
        ));
        let tenants = Tenants::new(ports.tenants, ports.driver.clone());
        let outbox = OutboxService::new(
            ports.outbox,
            ports.outbox_transport,
            webhook_url,
            outbox_notify,
        );
        let lifecycle = NodeLifecycle::new(node_id, ports.lifecycle, ports.driver, cleanup);

        let app = Arc::new(Self {
            leases,
            tenants,
            outbox,
            lifecycle,
        });
        NodeLifecycle::spawn_workers(&app, stale);
        Ok(app)
    }
}
