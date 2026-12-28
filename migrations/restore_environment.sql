-- The baseline emits completion events on UPDATE only. Restore original events verbatim.
UPDATE node_meta SET (node_id,draining,updated_at) = (SELECT * FROM saved_node);
INSERT INTO local_workspaces SELECT * FROM saved_workspaces;
INSERT INTO local_tenant_networks(tenant_id,network_address,max_instances,max_cpu_percent,max_memory_bytes,updated_at) SELECT * FROM saved_networks;
INSERT INTO revision_cache SELECT * FROM saved_revisions;
INSERT INTO instances SELECT * FROM saved_instances;
INSERT INTO executions SELECT * FROM saved_runs;
INSERT INTO run_event_outbox SELECT * FROM saved_events;
DROP TABLE saved_node;
DROP TABLE saved_workspaces;
DROP TABLE saved_networks;
DROP TABLE saved_revisions;
DROP TABLE saved_instances;
DROP TABLE saved_runs;
DROP TABLE saved_events;
