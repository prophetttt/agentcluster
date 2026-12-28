//! Environment-only schema. Never run the former mixed-node migrations.
use rusqlite::{Connection, TransactionBehavior};
use std::path::Path;

const VERSION: &str = "0010_environments";
const BASELINE: &str = include_str!("../migrations/0001_node_runtime.sql");
const UPGRADE: &str = include_str!("../migrations/upgrade_environment.sql");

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
        [], |r|r.get(0),
    )?;
    if empty {
        tx.execute_batch(
            "CREATE TABLE schema_migrations (
            version TEXT PRIMARY KEY NOT NULL,
            applied_at INTEGER NOT NULL DEFAULT (unixepoch())
        ) STRICT;",
        )?;
    } else {
        let installed = |version: &str| {
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=?1)",
                [version],
                |r| r.get::<_, bool>(0),
            )
        };
        if installed(VERSION)? {
            return tx.commit();
        }
        if !installed("0009_node_profile")?
            || !tx.query_row(
                "SELECT runtime_profile IS 'environment' FROM node_meta WHERE id=1",
                [],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Err(rusqlite::Error::InvalidParameterName("incompatible node database, preserve the original and use a new AGENTCLUSTER_DB and AGENTCLUSTER_INSTANCE_ROOT".into()));
        }
        tx.execute_batch(UPGRADE)?;
    }
    tx.execute_batch(BASELINE)?;
    if !empty {
        tx.execute_batch(include_str!("../migrations/restore_environment.sql"))?;
    }
    tx.execute(
        "INSERT INTO schema_migrations(version) VALUES (?1)",
        [VERSION],
    )?;
    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn clean_schema_is_idempotent_and_contains_only_runtime_data() {
        let mut db = Connection::open_in_memory().unwrap();
        apply(&mut db).unwrap();
        apply(&mut db).unwrap();
        let tables:String=db.query_row("SELECT group_concat(name,',') FROM (SELECT name FROM sqlite_schema WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name)",[],|r|r.get(0)).unwrap();
        assert_eq!(
            tables,
            "executions,instances,local_tenant_networks,local_workspaces,node_meta,revision_cache,run_event_outbox,schema_migrations"
        );
    }

    #[test]
    fn incompatible_database_is_never_modified() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE schema_migrations(version TEXT); INSERT INTO schema_migrations VALUES ('0009_node_profile');
            CREATE TABLE node_meta(id INTEGER,runtime_profile TEXT); INSERT INTO node_meta VALUES(1,'old');").unwrap();
        assert!(apply(&mut db).is_err());
        assert_eq!(
            db.query_row("SELECT runtime_profile FROM node_meta", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "old"
        );
    }
}
