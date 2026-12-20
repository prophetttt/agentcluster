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
        self.max_instances > 0 && self.max_concurrent_tasks > 0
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
    pub run_id: String,
    #[serde(flatten)]
    pub credential: Issued,
}

pub fn reap(db: &Connection) -> rusqlite::Result<usize> {
    db.execute(
        "UPDATE agent_instances AS i SET retired_at=unixepoch()
 WHERE retired_at IS NULL AND idle_seconds IS NOT NULL
 AND (SELECT max(min(coalesce(revoked_at,expires_at),expires_at)) FROM agent_credentials
 WHERE instance_id=i.id) + idle_seconds <= unixepoch()",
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
    let pool = match policy.mode {
        Mode::PerUser => format!("user:{}", input.user_id),
        Mode::PerTask => format!("task:{}:{}", input.user_id, input.task_id),
        Mode::Shared => "shared".into(),
    };
    let duplicate:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM active_runs r JOIN agent_instances i ON i.id=r.instance_id WHERE i.agent_id=?1 AND r.user_id=?2 AND r.task_id=?3)",params![agent,input.user_id,input.task_id],|r|r.get(0))?;
    if duplicate {
        return Err(Failure::Conflict);
    }
    let existing:Option<String>=tx.query_row("SELECT i.id FROM agent_instances i WHERE agent_id=?1 AND pool_key=?2 AND retired_at IS NULL
 AND (SELECT count(*) FROM active_runs WHERE instance_id=i.id) < ?3 LIMIT 1",params![agent,pool,policy.max_concurrent_tasks],|r|r.get(0)).optional()?;
    let instance = if let Some(id) = existing {
        id
    } else {
        let (total,same):(u32,u32)=tx.query_row("SELECT count(*),count(*) FILTER(WHERE pool_key=?2) FROM agent_instances WHERE agent_id=?1 AND retired_at IS NULL",params![agent,pool],|r|Ok((r.get(0)?,r.get(1)?)))?;
        if total >= policy.max_instances || (same > 0 && !matches!(policy.mode, Mode::Shared)) {
            return Err(Failure::Conflict);
        }
        tx.query_row("SELECT lower(hex(randomblob(16)))", [], |r| r.get(0))?
    };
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
        run_id: run,
        credential,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{credentials, source_store};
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
        db.execute("INSERT INTO agent_blueprints(name,nix_file_name,nix_source,stream_loop_engine,llm_source_id,network_mode,filesystem_mode,instance_policy) VALUES ('a','a.nix','{}','engine','source:primary','bridge','isolated',?1)",[r#"{"maxInstances":2,"maxConcurrentTasks":2,"idleTimeoutSeconds":0}"#]).unwrap();
        let id = db.last_insert_rowid();
        let req = |u: &str, t: &str| Start {
            blueprint_id: id,
            user_id: u.into(),
            task_id: t.into(),
            ttl_seconds: 60,
        };
        let a = start(&mut db, req("alice", "1")).unwrap();
        let b = start(&mut db, req("alice", "2")).unwrap();
        assert_eq!(a.instance_id, b.instance_id);
        assert_ne!(a.run_id, b.run_id);
        assert!(start(&mut db, req("alice", "3")).is_err());
        let c = start(&mut db, req("bob", "1")).unwrap();
        assert_ne!(a.instance_id, c.instance_id);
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
        credentials::revoke(&db, a.credential.id).unwrap();
        assert_eq!(reap(&db).unwrap(), 0);
        assert!(start(&mut db, req("alice", "2")).is_err());
        credentials::revoke(&db, b.credential.id).unwrap();
        assert_eq!(reap(&db).unwrap(), 1);
        let retry = start(&mut db, req("alice", "1")).unwrap();
        assert_ne!(retry.instance_id, a.instance_id);
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
}
