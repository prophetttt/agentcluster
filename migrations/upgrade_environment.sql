-- Only called for a database previously marked as an environment node.
-- Abort before changing any tables if there is data owned by another service.
CREATE TEMP TABLE environment_guard (
    safe INTEGER CONSTRAINT incompatible_node_use_a_new_database CHECK (safe = 1)
);
INSERT INTO environment_guard SELECT NOT (
    EXISTS(SELECT 1 FROM codex_sessions)
    OR EXISTS(SELECT 1 FROM llm_credentials)
    OR EXISTS(SELECT 1 FROM personal_blueprints)
    OR EXISTS(SELECT 1 FROM archived_listeners)
    OR EXISTS(SELECT 1 FROM archived_listener_events)
    OR EXISTS(SELECT 1 FROM instance_ports)
    OR EXISTS(SELECT 1 FROM revision_cache WHERE engine_type <> 'environment')
    OR EXISTS(SELECT 1 FROM executions WHERE session_id IS NOT NULL OR turn_goal IS NOT NULL
        OR turn_model IS NOT NULL OR turn_status IS NOT NULL OR token_jti IS NOT NULL
        OR output IS NOT NULL OR error IS NOT NULL)
);
DROP TABLE environment_guard;

-- Snapshot only operational columns, never provider settings or untrusted source.
CREATE TEMP TABLE saved_node AS SELECT node_id,draining,updated_at FROM node_meta;
CREATE TEMP TABLE saved_workspaces AS SELECT * FROM local_workspaces;
CREATE TEMP TABLE saved_networks AS SELECT tenant_id,network_address,max_instances,max_cpu_percent,max_memory_bytes,updated_at FROM local_tenant_networks;
CREATE TEMP TABLE saved_revisions AS SELECT revision_id,package_hash,system_path,created_at,last_used_at FROM revision_cache;
CREATE TEMP TABLE saved_instances AS SELECT instance_id,tenant_id,workspace_id,storage_key,pool_key,revision_id,container_name,system_path,assigned_cidr,cpu_percent,memory_bytes,tasks_max,changing,state,failure,started_at,retired_at FROM instances;
CREATE TEMP TABLE saved_runs AS SELECT run_id,instance_id,tenant_id,workspace_id,workspace_epoch,user_id,state,outcome,deadline,created_at,started_at,ended_at,artifacts_json FROM executions;
CREATE TEMP TABLE saved_events AS SELECT * FROM run_event_outbox;

DROP TRIGGER purge_session_history;
DROP TABLE codex_sessions;
DROP TABLE llm_credentials;
DROP TABLE personal_blueprints;
DROP TABLE archived_listener_events;
DROP TABLE archived_listeners;
DROP TABLE run_event_outbox;
DROP TABLE executions;
DROP TABLE instance_ports;
DROP TABLE instances;
DROP TABLE revision_cache;
DROP TABLE local_tenant_networks;
DROP TABLE local_workspaces;
DROP TABLE node_meta;
