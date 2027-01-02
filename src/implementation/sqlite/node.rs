use crate::concept::lease::NodeStats;
use rusqlite::Connection;
pub fn is_draining(db: &Connection) -> rusqlite::Result<bool> {
    let flag: i64 = db.query_row("SELECT draining FROM node_meta WHERE id = 1", [], |r| {
        r.get(0)
    })?;
    Ok(flag != 0)
}

pub fn set_draining(db: &Connection, draining: bool) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE node_meta SET draining = ?1, updated_at = unixepoch() WHERE id = 1",
        [i64::from(draining)],
    )?;
    Ok(())
}

pub fn set_node_id(db: &Connection, node_id: &str) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE node_meta SET node_id = ?1, updated_at = unixepoch() WHERE id = 1",
        [node_id],
    )?;
    Ok(())
}

pub fn node_stats(db: &Connection) -> rusqlite::Result<NodeStats> {
    let active_executions: u32 = db.query_row(
        "SELECT COUNT(*) FROM executions WHERE ended_at IS NULL",
        [],
        |r| r.get(0),
    )?;
    let running_instances: u32 = db.query_row(
        "SELECT COUNT(*) FROM instances WHERE state = 'running'",
        [],
        |r| r.get(0),
    )?;
    let preparing_instances: u32 = db.query_row(
        "SELECT COUNT(*) FROM instances WHERE state = 'preparing'",
        [],
        |r| r.get(0),
    )?;
    Ok(NodeStats {
        active_executions,
        running_instances,
        preparing_instances,
    })
}
