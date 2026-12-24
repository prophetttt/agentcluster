-- Debug console support: persistent personal agent blueprints (uninstantiated)
-- and persisted turn inputs so conversation history is served entirely by the backend.

CREATE TABLE personal_blueprints (
    blueprint_id TEXT PRIMARY KEY NOT NULL,
    tenant_id TEXT NOT NULL,
    name TEXT NOT NULL,
    revision_id TEXT NOT NULL REFERENCES revision_cache(revision_id),
    runtime_settings TEXT NOT NULL,
    pool_key TEXT,
    default_workspace_id TEXT,
    default_ttl_seconds INTEGER NOT NULL DEFAULT 600 CHECK (default_ttl_seconds BETWEEN 1 AND 3600),
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at INTEGER NOT NULL DEFAULT (unixepoch())
) STRICT;

CREATE INDEX idx_personal_blueprints_tenant ON personal_blueprints(tenant_id, updated_at DESC);
CREATE INDEX idx_personal_blueprints_revision ON personal_blueprints(revision_id);

ALTER TABLE executions ADD COLUMN turn_goal TEXT;
ALTER TABLE executions ADD COLUMN turn_model TEXT;
