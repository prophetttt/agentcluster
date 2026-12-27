-- Recorded together with the terminal outcome. Older runs have no recorded manifest.
ALTER TABLE executions ADD COLUMN artifacts_json TEXT NOT NULL DEFAULT '[]'
    CHECK (json_type(artifacts_json) = 'array' AND (artifacts_json = '[]' OR outcome IS 'succeeded'));
