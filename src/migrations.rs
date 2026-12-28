//! Minimal `rusqlite`-only schema migration runner for the NixOS node agent.
use rusqlite::{Connection, TransactionBehavior, params};
use std::path::Path;

const SCRIPTS: &[(&str, &str)] = &[
    (
        "0001_node_runtime",
        include_str!("../migrations/0001_node_runtime.sql"),
    ),
    (
        "0002_debug_blueprints",
        include_str!("../migrations/0002_debug_blueprints.sql"),
    ),
    (
        "0003_llm_credentials",
        include_str!("../migrations/0003_llm_credentials.sql"),
    ),
    (
        "0004_concurrent_executions",
        include_str!("../migrations/0004_concurrent_executions.sql"),
    ),
    (
        "0005_run_artifacts",
        include_str!("../migrations/0005_run_artifacts.sql"),
    ),
    (
        "0006_listeners_and_outbox",
        include_str!("../migrations/0006_listeners_and_outbox.sql"),
    ),
    (
        "0007_retire_listeners",
        include_str!("../migrations/0007_retire_listeners.sql"),
    ),
    (
        "0008_codex_sessions",
        include_str!("../migrations/0008_codex_sessions.sql"),
    ),
];

pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut db = Connection::open(path)?;
    db.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;
         PRAGMA journal_mode = WAL;",
    )?;
    apply(&mut db, SCRIPTS)?;
    Ok(db)
}

fn apply(db: &mut Connection, scripts: &[(&str, &str)]) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version TEXT PRIMARY KEY NOT NULL,
            applied_at INTEGER NOT NULL DEFAULT (unixepoch())
        ) STRICT;",
    )?;
    for &(version, script) in scripts {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = ?1)",
            [version],
            |r| r.get(0),
        )?;
        if !exists {
            tx.execute_batch(script)?;
            tx.execute(
                "INSERT INTO schema_migrations(version) VALUES (?1)",
                params![version],
            )?;
        }
        tx.commit()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retire_listeners_requires_drain_and_preserves_history() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("PRAGMA foreign_keys = ON").unwrap();
        apply(&mut db, &SCRIPTS[..6]).unwrap();
        db.execute_batch("
            INSERT INTO local_tenant_networks(tenant_id) VALUES ('tenant');
            INSERT INTO local_workspaces(workspace_id, tenant_id, storage_key, epoch)
              VALUES ('ws', 'tenant', '0123456789abcdef0123456789abcdef', 1);
            INSERT INTO revision_cache(revision_id, package_hash, package_files, engine_type, engine_executable, default_settings)
              VALUES ('rev','hash','{}','codex','codex','{}');
            INSERT INTO listeners(listener_id,generation,tenant_id,trigger_id,revision,workspace_id,workspace_epoch,
              revision_id,listener_key,credential_ref,source_credential,resume_cursor,cpu_percent,memory_bytes,tasks_max,
              desired_state,state,lease_expires_at,lease_expires_at_ms)
              VALUES ('lst',1,'tenant','trigger',1,'ws',1,'rev','mail','ref','secret','cursor',1,1024,1,'running','running','ts',1);
            INSERT INTO listener_event_outbox(event_id,tenant_id,trigger_id,revision,listener_id,node_id,generation,
              event_type,source_event_id,occurred_at,content_hash,payload_json)
              VALUES ('evt','tenant','trigger',1,'lst','node',1,'mail','msg','ts','hash','{}');
        ").unwrap();
        let error = apply(&mut db, SCRIPTS).unwrap_err();
        assert!(error.to_string().contains("Stop resident listeners"));
        db.execute_batch("UPDATE listeners SET state='stopped',desired_state='stopped'")
            .unwrap();
        apply(&mut db, SCRIPTS).unwrap();
        apply(&mut db, SCRIPTS).unwrap();
        let result: (String, String) = db
            .query_row(
                "SELECT e.event_id,l.resume_cursor FROM archived_listener_events e
             JOIN archived_listeners l USING(listener_id)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(result, ("evt".into(), "cursor".into()));
        assert!(
            db.prepare("SELECT source_credential FROM archived_listeners")
                .is_err()
        );
        assert!(db.prepare("SELECT * FROM listeners").is_err());
        assert!(db.prepare("SELECT * FROM listener_event_outbox").is_err());
        assert!(
            !db.prepare("PRAGMA foreign_key_check")
                .unwrap()
                .exists([])
                .unwrap()
        );
    }

    #[test]
    fn schema_is_idempotent_and_enforces_triggers() {
        let path =
            std::env::temp_dir().join(format!("ac-node-schema-{}.sqlite", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = open(&path).unwrap();
        drop(db);
        let db = open(&path).unwrap();

        let key = "0123456789abcdef0123456789abcdef";
        db.execute(
            "INSERT INTO local_workspaces(workspace_id, tenant_id, storage_key, epoch) VALUES ('ws_1', 'ten_1', ?1, 1)",
            [key],
        )
        .unwrap();
        db.execute(
            "INSERT INTO local_tenant_networks(tenant_id, network_address) VALUES ('ten_1', ?1)",
            [u32::from(
                "10.247.0.17".parse::<std::net::Ipv4Addr>().unwrap(),
            )],
        )
        .unwrap();
        let cidr: String = db
            .query_row(
                "SELECT cidr FROM local_tenant_networks WHERE tenant_id = 'ten_1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cidr, "10.247.0.17/32");

        db.execute(
            "INSERT INTO revision_cache(revision_id, package_hash, package_files, engine_type, engine_executable, default_settings)
             VALUES ('rev_1', 'hash', '{}', 'codex', 'codex', '{}')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO instances(instance_id, tenant_id, workspace_id, storage_key, pool_key, revision_id, config_hash, runtime_settings, container_name, assigned_cidr, cpu_percent, memory_bytes, tasks_max, state)
             VALUES ('inst_1', 'ten_1', 'ws_1', ?1, 'default', 'rev_1', 'cfg', '{}', 'ac-00000001', '10.247.0.17/32', 100, 536870912, 128, 'running')",
            [key],
        )
        .unwrap();
        db.execute(
            "INSERT INTO instance_ports(tenant_id, protocol, port, instance_id) VALUES ('ten_1', 'tcp', 8080, 'inst_1')",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO executions(run_id, instance_id, tenant_id, workspace_id, workspace_epoch, state, deadline, turn_status)
             VALUES ('run_1', 'inst_1', 'ten_1', 'ws_1', 1, 'executing', unixepoch() + 60, 'running')",
            [],
        )
        .unwrap();

        // Multiple active executions on the same instance are allowed at the schema layer
        // for maxConcurrentTasks > 1, and all active executions close if the instance stops.
        db.execute(
            "INSERT INTO executions(run_id, instance_id, tenant_id, workspace_id, workspace_epoch, state, deadline)
             VALUES ('run_2', 'inst_1', 'ten_1', 'ws_1', 1, 'reserved', unixepoch() + 60)",
            [],
        )
        .unwrap();

        // Stopping instance releases ports and closes all active executions.
        db.execute(
            "UPDATE instances SET state = 'stopped' WHERE instance_id = 'inst_1'",
            [],
        )
        .unwrap();
        let port_count: i64 = db
            .query_row("SELECT COUNT(*) FROM instance_ports", [], |r| r.get(0))
            .unwrap();
        assert_eq!(port_count, 0);
        let (state, outcome, turn_status): (String, String, String) = db
            .query_row(
                "SELECT state, outcome, turn_status FROM executions WHERE run_id = 'run_1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(state, "ended");
        assert_eq!(outcome, "lost");
        assert_eq!(turn_status, "interrupted");
        let (state2, outcome2): (String, String) = db
            .query_row(
                "SELECT state, outcome FROM executions WHERE run_id = 'run_2'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(state2, "ended");
        assert_eq!(outcome2, "lost");

        // Cascading close_lost_executions also populates run_event_outbox in the same transaction.
        let outbox_rows: Vec<(String, String, String, String)> = db
            .prepare(
                "SELECT run_id, outcome, event_id, json_extract(payload_json, '$.eventId')
                 FROM run_event_outbox ORDER BY run_id ASC",
            )
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(outbox_rows.len(), 2);
        assert_eq!(outbox_rows[0].0, "run_1");
        assert_eq!(outbox_rows[0].1, "lost");
        assert_eq!(outbox_rows[0].2, outbox_rows[0].3);
        assert_eq!(outbox_rows[1].0, "run_2");
        assert_eq!(outbox_rows[1].1, "lost");
        assert_eq!(outbox_rows[1].2, outbox_rows[1].3);

        // llm_credentials accepts valid wire_api and rejects unknown values.
        db.execute(
            "INSERT INTO llm_credentials(credential_id, tenant_id, name, api_url, api_key, wire_api, default_model)
             VALUES ('cred_1', 'ten_1', 'OpenAI Runtime', 'https://api.example.com/v1', 'sk-test-1234', 'responses', 'gpt-5.2')",
            [],
        )
        .unwrap();
        assert!(
            db.execute(
                "INSERT INTO llm_credentials(credential_id, tenant_id, name, api_url, api_key, wire_api)
                 VALUES ('cred_bad', 'ten_1', 'Bad', 'https://api.example.com/v1', 'sk-test-1234', 'invalid')",
                [],
            )
            .is_err()
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
