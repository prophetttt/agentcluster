//! 无状态执行节点数据库架构初始化与版本守卫。拒绝加载包含旧持久化工作区或混合表结构的数据库。

use rusqlite::{Connection, TransactionBehavior};
use std::path::Path;

const VERSION: &str = "0011_stateless_node";
const BASELINE: &str = include_str!("../../../migrations/0001_node_runtime.sql");

pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|_| rusqlite::Error::InvalidPath(parent.into()))?;
    }
    let mut db = Connection::open(path)?;
    db.execute_batch("PRAGMA foreign_keys = ON; PRAGMA busy_timeout = 5000;")?;
    apply(&mut db)?;
    db.execute_batch("PRAGMA journal_mode = WAL;")?;
    Ok(db)
}

fn apply(db: &mut Connection) -> rusqlite::Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let empty: bool = tx.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%')",
        [],
        |r| r.get(0),
    )?;
    if empty {
        tx.execute_batch(
            "CREATE TABLE schema_migrations (
                version TEXT PRIMARY KEY NOT NULL,
                applied_at INTEGER NOT NULL DEFAULT (unixepoch())
            ) STRICT;",
        )?;
        tx.execute_batch(BASELINE)?;
        tx.execute(
            "INSERT INTO schema_migrations(version) VALUES (?1)",
            [VERSION],
        )?;
        return tx.commit();
    }

    let has_migrations: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='schema_migrations')",
        [],
        |r| r.get(0),
    )?;
    if has_migrations {
        let installed: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = ?1)",
            [VERSION],
            |r| r.get(0),
        )?;
        if installed {
            return tx.commit();
        }
    }
    Err(rusqlite::Error::InvalidParameterName(
        "incompatible node database, preserve the original and use a new AGENTCLUSTER_DB and AGENTCLUSTER_INSTANCE_ROOT"
            .into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_schema_is_idempotent_and_contains_only_stateless_runtime_tables() {
        let mut db = Connection::open_in_memory().unwrap();
        apply(&mut db).unwrap();
        apply(&mut db).unwrap();
        let tables: String = db
            .query_row(
                "SELECT group_concat(name,',') FROM (SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name)",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            tables,
            "executions,instances,local_tenant_networks,node_meta,revision_cache,run_event_outbox,schema_migrations"
        );
    }

    #[test]
    fn incompatible_database_is_never_modified() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE schema_migrations(version TEXT);
             INSERT INTO schema_migrations VALUES ('0010_environments');
             CREATE TABLE local_workspaces(workspace_id TEXT);",
        )
        .unwrap();
        assert!(apply(&mut db).is_err());
        let exists: bool = db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='local_workspaces')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(exists);
    }
}
