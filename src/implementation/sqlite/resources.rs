//! 租户配额读写与实例资源限额核算持久化。

use super::{db_err, network};
use crate::concept::{
    Failure,
    resources::{InstanceAllocationView, Limits, Quota, TenantResourcesView},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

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
    Ok(TenantResourcesView::summarize(tenant_id, q, instances))
}

fn check(
    db: &Connection,
    tenant_id: &str,
    q: Quota,
    skip: Option<&str>,
    new: Option<Limits>,
) -> Result<(), Failure> {
    let (count, cpu, memory): (u32, i64, i64) = db
        .query_row(
            "SELECT COUNT(*), COALESCE(SUM(cpu_percent), 0), COALESCE(SUM(memory_bytes), 0)
             FROM instances
             WHERE tenant_id = ?1 AND state IN ('preparing', 'running') AND instance_id IS NOT ?2",
            params![tenant_id, skip],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(db_err)?;
    q.check(count, cpu, memory, new)
}

pub fn set_quota(db: &mut Connection, tenant_id: &str, q: Quota) -> Result<Quota, Failure> {
    q.validate_for_tenant(tenant_id)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_err)?;
    network::ensure_tenant(&tx, tenant_id).map_err(db_err)?;
    check(&tx, tenant_id, q, None, None)?;
    tx.execute(
        "UPDATE local_tenant_networks
         SET max_instances = ?1, max_cpu_percent = ?2, max_memory_bytes = ?3, updated_at = unixepoch()
         WHERE tenant_id = ?4",
        params![q.max_instances, q.max_cpu_percent, q.max_memory_bytes, tenant_id],
    )
    .map_err(db_err)?;
    tx.commit().map_err(db_err)?;
    Ok(q)
}

pub(crate) fn compute_initial_limits(
    tx: &Connection,
    tenant_id: &str,
    requested: Option<Limits>,
) -> Result<Limits, Failure> {
    let q = quota(tx, tenant_id).map_err(db_err)?;
    let limits = match requested {
        Some(l) => {
            l.validate_resize()?;
            l
        }
        None => q.initial_limits()?,
    };
    check(tx, tenant_id, q, None, Some(limits))?;
    Ok(limits)
}

pub fn begin_resize(
    db: &mut Connection,
    tenant_id: &str,
    instance_id: &str,
    next: Limits,
) -> Result<(String, Limits, bool), Failure> {
    next.validate_resize()?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_err)?;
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
        .optional()
        .map_err(db_err)?
        .ok_or(Failure::Conflict)?;
    let held = old.hold_max(next);
    let q = quota(&tx, tenant_id).map_err(db_err)?;
    check(&tx, tenant_id, q, Some(instance_id), Some(held))?;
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
    )
    .map_err(db_err)?;
    tx.commit().map_err(db_err)?;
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
    use super::super::migrations;
    use super::*;

    #[test]
    fn quota_and_resize_track_active_instances() {
        let path = std::env::temp_dir().join(format!("ac-node-res-{}.sqlite", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut db = migrations::open(&path).unwrap();

        let q = Quota {
            max_instances: 1,
            max_cpu_percent: 200,
            max_memory_bytes: 1024 << 20,
        };
        set_quota(&mut db, "ten_a", q).unwrap();
        db.execute(
            "INSERT INTO revision_cache(revision_id, package_hash)
             VALUES ('rev_1', 'hash')",
            [],
        )
        .unwrap();
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let initial = compute_initial_limits(&tx, "ten_a", None).unwrap();
        assert_eq!(initial, Limits::default());
        tx.execute(
            "INSERT INTO instances(instance_id, tenant_id, pool_key, revision_id, container_name, assigned_cidr, cpu_percent, memory_bytes, tasks_max, state)
             VALUES ('inst_1', 'ten_a', 'default', 'rev_1', 'ac-00000001', '10.247.0.17/32', ?1, ?2, ?3, 'running')",
            params![initial.cpu_percent, initial.memory_bytes, initial.tasks_max],
        )
        .unwrap();
        assert_eq!(
            compute_initial_limits(&tx, "ten_a", None),
            Err(Failure::Conflict)
        );
        tx.commit().unwrap();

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
