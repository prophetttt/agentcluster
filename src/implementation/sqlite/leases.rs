//! 执行租约预留、激活、状态查询、最终产物清单落库与取消 SQL。

use super::{db_err, network, node::is_draining, resources};
use crate::{
    application::{
        leases::{LeaseError, Reservation},
        runtime::InstanceHandle,
    },
    concept::{
        Failure,
        artifact::PublishedArtifact,
        environment::Environment,
        ids::{self, valid_run_id},
        lease::{EnvironmentInput, EnvironmentStatus, LeaseIdentity},
        network::UserNetwork,
    },
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::json;

/// 每次 Run 始终分配全新的独占隔离实例，即使环境版本与租户相同也绝不复用。
pub(crate) fn prepare_environment(
    db: &mut Connection,
    req: EnvironmentInput,
    environment: Environment,
    ip_pool: Option<&str>,
) -> Result<Reservation, Failure> {
    let package_hash = ids::sha256_hex(&serde_json::to_vec(&req.package).map_err(db_err)?);
    let run_id = req.run_id;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_err)?;
    if is_draining(&tx).map_err(db_err)? {
        return Err(Failure::Draining);
    }
    let run_exists: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM executions WHERE run_id = ?1)",
            [&run_id],
            |r| r.get(0),
        )
        .map_err(db_err)?;
    if run_exists {
        return Err(Failure::Conflict);
    }

    let changed = tx
        .execute(
            "INSERT INTO revision_cache(revision_id, package_hash) VALUES (?1, ?2)
             ON CONFLICT(revision_id) DO UPDATE SET last_used_at = unixepoch()
             WHERE package_hash = excluded.package_hash",
            params![req.revision_id, package_hash],
        )
        .map_err(db_err)?;
    if changed != 1 {
        return Err(Failure::Conflict);
    }
    let assigned_cidr = network::allocate(&tx, &req.tenant_id, ip_pool)?;
    let limits = resources::compute_initial_limits(&tx, &req.tenant_id, req.limits)?;
    let mut chosen = None;
    for _ in 0..10 {
        let hex = ids::random_hex(16).map_err(db_err)?;
        let name = format!("ac-{}", &hex[..8]);
        let taken: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM instances WHERE container_name = ?1)",
                [&name],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        if !taken {
            chosen = Some((ids::ulid("inst_"), name));
            break;
        }
    }

    let (instance_id, container_name) = chosen.ok_or(Failure::Storage)?;
    tx.execute(
        "INSERT INTO instances(instance_id, tenant_id, pool_key, revision_id,
            container_name, assigned_cidr, cpu_percent, memory_bytes, tasks_max, state)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'preparing')",
        params![
            instance_id,
            req.tenant_id,
            format!("task:default:{run_id}"),
            req.revision_id,
            container_name,
            assigned_cidr,
            limits.cpu_percent,
            limits.memory_bytes,
            limits.tasks_max
        ],
    )
    .map_err(db_err)?;
    let deadline = ids::now_secs() + req.ttl_seconds;
    tx.execute(
        "INSERT INTO executions(run_id, instance_id, tenant_id, user_id, state, deadline)
         VALUES (?1, ?2, ?3, ?4, 'reserved', ?5)",
        params![run_id, instance_id, req.tenant_id, req.user_id, deadline],
    )
    .map_err(db_err)?;
    tx.commit().map_err(db_err)?;
    Ok(Reservation {
        run_id,
        instance: InstanceHandle {
            instance_id,
            container_name,
        },
        revision_id: req.revision_id,
        environment,
        network: UserNetwork {
            tenant_id: req.tenant_id,
            cidr: assigned_cidr,
        },
        limits,
        deadline,
    })
}

pub fn abort_execution_reservation(
    db: &Connection,
    run_id: &str,
    outcome: &str,
) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE executions
         SET state = 'ended', outcome = ?1, ended_at = COALESCE(ended_at, unixepoch())
         WHERE run_id = ?2 AND state = 'reserved'",
        params![outcome, run_id],
    )?;
    Ok(())
}

pub fn activate_environment(db: &Connection, run_id: &str) -> Result<(), Failure> {
    let changed = db
        .execute(
            "UPDATE executions SET state = 'leased', started_at = unixepoch()
             WHERE run_id = ?1 AND state = 'reserved' AND deadline > unixepoch()",
            [run_id],
        )
        .map_err(db_err)?;
    if changed == 1 {
        Ok(())
    } else {
        Err(Failure::Conflict)
    }
}

pub(super) fn is_active(db: &Connection, run_id: &str) -> bool {
    db.query_row(
        "SELECT e.state = 'leased' AND e.deadline > unixepoch() AND i.state = 'running'
         FROM executions e JOIN instances i USING(instance_id)
         WHERE e.run_id = ?1",
        [run_id],
        |r| r.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

pub fn get_environment(db: &Connection, run_id: &str) -> Result<EnvironmentStatus, Failure> {
    if !valid_run_id(run_id) {
        return Err(Failure::Invalid);
    }
    db.query_row(
        "SELECT instance_id, state, outcome, deadline, artifacts_json FROM executions WHERE run_id = ?1",
        [run_id],
        |r| {
            let artifacts: String = r.get(4)?;
            Ok(EnvironmentStatus {
                run_id: run_id.to_owned(),
                instance_id: r.get(0)?,
                state: r.get(1)?,
                outcome: r.get(2)?,
                deadline: r.get(3)?,
                artifacts: serde_json::from_str(&artifacts).map_err(|err| {
                    rusqlite::Error::FromSqlConversionFailure(
                        4,
                        rusqlite::types::Type::Text,
                        Box::new(err),
                    )
                })?,
            })
        },
    )
    .optional()
    .map_err(db_err)?
    .ok_or(Failure::NotFound)
}

pub fn cancel_environment(db: &Connection, run_id: &str) -> Result<(), Failure> {
    if !valid_run_id(run_id) {
        return Err(Failure::Invalid);
    }
    let changed = db
        .execute(
            "UPDATE executions SET state = 'ended', outcome = 'cancelled', ended_at = unixepoch()
             WHERE run_id = ?1 AND ended_at IS NULL",
            [run_id],
        )
        .map_err(db_err)?;
    if changed == 0
        && !db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM executions WHERE run_id = ?1)",
                [run_id],
                |r| r.get::<_, bool>(0),
            )
            .map_err(db_err)?
    {
        return Err(Failure::NotFound);
    }
    Ok(())
}

pub(super) fn complete_publish(
    db: &mut Connection,
    run: &str,
    artifacts: &[PublishedArtifact],
) -> Result<(), LeaseError> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_err)?;
    let n = tx
        .execute(
            "UPDATE executions
             SET state = 'ended', outcome = 'succeeded', ended_at = unixepoch(), artifacts_json = ?1
             WHERE run_id = ?2 AND state = 'leased' AND deadline > unixepoch()",
            params![json!(artifacts).to_string(), run],
        )
        .map_err(db_err)?;
    if n != 1 {
        return Err(LeaseError::Conflict("租约已失效"));
    }
    tx.commit().map_err(db_err)?;
    Ok(())
}

pub(super) fn fail_leased(db: &Connection, run: &str) {
    let _ = db.execute(
        "UPDATE executions SET state = 'ended', ended_at = unixepoch(),
         outcome = CASE WHEN deadline <= unixepoch() THEN 'expired' ELSE 'failed' END
         WHERE run_id = ?1 AND state = 'leased'",
        [run],
    );
}

pub(super) fn identity(db: &Connection, run: &str) -> Result<LeaseIdentity, Failure> {
    db.query_row(
        "SELECT tenant_id, user_id, deadline
         FROM executions
         WHERE run_id = ?1 AND state = 'leased' AND deadline > unixepoch()",
        [run],
        |row| {
            Ok(LeaseIdentity {
                tenant_id: row.get(0)?,
                user_id: row.get(1)?,
                deadline: row.get(2)?,
            })
        },
    )
    .map_err(|_| Failure::Conflict)
}
