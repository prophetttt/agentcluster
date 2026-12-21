ALTER TABLE agent_credentials ADD COLUMN delivered_at INTEGER;
ALTER TABLE agent_credentials ADD COLUMN file_removed_at INTEGER;
UPDATE agent_credentials
SET revoked_at = coalesce(revoked_at, unixepoch())
WHERE user_id IS NOT NULL AND delivered_at IS NULL;
CREATE INDEX credential_file_cleanup
ON agent_credentials(revoked_at, expires_at, file_removed_at)
WHERE user_id IS NOT NULL;
