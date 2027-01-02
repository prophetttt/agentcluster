//! 租户私网绑定、资源配额设置与运行中容器两阶段调额用例。

use super::runtime::{InstanceHandle, RuntimeDriver};
use crate::concept::{
    Failure,
    ids::valid_id,
    resources::{Limits, Quota, TenantResourcesView},
};
use std::sync::Arc;

pub trait TenantStore: Send + Sync {
    fn assigned_network(&self, tenant_id: &str) -> Result<Option<String>, Failure>;
    fn set_network(&self, tenant_id: &str, cidr: Option<&str>) -> Result<Option<String>, Failure>;
    fn resource_summary(&self, tenant_id: &str) -> Result<TenantResourcesView, Failure>;
    fn set_quota(&self, tenant_id: &str, quota: Quota) -> Result<TenantResourcesView, Failure>;
    fn begin_resize(
        &self,
        tenant_id: &str,
        instance_id: &str,
        next: Limits,
    ) -> Result<InstanceHandle, Failure>;
    fn finish_resize(&self, instance_id: &str, applied: Option<Limits>) -> Result<(), Failure>;
}

#[derive(Debug)]
pub enum ResizeError {
    State(Failure),
    ApplyFailed,
}

impl From<Failure> for ResizeError {
    fn from(value: Failure) -> Self {
        Self::State(value)
    }
}

pub struct Tenants {
    store: Arc<dyn TenantStore>,
    driver: Arc<dyn RuntimeDriver>,
}

impl Tenants {
    pub fn new(store: Arc<dyn TenantStore>, driver: Arc<dyn RuntimeDriver>) -> Self {
        Self { store, driver }
    }

    pub fn get_network(&self, tenant_id: &str) -> Result<Option<String>, Failure> {
        if !valid_id(tenant_id) {
            return Err(Failure::Invalid);
        }
        self.store.assigned_network(tenant_id)
    }

    pub fn set_network(&self, tenant_id: &str, cidr: &str) -> Result<Option<String>, Failure> {
        self.store.set_network(tenant_id, Some(cidr))
    }

    pub fn delete_network(&self, tenant_id: &str) -> Result<(), Failure> {
        self.store.set_network(tenant_id, None).map(|_| ())
    }

    pub fn get_resources(&self, tenant_id: &str) -> Result<TenantResourcesView, Failure> {
        if !valid_id(tenant_id) {
            return Err(Failure::Invalid);
        }
        self.store.resource_summary(tenant_id)
    }

    pub fn set_quota(&self, tenant_id: &str, quota: Quota) -> Result<TenantResourcesView, Failure> {
        self.store.set_quota(tenant_id, quota)
    }

    pub async fn resize_instance(
        &self,
        tenant_id: &str,
        instance_id: &str,
        next: Limits,
    ) -> Result<(), ResizeError> {
        let handle = self.store.begin_resize(tenant_id, instance_id, next)?;
        let driver = self.driver.clone();
        let applied = tokio::task::spawn_blocking(move || driver.set_limits(&handle, next)).await;
        let ok = matches!(applied, Ok(Ok(())));
        let _ = self.store.finish_resize(instance_id, ok.then_some(next));
        if ok {
            Ok(())
        } else {
            Err(ResizeError::ApplyFailed)
        }
    }
}
