//! Stable user IPv4 assignments and per-instance listener reservations.
use crate::{credentials::Failure, source_store::valid_id, workspace};
use ipnet::Ipv4Net;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

pub fn assigned(db: &Connection, user: &str) -> rusqlite::Result<Option<String>> {
    db.query_row(
        "SELECT n.cidr FROM users u JOIN tenant_networks n ON n.tenant_id=u.tenant_id WHERE u.id=?",
        [user],
        |r| r.get(0),
    )
    .optional()
}

pub fn set(db: &mut Connection, user: &str, cidr: Option<&str>) -> Result<(), Failure> {
    if !valid_id(user) {
        return Err(Failure::Invalid);
    }
    let address = cidr
        .map(|text| {
            let net = text.parse::<Ipv4Net>().map_err(|_| Failure::Invalid)?;
            if net.prefix_len() != 32
                || !net.network().is_private()
                || !net.broadcast().is_private()
                || net.to_string() != text
            {
                return Err(Failure::Invalid);
            }
            Ok(net)
        })
        .transpose()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if assigned(&tx, user)?.as_deref() == cidr {
        return Ok(());
    }
    let tenant = workspace::personal(&tx, user)?.tenant_id;
    let busy: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM tenant_allocations WHERE tenant_id=?)",
        [&tenant],
        |r| r.get(0),
    )?;
    if busy {
        return Err(Failure::Conflict);
    }
    tx.execute("DELETE FROM tenant_networks WHERE tenant_id=?", [&tenant])?;
    if let Some(net) = address {
        let first = u32::from(net.network());
        let last = u32::from(net.broadcast());
        let overlap:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM tenant_networks WHERE network_address<=? AND last_address>=?)",
            params![last,first],|r|r.get(0))?;
        if overlap {
            return Err(Failure::Conflict);
        }
        tx.execute(
            "INSERT INTO tenant_networks(tenant_id,network_address,prefix_len) VALUES (?,?,?)",
            params![tenant, first, net.prefix_len()],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn allocate(
    db: &Connection,
    user: &str,
    tenant: &str,
    pool: Option<&str>,
) -> Result<String, Failure> {
    if let Some(ip) = assigned(db, user)? {
        if !ip.ends_with("/32") {
            return Err(Failure::Conflict);
        }
        return Ok(ip);
    }
    let pool = pool.ok_or(Failure::Conflict)?;
    let net = pool.parse::<Ipv4Net>().map_err(|_| Failure::Storage)?;
    if net.addr() != net.network() || !net.network().is_private() || !net.broadcast().is_private() {
        return Err(Failure::Storage);
    }
    let mut hosts = net.hosts();
    let mut next = u32::from(hosts.next().ok_or(Failure::Conflict)?);
    let end = u32::from(hosts.next_back().unwrap_or(next.into()));
    let mut stmt=db.prepare("SELECT network_address,last_address FROM tenant_networks WHERE network_address<=? AND last_address>=? ORDER BY network_address")?;
    let mut rows = stmt.query(params![end, next])?;
    while let Some(row) = rows.next()? {
        if row.get::<_, u32>(0)? > next {
            break;
        }
        next = row.get::<_, u32>(1)? + 1;
    }
    if next > end {
        return Err(Failure::Conflict);
    }
    db.execute(
        "INSERT INTO tenant_networks(tenant_id,network_address,prefix_len) VALUES (?,?,32)",
        params![tenant, next],
    )?;
    assigned(db, user)?.ok_or(Failure::Storage)
}

pub(crate) fn reserve_ports(
    db: &Connection,
    tenant: &str,
    id: &str,
    settings: &str,
) -> Result<(), Failure> {
    let settings: serde_json::Value =
        serde_json::from_str(settings).map_err(|_| Failure::Storage)?;
    let Some(ports) = settings.pointer("/network/ports") else {
        return Ok(());
    };
    for p in ports.as_array().ok_or(Failure::Invalid)? {
        let protocol = p["protocol"]
            .as_str()
            .filter(|s| matches!(*s, "tcp" | "udp"))
            .ok_or(Failure::Invalid)?;
        let port = p["container"]
            .as_u64()
            .filter(|v| (1..=65535).contains(v))
            .ok_or(Failure::Invalid)?;
        let inserted = db.execute(
            "INSERT INTO instance_ports(tenant_id,protocol,port,instance_id)
             VALUES(?,?,?,?) ON CONFLICT(tenant_id,protocol,port) DO NOTHING",
            params![tenant, protocol, port, id],
        )?;
        if inserted == 0 {
            return Err(Failure::Conflict);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{revisions, scheduler, source_store};

    #[test]
    fn user_ip_and_listeners_follow_container_lifetime() {
        let path = std::env::temp_dir().join(format!("ac-ports-{}.sqlite", std::process::id()));
        source_store::save(
            &path,
            source_store::SourceInput {
                id: "test".into(),
                name: "test".into(),
                protocol: "openai-responses".into(),
                upstream_base: "https://example.org/v1".into(),
                provider_key: None,
            },
        )
        .unwrap();
        let mut db = Connection::open(&path).unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        let blueprint = |protocol: &str| {
            let settings =
                serde_json::json!({"network":{"ports":[{"protocol":protocol,"container":80}]}});
            db.execute("INSERT INTO agent_blueprints(name,nix_file_name,nix_source,stream_loop_engine,llm_source_id,network_mode,filesystem_mode,package_files,runtime_settings)
            VALUES (?1,'agent.nix','{}','codex','source:test','bridge','isolated','{}',?2)",params![protocol,settings.to_string()]).unwrap();
            let id = db.last_insert_rowid();
            revisions::publish(&db, id).unwrap();
            id
        };
        let tcp = blueprint("tcp");
        let udp = blueprint("udp");
        let ids = crate::installations::fixtures(&mut db, &["alice", "bob", "cat"], &[tcp, udp]);
        let reserve = |db: &mut Connection, user: &str, task: &str, blueprint_id| {
            scheduler::prepare(
                db,
                &scheduler::Start {
                    user_agent_id: ids[&(user.into(), blueprint_id)].clone(),
                    project_id: None,
                    user_id: user.into(),
                    task_id: task.into(),
                    ttl_seconds: 60,
                },
                Some("10.247.0.16/30"),
            )
        };
        let a = reserve(&mut db, "alice", "a", tcp).unwrap();
        assert_eq!(a.network.cidr, "10.247.0.17/32");
        assert!(matches!(
            reserve(&mut db, "alice", "b", tcp),
            Err(Failure::Conflict)
        ));
        let b = reserve(&mut db, "alice", "b", udp).unwrap();
        assert_eq!(a.network, b.network);
        let c = reserve(&mut db, "bob", "a", tcp).unwrap();
        assert_ne!(a.network.cidr, c.network.cidr);
        assert!(matches!(
            reserve(&mut db, "cat", "a", tcp),
            Err(Failure::Conflict)
        ));
        assert!(
            db.execute(
                "INSERT INTO task_runs(user_id,task_id,instance_id,revision_id,generation,state)
            SELECT 'bob','a',id,revision_id,2,'ended' FROM agent_instances WHERE id=?",
                [&a.instance_id]
            )
            .is_err()
        );
        scheduler::ready(&db, &a.instance_id, &a.container_name, "/nix/store/a").unwrap();
        scheduler::abort_reservation(&db, &a.run_id).unwrap();
        let reused = reserve(&mut db, "alice", "reuse", tcp).unwrap();
        assert_eq!(a.instance_id, reused.instance_id);
        scheduler::abort_reservation(&db, &reused.run_id).unwrap();
        db.execute(
            "UPDATE agent_instances SET retired_at=unixepoch() WHERE id=?",
            [&a.instance_id],
        )
        .unwrap();
        assert!(matches!(
            reserve(&mut db, "alice", "next", tcp),
            Err(Failure::Conflict)
        ));
        scheduler::stopped(&db, &a.instance_id).unwrap();
        let next = reserve(&mut db, "alice", "next", tcp).unwrap();
        scheduler::failed(&db, &next.instance_id, "build failed").unwrap();
        reserve(&mut db, "alice", "retry", tcp).unwrap();
        drop(db);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn tenant_cidr_is_reserved_atomically_and_pinned_to_instance() {
        let path = std::env::temp_dir().join(format!("ac-network-{}.sqlite", std::process::id()));
        source_store::save(
            &path,
            source_store::SourceInput {
                id: "test".into(),
                name: "test".into(),
                protocol: "openai-responses".into(),
                upstream_base: "https://example.org/v1".into(),
                provider_key: None,
            },
        )
        .unwrap();
        let mut db = Connection::open(&path).unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON; INSERT INTO agent_blueprints(name,nix_file_name,nix_source,stream_loop_engine,llm_source_id,network_mode,filesystem_mode,package_files,runtime_settings)
        VALUES ('a','agent.nix','{}','codex','source:test','bridge','isolated','{}','{}')").unwrap();
        let blueprint_id = db.last_insert_rowid();
        revisions::publish(&db, blueprint_id).unwrap();
        for value in [
            "10.247.0.3/28",
            "10.0.0.0/7",
            "192.0.2.0/24",
            "::1/128",
            "bad",
        ] {
            assert!(matches!(
                set(&mut db, "alice", Some(value)),
                Err(Failure::Invalid)
            ));
        }
        let a = Some("10.247.0.16/32");
        let b = Some("10.247.0.32/32");
        set(&mut db, "alice", a).unwrap();
        set(&mut db, "bob", b).unwrap();
        for value in ["10.247.0.16/32"] {
            assert!(matches!(
                set(&mut db, "bob", Some(value)),
                Err(Failure::Conflict)
            ));
            assert_eq!(assigned(&db, "bob").unwrap().as_deref(), b);
        }
        let ids = crate::installations::fixtures(&mut db, &["alice", "bob"], &[blueprint_id]);
        let req = |user: &str| scheduler::Start {
            user_agent_id: ids[&(user.into(), blueprint_id)].clone(),
            project_id: None,
            user_id: user.into(),
            task_id: "task".into(),
            ttl_seconds: 60,
        };
        let p = scheduler::prepare(&mut db, &req("alice"), None).unwrap();
        assert!(matches!(
            set(&mut db, "alice", None),
            Err(Failure::Conflict)
        ));
        set(&mut db, "alice", a).unwrap();
        let owner: (String, String) = db
            .query_row(
                "SELECT user_id,assigned_cidr FROM user_instances WHERE instance_id=?",
                [&p.instance_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(owner, ("alice".into(), a.unwrap().into()));
        scheduler::ready(&db, &p.instance_id, &p.container_name, "/nix/store/mock").unwrap();
        let lease = scheduler::start(&mut db, &p.run_id, 60).unwrap();
        assert_eq!(
            serde_json::to_value(lease).unwrap()["assignedCidr"],
            a.unwrap()
        );
        assert!(matches!(
            set(&mut db, "alice", Some("10.247.0.64/32")),
            Err(Failure::Conflict)
        ));
        set(&mut db, "bob", None).unwrap();
        assert!(matches!(
            scheduler::prepare(&mut db, &req("bob"), None),
            Err(Failure::Conflict)
        ));
        set(&mut db, "bob", b).unwrap();
        let other = scheduler::prepare(&mut db, &req("bob"), None).unwrap();
        assert!(db.execute("UPDATE agent_instances SET user_agent_id=(SELECT user_agent_id FROM agent_instances WHERE id=?) WHERE id=?",params![p.instance_id,other.instance_id]).is_err());
        assert!(db.execute("INSERT INTO agent_instances(id,agent_id,user_agent_id,state,revision_id,assigned_cidr)
            SELECT 'forged',agent_id,user_agent_id,'preparing',revision_id,'10.247.0.16/32' FROM agent_instances WHERE id=?",[&other.instance_id]).is_err());
        scheduler::ready(
            &db,
            &other.instance_id,
            &other.container_name,
            "/nix/store/mock",
        )
        .unwrap();
        assert_eq!(
            scheduler::start(&mut db, &other.run_id, 60)
                .unwrap()
                .assigned_cidr,
            b.unwrap()
        );
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
}
