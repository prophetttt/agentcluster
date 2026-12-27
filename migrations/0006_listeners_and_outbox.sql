-- ADR 0014: Resident listeners, connector event outbox, and atomic Run completion outbox.

ALTER TABLE node_meta ADD COLUMN node_id TEXT NOT NULL DEFAULT 'local';

ALTER TABLE instances ADD COLUMN kind TEXT NOT NULL DEFAULT 'run'
    CHECK (kind IN ('run', 'listener'));

CREATE TABLE listeners (
    listener_id TEXT PRIMARY KEY NOT NULL,
    generation INTEGER NOT NULL CHECK (generation >= 1),
    tenant_id TEXT NOT NULL REFERENCES local_tenant_networks(tenant_id),
    trigger_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 1),
    workspace_id TEXT NOT NULL REFERENCES local_workspaces(workspace_id),
    workspace_epoch INTEGER NOT NULL CHECK (workspace_epoch >= 1),
    revision_id TEXT NOT NULL REFERENCES revision_cache(revision_id),
    listener_key TEXT NOT NULL,
    credential_ref TEXT NOT NULL,
    source_credential TEXT,
    resume_cursor TEXT,
    cpu_percent INTEGER NOT NULL CHECK (cpu_percent > 0),
    memory_bytes INTEGER NOT NULL CHECK (memory_bytes > 0),
    tasks_max INTEGER NOT NULL CHECK (tasks_max > 0),
    desired_state TEXT NOT NULL CHECK (desired_state IN ('running', 'stopped')),
    state TEXT NOT NULL CHECK (state IN (
        'pending', 'starting', 'running', 'backoff', 'stopping', 'stopped', 'expired', 'failed'
    )),
    instance_id TEXT REFERENCES instances(instance_id),
    lease_expires_at_ms INTEGER NOT NULL,
    lease_expires_at TEXT NOT NULL,
    last_heartbeat_at TEXT,
    last_error_code TEXT,
    consecutive_failures INTEGER NOT NULL DEFAULT 0 CHECK (consecutive_failures >= 0),
    generation_halted INTEGER NOT NULL DEFAULT 0 CHECK (generation_halted IN (0, 1)),
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at INTEGER NOT NULL DEFAULT (unixepoch())
) STRICT;

CREATE INDEX idx_listeners_tenant_state ON listeners(tenant_id, state);
CREATE INDEX idx_listeners_workspace_state ON listeners(workspace_id, state);
CREATE INDEX idx_listeners_revision ON listeners(revision_id);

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
    );
END;

CREATE TRIGGER enqueue_run_ended_outbox_insert AFTER INSERT ON executions
WHEN NEW.state = 'ended'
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
    );
END;

CREATE TABLE listener_event_outbox (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id TEXT NOT NULL UNIQUE,
    tenant_id TEXT NOT NULL,
    trigger_id TEXT NOT NULL,
    revision INTEGER NOT NULL CHECK (revision >= 1),
    listener_id TEXT NOT NULL REFERENCES listeners(listener_id),
    node_id TEXT NOT NULL,
    generation INTEGER NOT NULL CHECK (generation >= 1),
    event_type TEXT NOT NULL,
    source_event_id TEXT NOT NULL,
    occurred_at TEXT NOT NULL,
    cursor TEXT,
    content_hash TEXT NOT NULL,
    payload_json TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'accepted', 'rejected')),
    delivery_state TEXT NOT NULL DEFAULT 'pending'
        CHECK (delivery_state IN ('pending', 'delivered', 'halted', 'quarantined')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
    next_attempt_at INTEGER NOT NULL DEFAULT (unixepoch()),
    last_error TEXT,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    delivered_at INTEGER,
    UNIQUE(tenant_id, trigger_id, revision, source_event_id)
) STRICT;

CREATE INDEX idx_listener_event_outbox_lane
    ON listener_event_outbox(listener_id, seq);
CREATE INDEX idx_listener_event_outbox_due
    ON listener_event_outbox(delivery_state, next_attempt_at, seq)
    WHERE delivery_state = 'pending';
