ALTER TABLE agent_blueprints ADD COLUMN package_files TEXT;
ALTER TABLE agent_blueprints ADD COLUMN runtime_settings TEXT;
CREATE TABLE blueprint_assets (
    blueprint_id INTEGER NOT NULL REFERENCES agent_blueprints(id) ON DELETE CASCADE,
    asset_id INTEGER NOT NULL REFERENCES database_assets(id) ON DELETE RESTRICT,
    PRIMARY KEY (blueprint_id, asset_id)
);
