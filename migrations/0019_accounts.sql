-- ADR 0010: Accounts, tenant membership, identities, service principals, audit log, outbox, idempotency.
-- Keeps users.tenant_id and tenants.owner_user_id as compatibility columns for existing SQL views.

DROP TRIGGER IF EXISTS register_personal_user;
DROP TRIGGER IF EXISTS assign_default_role;

ALTER TABLE users ADD COLUMN handle TEXT;
ALTER TABLE users ADD COLUMN display_name TEXT;
ALTER TABLE users ADD COLUMN email TEXT;
ALTER TABLE users ADD COLUMN status TEXT NOT NULL DEFAULT 'active'
    CHECK(status IN ('active','suspended','deleted'));
ALTER TABLE users ADD COLUMN purge_state TEXT
    CHECK(purge_state IS NULL OR purge_state IN ('pending','running','done'));
ALTER TABLE users ADD COLUMN created_at INTEGER NOT NULL DEFAULT 0;
ALTER TABLE users ADD COLUMN updated_at INTEGER NOT NULL DEFAULT 0;
ALTER TABLE users ADD COLUMN suspended_at INTEGER;
ALTER TABLE users ADD COLUMN deleted_at INTEGER;

UPDATE users
SET handle = id,
    display_name = id,
    created_at = unixepoch(),
    updated_at = unixepoch()
WHERE handle IS NULL;

CREATE UNIQUE INDEX users_handle_unique ON users(handle) WHERE handle IS NOT NULL;

ALTER TABLE tenants ADD COLUMN kind TEXT NOT NULL DEFAULT 'personal'
    CHECK(kind IN ('personal','team'));
ALTER TABLE tenants ADD COLUMN display_name TEXT;
ALTER TABLE tenants ADD COLUMN status TEXT NOT NULL DEFAULT 'active'
    CHECK(status IN ('active','suspended','deleted'));
ALTER TABLE tenants ADD COLUMN created_at INTEGER NOT NULL DEFAULT 0;

UPDATE tenants
SET display_name = owner_user_id,
    created_at = unixepoch()
WHERE display_name IS NULL;

CREATE TABLE tenant_members (
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    user_id TEXT NOT NULL REFERENCES users(id),
    role TEXT NOT NULL CHECK(role IN ('owner','admin','member','viewer')),
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    PRIMARY KEY(tenant_id, user_id)
);

INSERT OR IGNORE INTO tenant_members(tenant_id, user_id, role)
SELECT id, owner_user_id, 'owner' FROM tenants;

-- Remove obsolete default 'user' role rows; platform roles are strictly 'admin' and 'developer'.
DELETE FROM user_roles WHERE role = 'user';

CREATE TABLE user_identities (
    id TEXT PRIMARY KEY NOT NULL,
    user_id TEXT NOT NULL REFERENCES users(id),
    issuer TEXT NOT NULL,
    subject TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    last_seen_at INTEGER NOT NULL DEFAULT (unixepoch()),
    UNIQUE(issuer, subject)
);

CREATE TABLE service_principals (
    id TEXT PRIMARY KEY NOT NULL,
    allowed_scopes TEXT NOT NULL DEFAULT '[]',
    credential_hash BLOB,
    status TEXT NOT NULL DEFAULT 'active' CHECK(status IN ('active','suspended','deleted')),
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE TABLE audit_log (
    id TEXT PRIMARY KEY NOT NULL,
    occurred_at INTEGER NOT NULL DEFAULT (unixepoch()),
    actor_type TEXT NOT NULL CHECK(actor_type IN ('user','service','bootstrap')),
    actor_id TEXT NOT NULL,
    on_behalf_of_user_id TEXT REFERENCES users(id),
    tenant_id TEXT REFERENCES tenants(id),
    action TEXT NOT NULL,
    target_type TEXT NOT NULL,
    target_id TEXT NOT NULL,
    request_id TEXT,
    outcome TEXT NOT NULL
);
CREATE INDEX audit_log_occurred ON audit_log(occurred_at DESC, id DESC);
CREATE INDEX audit_log_tenant ON audit_log(tenant_id, occurred_at DESC);

CREATE TABLE account_outbox (
    id TEXT PRIMARY KEY NOT NULL,
    event_type TEXT NOT NULL,
    payload TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    processed_at INTEGER
);

CREATE TABLE idempotency_keys (
    tenant_id TEXT NOT NULL,
    key TEXT NOT NULL CHECK(length(key) BETWEEN 1 AND 128),
    request_hash TEXT NOT NULL,
    response_status INTEGER NOT NULL,
    response_headers TEXT NOT NULL DEFAULT '{}',
    response_body TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    expires_at INTEGER NOT NULL,
    PRIMARY KEY(tenant_id, key)
);
