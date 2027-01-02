//! Run 执行租约生命周期编排、动态 Profile 挂载与最终产物 S3 发布。每个 Run 独占一份临时实例。

mod access;
mod profiles;
mod provision;

pub use access::Permit;

use super::runtime::{
    GuestProcess, InstanceHandle, ObjectTransfer, PackageParser, RuntimeDriver, StdioProcess,
};
use crate::concept::{
    Failure,
    artifact::PublishedArtifact,
    environment::{Environment, StdioMcp},
    ids,
    lease::{
        CompleteEnvironmentInput, CompleteEnvironmentResult, CredentialAction, EnvironmentInput,
        EnvironmentLease, EnvironmentStatus, LeaseIdentity,
    },
    network::UserNetwork,
    profile::MountedProfileView,
    resources::Limits,
};
use futures_util::future::BoxFuture;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};
use tokio::sync::{Notify, watch};

pub struct Reservation {
    pub run_id: String,
    pub instance: InstanceHandle,
    pub revision_id: String,
    pub environment: Environment,
    pub network: UserNetwork,
    pub limits: Limits,
    pub deadline: i64,
}

pub trait LeaseStore: Send + Sync {
    fn reserve(
        &self,
        input: EnvironmentInput,
        environment: Environment,
    ) -> Result<Reservation, Failure>;
    fn activate(
        &self,
        run: &str,
        instance: &str,
        revision: &str,
        path: &str,
        deadline: i64,
    ) -> Result<(), Failure>;
    fn provision_failed(&self, run: &str, instance: &str, reason: &str) -> Result<(), Failure>;
    fn active(&self, run: &str) -> bool;
    fn status(&self, run: &str) -> Result<EnvironmentStatus, Failure>;
    fn identity(&self, run: &str) -> Result<LeaseIdentity, Failure>;
    fn cancel(&self, run: &str) -> Result<(), Failure>;
    fn complete_publish(
        &self,
        run: &str,
        artifacts: &[PublishedArtifact],
    ) -> Result<(), LeaseError>;
    fn fail_leased(&self, run: &str);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrokerFailure {
    Denied,
    Unknown,
}

pub trait CredentialBroker: Send + Sync {
    fn is_configured(&self) -> bool;
    fn authorize<'a>(
        &'a self,
        node_id: &'a str,
        run_id: &'a str,
        identity: LeaseIdentity,
        action: CredentialAction,
    ) -> BoxFuture<'a, Result<(), BrokerFailure>>;
}

#[derive(Debug)]
pub enum LeaseError {
    State(Failure),
    Validation(&'static str),
    InvalidToken,
    UnknownTool,
    Forbidden(&'static str),
    Conflict(&'static str),
    Unavailable(&'static str),
}

impl From<Failure> for LeaseError {
    fn from(value: Failure) -> Self {
        Self::State(value)
    }
}

pub(super) struct Grant {
    pub(super) digest: String,
    pub(super) deadline: i64,
    pub(super) tools: Vec<StdioMcp>,
    pub(super) directory: String,
    pub(super) artifact_dir: String,
    pub(super) instance: InstanceHandle,
    pub(super) revoked_tx: watch::Sender<bool>,
    pub(super) profiles: Mutex<BTreeMap<String, MountedProfileView>>,
}

pub struct Leases {
    node_id: String,
    store: Arc<dyn LeaseStore>,
    parser: Arc<dyn PackageParser>,
    driver: Arc<dyn RuntimeDriver>,
    transfer: Arc<dyn ObjectTransfer>,
    broker: Arc<dyn CredentialBroker>,
    grants: Mutex<HashMap<String, Arc<Grant>>>,
    cleanup: Arc<Notify>,
    outbox: Arc<Notify>,
}

impl Leases {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        node_id: String,
        store: Arc<dyn LeaseStore>,
        parser: Arc<dyn PackageParser>,
        driver: Arc<dyn RuntimeDriver>,
        transfer: Arc<dyn ObjectTransfer>,
        broker: Arc<dyn CredentialBroker>,
        cleanup: Arc<Notify>,
        outbox: Arc<Notify>,
    ) -> Self {
        Self {
            node_id,
            store,
            parser,
            driver,
            transfer,
            broker,
            grants: Mutex::default(),
            cleanup,
            outbox,
        }
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, HashMap<String, Arc<Grant>>>, Failure> {
        self.grants.lock().map_err(|_| Failure::Storage)
    }

    fn notify_end(&self) {
        self.cleanup.notify_one();
        self.outbox.notify_one();
    }

    pub fn reap(&self) {
        if let Ok(mut grants) = self.grants.lock() {
            let now = ids::now_secs();
            grants.retain(|_, g| {
                if g.deadline <= now {
                    let _ = g.revoked_tx.send(true);
                    false
                } else {
                    true
                }
            });
        }
    }

    pub fn active(&self, run: &str) -> bool {
        self.store.active(run)
    }

    pub fn status(&self, run: &str) -> Result<EnvironmentStatus, Failure> {
        self.store.status(run)
    }

    pub fn spawn_stdio(&self, spec: &StdioProcess) -> std::io::Result<GuestProcess> {
        self.driver.spawn_stdio(spec)
    }

    pub fn cancel(&self, run: &str) -> Result<(), LeaseError> {
        let mut grants = self.lock()?;
        self.store.cancel(run)?;
        if let Some(grant) = grants.remove(run) {
            let _ = grant.revoked_tx.send(true);
        }
        self.notify_end();
        Ok(())
    }

    pub async fn complete(
        self: Arc<Self>,
        run: String,
        input: CompleteEnvironmentInput,
    ) -> Result<CompleteEnvironmentResult, LeaseError> {
        input.validate()?;
        // 先移除唯一内存授权以关闭新进程/Profile 准入，再收集最终产物并上传至用户 S3。
        let grant = {
            let mut grants = self.lock()?;
            let g = grants
                .get(&run)
                .ok_or(LeaseError::Conflict("租约已关闭或正在发布"))?;
            if Arc::strong_count(g) != 1 || !self.store.active(&run) {
                return Err(LeaseError::Conflict("请先关闭所有进程并检查租约"));
            }
            let removed = grants.remove(&run).unwrap();
            let _ = removed.revoked_tx.send(true);
            removed
        };

        let result = self.collect_and_publish(&run, &grant, input).await;
        if result.is_err() {
            self.store.fail_leased(&run);
        }
        self.notify_end();
        result
    }

    async fn collect_and_publish(
        &self,
        run: &str,
        grant: &Grant,
        input: CompleteEnvironmentInput,
    ) -> Result<CompleteEnvironmentResult, LeaseError> {
        let driver = self.driver.clone();
        let instance = grant.instance.clone();
        let run_owned = run.to_owned();
        let collected =
            tokio::task::spawn_blocking(move || driver.collect_artifacts(&instance, &run_owned))
                .await
                .map_err(|_| LeaseError::State(Failure::Storage))?
                .map_err(|_| LeaseError::Unavailable("最终产物收集失败"))?;

        let mut published = Vec::with_capacity(collected.len());
        if !collected.is_empty() {
            let target = input
                .output_upload
                .as_ref()
                .ok_or(LeaseError::Validation("存在最终产物但未提供 S3 上传目标"))?;
            for item in collected {
                let (url, object_key, headers) = target
                    .resolve(&item.original_name)
                    .ok_or(LeaseError::Validation("存在未授权上传目标的最终产物"))?;
                self.transfer
                    .put_bytes(&url, &headers, &item.media_type, &item.sha256, &item.bytes)
                    .await
                    .map_err(|_| LeaseError::Unavailable("上传最终产物至对象存储失败"))?;
                published.push(PublishedArtifact {
                    original_name: item.original_name,
                    object_key,
                    sha256: item.sha256,
                    media_type: item.media_type,
                    size_bytes: item.size_bytes,
                    producer_run_id: run.to_owned(),
                });
            }
        }

        self.store.complete_publish(run, &published)?;
        Ok(CompleteEnvironmentResult {
            run_id: run.to_owned(),
            outcome: "succeeded".to_owned(),
            artifacts: published,
        })
    }
}
