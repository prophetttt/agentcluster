//! Node-local tenant IPv4 (/32) assignments and per-instance listener reservations.
use crate::{blueprint::Settings, ids::valid_id, problem::Failure};
use ipnet::Ipv4Net;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::net::Ipv4Addr;

pub fn ensure_tenant(tx: &Connection, tenant_id: &str) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO local_tenant_networks(tenant_id) VALUES (?1) ON CONFLICT(tenant_id) DO NOTHING",
        [tenant_id],
    )?;
    Ok(())
}

pub fn assigned(db: &Connection, tenant_id: &str) -> rusqlite::Result<Option<String>> {
    db.query_row(
        "SELECT cidr FROM local_tenant_networks WHERE tenant_id = ?1",
        [tenant_id],
        |r| r.get(0),
    )
    .optional()
    .map(Option::flatten)
}

pub fn set(
    db: &mut Connection,
    tenant_id: &str,
    cidr: Option<&str>,
) -> Result<Option<String>, Failure> {
    if !valid_id(tenant_id) {
        return Err(Failure::Invalid);
    }
    let address = cidr
        .map(|text| {
            let net = text.parse::<Ipv4Net>().map_err(|_| Failure::Invalid)?;
            if net.prefix_len() != 32 || !net.network().is_private() || net.to_string() != text {
                return Err(Failure::Invalid);
            }
            Ok(u32::from(net.network()))
        })
        .transpose()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if assigned(&tx, tenant_id)?.as_deref() == cidr {
        return Ok(cidr.map(str::to_owned));
    }
    let busy: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM instances WHERE tenant_id = ?1 AND state IN ('preparing', 'running'))",
        [tenant_id],
        |r| r.get(0),
    )?;
    if busy {
        return Err(Failure::Conflict);
    }
    ensure_tenant(&tx, tenant_id)?;
    if let Some(addr) = address {
        let taken: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM local_tenant_networks WHERE network_address = ?1 AND tenant_id <> ?2)",
            params![addr, tenant_id],
            |r| r.get(0),
        )?;
        if taken {
            return Err(Failure::Conflict);
        }
    }
    tx.execute(
        "UPDATE local_tenant_networks SET network_address = ?1, updated_at = unixepoch() WHERE tenant_id = ?2",
        params![address, tenant_id],
    )?;
    let out = assigned(&tx, tenant_id)?;
    tx.commit()?;
    Ok(out)
}

pub(crate) fn allocate(
    tx: &Connection,
    tenant_id: &str,
    pool: Option<&str>,
) -> Result<String, Failure> {
    ensure_tenant(tx, tenant_id)?;
    if let Some(cidr) = assigned(tx, tenant_id)? {
        return Ok(cidr);
    }
    let pool = pool.ok_or(Failure::IpPoolMissing)?;
    let net = pool.parse::<Ipv4Net>().map_err(|_| Failure::Storage)?;
    if net.addr() != net.network() || !net.network().is_private() || !net.broadcast().is_private() {
        return Err(Failure::Storage);
    }
    let mut hosts = net.hosts();
    let mut next = u32::from(hosts.next().ok_or(Failure::IpPoolExhausted)?);
    let end = u32::from(hosts.next_back().unwrap_or(Ipv4Addr::from(next)));
    let mut stmt = tx.prepare(
        "SELECT network_address FROM local_tenant_networks
         WHERE network_address IS NOT NULL AND network_address BETWEEN ?1 AND ?2
         ORDER BY network_address ASC",
    )?;
    let mut rows = stmt.query(params![next, end])?;
    while let Some(row) = rows.next()? {
        let used: u32 = row.get(0)?;
        if used > next {
            break;
        }
        next = used.checked_add(1).ok_or(Failure::IpPoolExhausted)?;
    }
    drop(rows);
    drop(stmt);
    if next > end {
        return Err(Failure::IpPoolExhausted);
    }
    tx.execute(
        "UPDATE local_tenant_networks SET network_address = ?1, updated_at = unixepoch() WHERE tenant_id = ?2",
        params![next, tenant_id],
    )?;
    assigned(tx, tenant_id)?.ok_or(Failure::Storage)
}

pub(crate) fn reserve_ports(
    tx: &Connection,
    tenant_id: &str,
    instance_id: &str,
    settings: &Settings,
) -> Result<(), Failure> {
    for p in &settings.network.ports {
        if !matches!(p.protocol.as_str(), "tcp" | "udp") || p.container == 0 {
            return Err(Failure::Invalid);
        }
        let inserted = tx.execute(
            "INSERT INTO instance_ports(tenant_id, protocol, port, instance_id)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(tenant_id, protocol, port) DO NOTHING",
            params![tenant_id, p.protocol, p.container, instance_id],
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
    use crate::migrations;

    #[test]
    fn tenant_ip_pool_and_validation() {
        let path = std::env::temp_dir().join(format!("ac-node-net-{}.sqlite", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut db = migrations::open(&path).unwrap();

        for bad in ["10.247.0.3/28", "192.0.2.1/32", "::1/128", "not-an-ip"] {
            assert_eq!(set(&mut db, "ten_a", Some(bad)), Err(Failure::Invalid));
        }

        assert_eq!(
            set(&mut db, "ten_a", Some("10.247.0.16/32"))
                .unwrap()
                .as_deref(),
            Some("10.247.0.16/32")
        );
        assert_eq!(
            set(&mut db, "ten_b", Some("10.247.0.16/32")),
            Err(Failure::Conflict)
        );
        assert_eq!(assigned(&db, "ten_b").unwrap(), None);

        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        assert_eq!(
            allocate(&tx, "ten_b", Some("10.247.0.16/30")).unwrap(),
            "10.247.0.17/32"
        );
        assert_eq!(
            allocate(&tx, "ten_c", Some("10.247.0.16/30")).unwrap(),
            "10.247.0.18/32"
        );
        assert_eq!(
            allocate(&tx, "ten_d", Some("10.247.0.16/30")),
            Err(Failure::IpPoolExhausted)
        );
        assert_eq!(allocate(&tx, "ten_d", None), Err(Failure::IpPoolMissing));
        tx.commit().unwrap();

        // A smoke tenant releases its address after retirement. The next test
        // can explicitly pin it even on a node without an automatic pool.
        set(&mut db, "ten_b", None).unwrap();
        set(&mut db, "ten_d", Some("10.247.0.17/32")).unwrap();
        let tx = db.transaction().unwrap();
        assert_eq!(allocate(&tx, "ten_d", None).unwrap(), "10.247.0.17/32");
        tx.commit().unwrap();

        assert_eq!(set(&mut db, "ten_a", None).unwrap(), None);
        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
