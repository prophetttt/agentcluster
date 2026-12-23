use rusqlite::{Connection, params};

// The mutable blueprint row is a compatibility projection for the admin API.
pub fn publish(db: &Connection, id: i64) -> rusqlite::Result<i64> {
    db.query_row("INSERT INTO blueprint_revisions(blueprint_key,schema_version,package_files,runtime_settings,instance_policy,source_ref)
        SELECT agent_key,1,package_files,runtime_settings,instance_policy,llm_source_id
        FROM agent_blueprints WHERE id=? RETURNING id",[id],|r|r.get(0))
}
pub struct Revision {
    pub blueprint_id: i64,
    pub revision_id: i64,
    pub schema_version: i64,
    pub policy: String,
    pub package: String,
    pub settings: String,
    pub source: Option<String>,
}

pub fn installed(db: &Connection, user: &str, agent: &str) -> rusqlite::Result<Option<Revision>> {
    use rusqlite::OptionalExtension;
    db.query_row("SELECT b.id,r.id,r.schema_version,r.instance_policy,r.package_files,r.runtime_settings,r.source_ref
        FROM user_agents a JOIN users u ON u.tenant_id=a.tenant_id
        JOIN agent_blueprints b ON b.agent_key=a.blueprint_key
        JOIN blueprint_revisions r ON r.blueprint_key=a.blueprint_key AND r.id=a.installed_revision_id
        WHERE a.id=?1 AND u.id=?2 AND a.status='active'",params![agent,user],|r|Ok(Revision{
            blueprint_id:r.get(0)?,revision_id:r.get(1)?,schema_version:r.get(2)?,
            policy:r.get(3)?,package:r.get(4)?,settings:r.get(5)?,source:r.get(6)?
        })).optional()
}
