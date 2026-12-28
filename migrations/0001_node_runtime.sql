-- Node-local SQLite schema for a single NixOS runtime host.
-- Central Auth, Control Plane / Router, and LLM Gateway own their own remote databases.

CREATE TABLE node_meta (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    node_id TEXT NOT NULL DEFAULT 'local',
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

-- 3. Immutable environment revision hashes. Source is supplied per request.
CREATE TABLE revision_cache (
    revision_id TEXT PRIMARY KEY NOT NULL,
    package_hash TEXT NOT NULL,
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
    container_name TEXT NOT NULL UNIQUE,
    system_path TEXT,
    assigned_cidr TEXT NOT NULL,
    cpu_percent INTEGER NOT NULL CHECK (cpu_percent > 0),
    memory_bytes INTEGER NOT NULL CHECK (memory_bytes > 0),
    tasks_max INTEGER NOT NULL CHECK (tasks_max > 0),
    changing INTEGER NOT NULL DEFAULT 0 CHECK (changing IN (0, 1, 2)),
    state TEXT NOT NULL CHECK (state IN ('preparing', 'running', 'failed', 'stopped')),
    failure TEXT,
    started_at INTEGER NOT NULL DEFAULT (unixepoch()),
    retired_at INTEGER
) STRICT;

CREATE INDEX idx_instances_pool ON instances(tenant_id, workspace_id, pool_key, state, retired_at);
CREATE INDEX idx_instances_tenant_state ON instances(tenant_id, state);
CREATE INDEX idx_instances_workspace_state ON instances(workspace_id, state);


-- 5. A Run owns its instance for the entire lease.
CREATE TABLE executions (
    run_id TEXT PRIMARY KEY NOT NULL,
    instance_id TEXT NOT NULL UNIQUE REFERENCES instances(instance_id),
    tenant_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    workspace_epoch INTEGER NOT NULL CHECK (workspace_epoch >= 1),
    user_id TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('reserved','leased','ended')),
    outcome TEXT CHECK (outcome IN ('succeeded','failed','cancelled','expired','interrupted','lost')),
    deadline INTEGER NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    started_at INTEGER,
    ended_at INTEGER,
    artifacts_json TEXT NOT NULL DEFAULT '[]'
        CHECK (json_type(artifacts_json) = 'array' AND (artifacts_json = '[]' OR outcome IS 'succeeded')),
    CHECK ((state = 'ended') = (ended_at IS NOT NULL)),
    CHECK ((state = 'ended') = (outcome IS NOT NULL))
) STRICT;

CREATE INDEX idx_executions_expiry ON executions(deadline) WHERE ended_at IS NULL;
CREATE TRIGGER close_lost_executions AFTER UPDATE OF state ON instances
WHEN NEW.state IN ('stopped', 'failed')
BEGIN
    UPDATE executions SET state='ended', outcome='lost', ended_at=unixepoch()
    WHERE instance_id=NEW.instance_id AND ended_at IS NULL;
END;

CREATE TABLE run_event_outbox (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id TEXT NOT NULL UNIQUE,
    event_type TEXT NOT NULL CHECK (event_type = 'run.ended.v1'),
    node_id TEXT NOT NULL,
    run_id TEXT NOT NULL REFERENCES executions(run_id),
    tenant_id TEXT NOT NULL,
    workspace_id TEXT NOT NULL,
    workspace_epoch INTEGER NOT NULL CHECK (workspace_epoch >= 1),
    outcome TEXT NOT NULL CHECK (outcome IN (
        'succeeded', 'failed', 'cancelled', 'expired', 'interrupted', 'lost'
    )),
    ended_at TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'delivered', 'quarantined')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_attempt_at INTEGER NOT NULL DEFAULT (unixepoch()),
    last_error TEXT,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    delivered_at INTEGER,
    UNIQUE(node_id, run_id, event_type)
) STRICT;

CREATE INDEX idx_run_event_outbox_due ON run_event_outbox(status, next_attempt_at, seq)
    WHERE status = 'pending';
CREATE INDEX idx_run_event_outbox_workspace ON run_event_outbox(workspace_id, status);

CREATE TRIGGER enqueue_run_ended_outbox AFTER UPDATE OF state ON executions
WHEN OLD.state <> 'ended' AND NEW.state = 'ended'
BEGIN
    INSERT OR IGNORE INTO run_event_outbox(
        event_id, event_type, node_id, run_id, tenant_id,
        workspace_id, workspace_epoch, outcome, ended_at, payload_json
    )
    SELECT
        eid,
        'run.ended.v1',
        nid,
        NEW.run_id,
        NEW.tenant_id,
        NEW.workspace_id,
        NEW.workspace_epoch,
        COALESCE(NEW.outcome, 'failed'),
        ts,
        json_object(
            'eventId', eid,
            'type', 'run.ended.v1',
            'nodeId', nid,
            'runId', NEW.run_id,
            'tenantId', NEW.tenant_id,
            'workspaceId', NEW.workspace_id,
            'workspaceEpoch', NEW.workspace_epoch,
            'outcome', COALESCE(NEW.outcome, 'failed'),
            'endedAt', ts
        )
    FROM (
        SELECT
            'evt_end_' || lower(hex(randomblob(12))) AS eid,
            (SELECT node_id FROM node_meta WHERE id = 1) AS nid,
            strftime('%Y-%m-%dT%H:%M:%SZ', COALESCE(NEW.ended_at, unixepoch()), 'unixepoch') AS ts
        LIMIT 1 OFFSET 0
    );
END;
