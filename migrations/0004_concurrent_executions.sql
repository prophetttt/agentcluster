-- Allow an instance with instancePolicy.maxConcurrentTasks > 1 to host multiple active runs,
-- while pinning every container instance strictly to a single user_id.

DROP INDEX IF EXISTS idx_instance_busy;

CREATE INDEX idx_instance_active_executions ON executions(instance_id) WHERE ended_at IS NULL;

ALTER TABLE instances ADD COLUMN user_id TEXT;

DROP INDEX IF EXISTS idx_instances_pool;

CREATE INDEX idx_instances_pool ON instances(tenant_id, workspace_id, user_id, pool_key, state, retired_at);
