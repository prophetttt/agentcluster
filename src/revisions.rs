use rusqlite::{Connection, params};

// The mutable blueprint row is a compatibility projection for the admin API.
pub fn publish(db: &Connection, id: i64) -> rusqlite::Result<i64> {
    db.query_row("INSERT INTO blueprint_revisions(blueprint_key,schema_version,package_files,runtime_settings,instance_policy,source_ref)
        SELECT agent_key,1,package_files,runtime_settings,instance_policy,llm_source_id
        FROM agent_blueprints WHERE id=? RETURNING id",[id],|r|r.get(0))
}
pub fn agent(db: &Connection, tenant: &str, key: &str) -> rusqlite::Result<String> {
    db.execute(
        "INSERT INTO user_agents(tenant_id,blueprint_key) VALUES (?1,?2) ON CONFLICT DO NOTHING",
        params![tenant, key],
    )?;
    db.query_row(
        "SELECT id FROM user_agents WHERE tenant_id=?1 AND blueprint_key=?2",
        params![tenant, key],
        |r| r.get(0),
    )
}

pub struct Revision {
    pub key: String,
    pub revision_id: i64,
    pub schema_version: i64,
    pub policy: String,
    pub package: String,
    pub settings: String,
}

pub fn current(db: &Connection, id: i64) -> rusqlite::Result<Option<Revision>> {
    use rusqlite::OptionalExtension;
    db.query_row(
        "SELECT r.blueprint_key,r.id,r.schema_version,r.instance_policy,r.package_files,r.runtime_settings
         FROM agent_blueprints b JOIN blueprint_revisions r ON r.blueprint_key=b.agent_key
         WHERE b.id=?1 AND r.id=(SELECT max(id) FROM blueprint_revisions WHERE blueprint_key=b.agent_key)
         AND EXISTS(SELECT 1 FROM provider_profiles WHERE id=r.source_ref AND status='active')",
        [id],|r|Ok(Revision{
            key:r.get(0)?,revision_id:r.get(1)?,schema_version:r.get(2)?,
            policy:r.get(3)?,package:r.get(4)?,settings:r.get(5)?
        })
    ).optional()
}
