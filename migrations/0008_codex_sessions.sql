-- Only the most recent successfully committed conversation is resumable.
CREATE TABLE codex_sessions (
    session_id TEXT PRIMARY KEY NOT NULL,
    tenant_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL REFERENCES local_workspaces(workspace_id),
    workspace_epoch INTEGER NOT NULL,
    user_id TEXT NOT NULL,
    revision_id TEXT NOT NULL,
    agent_id TEXT,
    blueprint_key TEXT,
    source_id TEXT,
    config_hash TEXT NOT NULL,
    version INTEGER NOT NULL DEFAULT 0,
    checkpoint BLOB,
    CHECK ((version = 0) = (checkpoint IS NULL))
) STRICT;
ALTER TABLE executions ADD COLUMN session_id TEXT;
ALTER TABLE executions ADD COLUMN session_version INTEGER;
CREATE UNIQUE INDEX idx_active_session ON executions(session_id)
    WHERE session_id IS NOT NULL AND ended_at IS NULL;
CREATE TRIGGER purge_session_history AFTER UPDATE OF state, epoch ON local_workspaces
WHEN NEW.state='deleted' OR NEW.epoch <> OLD.epoch
BEGIN
    DELETE FROM codex_sessions WHERE workspace_id = NEW.workspace_id;
END;
