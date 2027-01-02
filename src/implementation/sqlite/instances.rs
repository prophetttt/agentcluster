//! 容器/microVM 实例状态流转、启动崩溃恢复、到期回收与退役查询 SQL。

use super::db_err;
use crate::{
    application::runtime::InstanceHandle,
    concept::{Failure, ids::valid_id},
};
use rusqlite::{Connection, TransactionBehavior, params};

pub fn record_revision_system_path(
    db: &Connection,
    revision_id: &str,
    system_path: &str,
) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE revision_cache SET system_path = ?1, last_used_at = unixepoch() WHERE revision_id = ?2",
        params![system_path, revision_id],
    )?;
    Ok(())
}

pub fn mark_instance_ready(
    db: &Connection,
    instance_id: &str,
    system_path: &str,
) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE instances SET state = 'running', system_path = ?1 WHERE instance_id = ?2 AND state = 'preparing'",
        params![system_path, instance_id],
    )?;
    Ok(())
}

pub fn mark_instance_failed(
    db: &Connection,
    instance_id: &str,
    reason: &str,
) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE instances SET state = 'failed', failure = ?1, retired_at = COALESCE(retired_at, unixepoch())
         WHERE instance_id = ?2 AND state IN ('preparing', 'running')",
        params![reason, instance_id],
    )?;
    Ok(())
}

pub fn mark_instance_stopped(db: &Connection, instance_id: &str) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE instances SET state = 'stopped', retired_at = COALESCE(retired_at, unixepoch())
         WHERE instance_id = ?1",
        [instance_id],
    )?;
    Ok(())
}

pub fn retire_idle_instances(
    db: &mut Connection,
    tenant_id: &str,
    pool_key: Option<&str>,
    instance_id: Option<&str>,
) -> Result<Vec<InstanceHandle>, Failure> {
    if !valid_id(tenant_id) {
        return Err(Failure::Invalid);
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_err)?;
    let mut stmt = tx
        .prepare(
            "SELECT i.instance_id, i.container_name
             FROM instances i
             WHERE i.tenant_id = ?1
               AND (?2 IS NULL OR i.pool_key = ?2)
               AND (?3 IS NULL OR i.instance_id = ?3)
               AND i.state = 'running' AND i.retired_at IS NULL
               AND i.changing IN (0, 2)
               AND NOT EXISTS (SELECT 1 FROM executions WHERE instance_id = i.instance_id AND ended_at IS NULL)",
        )
        .map_err(db_err)?;
    let candidates = stmt
        .query_map(params![tenant_id, pool_key, instance_id], |r| {
            Ok(InstanceHandle {
                instance_id: r.get(0)?,
                container_name: r.get(1)?,
            })
        })
        .map_err(db_err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_err)?;
    drop(stmt);
    for handle in &candidates {
        tx.execute(
            "UPDATE instances SET retired_at = unixepoch() WHERE instance_id = ?1",
            [&handle.instance_id],
        )
        .map_err(db_err)?;
    }
    tx.commit().map_err(db_err)?;
    Ok(candidates)
}

pub fn recover_on_startup(db: &Connection) -> rusqlite::Result<Vec<InstanceHandle>> {
    db.execute("UPDATE instances SET changing = 2 WHERE changing = 1", [])?;
    let mut stmt = db.prepare(
        "SELECT instance_id, container_name FROM instances WHERE state IN ('preparing', 'running')",
    )?;
    let stale = stmt
        .query_map([], |r| {
            Ok(InstanceHandle {
                instance_id: r.get(0)?,
                container_name: r.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(stmt);
    db.execute(
        "UPDATE instances
         SET state = 'failed', failure = 'node agent restarted during provisioning', retired_at = COALESCE(retired_at, unixepoch())
         WHERE state = 'preparing'",
        [],
    )?;
    db.execute(
        "UPDATE executions
         SET state = 'ended', outcome = 'interrupted', ended_at = unixepoch()
         WHERE state IN ('reserved', 'leased')",
        [],
    )?;
    Ok(stale)
}

pub fn reap(db: &Connection) -> rusqlite::Result<usize> {
    db.execute(
        "UPDATE executions
         SET state = 'ended', outcome = 'expired', ended_at = deadline
         WHERE state IN ('reserved', 'leased') AND deadline <= unixepoch()",
        [],
    )?;
    db.execute(
        "UPDATE instances
         SET retired_at = unixepoch()
         WHERE state = 'running' AND retired_at IS NULL AND changing IN (0, 2)
           AND NOT EXISTS (SELECT 1 FROM executions WHERE instance_id = instances.instance_id AND ended_at IS NULL)",
        [],
    )
}

pub fn retired_containers(db: &Connection) -> rusqlite::Result<Vec<InstanceHandle>> {
    let mut stmt = db.prepare(
        "SELECT instance_id, container_name
         FROM instances
         WHERE state = 'running' AND retired_at IS NOT NULL
           AND NOT EXISTS (SELECT 1 FROM executions WHERE instance_id = instances.instance_id AND ended_at IS NULL)",
    )?;
    stmt.query_map([], |r| {
        Ok(InstanceHandle {
            instance_id: r.get(0)?,
            container_name: r.get(1)?,
        })
    })?
    .collect()
}
