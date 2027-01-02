//! 容器资源限额、租户配额核算与两阶段扩容上限预留规则。

use super::{Failure, ids::valid_id};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Limits {
    pub cpu_percent: u32,
    pub memory_bytes: i64,
    pub tasks_max: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            cpu_percent: 100,
            memory_bytes: 512 << 20,
            tasks_max: 128,
        }
    }
}

impl Limits {
    pub fn validate_resize(self) -> Result<(), Failure> {
        if self.cpu_percent == 0 || self.memory_bytes <= 0 || self.tasks_max == 0 {
            return Err(Failure::Invalid);
        }
        Ok(())
    }

    /// 调额落地前先按新旧峰值占用配额，避免 cgroup 部分生效导致超卖。
    pub fn hold_max(self, next: Self) -> Self {
        Self {
            cpu_percent: self.cpu_percent.max(next.cpu_percent),
            memory_bytes: self.memory_bytes.max(next.memory_bytes),
            tasks_max: self.tasks_max.max(next.tasks_max),
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Quota {
    pub max_instances: u32,
    pub max_cpu_percent: u32,
    pub max_memory_bytes: i64,
}

impl Default for Quota {
    fn default() -> Self {
        let n = 20;
        Self {
            max_instances: n,
            max_cpu_percent: n * Limits::default().cpu_percent,
            max_memory_bytes: i64::from(n) * Limits::default().memory_bytes,
        }
    }
}

impl Quota {
    pub fn validate_for_tenant(self, tenant_id: &str) -> Result<(), Failure> {
        if !valid_id(tenant_id) || self.max_memory_bytes < 0 {
            return Err(Failure::Invalid);
        }
        Ok(())
    }

    pub fn initial_limits(self) -> Result<Limits, Failure> {
        let mut limits = Limits::default();
        limits.cpu_percent = limits.cpu_percent.min(self.max_cpu_percent);
        limits.memory_bytes = limits.memory_bytes.min(self.max_memory_bytes);
        if limits.cpu_percent == 0 || limits.memory_bytes == 0 {
            return Err(Failure::Conflict);
        }
        Ok(limits)
    }

    pub fn check(
        self,
        count: u32,
        cpu: i64,
        memory: i64,
        new: Option<Limits>,
    ) -> Result<(), Failure> {
        if count > self.max_instances
            || cpu > i64::from(self.max_cpu_percent)
            || memory > self.max_memory_bytes
        {
            return Err(Failure::Conflict);
        }
        if let Some(l) = new
            && (count == self.max_instances
                || cpu + i64::from(l.cpu_percent) > i64::from(self.max_cpu_percent)
                || l.memory_bytes > self.max_memory_bytes - memory)
        {
            return Err(Failure::Conflict);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceAllocationView {
    pub instance_id: String,
    pub container_name: String,
    pub state: String,
    pub cpu_percent: u32,
    pub memory_bytes: i64,
    pub tasks_max: u32,
    pub changing: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TenantResourcesView {
    pub tenant_id: String,
    pub quota: Quota,
    pub used_instances: u32,
    pub used_cpu_percent: i64,
    pub used_memory_bytes: i64,
    pub instances: Vec<InstanceAllocationView>,
}

impl TenantResourcesView {
    pub fn summarize(
        tenant_id: impl Into<String>,
        quota: Quota,
        instances: Vec<InstanceAllocationView>,
    ) -> Self {
        let used_instances = instances.len() as u32;
        let used_cpu_percent = instances.iter().map(|i| i64::from(i.cpu_percent)).sum();
        let used_memory_bytes = instances.iter().map(|i| i.memory_bytes).sum();
        Self {
            tenant_id: tenant_id.into(),
            quota,
            used_instances,
            used_cpu_percent,
            used_memory_bytes,
            instances,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_allows_exact_capacity_and_rejects_one_more() {
        let q = Quota {
            max_instances: 1,
            max_cpu_percent: 50,
            max_memory_bytes: 1 << 20,
        };
        let first = q.initial_limits().unwrap();
        assert_eq!(first.cpu_percent, 50);
        assert_eq!(first.memory_bytes, 1 << 20);
        assert_eq!(q.check(0, 0, 0, Some(first)), Ok(()));
        for usage in [(1, 0, 0), (0, 1, 0), (0, 0, 1)] {
            assert_eq!(
                q.check(usage.0, usage.1, usage.2, Some(first)),
                Err(Failure::Conflict)
            );
        }
    }
}
