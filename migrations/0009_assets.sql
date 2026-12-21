CREATE TABLE assets (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL,
    resource_ref TEXT NOT NULL UNIQUE,
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
INSERT INTO assets(id,name,kind,resource_ref)
SELECT id,name,kind,connection_ref FROM database_assets;

CREATE TABLE blueprint_asset_requirements (
    blueprint_id INTEGER NOT NULL REFERENCES agent_blueprints(id) ON DELETE CASCADE,
    asset_id INTEGER NOT NULL REFERENCES assets(id) ON DELETE RESTRICT,
    role TEXT NOT NULL CHECK (role IN ('database','directory','secret')),
    access TEXT NOT NULL CHECK (access IN ('read-only','read-write')),
    PRIMARY KEY (blueprint_id,asset_id,role)
);
CREATE TABLE instance_asset_grants (
    instance_id TEXT NOT NULL REFERENCES agent_instances(id) ON DELETE CASCADE,
    asset_id INTEGER NOT NULL REFERENCES assets(id) ON DELETE RESTRICT,
    role TEXT NOT NULL,
    access TEXT NOT NULL,
    granted_at INTEGER NOT NULL DEFAULT (unixepoch()),
    revoked_at INTEGER,
    PRIMARY KEY (instance_id,asset_id,role)
);
INSERT INTO blueprint_asset_requirements(blueprint_id,asset_id,role,access)
SELECT blueprint_id,asset_id,'database','read-only' FROM blueprint_assets;
DROP TABLE blueprint_assets;
DROP INDEX idx_agent_blueprints_asset;
ALTER TABLE agent_blueprints DROP COLUMN database_asset_id;
DROP TABLE database_assets;
