-- Each personal tenant already has a unique owner. Preserve that identity
-- without rebuilding tenants and its referenced children on upgrade.
CREATE UNIQUE INDEX tenant_owner_pair ON tenants(owner_user_id,id);
CREATE TABLE users (
    id TEXT PRIMARY KEY NOT NULL,
    tenant_id TEXT NOT NULL UNIQUE,
    FOREIGN KEY(id,tenant_id) REFERENCES tenants(owner_user_id,id)
);
INSERT INTO users(id,tenant_id) SELECT owner_user_id,id FROM tenants;
CREATE TRIGGER register_personal_user AFTER INSERT ON tenants
BEGIN
    INSERT INTO users(id,tenant_id) VALUES (NEW.owner_user_id,NEW.id);
END;

-- A CIDR is administrative metadata. It does not replace bridge DHCP.
CREATE TABLE tenant_networks (
    tenant_id TEXT PRIMARY KEY NOT NULL REFERENCES tenants(id),
    network_address INTEGER NOT NULL CHECK(network_address BETWEEN 0 AND 4294967295),
    prefix_len INTEGER NOT NULL CHECK(prefix_len BETWEEN 1 AND 32),
    last_address INTEGER GENERATED ALWAYS AS (network_address + (1 << (32-prefix_len)) - 1) STORED,
    cidr TEXT GENERATED ALWAYS AS (printf('%d.%d.%d.%d/%d',
        network_address >> 24, (network_address >> 16) & 255,
        (network_address >> 8) & 255, network_address & 255, prefix_len)) STORED,
    CHECK(network_address % (1 << (32-prefix_len)) = 0)
) STRICT;
CREATE UNIQUE INDEX tenant_network_start ON tenant_networks(network_address);
CREATE TRIGGER tenant_network_no_overlap BEFORE INSERT ON tenant_networks
WHEN EXISTS (SELECT 1 FROM tenant_networks
    WHERE network_address <= NEW.last_address AND last_address >= NEW.network_address)
BEGIN SELECT RAISE(ABORT,'overlapping tenant network'); END;
CREATE TRIGGER tenant_network_replace BEFORE UPDATE ON tenant_networks
BEGIN SELECT RAISE(ABORT,'replace tenant network in a transaction'); END;

ALTER TABLE agent_instances ADD COLUMN user_agent_id TEXT REFERENCES user_agents(id)
    CHECK(user_agent_id IS NULL OR user_agent_id=agent_id);
ALTER TABLE agent_instances ADD COLUMN assigned_cidr TEXT;
CREATE INDEX instances_by_user_agent ON agent_instances(user_agent_id,state);
-- Leave external Gateway identities and unverifiable legacy rows unassigned.
UPDATE agent_instances AS i SET user_agent_id=i.agent_id
WHERE i.state<>'external' AND EXISTS (
    SELECT 1 FROM user_agents a
    JOIN blueprint_revisions b ON b.blueprint_key=a.blueprint_key
    JOIN users u ON u.tenant_id=a.tenant_id
    WHERE a.id=i.agent_id AND b.id=i.revision_id
    AND (i.project_id IS NULL OR EXISTS (
        SELECT 1 FROM projects p JOIN workspaces w ON w.id=p.workspace_id
        WHERE p.id=i.project_id AND w.tenant_id=a.tenant_id))
    AND NOT EXISTS (SELECT 1 FROM task_runs r WHERE r.instance_id=i.id AND r.user_id<>u.id)
);
CREATE TRIGGER managed_instance_owner BEFORE INSERT ON agent_instances
WHEN NEW.state IN ('preparing','running') AND NOT EXISTS (
    SELECT 1 FROM user_agents a JOIN blueprint_revisions b ON b.blueprint_key=a.blueprint_key
    LEFT JOIN tenant_networks n ON n.tenant_id=a.tenant_id
    WHERE a.id=NEW.user_agent_id AND b.id=NEW.revision_id AND NEW.assigned_cidr IS n.cidr
    AND (NEW.project_id IS NULL OR EXISTS (
        SELECT 1 FROM projects p JOIN workspaces w ON w.id=p.workspace_id
        WHERE p.id=NEW.project_id AND w.tenant_id=a.tenant_id))
)
BEGIN SELECT RAISE(ABORT,'invalid instance ownership or network'); END;
CREATE TRIGGER immutable_instance_owner BEFORE UPDATE OF agent_id,user_agent_id,assigned_cidr ON agent_instances
WHEN OLD.agent_id IS NOT NEW.agent_id OR OLD.user_agent_id IS NOT NEW.user_agent_id
     OR OLD.assigned_cidr IS NOT NEW.assigned_cidr
BEGIN SELECT RAISE(ABORT,'immutable instance owner and network snapshot'); END;

CREATE VIEW user_instances AS
SELECT u.id AS user_id,u.tenant_id,a.id AS user_agent_id,i.agent_id AS gateway_agent_id,
       i.id AS instance_id,i.container_name,i.blueprint_id,i.revision_id,i.project_id,
       i.state,i.retired_at,i.assigned_cidr
FROM users u JOIN user_agents a ON a.tenant_id=u.tenant_id
JOIN agent_instances i ON i.user_agent_id=a.id;

DROP VIEW tenant_allocations;
CREATE VIEW tenant_allocations AS
SELECT u.tenant_id,u.instance_id,u.container_name,u.state,u.retired_at,
       l.cpu_percent,l.memory_bytes,l.tasks_max,l.changing
FROM user_instances u LEFT JOIN instance_limits l ON l.instance_id=u.instance_id
WHERE u.state IN ('preparing','running');

DROP VIEW run_workspaces;
CREATE VIEW run_workspaces AS
SELECT r.run_id,r.user_id,r.instance_id,t.agent_id,i.tenant_id,
       w.id AS workspace_id,t.project_id,b.backend,b.node_id,b.storage_key,b.epoch
FROM task_runs r JOIN tasks t ON t.user_id=r.user_id AND t.task_id=r.task_id
JOIN user_instances i ON i.instance_id=r.instance_id AND i.user_agent_id=t.agent_id
    AND i.user_id=r.user_id AND i.project_id IS t.project_id
JOIN workspaces w ON w.tenant_id=i.tenant_id
JOIN storage_bindings b ON b.workspace_id=w.id
WHERE t.project_id IS NULL OR EXISTS (
    SELECT 1 FROM projects p WHERE p.id=t.project_id AND p.workspace_id=w.id
);
