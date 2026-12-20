CREATE TABLE agent_instances (
    id TEXT PRIMARY KEY NOT NULL,
    agent_id TEXT NOT NULL REFERENCES gateway_agents(id)
);
CREATE TABLE agent_credentials (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    instance_id TEXT NOT NULL REFERENCES agent_instances(id),
    token_hash BLOB NOT NULL UNIQUE,
    profile_id TEXT REFERENCES provider_profiles(id),
    task_id TEXT,
    run_id TEXT,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    expires_at INTEGER NOT NULL,
    revoked_at INTEGER,
    last_used_at INTEGER
);
UPDATE api_configs SET client_token = '';
