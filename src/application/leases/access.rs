use super::{
    Arc, BrokerFailure, CredentialAction, Grant, LeaseError, Leases, StdioMcp, StdioProcess, ids,
};
use std::time::Duration;
use tokio::sync::watch;

/// 存活期间持有租约引用计数，阻止 `complete` 在子进程、Profile 操作或凭证动作结束前关闭租约。
pub struct Permit {
    grant: Arc<Grant>,
    revoked: watch::Receiver<bool>,
}

impl Permit {
    pub(super) fn new(grant: Arc<Grant>) -> Self {
        let revoked = grant.revoked_tx.subscribe();
        Self { grant, revoked }
    }

    pub(super) fn grant(&self) -> &Grant {
        &self.grant
    }

    /// 事件驱动等待租约被撤销或到期，避免后台高频轮询 SQLite。
    pub async fn wait_revoked(&mut self) {
        if *self.revoked.borrow() {
            return;
        }
        let remaining = (self.grant.deadline - ids::now_secs()).max(0) as u64;
        let timeout = tokio::time::sleep(Duration::from_secs(remaining));
        tokio::pin!(timeout);
        loop {
            tokio::select! {
                _ = &mut timeout => return,
                changed = self.revoked.changed() => {
                    if changed.is_err() || *self.revoked.borrow() {
                        return;
                    }
                }
            }
        }
    }
}

const MAX_PROCESSES: usize = 8;

impl Leases {
    pub(super) fn operation_permit(&self, run: &str) -> Result<Permit, LeaseError> {
        let grant = self
            .lock()?
            .get(run)
            .cloned()
            .ok_or(LeaseError::Conflict("无活动租约"))?;
        if !self.store.active(run) {
            return Err(LeaseError::Conflict("租约已失效"));
        }
        Ok(Permit::new(grant))
    }

    pub async fn authorize_credential(
        &self,
        run: &str,
        action: CredentialAction,
    ) -> Result<(), LeaseError> {
        if action.validate().is_err() {
            return Err(LeaseError::Validation("需要独立签发的 grantId"));
        }
        if !self.broker.is_configured() {
            return Err(LeaseError::Unavailable("未配置隔离凭证服务"));
        }
        let _permit = self.operation_permit(run)?;
        let identity = self
            .store
            .identity(run)
            .map_err(|_| LeaseError::Conflict("租约已失效"))?;
        self.broker
            .authorize(&self.node_id, run, identity, action)
            .await
            .map_err(|err| match err {
                BrokerFailure::Denied => LeaseError::Forbidden("凭证服务未批准操作"),
                BrokerFailure::Unknown => {
                    LeaseError::Unavailable("凭证操作状态未知，请按 grantId 对账")
                }
            })
    }

    pub fn stdio(
        &self,
        run: &str,
        tool: &str,
        secret: &str,
    ) -> Result<(Permit, StdioProcess), LeaseError> {
        let grants = self.lock()?;
        let g = grants
            .get(run)
            .filter(|g| g.digest == ids::sha256_hex(secret.as_bytes()))
            .ok_or(LeaseError::InvalidToken)?;
        if !self.store.active(run) || Arc::strong_count(g) > MAX_PROCESSES {
            return Err(LeaseError::Conflict("租约已失效或进程数已达上限"));
        }
        let (program, args) =
            StdioMcp::resolve_command(&g.tools, tool).ok_or(LeaseError::UnknownTool)?;
        let spec = StdioProcess {
            instance: g.instance.clone(),
            unit: format!("ac-tool-{}.service", ids::ulid("p")),
            directory: g.directory.clone(),
            artifact_dir: g.artifact_dir.clone(),
            program,
            args,
            seconds: (g.deadline - ids::now_secs()).max(1),
        };
        Ok((Permit::new(g.clone()), spec))
    }
}
