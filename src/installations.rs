//! A concrete installation owns its settings, tasks and pinned blueprint revision.
use crate::{
    credentials::Failure, deployment, revisions, scheduler, source_store::valid_id, workspace,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Install {
    pub blueprint_id: i64,
    pub display_name: String,
    pub revision_id: Option<i64>,
}
#[derive(Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Upgrade {
    pub revision_id: i64,
    pub config_revision: i64,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Installation {
    pub user_agent_id: String,
    pub display_name: String,
    pub blueprint_id: i64,
    pub installed_revision_id: i64,
    pub latest_revision_id: i64,
    pub config_revision: i64,
    pub installed_at: i64,
}

pub fn list(db: &Connection, user: &str) -> Result<Vec<Installation>, Failure> {
    if !valid_id(user) {
        return Err(Failure::Invalid);
    }
    let mut stmt=db.prepare("SELECT a.id,a.display_name,b.id,a.installed_revision_id,
        (SELECT max(id) FROM blueprint_revisions WHERE blueprint_key=a.blueprint_key),a.config_revision,a.installed_at
        FROM user_agents a JOIN users u ON u.tenant_id=a.tenant_id JOIN agent_blueprints b ON b.agent_key=a.blueprint_key
        WHERE u.id=? AND a.status='active' ORDER BY a.installed_at,a.id")?;
    Ok(stmt
        .query_map([user], |r| {
            Ok(Installation {
                user_agent_id: r.get(0)?,
                display_name: r.get(1)?,
                blueprint_id: r.get(2)?,
                installed_revision_id: r.get(3)?,
                latest_revision_id: r.get(4)?,
                config_revision: r.get(5)?,
                installed_at: r.get(6)?,
            })
        })?
        .collect::<Result<_, _>>()?)
}

pub fn install(db: &mut Connection, user: &str, input: Install) -> Result<Installation, Failure> {
    let name = input.display_name.trim();
    if !valid_id(user)
        || name.is_empty()
        || name.chars().count() > 128
        || name.chars().any(char::is_control)
    {
        return Err(Failure::Invalid);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let space = workspace::personal(&tx, user)?;
    let id:String=tx.query_row("INSERT INTO user_agents(tenant_id,blueprint_key,display_name,installed_revision_id)
        SELECT ?1,b.agent_key,?2,r.id FROM agent_blueprints b JOIN blueprint_revisions r ON r.blueprint_key=b.agent_key
        WHERE b.id=?3 AND (?4 IS NULL OR r.id=?4) ORDER BY r.id DESC LIMIT 1 RETURNING id",
        params![space.tenant_id,name,input.blueprint_id,input.revision_id],|r|r.get(0)).optional()?.ok_or(Failure::Invalid)?;
    let installed = list(&tx, user)?
        .into_iter()
        .find(|i| i.user_agent_id == id)
        .ok_or(Failure::Storage)?;
    tx.commit()?;
    Ok(installed)
}

pub fn upgrade(db: &mut Connection, user: &str, id: &str, input: Upgrade) -> Result<(), Failure> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let old = revisions::installed(&tx, user, id)?.ok_or(Failure::Conflict)?;
    let (version, overrides) = deployment::load(&tx, user, id)?;
    if version != input.config_revision || input.revision_id < old.revision_id {
        return Err(Failure::Conflict);
    }
    if input.revision_id == old.revision_id {
        return Ok(());
    }
    let updated=tx.execute("UPDATE user_agents SET installed_revision_id=?1,config_revision=config_revision+1,updated_at=unixepoch()
        WHERE id=?2 AND EXISTS(SELECT 1 FROM blueprint_revisions WHERE id=?1 AND blueprint_key=user_agents.blueprint_key)",params![input.revision_id,id])?;
    if updated != 1 {
        return Err(Failure::Conflict);
    }
    let new = revisions::installed(&tx, user, id)?.ok_or(Failure::Conflict)?;
    let defaults = serde_json::from_str(&new.settings).map_err(|_| Failure::Storage)?;
    let effective = deployment::resolve(&defaults, &overrides)?;
    deployment::check_replacement(&tx, id, &effective)?;
    scheduler::reap(&tx)?;
    tx.commit()?;
    Ok(())
}

pub fn remove(db: &mut Connection, user: &str, id: &str) -> Result<(), Failure> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let changed=tx.execute("UPDATE user_agents SET status='removed',desired_state='stopped',updated_at=unixepoch(),config_revision=config_revision+1
        WHERE id=? AND tenant_id=(SELECT tenant_id FROM users WHERE id=?) AND status='active'
        AND NOT EXISTS(SELECT 1 FROM agent_instances WHERE user_agent_id=user_agents.id AND state IN ('preparing','running') AND workspace_key IS NULL)",params![id,user])?;
    if changed != 1 {
        return Err(Failure::Conflict);
    }
    scheduler::reap(&tx)?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn fixtures(
    db: &mut Connection,
    users: &[&str],
    blueprints: &[i64],
) -> std::collections::HashMap<(String, i64), String> {
    let mut ids = std::collections::HashMap::new();
    for user in users {
        for &blueprint_id in blueprints {
            let a = install(
                db,
                user,
                Install {
                    blueprint_id,
                    display_name: "test".into(),
                    revision_id: None,
                },
            )
            .unwrap();
            ids.insert((user.to_string(), blueprint_id), a.user_agent_id);
        }
    }
    ids
}
