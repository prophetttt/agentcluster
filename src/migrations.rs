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
    (
        "0013_workspace_policy",
        include_str!("../migrations/0013_workspace_policy.sql"),
    ),
    (
        "0014_instance_limits",
        include_str!("../migrations/0014_instance_limits.sql"),
    ),
    (
        "0015_instance_ownership",
        include_str!("../migrations/0015_instance_ownership.sql"),
    ),
    (
        "0016_user_ports",
        include_str!("../migrations/0016_user_ports.sql"),
    ),
    (
        "0017_user_settings",
        include_str!("../migrations/0017_user_settings.sql"),
    ),
    (
        "0018_installations",
        include_str!("../migrations/0018_installations.sql"),
    ),
    (
        "0019_accounts",
        include_str!("../migrations/0019_accounts.sql"),
    ),
    ("0020_tasks", include_str!("../migrations/0020_tasks.sql")),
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

#[test]
fn workspace_bindings_survive_upgrade_and_isolate_tenants() {
    let path = std::env::temp_dir().join(format!("ac-workspace-{}.sqlite", std::process::id()));
    let mut db = crate::api_config::connect(&path).unwrap();
    let before = SCRIPTS
        .iter()
        .position(|s| s.0 == "0013_workspace_policy")
        .unwrap();
    apply(&mut db, &SCRIPTS[..before]).unwrap();
    db.batch_execute("
        INSERT INTO tenants VALUES ('ta','alice');
        INSERT INTO workspaces VALUES ('wa','ta');
        INSERT INTO user_agents(id,tenant_id,blueprint_key) VALUES ('dev','ta','a'),('review','ta','b');
    ").unwrap();
    apply(&mut db, SCRIPTS).unwrap();
    apply(&mut db, SCRIPTS).unwrap();
    drop(db);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("
        PRAGMA foreign_keys=ON;
        INSERT INTO tenants(id, owner_user_id, display_name, created_at) VALUES ('tb','bob','bob',unixepoch());
        INSERT INTO users(id, tenant_id, handle, display_name, status, created_at, updated_at) VALUES ('bob','tb','bob','bob','active',unixepoch(),unixepoch());
        INSERT INTO tenant_members(tenant_id, user_id, role, created_at) VALUES ('tb','bob','owner',unixepoch());
        INSERT INTO workspaces VALUES ('wb','tb');

        INSERT INTO projects(id,name,workspace_id) VALUES (1,'site','wa'),(2,'site','wb'),(3,'legacy',NULL);
        INSERT INTO blueprint_revisions(id,blueprint_key,schema_version,package_files,runtime_settings,instance_policy)
            VALUES (1,'a',1,'{}','{}','{}'),(2,'b',1,'{}','{}','{}');
        INSERT INTO user_agents(id,tenant_id,blueprint_key,display_name,installed_revision_id) VALUES ('other','tb','a','other',1);
        INSERT INTO gateway_agents(id,display_name) SELECT id,id FROM user_agents;
        INSERT INTO tasks(user_id,task_id,agent_id,project_id) VALUES
            ('alice','one','dev',1),('alice','two','review',1),('bob','three','other',NULL),
            ('alice','foreign','dev',2),('alice','legacy','dev',3),('bob','wrong','dev',NULL);
        INSERT INTO agent_instances(id,agent_id,user_agent_id,project_id,revision_id)
            SELECT task_id,agent_id,agent_id,project_id,CASE WHEN agent_id='review' THEN 2 ELSE 1 END FROM tasks;
        INSERT INTO task_runs(run_id,user_id,task_id,instance_id,revision_id,generation,state)
            SELECT t.task_id,t.user_id,t.task_id,i.id,i.revision_id,1,'reserved'
            FROM tasks t JOIN agent_instances i ON i.id=t.task_id WHERE t.task_id<>'wrong';
    ").unwrap();
    let rejected = db
        .execute(
            "INSERT INTO task_runs(run_id,user_id,task_id,instance_id,revision_id,generation,state)
        VALUES ('wrong','bob','wrong','wrong',1,1,'reserved')",
            [],
        )
        .unwrap_err();
    assert!(
        rejected
            .to_string()
            .contains("run does not belong to instance owner")
    );
    let summary:(i64,i64,i64,i64)=db.query_row(
        "SELECT count(*), count(DISTINCT storage_key), count(DISTINCT CASE WHEN user_id='alice' THEN storage_key END),
         sum(run_id IN ('one','two','three')) FROM run_workspaces",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
    assert_eq!(summary, (3, 2, 1, 3));
    let default_count:i64=db.query_row("SELECT count(*) FROM user_agents WHERE runtime_mode='on_demand' AND desired_state='stopped'",[],|r|r.get(0)).unwrap();
    assert_eq!(default_count, 3);
    assert!(
        db.execute(
            "UPDATE user_agents SET desired_state='running' WHERE id='dev'",
            []
        )
        .is_err()
    );
    db.execute(
        "UPDATE user_agents SET runtime_mode='resident',desired_state='running' WHERE id='dev'",
        [],
    )
    .unwrap();
    assert!(
        db.execute("INSERT INTO tenant_quotas VALUES ('ta',1,2,1024,100)", [])
            .is_err()
    );
    assert!(
        db.execute("UPDATE storage_bindings SET storage_key='../escape'", [])
            .is_err()
    );
    drop(db);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn existing_containers_keep_their_allocated_limits() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(r#"
        CREATE TABLE blueprint_revisions(id INTEGER PRIMARY KEY,runtime_settings TEXT);
        CREATE TABLE agent_instances(id TEXT PRIMARY KEY,agent_id TEXT,state TEXT,revision_id INTEGER,container_name TEXT,retired_at INTEGER);
        CREATE TABLE user_agents(id TEXT PRIMARY KEY,tenant_id TEXT);
        INSERT INTO user_agents VALUES ('dev','alice');
        INSERT INTO blueprint_revisions VALUES(1,'{"resources":{"cpu":0.125,"memory":"2GiB","pids":99}}');
        INSERT INTO agent_instances VALUES('instance','dev','running',1,'ac-test',NULL);
    "#).unwrap();
    db.execute_batch(include_str!("../migrations/0014_instance_limits.sql"))
        .unwrap();
    let limits:(i64,i64,i64)=db.query_row("SELECT cpu_percent,memory_bytes,tasks_max FROM tenant_allocations WHERE tenant_id='alice'",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(limits, (13, 2 << 30, 99));
}

#[test]
fn upgrade_links_managed_instances_only() {
    let path = std::env::temp_dir().join(format!("ac-owner-{}.sqlite", std::process::id()));
    let mut db = crate::api_config::connect(&path).unwrap();
    let before = SCRIPTS
        .iter()
        .position(|s| s.0 == "0015_instance_ownership")
        .unwrap();
    apply(&mut db, &SCRIPTS[..before]).unwrap();
    db.batch_execute("INSERT INTO tenants VALUES ('t','alice');
        INSERT INTO user_agents(id,tenant_id,blueprint_key) VALUES('dev','t','key');
        INSERT INTO gateway_agents(id,display_name) VALUES ('dev','Developer');
        INSERT INTO blueprint_revisions(id,blueprint_key,schema_version,package_files,runtime_settings,instance_policy)
        VALUES(1,'key',1,'{}','{}','{}'),(2,'other',1,'{}','{}','{}');
        INSERT INTO agent_instances(id,agent_id,revision_id,state) VALUES
        ('managed','dev',1,'running'),('external','dev',1,'external'),('unknown','dev',2,'stopped');").unwrap();
    apply(&mut db, SCRIPTS).unwrap();
    apply(&mut db, SCRIPTS).unwrap();
    drop(db);
    let db = rusqlite::Connection::open(&path).unwrap();
    let ids: String = db
        .query_row(
            "SELECT group_concat(instance_id) FROM user_instances WHERE user_id='alice'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(ids, "managed");
    assert!(
        !db.prepare("PRAGMA foreign_key_check")
            .unwrap()
            .exists([])
            .unwrap()
    );
    drop(db);
    std::fs::remove_file(path).unwrap();
}
