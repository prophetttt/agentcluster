ALTER TABLE agent_instances ADD COLUMN state TEXT NOT NULL DEFAULT 'external'
    CHECK (state IN ('external', 'preparing', 'running', 'failed', 'stopped'));
ALTER TABLE agent_instances ADD COLUMN blueprint_id INTEGER REFERENCES agent_blueprints(id) ON DELETE SET NULL;
ALTER TABLE agent_instances ADD COLUMN container_name TEXT;
ALTER TABLE agent_instances ADD COLUMN system_path TEXT;
ALTER TABLE agent_instances ADD COLUMN failure TEXT;
ALTER TABLE agent_instances ADD COLUMN started_at INTEGER;
CREATE INDEX instance_state ON agent_instances(state, agent_id, pool_key);
CREATE UNIQUE INDEX instance_container_name ON agent_instances(container_name) WHERE container_name IS NOT NULL;
UPDATE agent_credentials SET revoked_at=coalesce(revoked_at,unixepoch()) WHERE user_id IS NOT NULL;
