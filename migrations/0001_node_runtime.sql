-- Node-local SQLite schema for a single NixOS runtime host.
-- Central Auth, Control Plane / Router, and LLM Gateway own their own remote databases.

CREATE TABLE node_meta (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    draining INTEGER NOT NULL DEFAULT 0 CHECK (draining IN (0, 1)),
    updated_at INTEGER NOT NULL DEFAULT (unixepoch())
) STRICT;

INSERT INTO node_meta(id, draining) VALUES (1, 0);

-- 1. Local workspaces pinned to this node with monotonic fencing epoch.
CREATE TABLE local_workspaces (
    workspace_id TEXT PRIMARY KEY NOT NULL,
    tenant_id TEXT NOT NULL,
    storage_key TEXT NOT NULL UNIQUE
        CHECK (length(storage_key) = 32 AND storage_key NOT GLOB '*[^0-9a-f]*'),
    epoch INTEGER NOT NULL CHECK (epoch >= 1),
    disk_quota_bytes INTEGER CHECK (disk_quota_bytes IS NULL OR disk_quota_bytes > 0),
    state TEXT NOT NULL DEFAULT 'active'
        CHECK (state IN ('active', 'migrating', 'deleted')),
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at INTEGER NOT NULL DEFAULT (unixepoch())
) STRICT;

CREATE INDEX idx_local_workspaces_tenant ON local_workspaces(tenant_id, state);

-- 2. Node-local tenant bridge IPv4 (/32) and cgroup resource budget.
CREATE TABLE local_tenant_networks (
    tenant_id TEXT PRIMARY KEY NOT NULL,
    network_address INTEGER UNIQUE
        CHECK (network_address IS NULL OR (network_address BETWEEN 0 AND 4294967295)),
    cidr TEXT GENERATED ALWAYS AS (
        CASE WHEN network_address IS NULL THEN NULL
        ELSE printf('%d.%d.%d.%d/32',
            (network_address >> 24) & 255,
            (network_address >> 16) & 255,
            (network_address >> 8) & 255,
            network_address & 255)
        END
    ) STORED,
    max_instances INTEGER NOT NULL DEFAULT 20 CHECK (max_instances >= 0),
    max_cpu_percent INTEGER NOT NULL DEFAULT 2000 CHECK (max_cpu_percent >= 0),
    max_memory_bytes INTEGER NOT NULL DEFAULT 10737418240 CHECK (max_memory_bytes >= 0),
    updated_at INTEGER NOT NULL DEFAULT (unixepoch())
) STRICT;

-- 3. Immutable role package cache stored on this NixOS host.
CREATE TABLE revision_cache (
    revision_id TEXT PRIMARY KEY NOT NULL,
    package_hash TEXT NOT NULL,
    package_files TEXT NOT NULL,
    engine_type TEXT NOT NULL,
    engine_executable TEXT NOT NULL,
    default_settings TEXT NOT NULL,
    system_path TEXT,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    last_used_at INTEGER NOT NULL DEFAULT (unixepoch())
) STRICT;

-- 4. Container instances and their active cgroup resource ceilings.
CREATE TABLE instances (
    instance_id TEXT PRIMARY KEY NOT NULL,
    tenant_id TEXT NOT NULL REFERENCES local_tenant_networks(tenant_id),
    workspace_id TEXT NOT NULL REFERENCES local_workspaces(workspace_id),
    storage_key TEXT NOT NULL,
    pool_key TEXT NOT NULL,
    revision_id TEXT NOT NULL REFERENCES revision_cache(revision_id),
    config_hash TEXT NOT NULL,
    runtime_settings TEXT NOT NULL,
    container_name TEXT NOT NULL UNIQUE,
    system_path TEXT,
    assigned_cidr TEXT NOT NULL,
    cpu_percent INTEGER NOT NULL CHECK (cpu_percent > 0),
    memory_bytes INTEGER NOT NULL CHECK (memory_bytes > 0),
    tasks_max INTEGER NOT NULL CHECK (tasks_max > 0),
    changing INTEGER NOT NULL DEFAULT 0 CHECK (changing IN (0, 1, 2)),
    state TEXT NOT NULL CHECK (state IN ('preparing', 'running', 'failed', 'stopped')),
    idle_seconds INTEGER CHECK (idle_seconds IS NULL OR idle_seconds >= 0),
    failure TEXT,
    started_at INTEGER NOT NULL DEFAULT (unixepoch()),
    retired_at INTEGER
) STRICT;

CREATE INDEX idx_instances_pool ON instances(tenant_id, workspace_id, pool_key, state, retired_at);
CREATE INDEX idx_instances_tenant_state ON instances(tenant_id, state);
CREATE INDEX idx_instances_workspace_state ON instances(workspace_id, state);

-- 5. Per-tenant listening port reservations inside the shared user netns.
CREATE TABLE instance_ports (
    tenant_id TEXT NOT NULL REFERENCES local_tenant_networks(tenant_id),
    protocol TEXT NOT NULL CHECK (protocol IN ('tcp', 'udp')),
    port INTEGER NOT NULL CHECK (port BETWEEN 1 AND 65535),
    instance_id TEXT NOT NULL REFERENCES instances(instance_id) ON DELETE CASCADE,
    PRIMARY KEY (tenant_id, protocol, port)
) STRICT;

CREATE INDEX idx_instance_ports_instance ON instance_ports(instance_id);

CREATE TRIGGER release_instance_ports AFTER UPDATE OF state ON instances
WHEN NEW.state IN ('stopped', 'failed')
BEGIN
    DELETE FROM instance_ports WHERE instance_id = NEW.instance_id;
END;

-- 6. Local run executions, token file delivery tracking, and Codex turn state.
CREATE TABLE executions (
    run_id TEXT PRIMARY KEY NOT NULL,
    instance_id TEXT NOT NULL REFERENCES instances(instance_id),
    tenant_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    workspace_epoch INTEGER NOT NULL CHECK (workspace_epoch >= 1),
    user_id TEXT,
    task_id TEXT,
    agent_id TEXT,
    blueprint_key TEXT,
    source_id TEXT,
    state TEXT NOT NULL CHECK (state IN ('reserved', 'leased', 'executing', 'stopping', 'ended')),
    outcome TEXT CHECK (outcome IS NULL OR outcome IN ('succeeded', 'failed', 'cancelled', 'expired', 'interrupted', 'lost')),
    deadline INTEGER NOT NULL,
    token_jti TEXT,
    token_delivered_at INTEGER,
    token_removed_at INTEGER,
    turn_status TEXT CHECK (turn_status IS NULL OR turn_status IN ('running', 'succeeded', 'failed', 'cancelled', 'expired', 'interrupted')),
    output TEXT,
    error TEXT,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    started_at INTEGER,
    ended_at INTEGER,
    CHECK ((state = 'ended') = (ended_at IS NOT NULL))
) STRICT;

CREATE UNIQUE INDEX idx_instance_busy ON executions(instance_id) WHERE ended_at IS NULL;
CREATE INDEX idx_executions_instance_ended ON executions(instance_id, ended_at);
CREATE INDEX idx_executions_token_cleanup ON executions(state, deadline, token_removed_at)
    WHERE token_delivered_at IS NOT NULL AND token_removed_at IS NULL;

CREATE TRIGGER close_lost_executions AFTER UPDATE OF state ON instances
WHEN NEW.state IN ('stopped', 'failed')
BEGIN
    UPDATE executions
    SET state = 'ended',
        outcome = COALESCE(outcome, 'lost'),
        turn_status = CASE WHEN turn_status = 'running' THEN 'interrupted' ELSE turn_status END,
        ended_at = COALESCE(ended_at, unixepoch())
    WHERE instance_id = NEW.instance_id AND ended_at IS NULL;
END;
