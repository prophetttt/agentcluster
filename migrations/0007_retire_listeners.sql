-- Old binaries must release live containers before their supervisor is removed.
CREATE TEMP TABLE retirement_guard (active INTEGER);
CREATE TEMP TRIGGER require_stopped BEFORE INSERT ON retirement_guard
WHEN NEW.active <> 0 BEGIN
    SELECT RAISE(ABORT, 'Stop resident listeners with the previous runtime before upgrading (ADR 0014 section 5)');
END;
INSERT INTO retirement_guard SELECT
    EXISTS(SELECT 1 FROM instances WHERE kind = 'listener' AND state IN ('preparing','running'))
    OR EXISTS(SELECT 1 FROM listeners WHERE state NOT IN ('stopped','expired','failed'));
DROP TABLE retirement_guard;

-- Keep historical events and cursor information for offline reconciliation,
-- without live references to workspaces, revisions or inline credentials.
CREATE TABLE archived_listener_events AS SELECT * FROM listener_event_outbox;
CREATE TABLE archived_listeners AS
    SELECT listener_id, tenant_id, trigger_id, revision, generation, instance_id,
           workspace_id, workspace_epoch, revision_id, listener_key, credential_ref,
           resume_cursor, state, updated_at
    FROM listeners;
DROP TABLE listener_event_outbox;
DROP TABLE listeners;
ALTER TABLE instances DROP COLUMN kind;
