-- Rebuild the parent in one transaction, keeping every referenced ID.
PRAGMA defer_foreign_keys=ON;
CREATE TEMP TABLE previous_installations AS SELECT * FROM user_agents;
DROP TABLE user_agents;
CREATE UNIQUE INDEX revision_identity ON blueprint_revisions(blueprint_key,id);
CREATE TABLE user_agents (
    id TEXT PRIMARY KEY NOT NULL DEFAULT ('bp-agent-' || lower(hex(randomblob(16)))),
    tenant_id TEXT NOT NULL REFERENCES tenants(id),
    blueprint_key TEXT NOT NULL,
    installed_revision_id INTEGER,
    display_name TEXT NOT NULL CHECK(length(trim(display_name)) BETWEEN 1 AND 128),
    installed_at INTEGER NOT NULL DEFAULT (unixepoch()),
    status TEXT NOT NULL DEFAULT 'active' CHECK(status IN ('active','removed')),
    runtime_mode TEXT NOT NULL DEFAULT 'on_demand' CHECK(runtime_mode IN ('on_demand','resident')),
    desired_state TEXT NOT NULL DEFAULT 'stopped' CHECK(desired_state IN ('running','stopped')
          AND (desired_state='stopped' OR runtime_mode='resident')),
    runtime_overrides TEXT NOT NULL DEFAULT '{}',
    config_revision INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER,
    CHECK(status='removed' OR installed_revision_id IS NOT NULL),
    FOREIGN KEY(blueprint_key,installed_revision_id) REFERENCES blueprint_revisions(blueprint_key,id)
);
INSERT INTO user_agents(id,tenant_id,blueprint_key,installed_revision_id,display_name,status,
    runtime_mode,desired_state,runtime_overrides,config_revision,updated_at)
SELECT a.id,a.tenant_id,a.blueprint_key,
    (SELECT max(id) FROM blueprint_revisions WHERE blueprint_key=a.blueprint_key),
    coalesce(nullif(trim(substr(b.name,1,128)),''),a.id),
    CASE WHEN b.id IS NULL OR NOT EXISTS (SELECT 1 FROM blueprint_revisions WHERE blueprint_key=a.blueprint_key)
        THEN 'removed' ELSE 'active' END,
    a.runtime_mode,a.desired_state,a.runtime_overrides,a.config_revision,a.updated_at
FROM previous_installations a LEFT JOIN agent_blueprints b ON b.agent_key=a.blueprint_key;
DROP TABLE previous_installations;
CREATE INDEX installed_by_user ON user_agents(tenant_id,status,blueprint_key);
CREATE INDEX installed_by_blueprint ON user_agents(blueprint_key,status);
CREATE TRIGGER immutable_installation BEFORE UPDATE OF id,tenant_id,blueprint_key ON user_agents
BEGIN SELECT RAISE(ABORT,'immutable installation identity'); END;

CREATE TABLE roles (name TEXT PRIMARY KEY NOT NULL);
INSERT INTO roles VALUES ('user'),('developer'),('admin');
CREATE TABLE permissions (name TEXT PRIMARY KEY NOT NULL);
INSERT INTO permissions VALUES ('manage_own_installations'),('publish_own_blueprints'),('manage_platform');
CREATE TABLE role_permissions (
    role TEXT NOT NULL REFERENCES roles(name), permission TEXT NOT NULL REFERENCES permissions(name),
    PRIMARY KEY(role,permission)
);
INSERT INTO role_permissions VALUES ('user','manage_own_installations'),
    ('developer','publish_own_blueprints'),('admin','manage_platform');
CREATE TABLE user_roles (
    user_id TEXT NOT NULL REFERENCES users(id),role TEXT NOT NULL REFERENCES roles(name),
    PRIMARY KEY(user_id,role)
);
INSERT INTO user_roles SELECT id,'user' FROM users;
CREATE TRIGGER assign_default_role AFTER INSERT ON users
BEGIN INSERT INTO user_roles VALUES (NEW.id,'user'); END;
CREATE TABLE installation_events (
    id INTEGER PRIMARY KEY, user_agent_id TEXT NOT NULL REFERENCES user_agents(id),
    action TEXT NOT NULL CHECK(action IN ('install','upgrade','configure','remove')),
    revision_id INTEGER NOT NULL REFERENCES blueprint_revisions(id),
    config_revision INTEGER NOT NULL, created_at INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE TRIGGER installation_created AFTER INSERT ON user_agents WHEN NEW.status='active'
BEGIN INSERT INTO installation_events(user_agent_id,action,revision_id,config_revision)
VALUES(NEW.id,'install',NEW.installed_revision_id,NEW.config_revision); END;
CREATE TRIGGER installation_changed AFTER UPDATE ON user_agents
WHEN OLD.status<>NEW.status OR OLD.installed_revision_id IS NOT NEW.installed_revision_id
    OR OLD.config_revision<>NEW.config_revision
BEGIN INSERT INTO installation_events(user_agent_id,action,revision_id,config_revision)
VALUES(NEW.id,CASE WHEN NEW.status='removed' THEN 'remove' WHEN OLD.installed_revision_id<>NEW.installed_revision_id
    THEN 'upgrade' ELSE 'configure' END,NEW.installed_revision_id,NEW.config_revision); END;
