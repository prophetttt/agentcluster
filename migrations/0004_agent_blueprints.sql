CREATE TABLE IF NOT EXISTS database_assets (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL CHECK (kind IN ('sqlite', 'postgres', 'mysql')),
    connection_ref TEXT NOT NULL UNIQUE,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);

CREATE TABLE IF NOT EXISTS agent_blueprints (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    nix_file_name TEXT NOT NULL,
    nix_source TEXT NOT NULL,
    stream_loop_engine TEXT NOT NULL,
    llm_source_id TEXT REFERENCES provider_profiles(id) ON DELETE RESTRICT,
    network_mode TEXT NOT NULL CHECK (network_mode IN ('host', 'bridge')),
    filesystem_mode TEXT NOT NULL CHECK (filesystem_mode IN ('isolated', 'read-only', 'read-write')),
    filesystem_ref TEXT,
    database_asset_id INTEGER REFERENCES database_assets(id) ON DELETE RESTRICT,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX IF NOT EXISTS idx_agent_blueprints_source ON agent_blueprints(llm_source_id);
CREATE INDEX IF NOT EXISTS idx_agent_blueprints_asset ON agent_blueprints(database_asset_id);
