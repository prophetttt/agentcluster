//! Node-local tenant resource ceilings and live container cgroup limit updates.
use crate::{ids::valid_id, network, problem::Failure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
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

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, utoipa::ToSchema)]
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

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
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

#[derive(Clone, Debug, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct TenantResourcesView {
    pub tenant_id: String,
    pub quota: Quota,
    pub used_instances: u32,
    pub used_cpu_percent: i64,
    pub used_memory_bytes: i64,
    pub instances: Vec<InstanceAllocationView>,
}

pub fn quota(db: &Connection, tenant_id: &str) -> rusqlite::Result<Quota> {
    Ok(db
        .query_row(
            "SELECT max_instances, max_cpu_percent, max_memory_bytes
             FROM local_tenant_networks WHERE tenant_id = ?1",
            [tenant_id],
            |r| {
                Ok(Quota {
                    max_instances: r.get(0)?,
                    max_cpu_percent: r.get(1)?,
                    max_memory_bytes: r.get(2)?,
                })
            },
        )
        .optional()?
        .unwrap_or_default())
}

pub fn get_summary(db: &Connection, tenant_id: &str) -> rusqlite::Result<TenantResourcesView> {
    let q = quota(db, tenant_id)?;
    let mut stmt = db.prepare(
        "SELECT instance_id, container_name, state, cpu_percent, memory_bytes, tasks_max, changing
         FROM instances
         WHERE tenant_id = ?1 AND state IN ('preparing', 'running')
         ORDER BY started_at ASC, instance_id ASC",
    )?;
    let instances = stmt
        .query_map([tenant_id], |r| {
            Ok(InstanceAllocationView {
                instance_id: r.get(0)?,
                container_name: r.get(1)?,
                state: r.get(2)?,
                cpu_percent: r.get(3)?,
                memory_bytes: r.get(4)?,
                tasks_max: r.get(5)?,
                changing: r.get(6)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let used_instances = instances.len() as u32;
    let used_cpu_percent = instances.iter().map(|i| i64::from(i.cpu_percent)).sum();
    let used_memory_bytes = instances.iter().map(|i| i.memory_bytes).sum();
    Ok(TenantResourcesView {
        tenant_id: tenant_id.to_owned(),
        quota: q,
        used_instances,
        used_cpu_percent,
        used_memory_bytes,
        instances,
    })
}

fn check(
    db: &Connection,
    tenant_id: &str,
    q: Quota,
    skip: Option<&str>,
    new: Option<Limits>,
) -> Result<(), Failure> {
    let (count, cpu, memory): (u32, i64, i64) = db.query_row(
        "SELECT COUNT(*), COALESCE(SUM(cpu_percent), 0), COALESCE(SUM(memory_bytes), 0)
         FROM instances
         WHERE tenant_id = ?1 AND state IN ('preparing', 'running') AND instance_id IS NOT ?2",
        params![tenant_id, skip],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if count > q.max_instances || cpu > i64::from(q.max_cpu_percent) || memory > q.max_memory_bytes
    {
        return Err(Failure::Conflict);
    }
    if let Some(l) = new
        && (count == q.max_instances
            || cpu + i64::from(l.cpu_percent) > i64::from(q.max_cpu_percent)
            || l.memory_bytes > q.max_memory_bytes - memory)
    {
        return Err(Failure::Conflict);
    }
    Ok(())
}

pub fn set_quota(db: &mut Connection, tenant_id: &str, q: Quota) -> Result<Quota, Failure> {
    if !valid_id(tenant_id) || q.max_memory_bytes < 0 {
        return Err(Failure::Invalid);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    network::ensure_tenant(&tx, tenant_id)?;
    check(&tx, tenant_id, q, None, None)?;
    tx.execute(
        "UPDATE local_tenant_networks
         SET max_instances = ?1, max_cpu_percent = ?2, max_memory_bytes = ?3, updated_at = unixepoch()
         WHERE tenant_id = ?4",
        params![q.max_instances, q.max_cpu_percent, q.max_memory_bytes, tenant_id],
    )?;
    tx.commit()?;
    Ok(q)
}

#[cfg(test)]
pub(crate) fn compute_initial_limits(tx: &Connection, tenant_id: &str) -> Result<Limits, Failure> {
    compute_initial_limits_for(tx, tenant_id, 1)
}

pub(crate) fn compute_initial_limits_for(
    tx: &Connection,
    tenant_id: &str,
    max_concurrent_tasks: u32,
) -> Result<Limits, Failure> {
    let q = quota(tx, tenant_id)?;
    let mut limits = Limits::default();
    let extra_tasks = max_concurrent_tasks.saturating_sub(1).saturating_mul(32);
    limits.tasks_max = limits.tasks_max.saturating_add(extra_tasks).min(2048);
    limits.cpu_percent = limits.cpu_percent.min(q.max_cpu_percent);
    limits.memory_bytes = limits.memory_bytes.min(q.max_memory_bytes);
    if limits.cpu_percent == 0 || limits.memory_bytes == 0 {
        return Err(Failure::Conflict);
    }
    check(tx, tenant_id, q, None, Some(limits))?;
    Ok(limits)
}

/// Validates explicit instance limits and checks tenant quota capacity.
pub(crate) fn verify_explicit_limits(
    tx: &Connection,
    tenant_id: &str,
    limits: Limits,
) -> Result<(), Failure> {
    if limits.cpu_percent == 0 || limits.memory_bytes <= 0 || limits.tasks_max == 0 {
        return Err(Failure::Invalid);
    }
    let q = quota(tx, tenant_id)?;
    check(tx, tenant_id, q, None, Some(limits)).map_err(|err| match err {
        Failure::Conflict => Failure::CapacityExhausted,
        other => other,
    })
}

/// Reserves `max(old, next)` before applying cgroup updates so partial systemd failures never overcommit.
pub fn begin_resize(
    db: &mut Connection,
    tenant_id: &str,
    instance_id: &str,
    next: Limits,
) -> Result<(String, Limits, bool), Failure> {
    if next.cpu_percent == 0 || next.memory_bytes <= 0 || next.tasks_max == 0 {
        return Err(Failure::Invalid);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (name, old, retry): (String, Limits, bool) = tx
        .query_row(
            "SELECT container_name, cpu_percent, memory_bytes, tasks_max, changing = 2
             FROM instances
             WHERE tenant_id = ?1 AND instance_id = ?2
               AND state = 'running' AND retired_at IS NULL AND changing IN (0, 2)",
            params![tenant_id, instance_id],
            |r| {
                Ok((
                    r.get(0)?,
                    Limits {
                        cpu_percent: r.get(1)?,
                        memory_bytes: r.get(2)?,
                        tasks_max: r.get(3)?,
                    },
                    r.get(4)?,
                ))
            },
        )
        .optional()?
        .ok_or(Failure::Conflict)?;
    let held = Limits {
        cpu_percent: old.cpu_percent.max(next.cpu_percent),
        memory_bytes: old.memory_bytes.max(next.memory_bytes),
        tasks_max: old.tasks_max.max(next.tasks_max),
    };
    check(
        &tx,
        tenant_id,
        quota(&tx, tenant_id)?,
        Some(instance_id),
        Some(held),
    )?;
    tx.execute(
        "UPDATE instances
         SET changing = 1, cpu_percent = ?1, memory_bytes = ?2, tasks_max = ?3
         WHERE instance_id = ?4",
        params![
            held.cpu_percent,
            held.memory_bytes,
            held.tasks_max,
            instance_id
        ],
    )?;
    tx.commit()?;
    Ok((name, old, retry))
}

pub fn finish_resize(
    db: &Connection,
    instance_id: &str,
    applied: Option<Limits>,
) -> rusqlite::Result<()> {
    let changed = if let Some(l) = applied {
        db.execute(
            "UPDATE instances
             SET changing = 0, cpu_percent = ?1, memory_bytes = ?2, tasks_max = ?3
             WHERE instance_id = ?4 AND changing = 1",
            params![l.cpu_percent, l.memory_bytes, l.tasks_max, instance_id],
        )?
    } else {
        db.execute(
            "UPDATE instances SET changing = 2 WHERE instance_id = ?1 AND changing = 1",
            [instance_id],
        )?
    };
    if changed != 1 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrations;

    #[test]
    fn quota_and_resize_track_active_instances() {
        let path = std::env::temp_dir().join(format!("ac-node-res-{}.sqlite", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut db = migrations::open(&path).unwrap();

        let key = "0123456789abcdef0123456789abcdef";
        db.execute(
            "INSERT INTO local_workspaces(workspace_id, tenant_id, storage_key, epoch) VALUES ('ws_1', 'ten_a', ?1, 1)",
            [key],
        )
        .unwrap();
        let q = Quota {
            max_instances: 1,
            max_cpu_percent: 200,
            max_memory_bytes: 1024 << 20,
        };
        set_quota(&mut db, "ten_a", q).unwrap();
        db.execute(
            "INSERT INTO revision_cache(revision_id, package_hash, package_files, engine_type, engine_executable, default_settings)
             VALUES ('rev_1', 'hash', '{}', 'codex', 'codex', '{}')",
            [],
        )
        .unwrap();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let initial = compute_initial_limits(&tx, "ten_a").unwrap();
        assert_eq!(initial, Limits::default());
        tx.execute(
            "INSERT INTO instances(instance_id, tenant_id, workspace_id, storage_key, pool_key, revision_id, config_hash, runtime_settings, container_name, assigned_cidr, cpu_percent, memory_bytes, tasks_max, state)
             VALUES ('inst_1', 'ten_a', 'ws_1', ?1, 'default', 'rev_1', 'cfg', '{}', 'ac-00000001', '10.247.0.17/32', ?2, ?3, ?4, 'running')",
            params![key, initial.cpu_percent, initial.memory_bytes, initial.tasks_max],
        )
        .unwrap();
        assert_eq!(compute_initial_limits(&tx, "ten_a"), Err(Failure::Conflict));
        tx.commit().unwrap();

        // Exceeds tenant quota.
        assert_eq!(
            begin_resize(
                &mut db,
                "ten_a",
                "inst_1",
                Limits {
                    cpu_percent: 250,
                    ..Limits::default()
                },
            ),
            Err(Failure::Conflict)
        );

        let bigger = Limits {
            cpu_percent: 150,
            memory_bytes: 768 << 20,
            tasks_max: 256,
        };
        let (name, old, retry) = begin_resize(&mut db, "ten_a", "inst_1", bigger).unwrap();
        assert_eq!(name, "ac-00000001");
        assert_eq!(old, Limits::default());
        assert!(!retry);
        // Simulate failure leaving instance in changing=2.
        finish_resize(&db, "inst_1", None).unwrap();
        let (_, _, retry) = begin_resize(&mut db, "ten_a", "inst_1", bigger).unwrap();
        assert!(retry);
        finish_resize(&db, "inst_1", Some(bigger)).unwrap();

        let summary = get_summary(&db, "ten_a").unwrap();
        assert_eq!(summary.used_instances, 1);
        assert_eq!(summary.used_cpu_percent, 150);
        assert_eq!(summary.used_memory_bytes, 768 << 20);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
