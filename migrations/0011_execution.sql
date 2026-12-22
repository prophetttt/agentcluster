-- Upgrade with both services stopped. Unknown project owners remain unassigned.
CREATE TABLE IF NOT EXISTS projects (
    id INTEGER PRIMARY KEY, name TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE TABLE tenants (
    id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    owner_user_id TEXT NOT NULL UNIQUE
);
CREATE TABLE workspaces (
    id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    tenant_id TEXT NOT NULL UNIQUE REFERENCES tenants(id)
);
ALTER TABLE projects ADD COLUMN workspace_id TEXT REFERENCES workspaces(id);

-- agent_key is stable across deletion/reuse of SQLite numeric blueprint IDs.
CREATE TABLE blueprint_revisions (
    id INTEGER PRIMARY KEY,
    blueprint_key TEXT NOT NULL,
    schema_version INTEGER NOT NULL,
    package_files TEXT NOT NULL,
    runtime_settings TEXT NOT NULL,
    instance_policy TEXT NOT NULL,
    source_ref TEXT,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE INDEX revision_history ON blueprint_revisions(blueprint_key,id);
CREATE TRIGGER immutable_revision BEFORE UPDATE ON blueprint_revisions
BEGIN SELECT RAISE(ABORT,'immutable revision'); END;
CREATE TRIGGER retain_revision BEFORE DELETE ON blueprint_revisions
BEGIN SELECT RAISE(ABORT,'immutable revision'); END;
INSERT INTO blueprint_revisions(blueprint_key,schema_version,package_files,runtime_settings,instance_policy,source_ref)
SELECT agent_key,1,package_files,runtime_settings,instance_policy,llm_source_id
FROM agent_blueprints WHERE package_files IS NOT NULL AND runtime_settings IS NOT NULL;

CREATE TABLE user_agents (
    id TEXT PRIMARY KEY NOT NULL DEFAULT ('bp-agent-' || lower(hex(randomblob(16)))),
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    blueprint_key TEXT NOT NULL,
    UNIQUE(tenant_id,blueprint_key)
);
ALTER TABLE agent_instances ADD COLUMN node_id TEXT NOT NULL DEFAULT 'local';
ALTER TABLE agent_instances ADD COLUMN revision_id INTEGER REFERENCES blueprint_revisions(id);

-- Old instances lack a trustworthy revision and must drain before upgrade.
CREATE TABLE tasks (
    user_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    agent_id TEXT NOT NULL REFERENCES user_agents(id),
    project_id INTEGER REFERENCES projects(id),
    PRIMARY KEY(user_id, task_id)
);
ALTER TABLE agent_instances ADD COLUMN project_id INTEGER REFERENCES projects(id);
CREATE TABLE task_runs (
    run_id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(16)))),
    user_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    instance_id TEXT NOT NULL REFERENCES agent_instances(id),
    revision_id INTEGER NOT NULL REFERENCES blueprint_revisions(id),
    generation INTEGER NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('reserved','issuing','leased','executing','stopping','ended')),
    deadline INTEGER,
    ended_at INTEGER,
    CHECK ((state='ended')=(ended_at IS NOT NULL)),
    FOREIGN KEY(user_id,task_id) REFERENCES tasks(user_id,task_id),
    UNIQUE(user_id,task_id,generation)
);
CREATE UNIQUE INDEX instance_busy ON task_runs(instance_id) WHERE ended_at IS NULL;
CREATE UNIQUE INDEX task_busy ON task_runs(user_id,task_id) WHERE ended_at IS NULL;
DROP VIEW active_runs;
CREATE VIEW active_runs AS SELECT * FROM task_runs WHERE ended_at IS NULL;
UPDATE agent_instances SET retired_at=unixepoch() WHERE state='running' AND retired_at IS NULL;
CREATE VIEW busy_model_instances AS
SELECT DISTINCT instance_id FROM llm_requests WHERE status IN ('admitted','queued','running');
CREATE TRIGGER close_lost_runs AFTER UPDATE OF state ON agent_instances
WHEN NEW.state IN ('failed','stopped')
BEGIN
    UPDATE task_runs SET state='ended',ended_at=unixepoch()
    WHERE instance_id=NEW.id AND ended_at IS NULL;
END;
