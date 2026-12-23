//! Admission accounts for reserved ceilings, including containers still being
//! built or awaiting destruction. Actual CPU and memory use is enforced by systemd.
use crate::{credentials::Failure, workspace};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Limits {
    pub cpu_percent: u32,
    pub memory_bytes: i64,
    pub tasks_max: u32,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            cpu_percent: 100,
            memory_bytes: 512 << 20,
            tasks_max: 128,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Quota {
    pub max_instances: u32,
    pub max_cpu_percent: u32,
    pub max_memory_bytes: i64,
}

impl Default for Quota {
    fn default() -> Self {
        let n = 20;
        Self {
            max_instances: n,
            max_cpu_percent: n * Limits::default().cpu_percent,
            max_memory_bytes: i64::from(n) * Limits::default().memory_bytes,
        }
    }
}
pub fn quota(db: &Connection, tenant: &str) -> rusqlite::Result<Quota> {
    Ok(db.query_row("SELECT max_instances,max_cpu_percent,max_memory_bytes FROM tenant_quotas WHERE tenant_id=?",[tenant],
        |r|Ok(Quota{max_instances:r.get(0)?,max_cpu_percent:r.get(1)?,max_memory_bytes:r.get(2)?})).optional()?.unwrap_or_default())
}

fn check(
    db: &Connection,
    tenant: &str,
    q: Quota,
    skip: Option<&str>,
    new: Option<Limits>,
) -> Result<(), Failure> {
    let (count,cpu,memory,unknown):(u32,i64,i64,u32)=db.query_row(
        "SELECT count(*),coalesce(sum(cpu_percent),0),coalesce(sum(memory_bytes),0),count(*)-count(cpu_percent)
         FROM tenant_allocations WHERE tenant_id=?1 AND instance_id IS NOT ?2",
        params![tenant,skip],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
    if unknown != 0
        || count > q.max_instances
        || cpu > i64::from(q.max_cpu_percent)
        || memory > q.max_memory_bytes
    {
        return Err(Failure::Conflict);
    }
    if let Some(l) = new {
        if count == q.max_instances
            || cpu + i64::from(l.cpu_percent) > i64::from(q.max_cpu_percent)
            || l.memory_bytes > q.max_memory_bytes - memory
        {
            return Err(Failure::Conflict);
        }
    }
    Ok(())
}

pub fn set_quota(db: &mut Connection, user: &str, q: Quota) -> Result<(), Failure> {
    if !crate::source_store::valid_id(user) || q.max_memory_bytes < 0 {
        return Err(Failure::Invalid);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let tenant = workspace::personal(&tx, user)?.tenant_id;
    check(&tx, &tenant, q, None, None)?;
    let changed=tx.execute("INSERT INTO tenant_quotas(tenant_id,max_instances,max_resident_instances,max_cpu_percent,max_memory_bytes)
        VALUES (?,?,0,?,?) ON CONFLICT(tenant_id) DO UPDATE SET max_instances=excluded.max_instances,
        max_cpu_percent=excluded.max_cpu_percent,max_memory_bytes=excluded.max_memory_bytes
        WHERE max_resident_instances<=excluded.max_instances",
        params![tenant,q.max_instances,q.max_cpu_percent,q.max_memory_bytes])?;
    if changed != 1 {
        return Err(Failure::Conflict);
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn allocate(
    tx: &rusqlite::Transaction<'_>,
    tenant: &str,
    id: &str,
) -> Result<Limits, Failure> {
    let q = quota(tx, tenant)?;
    let mut l = Limits::default();
    l.cpu_percent = l.cpu_percent.min(q.max_cpu_percent);
    l.memory_bytes = l.memory_bytes.min(q.max_memory_bytes);
    if l.cpu_percent == 0 || l.memory_bytes == 0 {
        return Err(Failure::Conflict);
    }
    check(tx, tenant, q, Some(id), Some(l))?;
    tx.execute("INSERT INTO instance_limits(instance_id,cpu_percent,memory_bytes,tasks_max) VALUES (?,?,?,?)",
        params![id,l.cpu_percent,l.memory_bytes,l.tasks_max])?;
    Ok(l)
}

// Reserve the larger of old and new values before releasing the DB lock.
// systemd can apply only some properties on failure. Keep this reservation
// until a successful retry, including across a control process restart.
pub fn begin_resize(
    db: &mut Connection,
    user: &str,
    id: &str,
    next: Limits,
) -> Result<(String, Limits, bool), Failure> {
    if next.cpu_percent == 0 || next.memory_bytes <= 0 || next.tasks_max == 0 {
        return Err(Failure::Invalid);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (name,tenant,old,retry):(String,String,Limits,bool)=tx.query_row(
        "SELECT a.container_name,a.tenant_id,a.cpu_percent,a.memory_bytes,a.tasks_max,a.changing=2
         FROM tenant_allocations a JOIN tenants t ON t.id=a.tenant_id
         WHERE t.owner_user_id=? AND a.instance_id=? AND a.state='running' AND a.retired_at IS NULL
         AND a.changing IN (0,2) AND EXISTS(SELECT 1 FROM agent_instances WHERE id=a.instance_id AND node_id='local')",
        params![user,id],|r|Ok((r.get(0)?,r.get(1)?,Limits{cpu_percent:r.get(2)?,memory_bytes:r.get(3)?,tasks_max:r.get(4)?},r.get(5)?))).optional()?.ok_or(Failure::Conflict)?;
    let held = Limits {
        cpu_percent: old.cpu_percent.max(next.cpu_percent),
        memory_bytes: old.memory_bytes.max(next.memory_bytes),
        tasks_max: old.tasks_max.max(next.tasks_max),
    };
    check(&tx, &tenant, quota(&tx, &tenant)?, Some(id), Some(held))?;
    tx.execute("UPDATE instance_limits SET changing=1,cpu_percent=?,memory_bytes=?,tasks_max=? WHERE instance_id=?",
        params![held.cpu_percent,held.memory_bytes,held.tasks_max,id])?;
    tx.commit()?;
    Ok((name, old, retry))
}

pub fn finish_resize(db: &Connection, id: &str, applied: Option<Limits>) -> rusqlite::Result<()> {
    let changed = if let Some(l) = applied {
        db.execute("UPDATE instance_limits SET changing=0,cpu_percent=?,memory_bytes=?,tasks_max=? WHERE instance_id=? AND changing=1",
            params![l.cpu_percent,l.memory_bytes,l.tasks_max,id])?
    } else {
        db.execute(
            "UPDATE instance_limits SET changing=2 WHERE instance_id=? AND changing=1",
            [id],
        )?
    };
    if changed != 1 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        revisions,
        scheduler::{self, Start},
        source_store,
    };
    #[test]
    fn admission_and_resize_share_tenant_budget() {
        let path = std::env::temp_dir().join(format!("ac-limits-{}.sqlite", std::process::id()));
        source_store::save(
            &path,
            source_store::SourceInput {
                id: "test".into(),
                name: "test".into(),
                protocol: "openai-chat".into(),
                upstream_base: "https://example.org/v1".into(),
                provider_key: None,
            },
        )
        .unwrap();
        let mut db = Connection::open(&path).unwrap();
        let blueprint = |name: &str| {
            db.execute("INSERT INTO agent_blueprints(name,nix_file_name,nix_source,stream_loop_engine,llm_source_id,network_mode,filesystem_mode,package_files,runtime_settings) VALUES (?,'agent.nix','{}','engine','source:test','bridge','isolated','{}','{}')",[name]).unwrap();
            let id = db.last_insert_rowid();
            revisions::publish(&db, id).unwrap();
            id
        };
        let first = blueprint("a");
        let second = blueprint("b");
        let ids = crate::installations::fixtures(&mut db, &["alice", "bob"], &[first, second]);
        let req = |blueprint_id, user: &str, task: &str| Start {
            user_agent_id: ids[&(user.into(), blueprint_id)].clone(),
            project_id: None,
            user_id: user.into(),
            task_id: task.into(),
            ttl_seconds: 60,
        };
        let q = Quota {
            max_instances: 1,
            max_cpu_percent: 200,
            max_memory_bytes: 1024 << 20,
        };
        set_quota(&mut db, "alice", q).unwrap();
        let barrier = std::sync::Barrier::new(2);
        let race = |id, task: &str| {
            let mut db = Connection::open(&path).unwrap();
            barrier.wait();
            scheduler::prepare(&mut db, &req(id, "alice", task), Some("10.247.0.128/25"))
        };
        let a = std::thread::scope(|s| {
            let one = s.spawn(|| race(first, "one"));
            let two = s.spawn(|| race(second, "two"));
            match (one.join().unwrap(), two.join().unwrap()) {
                (Ok(a), Err(Failure::Conflict)) | (Err(Failure::Conflict), Ok(a)) => a,
                _ => panic!("only one tenant slot available"),
            }
        });
        assert_eq!(a.initial_limits, Some(Limits::default()));
        let id = &a.instance_id;
        scheduler::ready(&db, id, &a.container_name, "/nix/store/test").unwrap();
        scheduler::prepare(
            &mut db,
            &req(first, "bob", "other"),
            Some("10.247.0.128/25"),
        )
        .unwrap();
        assert!(
            set_quota(
                &mut db,
                "alice",
                Quota {
                    max_instances: 0,
                    ..q
                }
            )
            .is_err()
        );
        assert!(begin_resize(&mut db, "bob", id, Limits::default()).is_err());
        assert!(
            begin_resize(
                &mut db,
                "alice",
                id,
                Limits {
                    cpu_percent: 201,
                    ..Limits::default()
                }
            )
            .is_err()
        );
        let bigger = Limits {
            memory_bytes: 768 << 20,
            ..Limits::default()
        };
        begin_resize(&mut db, "alice", id, bigger).unwrap();
        assert!(begin_resize(&mut db, "alice", id, bigger).is_err());
        finish_resize(&db, id, None).unwrap();
        set_quota(
            &mut db,
            "alice",
            Quota {
                max_instances: 2,
                ..q
            },
        )
        .unwrap();
        assert!(matches!(
            scheduler::prepare(
                &mut db,
                &req(second, "alice", "more"),
                Some("10.247.0.128/25")
            ),
            Err(Failure::Conflict)
        ));
        begin_resize(&mut db, "alice", id, Limits::default()).unwrap();
        finish_resize(&db, id, Some(Limits::default())).unwrap();
        let other = scheduler::prepare(
            &mut db,
            &req(second, "alice", "more"),
            Some("10.247.0.128/25"),
        )
        .unwrap();
        scheduler::failed(&db, &other.instance_id, "test").unwrap();
        scheduler::prepare(
            &mut db,
            &req(first, "alice", "again"),
            Some("10.247.0.128/25"),
        )
        .unwrap();
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
}
