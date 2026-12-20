ALTER TABLE agent_blueprints ADD COLUMN instance_policy TEXT NOT NULL DEFAULT '{}';
ALTER TABLE agent_blueprints ADD COLUMN agent_key TEXT;
UPDATE agent_blueprints SET agent_key='bp-'||lower(hex(randomblob(16)));
CREATE UNIQUE INDEX blueprint_key ON agent_blueprints(agent_key);
CREATE TRIGGER assign_key AFTER INSERT ON agent_blueprints WHEN NEW.agent_key IS NULL
BEGIN
 UPDATE agent_blueprints SET agent_key='bp-'||lower(hex(randomblob(16))) WHERE id=NEW.id;
END;

ALTER TABLE agent_instances ADD COLUMN pool_key TEXT;
ALTER TABLE agent_instances ADD COLUMN idle_seconds INTEGER;
ALTER TABLE agent_instances ADD COLUMN retired_at INTEGER;
CREATE INDEX instance_pool ON agent_instances(agent_id,retired_at,pool_key);
ALTER TABLE agent_credentials ADD COLUMN user_id TEXT;
CREATE UNIQUE INDEX scheduled_run ON agent_credentials(run_id) WHERE user_id IS NOT NULL;
CREATE INDEX instance_runs ON agent_credentials(instance_id,expires_at,revoked_at);
CREATE VIEW active_runs AS SELECT * FROM agent_credentials
 WHERE user_id IS NOT NULL AND revoked_at IS NULL AND expires_at>unixepoch();

ALTER TABLE llm_requests ADD COLUMN user_id TEXT;
CREATE INDEX usage_user ON llm_requests(user_id,agent_id,task_id);
CREATE TRIGGER attribute_user AFTER INSERT ON llm_requests WHEN NEW.run_id IS NOT NULL
BEGIN
 UPDATE llm_requests SET user_id=(SELECT user_id FROM agent_credentials
 WHERE run_id=NEW.run_id AND instance_id=NEW.instance_id AND user_id IS NOT NULL)
 WHERE request_id=NEW.request_id;
END;
