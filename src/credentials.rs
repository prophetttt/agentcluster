use ring::{
    digest::{SHA256, digest},
    rand::{SecureRandom, SystemRandom},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Issue {
    pub agent_id: String,
    pub instance_id: String,
    pub source_id: Option<String>,
    pub task_id: Option<String>,
    pub run_id: Option<String>,
    pub ttl_seconds: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Issued {
    pub id: i64,
    #[serde(skip_serializing)]
    pub token: String,
    pub expires_at: i64,
}

#[derive(Debug)]
pub enum Failure {
    Invalid,
    Conflict,
    Storage,
}
impl From<rusqlite::Error> for Failure {
    fn from(_: rusqlite::Error) -> Self {
        Self::Storage
    }
}
pub fn issue(db: &mut Connection, scope: Issue) -> Result<Issued, Failure> {
    if scope.agent_id.starts_with("bp-") {
        return Err(Failure::Invalid);
    }
    let tx = db.transaction()?;
    let result = issue_in(&tx, scope)?;
    tx.commit()?;
    Ok(result)
}
pub(crate) fn issue_in(tx: &Connection, scope: Issue) -> Result<Issued, Failure> {
    let valid = |s: &str| {
        !s.is_empty()
            && s.len() <= 128
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
    };
    if !(1..=2592000).contains(&scope.ttl_seconds)
        || !valid(&scope.agent_id)
        || !valid(&scope.instance_id)
        || [&scope.source_id, &scope.task_id, &scope.run_id]
            .into_iter()
            .flatten()
            .any(|s| !valid(s))
        || (scope.run_id.is_some() && scope.task_id.is_none())
    {
        return Err(Failure::Invalid);
    }
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Failure::Storage)?;
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let hash = digest(&SHA256, token.as_bytes());

    tx.execute(
        "INSERT INTO gateway_agents(id,display_name) VALUES (?1,?1) ON CONFLICT DO NOTHING",
        [&scope.agent_id],
    )?;
    tx.execute(
        "INSERT INTO agent_instances(id,agent_id) VALUES (?1,?2) ON CONFLICT DO NOTHING",
        params![scope.instance_id, scope.agent_id],
    )?;
    let profile = scope.source_id.map(|s| format!("source:{s}"));
    let result=tx.query_row("INSERT INTO agent_credentials(instance_id,token_hash,profile_id,task_id,run_id,expires_at)
        SELECT i.id,?3,?4,?5,?6,unixepoch()+?7 FROM agent_instances i JOIN gateway_agents a ON a.id=i.agent_id
        WHERE i.id=?1 AND a.id=?2 AND a.disabled_at IS NULL
        AND ((?4 IS NULL AND EXISTS(SELECT 1 FROM api_configs WHERE id='model-gateway'))
        OR EXISTS(SELECT 1 FROM provider_profiles WHERE id=?4 AND status='active'))
        RETURNING id,expires_at",params![scope.instance_id,scope.agent_id,hash.as_ref(),profile,scope.task_id,scope.run_id,scope.ttl_seconds],
        |r|Ok(Issued{id:r.get(0)?,expires_at:r.get(1)?,token})).optional()?.ok_or(Failure::Conflict)?;

    Ok(result)
}

pub fn revoke(db: &Connection, id: i64) -> rusqlite::Result<usize> {
    db.execute(
        "UPDATE agent_credentials SET revoked_at=coalesce(revoked_at,unixepoch()) WHERE id=?1",
        [id],
    )
}

pub struct Identity {
    pub user: Option<String>,
    pub agent: String,
    pub instance: String,
    pub source: Option<String>,
    pub task: Option<String>,
    pub run: Option<String>,
}

pub fn authenticate(path: &std::path::Path, token: &str) -> rusqlite::Result<Option<Identity>> {
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.query_row("UPDATE agent_credentials SET last_used_at=unixepoch()
        WHERE token_hash=?1 AND revoked_at IS NULL AND expires_at>unixepoch()
        AND instance_id IN (SELECT i.id FROM agent_instances i JOIN gateway_agents a ON i.agent_id=a.id WHERE a.disabled_at IS NULL AND (agent_credentials.user_id IS NULL OR (i.state='running' AND agent_credentials.delivered_at IS NOT NULL)))
        RETURNING (SELECT agent_id FROM agent_instances WHERE id=agent_credentials.instance_id),instance_id,substr(profile_id,8),task_id,run_id,user_id",
        [digest(&SHA256,token.as_bytes()).as_ref()],|r|Ok(Identity{user:r.get(5)?,agent:r.get(0)?,instance:r.get(1)?,source:r.get(2)?,task:r.get(3)?,run:r.get(4)?})).optional()
}
