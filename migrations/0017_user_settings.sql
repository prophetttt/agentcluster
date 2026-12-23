ALTER TABLE user_agents ADD COLUMN runtime_overrides TEXT NOT NULL DEFAULT '{}';
ALTER TABLE user_agents ADD COLUMN config_revision INTEGER NOT NULL DEFAULT 0;
ALTER TABLE user_agents ADD COLUMN updated_at INTEGER;
ALTER TABLE agent_instances ADD COLUMN config_revision INTEGER NOT NULL DEFAULT 0;
ALTER TABLE agent_instances ADD COLUMN runtime_snapshot TEXT;
ALTER TABLE agent_instances ADD COLUMN source_snapshot TEXT;
ALTER TABLE agent_instances ADD COLUMN workspace_key TEXT;
CREATE TRIGGER immutable_instance_settings
BEFORE UPDATE OF runtime_snapshot,source_snapshot,config_revision,workspace_key ON agent_instances
BEGIN SELECT RAISE(ABORT,'immutable instance deployment'); END;
