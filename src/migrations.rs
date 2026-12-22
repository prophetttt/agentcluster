use diesel::{
    RunQueryDsl, SqliteConnection, connection::SimpleConnection, sql_query, sql_types::Text,
};
#[derive(diesel::QueryableByName)]
struct MigrationVersion {
    #[diesel(sql_type = Text)]
    version: String,
}

const SCRIPTS: &[(&str, &str)] = &[
    (
        "0001_llm_gateway",
        include_str!("../migrations/0001_llm_gateway.sql"),
    ),
    (
        "0002_source_names",
        include_str!("../migrations/0002_source_names.sql"),
    ),
    (
        "0003_attempt_timing",
        include_str!("../migrations/0003_attempt_timing.sql"),
    ),
    (
        "0004_agent_blueprints",
        include_str!("../migrations/0004_agent_blueprints.sql"),
    ),
    (
        "0005_agent_credentials",
        include_str!("../migrations/0005_agent_credentials.sql"),
    ),
    (
        "0006_run_scheduling",
        include_str!("../migrations/0006_run_scheduling.sql"),
    ),
    (
        "0007_agent_packages",
        include_str!("../migrations/0007_agent_packages.sql"),
    ),
    (
        "0008_instance_lifecycle",
        include_str!("../migrations/0008_instance_lifecycle.sql"),
    ),
    ("0009_assets", include_str!("../migrations/0009_assets.sql")),
    (
        "0010_credential_delivery",
        include_str!("../migrations/0010_credential_delivery.sql"),
    ),
    (
        "0011_execution",
        include_str!("../migrations/0011_execution.sql"),
    ),
    (
        "0012_codex_turns",
        include_str!("../migrations/0012_codex_turns.sql"),
    ),
];

pub fn open(path: &std::path::Path) -> Result<SqliteConnection, Box<dyn std::error::Error>> {
    let mut db = crate::api_config::connect(path)?;
    apply(&mut db, SCRIPTS)?;
    Ok(db)
}

fn apply(
    db: &mut SqliteConnection,
    scripts: &[(&str, &str)],
) -> Result<(), Box<dyn std::error::Error>> {
    db.batch_execute("CREATE TABLE IF NOT EXISTS schema_migrations (version TEXT PRIMARY KEY NOT NULL, applied_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')))")?;
    let applied: Vec<MigrationVersion> =
        sql_query("SELECT version FROM schema_migrations").load(db)?;
    for &(version, script) in scripts {
        if !applied.iter().any(|row| row.version == version) {
            db.immediate_transaction::<(), Box<dyn std::error::Error>, _>(|db| {
                if sql_query("SELECT version FROM schema_migrations WHERE version=?1")
                    .bind::<Text, _>(version)
                    .load::<MigrationVersion>(db)?
                    .is_empty()
                {
                    if version == "0011_execution" {
                        // Fail closed rather than discard active legacy leases.
                        let active =
                            sql_query("SELECT 'active' AS version FROM active_runs LIMIT 1")
                                .load::<MigrationVersion>(db)?;
                        if !active.is_empty() {
                            return Err("0011 requires draining active runs before upgrade".into());
                        }
                    }
                    db.batch_execute(script)?;
                    sql_query("INSERT INTO schema_migrations (version) VALUES (?1)")
                        .bind::<Text, _>(version)
                        .execute(db)?;
                }
                Ok(())
            })?;
        }
    }
    Ok(())
}

#[test]
fn upgrade_drains_backfills_and_quarantines_legacy_projects() {
    let path = std::env::temp_dir().join(format!("ac-upgrade-{}.sqlite", std::process::id()));
    let mut db = crate::api_config::connect(&path).unwrap();
    let limit = SCRIPTS
        .iter()
        .position(|x| x.0 == "0011_execution")
        .unwrap();
    apply(&mut db, &SCRIPTS[..limit]).unwrap();
    db.batch_execute("CREATE TABLE projects(id INTEGER PRIMARY KEY,name TEXT NOT NULL,created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP);
        INSERT INTO projects(name) VALUES('unassigned');
        INSERT INTO agent_blueprints(name,nix_file_name,nix_source,stream_loop_engine,network_mode,filesystem_mode,package_files,runtime_settings)
        VALUES('old','agent.nix','{}','engine','bridge','isolated','{}','{}');
        INSERT INTO gateway_agents(id,display_name) VALUES('old','old');
        INSERT INTO agent_instances(id,agent_id,state) VALUES('instance','old','running');
        INSERT INTO agent_credentials(instance_id,token_hash,expires_at,user_id,run_id)
        VALUES('instance',randomblob(32),unixepoch()+600,'alice','run');").unwrap();
    assert!(
        apply(&mut db, SCRIPTS)
            .unwrap_err()
            .to_string()
            .contains("draining")
    );
    db.batch_execute("UPDATE agent_credentials SET revoked_at=unixepoch()")
        .unwrap();
    apply(&mut db, SCRIPTS).unwrap();
    apply(&mut db, SCRIPTS).unwrap();
    drop(db);
    let mut db = rusqlite::Connection::open(&path).unwrap();
    let count: i64 = db
        .query_row(
            "SELECT count(*) FROM blueprint_revisions WHERE schema_version=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
    let isolated: bool = db
        .query_row(
            "SELECT workspace_id IS NULL FROM projects WHERE id=1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(isolated);
    use crate::workspace::assign_legacy_project;
    assign_legacy_project(&mut db, 1, "alice").unwrap();
    assign_legacy_project(&mut db, 1, "alice").unwrap();
    assert!(assign_legacy_project(&mut db, 1, "bob").is_err());
    drop(db);
    std::fs::remove_file(path).unwrap();
}
