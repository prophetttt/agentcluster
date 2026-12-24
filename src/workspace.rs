use rusqlite::{Transaction, params};

pub struct PersonalSpace {
    pub tenant_id: String,
    pub workspace_id: String,
}

pub fn personal(tx: &Transaction<'_>, user: &str) -> rusqlite::Result<PersonalSpace> {
    tx.execute(
        "INSERT INTO tenants(owner_user_id, display_name, created_at) VALUES (?1, ?1, unixepoch()) ON CONFLICT DO NOTHING",
        [user],
    )?;
    let tenant_id: String = tx.query_row(
        "SELECT id FROM tenants WHERE owner_user_id=?",
        [user],
        |r| r.get(0),
    )?;
    tx.execute(
        "INSERT INTO users(id, tenant_id, handle, display_name, status, created_at, updated_at)
         VALUES (?1, ?2, ?1, ?1, 'active', unixepoch(), unixepoch())
         ON CONFLICT(id) DO NOTHING",
        params![user, tenant_id],
    )?;
    tx.execute(
        "INSERT INTO tenant_members(tenant_id, user_id, role, created_at)
         VALUES (?1, ?2, 'owner', unixepoch())
         ON CONFLICT DO NOTHING",
        params![tenant_id, user],
    )?;
    tx.execute(
        "INSERT INTO workspaces(tenant_id) VALUES (?) ON CONFLICT DO NOTHING",
        [&tenant_id],
    )?;
    let workspace_id = tx.query_row(
        "SELECT id FROM workspaces WHERE tenant_id=?",
        params![tenant_id],
        |r| r.get(0),
    )?;
    Ok(PersonalSpace {
        tenant_id,
        workspace_id,
    })
}

// Offline administrator operation. Never implicitly adopt an unowned project.
pub fn assign_legacy_project(
    db: &mut rusqlite::Connection,
    id: i64,
    user: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    if !crate::source_store::valid_id(user) {
        return Err("invalid user id".into());
    }
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let space = personal(&tx, user)?;
    let changed=tx.execute("UPDATE projects SET workspace_id=?1 WHERE id=?2 AND (workspace_id IS NULL OR workspace_id=?1)",params![space.workspace_id,id])?;
    if changed != 1 {
        return Err("project missing or owned by another tenant".into());
    }
    tx.commit()?;
    Ok(())
}
