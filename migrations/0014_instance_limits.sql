CREATE TABLE instance_limits (
    instance_id TEXT PRIMARY KEY NOT NULL REFERENCES agent_instances(id) ON DELETE CASCADE,
    cpu_percent INTEGER NOT NULL CHECK(cpu_percent > 0),
    memory_bytes INTEGER NOT NULL CHECK(memory_bytes > 0),
    tasks_max INTEGER NOT NULL CHECK(tasks_max > 0),
    changing INTEGER NOT NULL DEFAULT 0 CHECK(changing IN (0,1,2))
);

-- Recover existing allocations from the immutable settings used at creation.
-- Unknown legacy settings remain unaccounted for and block new allocations.
WITH legacy AS (
    SELECT i.id, json_extract(b.runtime_settings,'$.resources.cpu') * 100.0 AS cpu,
           json_extract(b.runtime_settings,'$.resources.memory') AS memory,
           json_extract(b.runtime_settings,'$.resources.pids') AS pids
    FROM agent_instances i JOIN blueprint_revisions b ON i.revision_id=b.id
    WHERE i.state IN ('preparing','running') AND json_valid(b.runtime_settings)
)
INSERT INTO instance_limits(instance_id,cpu_percent,memory_bytes,tasks_max)
SELECT id, CAST(cpu AS INTEGER) + (cpu > CAST(cpu AS INTEGER)),
       CAST(memory AS INTEGER) * CASE substr(memory,-3)
           WHEN 'KiB' THEN 1024 WHEN 'MiB' THEN 1048576 WHEN 'GiB' THEN 1073741824 END,
       pids
FROM legacy WHERE cpu>0 AND pids>0 AND CAST(memory AS INTEGER)>0 AND substr(memory,-3) IN ('KiB','MiB','GiB');

CREATE INDEX instances_by_agent_state ON agent_instances(agent_id,state);
CREATE VIEW tenant_allocations AS
SELECT a.tenant_id,i.id AS instance_id,i.container_name,i.state,i.retired_at,
       l.cpu_percent,l.memory_bytes,l.tasks_max,l.changing
FROM user_agents a JOIN agent_instances i ON i.agent_id=a.id
LEFT JOIN instance_limits l ON l.instance_id=i.id
WHERE i.state IN ('preparing','running');
