CREATE TRIGGER single_user_ip BEFORE INSERT ON tenant_networks
WHEN NEW.prefix_len <> 32
BEGIN SELECT RAISE(ABORT,'one IPv4 address per user'); END;

CREATE TABLE instance_ports (
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    protocol TEXT NOT NULL CHECK(protocol IN ('tcp','udp')),
    port INTEGER NOT NULL CHECK(port BETWEEN 1 AND 65535),
    instance_id TEXT NOT NULL REFERENCES agent_instances(id) ON DELETE CASCADE,
    PRIMARY KEY(tenant_id,protocol,port)
) STRICT;
CREATE INDEX ports_by_instance ON instance_ports(instance_id);
CREATE TRIGGER port_owner BEFORE INSERT ON instance_ports
WHEN NOT EXISTS (SELECT 1 FROM user_instances WHERE instance_id=NEW.instance_id
    AND tenant_id=NEW.tenant_id AND state='preparing')
BEGIN SELECT RAISE(ABORT,'invalid port owner'); END;
CREATE TRIGGER release_instance_ports AFTER UPDATE OF state ON agent_instances
WHEN NEW.state IN ('stopped','failed')
BEGIN DELETE FROM instance_ports WHERE instance_id=NEW.id; END;

CREATE TRIGGER run_owner BEFORE INSERT ON task_runs
WHEN NOT EXISTS (SELECT 1 FROM user_instances i JOIN tasks t
    ON t.user_id=i.user_id AND t.agent_id=i.user_agent_id AND t.project_id IS i.project_id
    WHERE i.instance_id=NEW.instance_id AND i.user_id=NEW.user_id
      AND t.task_id=NEW.task_id AND i.revision_id=NEW.revision_id)
BEGIN SELECT RAISE(ABORT,'run does not belong to instance owner'); END;
CREATE TRIGGER immutable_run_scope BEFORE UPDATE OF user_id,task_id,instance_id,revision_id ON task_runs
BEGIN SELECT RAISE(ABORT,'immutable run scope'); END;
