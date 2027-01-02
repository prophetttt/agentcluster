//! 终态事件出站表（`run_event_outbox`）同步 SQL 操作。不含任何异步网络投递逻辑。

use super::db_err;
use crate::concept::{
    Failure,
    events::{DeliveryDecision, DueRunEvent, OutboxEventView, OutboxQueue},
    ids::{self, valid_id},
};
use rusqlite::{Connection, TransactionBehavior, params};

fn map_outbox_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<OutboxEventView> {
    Ok(OutboxEventView {
        queue: OutboxQueue::Run,
        event_id: r.get(0)?,
        event_type: r.get(1)?,
        tenant_id: r.get(2)?,
        target_id: r.get(3)?,
        delivery_state: r.get(4)?,
        attempts: r.get(5)?,
        next_attempt_at: r.get(6)?,
        last_error: r.get(7)?,
        created_at: r.get(8)?,
        delivered_at: r.get(9)?,
    })
}

pub fn list_events(
    db: &Connection,
    _queue: Option<OutboxQueue>,
    state_filter: Option<&str>,
    limit: usize,
) -> Result<Vec<OutboxEventView>, Failure> {
    let limit = limit.clamp(1, 200) as i64;
    if let Some(st) = state_filter
        && !matches!(st, "pending" | "delivered" | "quarantined")
    {
        return Err(Failure::Invalid);
    }
    let mut stmt = db
        .prepare(
            "SELECT event_id, event_type, tenant_id, run_id, status, attempts,
                    next_attempt_at, last_error, created_at, delivered_at
             FROM run_event_outbox
             WHERE (?1 IS NULL OR status = ?1)
             ORDER BY seq DESC LIMIT ?2",
        )
        .map_err(db_err)?;
    stmt.query_map(params![state_filter, limit], map_outbox_row)
        .map_err(db_err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_err)
}

pub fn replay_event(db: &mut Connection, event_id: &str) -> Result<OutboxEventView, Failure> {
    if !valid_id(event_id) {
        return Err(Failure::Invalid);
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_err)?;
    let now = ids::now_secs();
    let run_updated = tx
        .execute(
            "UPDATE run_event_outbox
             SET status = 'pending', next_attempt_at = ?1, created_at = ?1, last_error = NULL
             WHERE event_id = ?2 AND status IN ('quarantined', 'pending')",
            params![now, event_id],
        )
        .map_err(db_err)?;
    if run_updated == 1 {
        let view = tx
            .query_row(
                "SELECT event_id, event_type, tenant_id, run_id, status, attempts,
                        next_attempt_at, last_error, created_at, delivered_at
                 FROM run_event_outbox WHERE event_id = ?1",
                [event_id],
                map_outbox_row,
            )
            .map_err(db_err)?;
        tx.commit().map_err(db_err)?;
        return Ok(view);
    }

    let exists: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM run_event_outbox WHERE event_id = ?1)",
            [event_id],
            |r| r.get(0),
        )
        .map_err(db_err)?;
    if exists {
        Err(Failure::Conflict)
    } else {
        Err(Failure::NotFound)
    }
}

pub fn dispose_event(db: &mut Connection, event_id: &str) -> Result<(), Failure> {
    if !valid_id(event_id) {
        return Err(Failure::Invalid);
    }
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_err)?;
    let deleted = tx
        .execute(
            "DELETE FROM run_event_outbox WHERE event_id = ?1",
            [event_id],
        )
        .map_err(db_err)?;
    if deleted == 0 {
        return Err(Failure::NotFound);
    }
    tx.commit().map_err(db_err)?;
    Ok(())
}

pub(super) fn due_events(db: &Connection, now: i64, limit: usize) -> Vec<DueRunEvent> {
    let Ok(mut stmt) = db.prepare(
        "SELECT event_id, node_id, payload_json, attempts, created_at
         FROM run_event_outbox
         WHERE status = 'pending' AND next_attempt_at <= ?1
         ORDER BY seq ASC LIMIT ?2",
    ) else {
        return Vec::new();
    };
    stmt.query_map(params![now, limit as i64], |r| {
        Ok(DueRunEvent {
            event_id: r.get(0)?,
            node_id: r.get(1)?,
            payload_json: r.get(2)?,
            attempts: r.get(3)?,
            created_at: r.get(4)?,
        })
    })
    .ok()
    .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>().ok())
    .unwrap_or_default()
}

pub(super) fn record_decision(
    db: &Connection,
    event_id: &str,
    attempts: u32,
    now: i64,
    decision: &DeliveryDecision,
) {
    match decision {
        DeliveryDecision::Delivered => {
            let _ = db.execute(
                "UPDATE run_event_outbox
                 SET status = 'delivered', attempts = ?1, delivered_at = ?2, last_error = NULL
                 WHERE event_id = ?3 AND status = 'pending'",
                params![attempts, now, event_id],
            );
        }
        DeliveryDecision::Quarantine { error, .. } => {
            let _ = db.execute(
                "UPDATE run_event_outbox
                 SET status = 'quarantined', attempts = ?1, last_error = ?2
                 WHERE event_id = ?3 AND status = 'pending'",
                params![attempts, error, event_id],
            );
        }
        DeliveryDecision::Retry {
            next_attempt_at,
            error,
        } => {
            let _ = db.execute(
                "UPDATE run_event_outbox
                 SET attempts = ?1, next_attempt_at = ?2, last_error = ?3
                 WHERE event_id = ?4 AND status = 'pending'",
                params![attempts, next_attempt_at, error, event_id],
            );
        }
    }
}
