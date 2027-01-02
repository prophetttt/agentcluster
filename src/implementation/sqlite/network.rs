//! 租户本地私网 IPv4（`/32`）记录查询与地址池持久化。

use super::db_err;
use crate::concept::{
    Failure,
    ids::valid_id,
    network::{parse_private_host_cidr, parse_private_pool_bounds, select_lowest_free_host},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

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
    let address = cidr.map(parse_private_host_cidr).transpose()?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(db_err)?;
    if assigned(&tx, tenant_id).map_err(db_err)?.as_deref() == cidr {
        return Ok(cidr.map(str::to_owned));
    }
    let busy: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM instances WHERE tenant_id = ?1 AND state IN ('preparing', 'running'))",
            [tenant_id],
            |r| r.get(0),
        )
        .map_err(db_err)?;
    if busy {
        return Err(Failure::Conflict);
    }
    ensure_tenant(&tx, tenant_id).map_err(db_err)?;
    if let Some(addr) = address {
        let taken: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM local_tenant_networks WHERE network_address = ?1 AND tenant_id <> ?2)",
                params![addr, tenant_id],
                |r| r.get(0),
            )
            .map_err(db_err)?;
        if taken {
            return Err(Failure::Conflict);
        }
    }
    tx.execute(
        "UPDATE local_tenant_networks SET network_address = ?1, updated_at = unixepoch() WHERE tenant_id = ?2",
        params![address, tenant_id],
    )
    .map_err(db_err)?;
    let out = assigned(&tx, tenant_id).map_err(db_err)?;
    tx.commit().map_err(db_err)?;
    Ok(out)
}

pub(crate) fn allocate(
    tx: &Connection,
    tenant_id: &str,
    pool: Option<&str>,
) -> Result<String, Failure> {
    ensure_tenant(tx, tenant_id).map_err(db_err)?;
    if let Some(cidr) = assigned(tx, tenant_id).map_err(db_err)? {
        return Ok(cidr);
    }
    let pool = pool.ok_or(Failure::IpPoolMissing)?;
    let (start, end) = parse_private_pool_bounds(pool)?;
    let mut stmt = tx
        .prepare(
            "SELECT network_address FROM local_tenant_networks
             WHERE network_address IS NOT NULL AND network_address BETWEEN ?1 AND ?2
             ORDER BY network_address ASC",
        )
        .map_err(db_err)?;
    let used = stmt
        .query_map(params![start, end], |r| r.get::<_, u32>(0))
        .map_err(db_err)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(db_err)?;
    drop(stmt);
    let next = select_lowest_free_host(start, end, &used)?;
    tx.execute(
        "UPDATE local_tenant_networks SET network_address = ?1, updated_at = unixepoch() WHERE tenant_id = ?2",
        params![next, tenant_id],
    )
    .map_err(db_err)?;
    assigned(tx, tenant_id)
        .map_err(db_err)?
        .ok_or(Failure::Storage)
}

#[cfg(test)]
mod tests {
    use super::super::migrations;
    use super::*;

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
