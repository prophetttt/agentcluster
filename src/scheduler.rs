use crate::credentials::{Failure, Issue, Issued, issue_in};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    #[default]
    PerUser,
    PerTask,
    Shared,
}

#[derive(Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Policy {
    pub mode: Mode,
    pub max_instances: u32,
    pub max_concurrent_tasks: u32,
    pub idle_timeout_seconds: u32,
    pub destroy_on_idle: bool,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            mode: Mode::PerUser,
            max_instances: 20,
            max_concurrent_tasks: 3,
            idle_timeout_seconds: 600,
            destroy_on_idle: true,
        }
    }
}
impl Policy {
    pub fn valid(&self) -> bool {
        self.max_instances > 0
            && self.max_concurrent_tasks > 0
            && !matches!(self.mode, Mode::Shared)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Start {
    pub blueprint_id: i64,
    pub user_id: String,
    pub task_id: String,
    pub ttl_seconds: i64,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Lease {
    pub agent_id: String,
    pub instance_id: String,
    pub container_name: String,
    pub run_id: String,
    #[serde(flatten)]
    pub credential: Issued,
}

pub struct Preparation {
    pub instance_id: String,
    pub container_name: String,
    pub package: String,
    pub settings: String,
    pub needs_start: bool,
}

pub fn prepare(db: &mut Connection, input: &Start) -> Result<Preparation, Failure> {
    if !crate::source_store::valid_id(&input.user_id)
        || !crate::source_store::valid_id(&input.task_id)
        || !(1..=3600).contains(&input.ttl_seconds)
    {
        return Err(Failure::Invalid);
    }
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let (agent, profile, policy, package, settings): (String, Option<String>, String, Option<String>, Option<String>) = tx
        .query_row("SELECT agent_key,llm_source_id,instance_policy,package_files,runtime_settings FROM agent_blueprints WHERE id=?1",[input.blueprint_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))
        .optional()?.ok_or(Failure::Conflict)?;
    let package = package.ok_or(Failure::Conflict)?;
    let settings = settings.ok_or(Failure::Conflict)?;
    let Some(profile_id) = profile.as_deref() else {
        return Err(Failure::Conflict);
    };
    let active: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM provider_profiles WHERE id=?1 AND status='active')",
        [profile_id],
        |r| r.get(0),
    )?;
    if !active {
        return Err(Failure::Conflict);
    }
    let policy: Policy = serde_json::from_str(&policy).map_err(|_| Failure::Storage)?;
    if !policy.valid() {
        return Err(Failure::Conflict);
    }
    let pool = match policy.mode {
        Mode::PerUser => format!("user:{}", input.user_id),
        Mode::PerTask => format!("task:{}:{}", input.user_id, input.task_id),
        Mode::Shared => "shared".into(),
    };
    let duplicate: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM active_runs r JOIN agent_instances i ON i.id=r.instance_id WHERE i.agent_id=?1 AND r.user_id=?2 AND r.task_id=?3)",params![agent,input.user_id,input.task_id],|r|r.get(0))?;
    if duplicate {
        return Err(Failure::Conflict);
    }
    let existing: Option<(String, String)> = tx.query_row("SELECT id,container_name FROM agent_instances WHERE agent_id=?1 AND pool_key=?2 AND state='running' AND container_name IS NOT NULL AND retired_at IS NULL AND (SELECT count(*) FROM active_runs WHERE instance_id=agent_instances.id) < ?3 LIMIT 1",params![agent,pool,policy.max_concurrent_tasks],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    if let Some((instance_id, container_name)) = existing {
        tx.commit()?;
        return Ok(Preparation {
            instance_id,
            container_name,
            package,
            settings,
            needs_start: false,
        });
    }
    let (total,same):(u32,u32)=tx.query_row("SELECT count(*),count(*) FILTER(WHERE pool_key=?2) FROM agent_instances WHERE agent_id=?1 AND state IN ('preparing','running') AND retired_at IS NULL",params![agent,pool],|r|Ok((r.get(0)?,r.get(1)?)))?;
    if total >= policy.max_instances || (same > 0 && !matches!(policy.mode, Mode::Shared)) {
        return Err(Failure::Conflict);
    }
    let mut candidate = None;
    for _ in 0..10 {
        let id: String = tx.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?;
        let name = format!("ac-{}", &id[..8]);
        let taken: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_instances WHERE container_name=?1)",
            [&name],
            |r| r.get(0),
        )?;
        if !taken {
            candidate = Some((id, name));
            break;
        }
    }
    let (instance_id, container_name) = candidate.ok_or(Failure::Storage)?;
    tx.execute(
        "INSERT INTO gateway_agents(id,display_name) VALUES (?1,?1) ON CONFLICT DO NOTHING",
        [&agent],
    )?;
    tx.execute("INSERT INTO agent_instances(id,agent_id,pool_key,state,blueprint_id,container_name) VALUES (?1,?2,?3,'preparing',?4,?5)",params![instance_id,agent,pool,input.blueprint_id,container_name])?;
    tx.commit()?;
    Ok(Preparation {
        instance_id,
        container_name,
        package,
        settings,
        needs_start: true,
    })
}

pub fn ready(db: &Connection, id: &str, name: &str, path: &str) -> rusqlite::Result<()> {
    let changed=db.execute("UPDATE agent_instances SET state='running',system_path=?3,started_at=unixepoch(),failure=NULL WHERE id=?1 AND state='preparing' AND container_name=?2",params![id,name,path])?;
    if changed != 1 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(())
}

pub fn recover_preparing(db: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut query = db.prepare("SELECT container_name FROM agent_instances WHERE state='preparing' AND container_name IS NOT NULL")?;
    let names: Vec<String> = query
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    db.execute("UPDATE agent_instances SET state='failed',failure='control process restarted during provisioning',retired_at=unixepoch() WHERE state='preparing'",[])?;
    Ok(names)
}

pub fn recover_undelivered(db: &Connection) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE agent_credentials SET revoked_at=coalesce(revoked_at,unixepoch()) WHERE user_id IS NOT NULL AND delivered_at IS NULL AND revoked_at IS NULL",
        [],
    )?;
    Ok(())
}

pub fn failed(db: &Connection, id: &str, message: &str) -> rusqlite::Result<()> {
    db.execute("UPDATE agent_instances SET state='failed',failure=?2,retired_at=unixepoch() WHERE id=?1 AND state='preparing'",params![id,message])?;
    Ok(())
}

pub fn lost(db: &mut Connection, id: &str) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    tx.execute("UPDATE agent_instances SET state='failed',failure='container is not active',retired_at=unixepoch() WHERE id=?1 AND state='running'",[id])?;
    tx.execute("UPDATE agent_credentials SET revoked_at=coalesce(revoked_at,unixepoch()) WHERE instance_id=?1 AND user_id IS NOT NULL AND revoked_at IS NULL",[id])?;
    tx.commit()
}

pub fn retired_containers(db: &Connection) -> rusqlite::Result<Vec<(String, String)>> {
    let mut query=db.prepare("SELECT id,container_name FROM agent_instances WHERE state='running' AND retired_at IS NOT NULL AND container_name IS NOT NULL")?;
    query
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
}

pub fn stopped(db: &Connection, id: &str) -> rusqlite::Result<()> {
    db.execute("UPDATE agent_instances SET state='stopped' WHERE id=?1 AND state='running' AND retired_at IS NOT NULL",[id])?;
    Ok(())
}

pub fn abandon(db: &Connection, id: &str) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE agent_instances SET retired_at=unixepoch() WHERE id=?1 AND state='running'",
        [id],
    )?;
    Ok(())
}

pub fn delivered(db: &Connection, credential_id: i64) -> rusqlite::Result<()> {
    let changed = db.execute(
        "UPDATE agent_credentials SET delivered_at=unixepoch() WHERE id=?1 AND user_id IS NOT NULL AND revoked_at IS NULL AND expires_at>unixepoch() AND EXISTS (SELECT 1 FROM agent_instances i WHERE i.id=agent_credentials.instance_id AND i.state='running')",
        [credential_id],
    )?;
    if changed != 1 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(())
}

pub fn credentials_to_remove(db: &Connection) -> rusqlite::Result<Vec<(i64, String, String)>> {
    let mut query = db.prepare(
        "SELECT c.id,i.container_name,c.run_id FROM agent_credentials c JOIN agent_instances i ON i.id=c.instance_id WHERE c.user_id IS NOT NULL AND c.file_removed_at IS NULL AND (c.revoked_at IS NOT NULL OR c.expires_at<=unixepoch()) AND i.state='running' AND i.container_name IS NOT NULL AND c.run_id IS NOT NULL",
    )?;
    query
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect()
}

pub fn credential_file_removed(db: &Connection, id: i64) -> rusqlite::Result<()> {
    db.execute(
        "UPDATE agent_credentials SET file_removed_at=coalesce(file_removed_at,unixepoch()) WHERE id=?1",
        [id],
    )?;
    Ok(())
}

pub fn reap(db: &Connection) -> rusqlite::Result<usize> {
    db.execute(
        "UPDATE agent_instances AS i SET retired_at=unixepoch()
 WHERE retired_at IS NULL AND idle_seconds IS NOT NULL
 AND coalesce((SELECT max(min(coalesce(revoked_at,expires_at),expires_at)) FROM agent_credentials
 WHERE instance_id=i.id),i.started_at+30) + idle_seconds <= unixepoch()
 AND NOT EXISTS (SELECT 1 FROM llm_requests r WHERE r.instance_id=i.id AND r.status IN ('admitted','queued','running'))",
        [],
    )
}

pub fn start(db: &mut Connection, input: Start) -> Result<Lease, Failure> {
    if !crate::source_store::valid_id(&input.user_id)
        || !crate::source_store::valid_id(&input.task_id)
        || !(1..=3600).contains(&input.ttl_seconds)
    {
        return Err(Failure::Invalid);
    }
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    reap(&tx)?;
    let (agent, profile, json): (String, Option<String>, String) = tx
        .query_row(
            "SELECT agent_key,llm_source_id,instance_policy FROM agent_blueprints WHERE id=?1",
            [input.blueprint_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .ok_or(Failure::Conflict)?;
    let source = profile
        .as_deref()
        .and_then(|s| s.strip_prefix("source:"))
        .ok_or(Failure::Conflict)?;
    let policy: Policy = serde_json::from_str(&json).map_err(|_| Failure::Storage)?;
    if !policy.valid() {
        return Err(Failure::Conflict);
    }
    let pool = match policy.mode {
        Mode::PerUser => format!("user:{}", input.user_id),
        Mode::PerTask => format!("task:{}:{}", input.user_id, input.task_id),
        Mode::Shared => "shared".into(),
    };
    let duplicate:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM active_runs r JOIN agent_instances i ON i.id=r.instance_id WHERE i.agent_id=?1 AND r.user_id=?2 AND r.task_id=?3)",params![agent,input.user_id,input.task_id],|r|r.get(0))?;
    if duplicate {
        return Err(Failure::Conflict);
    }
    let existing:Option<(String,String)>=tx.query_row("SELECT i.id,i.container_name FROM agent_instances i WHERE agent_id=?1 AND pool_key=?2 AND state='running' AND i.container_name IS NOT NULL AND retired_at IS NULL
 AND (SELECT count(*) FROM active_runs WHERE instance_id=i.id) < ?3 LIMIT 1",params![agent,pool,policy.max_concurrent_tasks],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    let (instance, container_name) = existing.ok_or(Failure::Conflict)?;
    let run: String = tx.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?;
    let credential = issue_in(
        &tx,
        Issue {
            agent_id: agent.clone(),
            instance_id: instance.clone(),
            source_id: Some(source.into()),
            task_id: Some(input.task_id),
            run_id: Some(run.clone()),
            ttl_seconds: input.ttl_seconds,
        },
    )?;
    tx.execute(
        "UPDATE agent_instances SET pool_key=?2,idle_seconds=?3 WHERE id=?1",
        params![
            instance,
            pool,
            policy
                .destroy_on_idle
                .then_some(policy.idle_timeout_seconds)
        ],
    )?;
    tx.execute(
        "UPDATE agent_credentials SET user_id=?2 WHERE id=?1",
        params![credential.id, input.user_id],
    )?;
    tx.commit()?;
    Ok(Lease {
        agent_id: agent,
        instance_id: instance,
        container_name,
        run_id: run,
        credential,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{credentials, source_store};

    #[test]
    fn migration_revokes_runs_without_real_containers() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE agent_blueprints(id INTEGER PRIMARY KEY); CREATE TABLE agent_instances(id TEXT PRIMARY KEY,agent_id TEXT,pool_key TEXT,idle_seconds INTEGER,retired_at INTEGER); CREATE TABLE agent_credentials(id INTEGER PRIMARY KEY,user_id TEXT,revoked_at INTEGER,expires_at INTEGER);
            INSERT INTO agent_credentials(id,user_id) VALUES (1,'alice'),(2,NULL);").unwrap();
        db.execute_batch(include_str!("../migrations/0008_instance_lifecycle.sql"))
            .unwrap();
        let scheduled: Option<i64> = db
            .query_row(
                "SELECT revoked_at FROM agent_credentials WHERE id=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let direct: Option<i64> = db
            .query_row(
                "SELECT revoked_at FROM agent_credentials WHERE id=2",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(scheduled.is_some());
        assert!(direct.is_none());
        db.execute_batch(include_str!("../migrations/0010_credential_delivery.sql"))
            .unwrap();
        let delivered: Option<i64> = db
            .query_row(
                "SELECT delivered_at FROM agent_credentials WHERE id=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(delivered.is_none());
    }
    #[test]
    fn shared_instances_cannot_deliver_isolated_run_tokens() {
        assert!(
            !Policy {
                mode: Mode::Shared,
                ..Policy::default()
            }
            .valid()
        );
    }
    #[test]
    fn isolation_capacity_and_recycling() {
        let path = std::env::temp_dir().join(format!("schedule-{}.sqlite", std::process::id()));
        source_store::save(
            &path,
            source_store::SourceInput {
                id: "primary".into(),
                name: "test".into(),
                protocol: "openai-chat".into(),
                upstream_base: "https://example.org/v1".into(),
                provider_key: Some("test".into()),
            },
        )
        .unwrap();
        let mut db = Connection::open(&path).unwrap();
        db.execute("INSERT INTO agent_blueprints(name,nix_file_name,nix_source,stream_loop_engine,llm_source_id,network_mode,filesystem_mode,instance_policy,package_files,runtime_settings) VALUES ('a','a.nix','{}','engine','source:primary','bridge','isolated',?1,'{}','{}')",[r#"{"maxInstances":2,"maxConcurrentTasks":2,"idleTimeoutSeconds":0}"#]).unwrap();
        let id = db.last_insert_rowid();
        let req = |u: &str, t: &str| Start {
            blueprint_id: id,
            user_id: u.into(),
            task_id: t.into(),
            ttl_seconds: 60,
        };
        assert!(start(&mut db, req("alice", "1")).is_err());
        let launch = |db: &mut Connection, user: &str, task: &str| {
            let input = req(user, task);
            let pending = prepare(db, &input).unwrap();
            assert!(pending.container_name.len() <= 11);
            if pending.needs_start {
                ready(
                    db,
                    &pending.instance_id,
                    &pending.container_name,
                    "/nix/store/test",
                )
                .unwrap();
            }
            let lease = start(db, input).unwrap();
            assert!(
                credentials::authenticate(&path, &lease.credential.token)
                    .unwrap()
                    .is_none()
            );
            delivered(db, lease.credential.id).unwrap();
            assert!(
                credentials::authenticate(&path, &lease.credential.token)
                    .unwrap()
                    .is_some()
            );
            lease
        };
        let a = launch(&mut db, "alice", "1");
        assert!(serde_json::to_value(&a).unwrap().get("token").is_none());
        let b = launch(&mut db, "alice", "2");
        assert_eq!(a.instance_id, b.instance_id);
        assert_ne!(a.run_id, b.run_id);
        assert!(start(&mut db, req("alice", "3")).is_err());
        let c = launch(&mut db, "bob", "1");
        assert_ne!(a.instance_id, c.instance_id);
        assert_ne!(a.container_name, c.container_name);
        assert!(start(&mut db, req("cat", "1")).is_err());
        assert_eq!(
            credentials::authenticate(&path, &a.credential.token)
                .unwrap()
                .unwrap()
                .user
                .as_deref(),
            Some("alice")
        );
        use crate::gateway_store::{ExchangeStart, GatewayStore};
        let mut store = GatewayStore::open(&path).unwrap();
        for lease in [&a, &c] {
            store
                .start_exchange(ExchangeStart {
                    agent_id: &lease.agent_id,
                    instance_id: Some(&lease.instance_id),
                    run_id: Some(&lease.run_id),
                    task_id: Some("1"),
                    client_request_id: None,
                    requested_model: "test",
                    provider_profile_id: Some("source:primary"),
                    provider_config_revision: Some(1),
                })
                .unwrap();
        }
        assert_eq!(
            store
                .usage_summary(None, Some("1"), None)
                .unwrap()
                .request_count,
            2
        );
        let summary = store.usage_summary(None, Some("1"), Some("alice")).unwrap();
        assert_eq!((summary.request_count, summary.attempt_count), (1, 1));
        drop(store);
        let pending = start(&mut db, req("bob", "pending")).unwrap();
        recover_undelivered(&db).unwrap();
        assert!(
            credentials::authenticate(&path, &pending.credential.token)
                .unwrap()
                .is_none()
        );
        assert!(
            credentials_to_remove(&db)
                .unwrap()
                .iter()
                .any(|(id, _, _)| *id == pending.credential.id)
        );
        credentials::revoke(&db, a.credential.id).unwrap();
        assert!(
            credentials_to_remove(&db)
                .unwrap()
                .iter()
                .any(|(id, name, run)| *id == a.credential.id
                    && name == &a.container_name
                    && run == &a.run_id)
        );
        credential_file_removed(&db, a.credential.id).unwrap();
        assert!(
            credentials_to_remove(&db)
                .unwrap()
                .iter()
                .all(|(id, _, _)| *id != a.credential.id)
        );
        assert_eq!(reap(&db).unwrap(), 0);
        assert!(start(&mut db, req("alice", "2")).is_err());
        credentials::revoke(&db, b.credential.id).unwrap();
        assert_eq!(reap(&db).unwrap(), 0);
        db.execute(
            "UPDATE llm_requests SET status='succeeded' WHERE instance_id=?1",
            [&a.instance_id],
        )
        .unwrap();
        assert_eq!(reap(&db).unwrap(), 1);
        let retry = launch(&mut db, "alice", "1");
        assert_ne!(retry.instance_id, a.instance_id);
        lost(&mut db, &retry.instance_id).unwrap();
        assert!(
            credentials::authenticate(&path, &retry.credential.token)
                .unwrap()
                .is_none()
        );
        credentials::revoke(&db, c.credential.id).unwrap();
        db.execute(
            "UPDATE llm_requests SET status='succeeded' WHERE instance_id=?1",
            [&c.instance_id],
        )
        .unwrap();
        reap(&db).unwrap();
        let failed_input = req("denied", "1");
        let pending = prepare(&mut db, &failed_input).unwrap();
        assert!(start(&mut db, req("denied", "1")).is_err());
        failed(&db, &pending.instance_id, "container start failed").unwrap();
        assert!(start(&mut db, req("denied", "1")).is_err());
        let replacement = prepare(&mut db, &failed_input).unwrap();
        assert_ne!(replacement.instance_id, pending.instance_id);
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
}
