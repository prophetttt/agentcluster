use crate::credentials::{Failure, Issue, Issued, issue_in};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    #[default]
    PerUser,
    PerTask,
}

#[derive(Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Policy {
    pub mode: Mode,
    pub max_instances: u32,
    #[serde(deserialize_with = "exclusive_capacity")]
    pub max_concurrent_tasks: u32,
    pub idle_timeout_seconds: u32,
    pub destroy_on_idle: bool,
}
// Read legacy positive concurrency settings, but never advertise unsafe sharing.
fn exclusive_capacity<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    Ok(u32::deserialize(d)?.min(1))
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            mode: Mode::PerUser,
            max_instances: 20,
            max_concurrent_tasks: 1,
            idle_timeout_seconds: 600,
            destroy_on_idle: true,
        }
    }
}
impl Policy {
    pub fn valid(&self) -> bool {
        self.max_instances > 0 && self.max_concurrent_tasks == 1
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Start {
    pub user_agent_id: String,
    pub project_id: Option<i64>,
    pub user_id: String,
    pub task_id: String,
    pub ttl_seconds: i64,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Lease {
    pub revision_id: i64,
    pub generation: i64,
    pub agent_id: String,
    pub user_agent_id: String,
    pub instance_id: String,
    pub container_name: String,
    pub run_id: String,
    pub assigned_cidr: String,
    #[serde(flatten)]
    pub credential: Issued,
}

#[derive(Debug, PartialEq)]
pub struct UserNetwork {
    pub tenant_id: String,
    pub cidr: String,
}

pub struct Preparation {
    pub run_id: String,
    pub schema_version: i64,
    pub instance_id: String,
    pub container_name: String,
    pub package: String,
    pub settings: String,
    pub network: UserNetwork,
    pub workspace_key: String,
    pub initial_limits: Option<crate::resources::Limits>,
}

pub fn prepare(
    db: &mut Connection,
    input: &Start,
    pool: Option<&str>,
) -> Result<Preparation, Failure> {
    if !crate::source_store::valid_id(&input.user_id)
        || !crate::source_store::valid_id(&input.task_id)
        || !(1..=3600).contains(&input.ttl_seconds)
    {
        return Err(Failure::Invalid);
    }
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    reap(&tx)?;
    let rev = crate::revisions::installed(&tx, &input.user_id, &input.user_agent_id)?
        .ok_or(Failure::Conflict)?;
    let (version, overrides) = crate::deployment::load(&tx, &input.user_id, &input.user_agent_id)?;
    let source = crate::deployment::profile(&tx, &rev, &overrides)?;
    let defaults = serde_json::from_str(&rev.settings).map_err(|_| Failure::Storage)?;
    let settings = crate::deployment::resolve(&defaults, &overrides)?.to_string();
    let crate::revisions::Revision {
        blueprint_id,
        revision_id,
        schema_version,
        policy,
        package,
        ..
    } = rev;
    let mut policy: Policy = serde_json::from_str(&policy).map_err(|_| Failure::Storage)?;
    if let Some(v) = overrides.destroy_on_idle {
        policy.destroy_on_idle = v
    }
    if let Some(v) = overrides.idle_timeout_seconds {
        policy.idle_timeout_seconds = v
    }
    if !policy.valid() || schema_version != 1 {
        return Err(Failure::Conflict);
    }
    let space = crate::workspace::personal(&tx, &input.user_id)?;
    let workspace_key:String=tx.query_row("SELECT storage_key FROM storage_bindings WHERE workspace_id=? AND node_id='local' AND backend='local'",[&space.workspace_id],|r|r.get(0)).optional()?.ok_or(Failure::Conflict)?;
    let assigned_cidr = crate::network::allocate(&tx, &input.user_id, &space.tenant_id, pool)?;
    let agent = &input.user_agent_id;
    if let Some(project) = input.project_id {
        let owned: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM projects WHERE id=? AND workspace_id=?)",
            params![project, space.workspace_id],
            |r| r.get(0),
        )?;
        if !owned {
            return Err(Failure::Conflict);
        }
    }
    let scope = params![input.user_id, input.task_id, agent, input.project_id];
    tx.execute("INSERT INTO tasks(user_id,task_id,agent_id,project_id) VALUES (?,?,?,?) ON CONFLICT DO NOTHING",scope)?;
    let same_task:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM tasks WHERE user_id=? AND task_id=? AND agent_id=? AND project_id IS ?)",scope,|r|r.get(0))?;
    if !same_task {
        return Err(Failure::Conflict);
    }
    let pool = match policy.mode {
        Mode::PerUser => format!("user:{}", input.user_id),
        Mode::PerTask => format!("task:{}:{}", input.user_id, input.task_id),
    };
    let busy: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM active_runs WHERE user_id=? AND task_id=?)",
        params![input.user_id, input.task_id],
        |r| r.get(0),
    )?;
    if busy {
        return Err(Failure::Conflict);
    }
    let existing:Option<(String,String)>=tx.query_row(
        "SELECT id,container_name FROM agent_instances i
         WHERE config_revision=?6 AND workspace_key=?7 AND user_agent_id=?1 AND assigned_cidr IS ?5 AND pool_key=?2 AND revision_id=?3 AND node_id='local' AND project_id IS ?4
         AND state='running' AND retired_at IS NULL AND container_name IS NOT NULL
         AND EXISTS(SELECT 1 FROM instance_limits WHERE instance_id=i.id AND changing=0)
         AND NOT EXISTS(SELECT 1 FROM active_runs WHERE instance_id=i.id)
         AND NOT EXISTS(SELECT 1 FROM agent_credentials WHERE instance_id=i.id AND file_removed_at IS NULL)
         AND NOT EXISTS(SELECT 1 FROM busy_model_instances WHERE instance_id=i.id)
         LIMIT 1",params![agent,pool,revision_id,input.project_id,assigned_cidr,version,workspace_key],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    let (instance_id, container_name, initial_limits) = if let Some((id, name)) = existing {
        (id, name, None)
    } else {
        let total:u32=tx.query_row("SELECT count(*) FROM agent_instances WHERE blueprint_id=? AND state IN ('preparing','running') AND retired_at IS NULL",[blueprint_id],|r|r.get(0))?;
        if total >= policy.max_instances {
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
        let idle = policy
            .destroy_on_idle
            .then_some(policy.idle_timeout_seconds);
        tx.execute("INSERT INTO agent_instances(id,agent_id,pool_key,state,blueprint_id,container_name,revision_id,idle_seconds,project_id,user_agent_id,assigned_cidr,config_revision,runtime_snapshot,source_snapshot,workspace_key)
        VALUES (?1,?2,?3,'preparing',?4,?5,?6,?7,?8,?2,?9,?10,?11,?12,?13)",params![instance_id,agent,pool,blueprint_id,container_name,revision_id,idle,input.project_id,assigned_cidr,version,settings,source,workspace_key])?;
        crate::network::reserve_ports(&tx, &space.tenant_id, &instance_id, &settings)?;
        let limits = crate::resources::allocate(&tx, &space.tenant_id, &instance_id)?;
        (instance_id, container_name, Some(limits))
    };
    let run_id=tx.query_row("INSERT INTO task_runs(user_id,task_id,instance_id,revision_id,generation,state)
        VALUES (?1,?2,?3,?4,(SELECT coalesce(max(generation),0)+1 FROM task_runs WHERE user_id=?1 AND task_id=?2),'reserved')
        RETURNING run_id",params![input.user_id,input.task_id,instance_id,revision_id],|r|r.get(0))?;
    tx.commit()?;
    Ok(Preparation {
        instance_id,
        container_name,
        package,
        settings,
        workspace_key,
        network: UserNetwork {
            tenant_id: space.tenant_id,
            cidr: assigned_cidr,
        },
        initial_limits,
        run_id,
        schema_version,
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
    let mut query = db.prepare("SELECT container_name FROM agent_instances WHERE node_id='local' AND state='preparing' AND container_name IS NOT NULL")?;
    let names: Vec<String> = query
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    db.execute("UPDATE agent_instances SET state='failed',failure='control process restarted during provisioning',retired_at=unixepoch() WHERE node_id='local' AND state='preparing'",[])?;
    Ok(names)
}

pub fn recover_undelivered(db: &Connection) -> rusqlite::Result<()> {
    db.execute("UPDATE task_runs SET state='ended',ended_at=unixepoch() WHERE state IN ('reserved','issuing') AND instance_id IN (SELECT id FROM agent_instances WHERE node_id='local')",[])?;
    db.execute(
        "UPDATE agent_credentials SET revoked_at=coalesce(revoked_at,unixepoch()) WHERE instance_id IN (SELECT id FROM agent_instances WHERE node_id='local') AND user_id IS NOT NULL AND delivered_at IS NULL AND revoked_at IS NULL",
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
    let mut query=db.prepare("SELECT id,container_name FROM agent_instances WHERE node_id='local' AND state='running' AND retired_at IS NOT NULL AND container_name IS NOT NULL")?;
    query
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect()
}

pub fn stopped(db: &Connection, id: &str) -> rusqlite::Result<()> {
    db.execute("UPDATE agent_instances SET state='stopped' WHERE id=?1 AND state='running' AND retired_at IS NOT NULL",[id])?;
    Ok(())
}

pub fn abort_reservation(db: &Connection, run: &str) -> rusqlite::Result<()> {
    db.execute("UPDATE task_runs SET state='ended',ended_at=unixepoch() WHERE run_id=? AND state='reserved'",[run])?;
    Ok(())
}

pub fn delivered(db: &Connection, credential_id: i64) -> rusqlite::Result<()> {
    let tx = db.unchecked_transaction()?;
    let updated=tx.execute("UPDATE task_runs SET state='leased'
        WHERE state='issuing' AND deadline>unixepoch()
        AND run_id=(SELECT run_id FROM agent_credentials WHERE id=? AND revoked_at IS NULL AND expires_at>unixepoch())
        AND EXISTS(SELECT 1 FROM agent_instances i WHERE i.id=task_runs.instance_id AND i.state='running' AND i.retired_at IS NULL)",[credential_id])?;
    if updated != 1 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    tx.execute(
        "UPDATE agent_credentials SET delivered_at=unixepoch() WHERE id=?",
        [credential_id],
    )?;
    tx.commit()
}

// Legacy DELETE explicitly cancels a lease. An executor must acknowledge exit before reuse.
pub fn cancel(db: &Connection, credential_id: i64) -> rusqlite::Result<usize> {
    let tx = db.unchecked_transaction()?;
    let count = crate::credentials::revoke(&tx, credential_id)?;
    tx.execute("UPDATE task_runs SET
        state=CASE WHEN state IN ('executing','stopping') THEN 'stopping' ELSE 'ended' END,
        ended_at=CASE WHEN state IN ('executing','stopping') THEN NULL ELSE unixepoch() END
        WHERE run_id=(SELECT run_id FROM agent_credentials WHERE id=? AND user_id IS NOT NULL) AND ended_at IS NULL",[credential_id])?;
    tx.commit()?;
    Ok(count)
}

pub fn mark_executing(db: &Connection, run: &str) -> rusqlite::Result<()> {
    let changed=db.execute("UPDATE task_runs SET state='executing' WHERE run_id=? AND state='leased' AND deadline>unixepoch()",[run])?;
    if changed == 1 {
        Ok(())
    } else {
        Err(rusqlite::Error::QueryReturnedNoRows)
    }
}

pub fn stopped_after_exit(db: &mut Connection, run: &str) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    record_exit(&tx, run)?;
    tx.commit()
}

pub fn record_exit(tx: &rusqlite::Transaction<'_>, run: &str) -> rusqlite::Result<()> {
    let changed=tx.execute("UPDATE task_runs SET state='ended',ended_at=unixepoch() WHERE run_id=? AND state IN ('executing','stopping')",[run])?;
    if changed != 1 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    tx.execute("UPDATE agent_credentials SET revoked_at=unixepoch() WHERE run_id=? AND user_id IS NOT NULL AND revoked_at IS NULL",[run])?;
    Ok(())
}

pub fn credentials_to_remove(db: &Connection) -> rusqlite::Result<Vec<(i64, String, String)>> {
    let mut query = db.prepare(
        "SELECT c.id,i.container_name,c.run_id FROM agent_credentials c JOIN agent_instances i ON i.id=c.instance_id WHERE i.node_id='local' AND c.user_id IS NOT NULL AND c.file_removed_at IS NULL AND (c.revoked_at IS NOT NULL OR c.expires_at<=unixepoch()) AND i.state='running' AND i.container_name IS NOT NULL AND c.run_id IS NOT NULL",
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

fn expire(db: &Connection) -> rusqlite::Result<()> {
    // Only leases without an executing process can time out automatically.
    db.execute(
        "UPDATE task_runs SET state='ended',ended_at=deadline
        WHERE state IN ('issuing','leased') AND deadline<=unixepoch()",
        [],
    )?;
    Ok(())
}

pub fn reap(db: &Connection) -> rusqlite::Result<usize> {
    expire(db)?;
    db.execute("UPDATE agent_instances AS i SET retired_at=unixepoch()
        WHERE state='running' AND node_id='local' AND retired_at IS NULL
        AND NOT EXISTS(SELECT 1 FROM active_runs WHERE instance_id=i.id)
        AND NOT EXISTS(SELECT 1 FROM busy_model_instances WHERE instance_id=i.id)
        AND NOT EXISTS(SELECT 1 FROM instance_limits WHERE instance_id=i.id AND changing=1)
        AND ( (idle_seconds IS NOT NULL AND coalesce((SELECT max(ended_at) FROM task_runs WHERE instance_id=i.id),started_at)+idle_seconds<=unixepoch())
        OR config_revision<>(SELECT config_revision FROM user_agents WHERE id=i.user_agent_id)
        OR NOT EXISTS(SELECT 1 FROM user_agents a WHERE a.id=i.user_agent_id AND a.status='active' AND a.installed_revision_id=i.revision_id))",[])
}

pub fn start(db: &mut Connection, run: &str, ttl_seconds: i64) -> Result<Lease, Failure> {
    if !(1..=3600).contains(&ttl_seconds) {
        return Err(Failure::Invalid);
    }
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let (instance,container_name,agent,user,task,profile,revision_id,generation,assigned_cidr):
        (String,String,String,String,String,String,i64,i64,String)=tx.query_row(
        "SELECT i.id,i.container_name,i.agent_id,r.user_id,r.task_id,i.source_snapshot,r.revision_id,r.generation,i.assigned_cidr
         FROM task_runs r JOIN agent_instances i ON i.id=r.instance_id AND i.revision_id=r.revision_id
         JOIN user_instances owner ON owner.instance_id=i.id AND owner.user_id=r.user_id
         JOIN tasks t ON t.user_id=r.user_id AND t.task_id=r.task_id AND t.agent_id=i.user_agent_id AND t.project_id IS i.project_id
         JOIN blueprint_revisions b ON b.id=r.revision_id
         WHERE r.run_id=? AND r.state='reserved' AND i.config_revision=(SELECT config_revision FROM user_agents WHERE id=i.user_agent_id) AND i.state='running' AND i.retired_at IS NULL",
         [run],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?)))
         .optional()?.ok_or(Failure::Conflict)?;
    let source = profile.strip_prefix("source:").ok_or(Failure::Conflict)?;
    let credential = issue_in(
        &tx,
        Issue {
            agent_id: agent.clone(),
            instance_id: instance.clone(),
            source_id: Some(source.into()),
            task_id: Some(task),
            run_id: Some(run.into()),
            ttl_seconds,
        },
    )?;
    tx.execute(
        "UPDATE agent_credentials SET user_id=? WHERE id=?",
        params![user, credential.id],
    )?;
    tx.execute(
        "UPDATE task_runs SET deadline=unixepoch()+?,state='issuing' WHERE run_id=?",
        params![ttl_seconds, run],
    )?;
    tx.commit()?;
    Ok(Lease {
        assigned_cidr,
        user_agent_id: agent.clone(),
        agent_id: agent,
        instance_id: instance,
        container_name,
        run_id: run.into(),
        credential,
        revision_id,
        generation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn prepare(db: &mut Connection, input: &Start) -> Result<Preparation, Failure> {
        super::prepare(db, input, Some("10.247.0.128/25"))
    }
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
        assert!(serde_json::from_str::<Policy>(r#"{"mode":"shared"}"#).is_err());
    }
    #[test]
    fn concurrent_reservation_pins_exact_revision() {
        let path = std::env::temp_dir().join(format!("ac-race-{}.sqlite", std::process::id()));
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
        db.execute("INSERT INTO agent_blueprints(name,nix_file_name,nix_source,stream_loop_engine,llm_source_id,network_mode,filesystem_mode,package_files,runtime_settings) VALUES ('a','agent.nix','{}','engine','source:primary','bridge','isolated','{}','{}')",[]).unwrap();
        let id = db.last_insert_rowid();
        let rev = crate::revisions::publish(&db, id).unwrap();
        let ids = crate::installations::fixtures(&mut db, &["alice"], &[id]);
        let barrier = std::sync::Barrier::new(2);
        let reserve = || {
            let mut db = Connection::open(&path).unwrap();
            barrier.wait();
            prepare(
                &mut db,
                &Start {
                    user_agent_id: ids[&("alice".into(), id)].clone(),
                    project_id: None,
                    user_id: "alice".into(),
                    task_id: "race".into(),
                    ttl_seconds: 60,
                },
            )
        };
        let winner = std::thread::scope(|s| {
            let a = s.spawn(reserve);
            let b = s.spawn(reserve);
            match (a.join().unwrap(), b.join().unwrap()) {
                (Ok(p), Err(Failure::Conflict)) | (Err(Failure::Conflict), Ok(p)) => p,
                _ => panic!("expected one reservation"),
            }
        });
        let next = crate::revisions::publish(&db, id).unwrap();
        ready(
            &db,
            &winner.instance_id,
            &winner.container_name,
            "/nix/store/test",
        )
        .unwrap();
        let lease = start(&mut db, &winner.run_id, 60).unwrap();
        assert_eq!(lease.revision_id, rev);
        assert_ne!(rev, next);
        assert_eq!(lease.instance_id, winner.instance_id);
        drop(db);
        std::fs::remove_file(path).unwrap();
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
        db.execute("INSERT INTO agent_blueprints(name,nix_file_name,nix_source,stream_loop_engine,llm_source_id,network_mode,filesystem_mode,instance_policy,package_files,runtime_settings) VALUES ('a','a.nix','{}','engine','source:primary','bridge','isolated',?1,'{}','{}')",[r#"{"maxInstances":4,"maxConcurrentTasks":2,"idleTimeoutSeconds":0}"#]).unwrap();
        let id = db.last_insert_rowid();
        let first = crate::revisions::publish(&db, id).unwrap();
        let ids =
            crate::installations::fixtures(&mut db, &["alice", "bob", "cat", "denied"], &[id]);
        let req = |u: &str, t: &str| Start {
            user_agent_id: ids[&(u.into(), id)].clone(),
            project_id: None,
            user_id: u.into(),
            task_id: t.into(),
            ttl_seconds: 60,
        };
        assert!(start(&mut db, "missing", 60).is_err());
        let launch = |db: &mut Connection, user: &str, task: &str| {
            let input = req(user, task);
            let pending = prepare(db, &input).unwrap();
            assert!(pending.container_name.len() <= 11);
            if pending.initial_limits.is_some() {
                ready(
                    db,
                    &pending.instance_id,
                    &pending.container_name,
                    "/nix/store/test",
                )
                .unwrap();
            }
            assert!(prepare(db, &input).is_err());
            let lease = start(db, &pending.run_id, input.ttl_seconds).unwrap();
            assert_eq!(pending.instance_id, lease.instance_id);
            assert!(start(db, &pending.run_id, 60).is_err());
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
        let workspace:String=db.query_row("SELECT w.id FROM workspaces w JOIN tenants t ON t.id=w.tenant_id WHERE owner_user_id='alice'",[],|r|r.get(0)).unwrap();
        db.execute(
            "INSERT INTO projects(name,workspace_id) VALUES ('website',?)",
            [workspace],
        )
        .unwrap();
        let mut other = req("bob", "attempt");
        other.project_id = Some(db.last_insert_rowid());
        assert!(matches!(prepare(&mut db, &other), Err(Failure::Conflict)));
        let b = launch(&mut db, "alice", "2");
        assert_ne!(a.instance_id, b.instance_id);
        assert_eq!(a.agent_id, b.agent_id);
        assert_eq!(first, a.revision_id);
        assert_ne!(a.run_id, b.run_id);
        assert!(prepare(&mut db, &req("alice", "1")).is_err());
        let c = launch(&mut db, "bob", "1");
        assert_ne!(a.instance_id, c.instance_id);
        assert_ne!(a.container_name, c.container_name);
        assert_ne!(a.agent_id, c.agent_id);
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
                    protocol: "openai-chat",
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
        let key: String = db
            .query_row(
                "SELECT agent_key FROM agent_blueprints WHERE id=?",
                [id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            store
                .usage_summary(Some(&key), None, None)
                .unwrap()
                .request_count,
            2
        );
        assert_eq!(
            store
                .usage_summary(Some(&a.agent_id), None, None)
                .unwrap()
                .request_count,
            1
        );
        let summary = store.usage_summary(None, Some("1"), Some("alice")).unwrap();
        assert_eq!((summary.request_count, summary.attempt_count), (1, 1));
        drop(store);
        let reserved = prepare(&mut db, &req("bob", "pending")).unwrap();
        assert!(prepare(&mut db, &req("cat", "1")).is_err());
        ready(
            &db,
            &reserved.instance_id,
            &reserved.container_name,
            "/nix/store/test",
        )
        .unwrap();
        let pending = start(&mut db, &reserved.run_id, 60).unwrap();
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
        assert_eq!(reap(&db).unwrap(), 1);
        credentials::revoke(&db, a.credential.id).unwrap();
        assert!(prepare(&mut db, &req("alice", "1")).is_err());
        cancel(&db, a.credential.id).unwrap();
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
        assert!(prepare(&mut db, &req("alice", "2")).is_err());
        mark_executing(&db, &b.run_id).unwrap();
        db.execute(
            "UPDATE task_runs SET deadline=0 WHERE run_id=?",
            [&b.run_id],
        )
        .unwrap();
        cancel(&db, b.credential.id).unwrap();
        assert_eq!(reap(&db).unwrap(), 0);
        assert!(prepare(&mut db, &req("alice", "2")).is_err());
        stopped_after_exit(&mut db, &b.run_id).unwrap();
        assert_eq!(reap(&db).unwrap(), 1);
        db.execute(
            "UPDATE llm_requests SET status='succeeded' WHERE instance_id=?1",
            [&a.instance_id],
        )
        .unwrap();
        assert_eq!(reap(&db).unwrap(), 1);
        let next = crate::revisions::publish(&db, id).unwrap();
        assert!(
            db.execute(
                "UPDATE blueprint_revisions SET schema_version=2 WHERE id=?",
                [first]
            )
            .is_err()
        );
        let retry = launch(&mut db, "alice", "1");
        assert_ne!(retry.instance_id, a.instance_id);
        assert_eq!(retry.generation, 2);
        assert_eq!(retry.revision_id, first);
        assert_ne!(retry.revision_id, next);
        lost(&mut db, &retry.instance_id).unwrap();
        assert!(
            credentials::authenticate(&path, &retry.credential.token)
                .unwrap()
                .is_none()
        );
        cancel(&db, c.credential.id).unwrap();
        db.execute(
            "UPDATE llm_requests SET status='succeeded' WHERE instance_id=?1",
            [&c.instance_id],
        )
        .unwrap();
        reap(&db).unwrap();
        let failed_input = req("denied", "1");
        let pending = prepare(&mut db, &failed_input).unwrap();
        assert!(start(&mut db, &pending.run_id, 60).is_err());
        failed(&db, &pending.instance_id, "container start failed").unwrap();
        assert!(start(&mut db, &pending.run_id, 60).is_err());
        let replacement = prepare(&mut db, &failed_input).unwrap();
        assert_ne!(replacement.instance_id, pending.instance_id);
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
}
