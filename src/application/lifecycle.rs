//! 节点排空、启动崩溃恢复、空闲实例退役与后台定期回收/出站巡检循环。

use super::{
    NodeApplication,
    runtime::{InstanceHandle, RuntimeDriver},
};
use crate::concept::{Failure, lease::NodeStats};
use std::{sync::Arc, time::Duration};
use tokio::sync::Notify;

pub trait LifecycleStore: Send + Sync {
    fn init_and_recover(&self, node_id: &str) -> Result<Vec<InstanceHandle>, Failure>;
    fn node_status(&self) -> Result<(bool, NodeStats), Failure>;
    fn set_drain(&self, draining: bool) -> Result<NodeStats, Failure>;
    fn reap_and_collect_retired(&self) -> Vec<InstanceHandle>;
    fn retire_idle_instances(
        &self,
        tenant_id: &str,
        pool_key: Option<&str>,
        instance_id: Option<&str>,
    ) -> Result<Vec<InstanceHandle>, Failure>;
    fn mark_instance_stopped(&self, instance_id: &str);
}

#[derive(Debug)]
pub enum RetireError {
    State(Failure),
    DestroyFailed,
}

impl From<Failure> for RetireError {
    fn from(value: Failure) -> Self {
        Self::State(value)
    }
}

pub struct NodeLifecycle {
    node_id: String,
    store: Arc<dyn LifecycleStore>,
    driver: Arc<dyn RuntimeDriver>,
    cleanup: Arc<Notify>,
}

impl NodeLifecycle {
    pub fn new(
        node_id: String,
        store: Arc<dyn LifecycleStore>,
        driver: Arc<dyn RuntimeDriver>,
        cleanup: Arc<Notify>,
    ) -> Self {
        Self {
            node_id,
            store,
            driver,
            cleanup,
        }
    }

    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    pub fn status(&self) -> Result<(bool, NodeStats), Failure> {
        self.store.node_status()
    }

    pub fn set_drain(&self, draining: bool) -> Result<NodeStats, Failure> {
        self.store.set_drain(draining)
    }

    pub async fn retire_instances(
        &self,
        tenant_id: &str,
        pool_key: Option<&str>,
        instance_id: Option<&str>,
    ) -> Result<usize, RetireError> {
        let targets = self
            .store
            .retire_idle_instances(tenant_id, pool_key, instance_id)?;
        let mut retired_count = 0usize;
        for handle in targets {
            let inst_id = handle.instance_id.clone();
            if self.destroy_instance(handle).await {
                self.store.mark_instance_stopped(&inst_id);
                retired_count += 1;
            } else {
                eprintln!("retire destroy failed for {inst_id}");
                self.cleanup.notify_one();
                return Err(RetireError::DestroyFailed);
            }
        }
        Ok(retired_count)
    }

    /// 销毁实例并由驱动层彻底清理本次 Run 的全部临时输入、Profile 内存盘与 scratch 目录。
    pub async fn destroy_instance(&self, handle: InstanceHandle) -> bool {
        let driver = self.driver.clone();
        tokio::task::spawn_blocking(move || driver.destroy(&handle).is_ok())
            .await
            .unwrap_or(false)
    }

    pub(super) fn spawn_workers(app: &Arc<NodeApplication>, stale: Vec<InstanceHandle>) {
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        Self::spawn_maintenance(app, stale);
        Self::spawn_outbox_worker(app);
    }

    fn spawn_maintenance(app: &Arc<NodeApplication>, stale: Vec<InstanceHandle>) {
        let cleanup = app.lifecycle.cleanup.clone();
        let weak = Arc::downgrade(app);
        tokio::spawn(async move {
            if let Some(node) = weak.upgrade() {
                for handle in stale {
                    node.lifecycle.destroy_instance(handle).await;
                }
            }
            let mut timer = tokio::time::interval(Duration::from_secs(15));
            loop {
                tokio::select! {
                    _ = timer.tick() => {}
                    _ = cleanup.notified() => {}
                }
                let Some(node) = weak.upgrade() else { break };
                node.leases.reap();
                let retired = node.lifecycle.store.reap_and_collect_retired();
                node.outbox.notify().notify_one();
                for handle in retired {
                    let inst_id = handle.instance_id.clone();
                    if node.lifecycle.destroy_instance(handle).await {
                        node.lifecycle.store.mark_instance_stopped(&inst_id);
                    } else {
                        eprintln!("instance cleanup failed for {inst_id}");
                    }
                }
            }
        });
    }

    fn spawn_outbox_worker(app: &Arc<NodeApplication>) {
        if !app.outbox.has_scheduler() {
            return;
        }
        let notify = app.outbox.notify();
        let weak = Arc::downgrade(app);
        tokio::spawn(async move {
            let mut timer = tokio::time::interval(Duration::from_secs(1));
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                let Some(node) = weak.upgrade() else { break };
                node.outbox.flush_once().await;
                drop(node);
                tokio::select! {
                    _ = timer.tick() => {}
                    _ = notify.notified() => {}
                }
            }
        });
    }
}
