-- ADR 0011: First-class tasks model, dependencies, results, events, and task_runs lifecycle columns.

CREATE TABLE tasks_v2 (
    id TEXT PRIMARY KEY NOT NULL,
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    project_id INTEGER NOT NULL REFERENCES projects(id),
    installation_id TEXT NOT NULL REFERENCES user_agents(id),
    created_by_user_id TEXT NOT NULL REFERENCES users(id),
    requested_by TEXT NOT NULL,
    title TEXT NOT NULL CHECK(length(trim(title)) BETWEEN 1 AND 256),
    goal TEXT NOT NULL CHECK(length(CAST(goal AS BLOB)) <= 131072),
    acceptance_criteria TEXT,
    inputs TEXT NOT NULL DEFAULT '[]',
    rework_of TEXT REFERENCES tasks_v2(id),
    state TEXT NOT NULL DEFAULT 'queued'
        CHECK(state IN ('queued','blocked','dispatching','running','delivered','failed','interrupted','cancelled')),
    blocked_reason TEXT
        CHECK(blocked_reason IS NULL OR blocked_reason IN ('dependency','help_requested','budget','user_input','capacity')),
    verification TEXT NOT NULL DEFAULT 'pending'
        CHECK(verification IN ('pending','passed','failed','not_applicable')),
    acceptance TEXT NOT NULL DEFAULT 'pending'
        CHECK(acceptance IN ('pending','accepted','changes_requested')),
    cancel_requested_at INTEGER,
    idempotency_key TEXT,
    request_hash TEXT,
    version INTEGER NOT NULL DEFAULT 1,
    attempts INTEGER NOT NULL DEFAULT 0,
    max_attempts INTEGER NOT NULL DEFAULT 3 CHECK(max_attempts >= 1),
    max_duration_seconds INTEGER NOT NULL DEFAULT 900 CHECK(max_duration_seconds >= 1),
    current_run_id TEXT,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at INTEGER NOT NULL DEFAULT (unixepoch()),
    finished_at INTEGER,
    legacy_task_ref TEXT
);

CREATE UNIQUE INDEX tasks_v2_idempotency ON tasks_v2(tenant_id, idempotency_key) WHERE idempotency_key IS NOT NULL;
CREATE UNIQUE INDEX tasks_v2_legacy_ref ON tasks_v2(tenant_id, legacy_task_ref) WHERE legacy_task_ref IS NOT NULL;
CREATE INDEX tasks_v2_tenant_cursor ON tasks_v2(tenant_id, created_at DESC, id DESC);
CREATE INDEX tasks_v2_dispatch ON tasks_v2(state, created_at ASC);

CREATE TABLE task_dependencies (
    task_id TEXT NOT NULL REFERENCES tasks_v2(id),
    depends_on_task_id TEXT NOT NULL REFERENCES tasks_v2(id),
    PRIMARY KEY(task_id, depends_on_task_id),
    CHECK(task_id <> depends_on_task_id)
);

CREATE TABLE task_results (
    run_id TEXT PRIMARY KEY NOT NULL REFERENCES task_runs(run_id),
    completion TEXT NOT NULL CHECK(completion IN ('completed','partial','blocked','failed')),
    summary TEXT NOT NULL,
    outputs TEXT NOT NULL DEFAULT '[]',
    self_reported_checks TEXT,
    open_issues TEXT,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE TABLE task_events (
    task_id TEXT NOT NULL REFERENCES tasks_v2(id),
    seq INTEGER NOT NULL,
    run_id TEXT,
    type TEXT NOT NULL,
    payload TEXT NOT NULL DEFAULT '{}',
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    PRIMARY KEY(task_id, seq)
);

ALTER TABLE task_runs ADD COLUMN v2_task_id TEXT REFERENCES tasks_v2(id);
ALTER TABLE task_runs ADD COLUMN outcome TEXT
    CHECK(outcome IS NULL OR outcome IN ('succeeded','failed','cancelled','expired','interrupted','lost'));
ALTER TABLE task_runs ADD COLUMN failure_code TEXT;
ALTER TABLE task_runs ADD COLUMN created_at INTEGER NOT NULL DEFAULT 0;
ALTER TABLE task_runs ADD COLUMN provisioned_at INTEGER;
ALTER TABLE task_runs ADD COLUMN executing_at INTEGER;
UPDATE task_runs SET created_at = unixepoch() WHERE created_at = 0;

-- Backfill legacy tasks into tasks_v2 where a tenant & project can be resolved.
INSERT OR IGNORE INTO projects(name, workspace_id)
SELECT '未归档', w.id
FROM workspaces w
WHERE EXISTS (
    SELECT 1 FROM tasks t
    JOIN users u ON u.id = t.user_id
    JOIN workspaces uw ON uw.tenant_id = u.tenant_id
    WHERE uw.id = w.id AND t.project_id IS NULL
)
AND NOT EXISTS (
    SELECT 1 FROM projects p WHERE p.workspace_id = w.id AND p.name = '未归档'
);

INSERT OR IGNORE INTO tasks_v2(
    id, tenant_id, project_id, installation_id, created_by_user_id, requested_by,
    title, goal, state, created_at, updated_at, legacy_task_ref
)
SELECT
    'tsk_legacy_' || lower(hex(randomblob(12))),
    u.tenant_id,
    COALESCE(
        t.project_id,
        (SELECT p.id FROM projects p JOIN workspaces w ON w.id = p.workspace_id WHERE w.tenant_id = u.tenant_id AND p.name = '未归档' LIMIT 1)
    ),
    t.agent_id,
    t.user_id,
    t.user_id,
    substr(t.task_id, 1, 256),
    '',
    CASE
        WHEN EXISTS (SELECT 1 FROM task_runs r WHERE r.user_id = t.user_id AND r.task_id = t.task_id AND r.state = 'executing') THEN 'running'
        WHEN EXISTS (SELECT 1 FROM task_runs r WHERE r.user_id = t.user_id AND r.task_id = t.task_id AND r.ended_at IS NULL) THEN 'dispatching'
        WHEN EXISTS (SELECT 1 FROM task_runs r WHERE r.user_id = t.user_id AND r.task_id = t.task_id) THEN 'delivered'
        ELSE 'queued'
    END,
    unixepoch(),
    unixepoch(),
    t.task_id
FROM tasks t
JOIN users u ON u.id = t.user_id
WHERE COALESCE(
    t.project_id,
    (SELECT p.id FROM projects p JOIN workspaces w ON w.id = p.workspace_id WHERE w.tenant_id = u.tenant_id AND p.name = '未归档' LIMIT 1)
) IS NOT NULL;

UPDATE task_runs
SET v2_task_id = (
    SELECT tv.id FROM tasks_v2 tv
    JOIN users u ON u.tenant_id = tv.tenant_id
    WHERE u.id = task_runs.user_id AND tv.legacy_task_ref = task_runs.task_id
)
WHERE v2_task_id IS NULL;
