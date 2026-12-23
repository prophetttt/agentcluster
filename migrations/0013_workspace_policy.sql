-- Tenant admission limits and reserved lifecycle fields. Existing agents
-- remain on demand. Their actual state is still owned by agent_instances.
CREATE TABLE tenant_quotas (
    tenant_id TEXT PRIMARY KEY REFERENCES tenants(id),
    max_instances INTEGER NOT NULL CHECK(max_instances >= 0),
    max_resident_instances INTEGER NOT NULL CHECK(max_resident_instances BETWEEN 0 AND max_instances),
    max_memory_bytes INTEGER NOT NULL CHECK(max_memory_bytes >= 0),
    max_cpu_percent INTEGER NOT NULL CHECK(max_cpu_percent >= 0)
);

ALTER TABLE user_agents ADD COLUMN runtime_mode TEXT NOT NULL DEFAULT 'on_demand'
    CHECK(runtime_mode IN ('on_demand','resident'));
ALTER TABLE user_agents ADD COLUMN desired_state TEXT NOT NULL DEFAULT 'stopped'
    CHECK(desired_state IN ('running','stopped')
          AND (desired_state='stopped' OR runtime_mode='resident'));

-- Stable logical storage identity, independent of container and Run lifetime.
-- No host paths or mount permissions are stored here.
CREATE TABLE storage_bindings (
    workspace_id TEXT PRIMARY KEY NOT NULL REFERENCES workspaces(id),
    backend TEXT NOT NULL DEFAULT 'local',
    node_id TEXT NOT NULL DEFAULT 'local',
    storage_key TEXT NOT NULL DEFAULT (lower(hex(randomblob(16))))
        CHECK(length(storage_key)=32 AND storage_key NOT GLOB '*[^0-9a-f]*'),
    epoch INTEGER NOT NULL DEFAULT 1 CHECK(epoch>0),
    UNIQUE(node_id, storage_key)
);

INSERT INTO storage_bindings(workspace_id) SELECT id FROM workspaces;
CREATE TRIGGER bind_new_workspace AFTER INSERT ON workspaces
BEGIN
    INSERT INTO storage_bindings(workspace_id) VALUES (NEW.id);
END;

-- Resolve ownership from the task, its agent and the actual instance.
-- Unassigned projects and mismatched tenants have no mapping.
CREATE VIEW run_workspaces AS
SELECT r.run_id, r.user_id, r.instance_id, a.id AS agent_id, a.tenant_id,
       w.id AS workspace_id, t.project_id, b.backend, b.node_id, b.storage_key, b.epoch
FROM task_runs r
JOIN tasks t ON t.user_id=r.user_id AND t.task_id=r.task_id
JOIN agent_instances i ON i.id=r.instance_id AND i.agent_id=t.agent_id
    AND i.project_id IS t.project_id
JOIN user_agents a ON a.id=t.agent_id
JOIN tenants n ON n.id=a.tenant_id AND n.owner_user_id=r.user_id
JOIN workspaces w ON w.tenant_id=n.id
JOIN storage_bindings b ON b.workspace_id=w.id
WHERE t.project_id IS NULL OR EXISTS (
    SELECT 1 FROM projects p WHERE p.id=t.project_id AND p.workspace_id=w.id
);
