//! User settings are overlays on an immutable blueprint, never edits to it.
use crate::{credentials::Failure, revisions, source_store::valid_id};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

#[derive(Default, Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Overrides {
    pub ports: BTreeMap<String, u16>,
    pub environment: BTreeMap<String, String>,
    pub source_ref: Option<String>,
    pub model: Option<String>,
    pub idle_timeout_seconds: Option<u32>,
    pub destroy_on_idle: Option<bool>,
}
#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Edit {
    pub blueprint_revision: i64,
    pub config_revision: i64,
    pub overrides: Overrides,
}
#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct Deployment {
    pub blueprint_revision: i64,
    pub config_revision: i64,
    pub overrides: Overrides,
    pub defaults: Value,
    pub effective: Value,
}

pub(crate) fn load(db: &Connection, user: &str, key: &str) -> Result<(i64, Overrides), Failure> {
    let row:Option<(i64,String)>=db.query_row(
        "SELECT a.config_revision,a.runtime_overrides FROM user_agents a JOIN users u ON u.tenant_id=a.tenant_id
        WHERE u.id=? AND a.id=? AND a.status='active'",params![user,key],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    match row {
        Some((version, raw)) => Ok((
            version,
            serde_json::from_str(&raw).map_err(|_| Failure::Storage)?,
        )),
        None => Err(Failure::Conflict),
    }
}

pub(crate) fn resolve(defaults: &Value, o: &Overrides) -> Result<Value, Failure> {
    let mut settings = defaults.clone();
    for (key, value) in &o.environment {
        if !defaults["environment"]
            .get(key)
            .is_some_and(Value::is_string)
            || value.contains(['\0', '\r', '\n'])
            || value.len() > 4096
        {
            return Err(Failure::Invalid);
        }
        settings["environment"][key] = value.clone().into();
    }
    let mut remaining = o.ports.clone();
    let mut listeners = HashSet::new();

    if let Some(ports) = settings.pointer_mut("/network/ports") {
        for p in ports.as_array_mut().ok_or(Failure::Invalid)? {
            if let Some(port) = p["name"].as_str().and_then(|name| remaining.remove(name)) {
                if p["editable"] != true || port == 0 || !p["environment"].is_string() {
                    return Err(Failure::Invalid);
                }
                p["container"] = port.into();
            }
            let port = p["container"]
                .as_u64()
                .filter(|v| (1..=65535).contains(v))
                .ok_or(Failure::Invalid)?;
            if !listeners.insert((p["protocol"].clone(), port)) {
                return Err(Failure::Conflict);
            }
        }
    }
    if !remaining.is_empty() {
        return Err(Failure::Invalid);
    }

    if let Some(s) = &o.source_ref {
        if !valid_id(s) {
            return Err(Failure::Invalid);
        }
        settings["llm"]["sourceRef"] = s.clone().into();
    }
    if let Some(s) = &o.model {
        if s.trim().is_empty() || s.len() > 128 || s.chars().any(char::is_control) {
            return Err(Failure::Invalid);
        }
        settings["llm"]["model"] = s.clone().into();
    }
    if let Some(s) = o.idle_timeout_seconds {
        settings["instancePolicy"]["idleTimeoutSeconds"] = s.into()
    }
    if let Some(s) = o.destroy_on_idle {
        settings["instancePolicy"]["destroyOnIdle"] = s.into()
    }
    Ok(settings)
}

pub(crate) fn profile(
    db: &Connection,
    revision: &revisions::Revision,
    o: &Overrides,
) -> Result<String, Failure> {
    let id = o
        .source_ref
        .as_ref()
        .map(|s| format!("source:{s}"))
        .or_else(|| revision.source.clone())
        .ok_or(Failure::Conflict)?;
    let active: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM provider_profiles WHERE id=? AND status='active')",
        [&id],
        |r| r.get(0),
    )?;
    if !active {
        return Err(Failure::Conflict);
    }
    Ok(id)
}

pub(crate) fn check_replacement(
    db: &Connection,
    agent: &str,
    effective: &Value,
) -> Result<(), Failure> {
    let legacy:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM agent_instances WHERE user_agent_id=? AND state IN ('preparing','running') AND workspace_key IS NULL)",[&agent],|r|r.get(0))?;
    if legacy {
        return Err(Failure::Conflict);
    }
    for p in effective["network"]["ports"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let taken:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM instance_ports p JOIN agent_instances i ON i.id=p.instance_id
                        WHERE p.tenant_id=(SELECT tenant_id FROM user_agents WHERE id=?) AND p.protocol=? AND p.port=? AND i.user_agent_id<>?)",
                        params![agent,p["protocol"].as_str(),p["container"].as_u64(),agent],|r|r.get(0))?;
        if taken {
            return Err(Failure::Conflict);
        }
    }
    Ok(())
}

pub fn configure(
    db: &mut Connection,
    user: &str,
    id: &str,
    edit: Option<Edit>,
) -> Result<Deployment, Failure> {
    if !valid_id(user) {
        return Err(Failure::Invalid);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let rev = revisions::installed(&tx, user, id)?.ok_or(Failure::Conflict)?;
    let (mut version, mut overrides) = load(&tx, user, id)?;
    let defaults: Value = serde_json::from_str(&rev.settings).map_err(|_| Failure::Storage)?;
    if let Some(mut edit) = edit {
        if edit.blueprint_revision != rev.revision_id || edit.config_revision != version {
            return Err(Failure::Conflict);
        }
        let effective = resolve(&defaults, &edit.overrides)?;
        // Values equal to the blueprint inherit future defaults. A redundant
        // save must not silently pin a setting without a version change.
        edit.overrides.ports.retain(|key, value| {
            !defaults["network"]["ports"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|p| p["name"] == *key && p["container"] == *value)
        });
        edit.overrides
            .environment
            .retain(|key, value| defaults["environment"][key] != *value);
        if defaults["llm"]["sourceRef"].as_str() == edit.overrides.source_ref.as_deref() {
            edit.overrides.source_ref = None
        }
        if defaults["llm"]["model"].as_str() == edit.overrides.model.as_deref() {
            edit.overrides.model = None
        }
        if defaults["instancePolicy"]["idleTimeoutSeconds"].as_u64()
            == edit.overrides.idle_timeout_seconds.map(u64::from)
        {
            edit.overrides.idle_timeout_seconds = None
        }
        if defaults["instancePolicy"]["destroyOnIdle"].as_bool() == edit.overrides.destroy_on_idle {
            edit.overrides.destroy_on_idle = None
        }

        if edit.overrides.source_ref.is_some() {
            profile(&tx, &rev, &edit.overrides)?;
        }
        if overrides != edit.overrides {
            let changed = resolve(&defaults, &overrides).ok().as_ref() != Some(&effective);
            if changed {
                check_replacement(&tx, id, &effective)?;
                version += 1;
            }
            overrides = edit.overrides;
            tx.execute("UPDATE user_agents SET runtime_overrides=?,config_revision=?,updated_at=unixepoch() WHERE id=?",
                params![serde_json::to_string(&overrides).map_err(|_|Failure::Storage)?,version,id])?;
            if changed {
                crate::scheduler::reap(&tx)?;
            }
        }
    }
    let effective = resolve(&defaults, &overrides)?;
    tx.commit()?;
    Ok(Deployment {
        blueprint_revision: rev.revision_id,
        config_revision: version,
        overrides,
        defaults,
        effective,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{scheduler, source_store};
    use serde_json::json;

    #[test]
    fn edits_are_scoped_versioned_and_drain_only_after_exit() {
        let path = std::env::temp_dir().join(format!("ac-deploy-{}.sqlite", std::process::id()));
        for id in ["test", "other"] {
            source_store::save(
                &path,
                source_store::SourceInput {
                    id: id.into(),
                    name: id.into(),
                    protocol: "openai-responses".into(),
                    upstream_base: "https://example.org/v1".into(),
                    provider_key: None,
                },
            )
            .unwrap();
        }
        let mut db = Connection::open(&path).unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        let add = |name: &str, port: u16| {
            let settings = json!({"llm":{"sourceRef":"test"},"network":{"ports":[{"name":"web","protocol":"tcp","editable":true,"environment":"PORT","container":port}]},"environment":{"MODE":"dev"}});
            db.execute("INSERT INTO agent_blueprints(name,nix_file_name,nix_source,stream_loop_engine,llm_source_id,network_mode,filesystem_mode,package_files,runtime_settings,instance_policy)
            VALUES (?1,'agent.nix','{}','codex','source:test','bridge','isolated','{}',?2,?3)",params![name,settings.to_string(),r#"{"destroyOnIdle":false}"#]).unwrap();
            let id = db.last_insert_rowid();
            (id, revisions::publish(&db, id).unwrap())
        };
        let (web, rev) = add("web", 8080);
        let (api, _) = add("api", 9000);
        let ids = crate::installations::fixtures(&mut db, &["alice", "bob"], &[web, api]);
        let prepare = |db: &mut Connection, user: &str, blueprint_id, task: &str| {
            scheduler::prepare(
                db,
                &scheduler::Start {
                    user_agent_id: ids[&(user.into(), blueprint_id)].clone(),
                    user_id: user.into(),
                    project_id: None,
                    task_id: task.into(),
                    ttl_seconds: 3600,
                },
                Some("10.247.0.128/25"),
            )
            .unwrap()
        };
        let alice = prepare(&mut db, "alice", web, "web");
        let bob = prepare(&mut db, "bob", web, "web");
        let other = prepare(&mut db, "alice", api, "api");
        assert_eq!(alice.workspace_key, other.workspace_key);
        assert_ne!(alice.workspace_key, bob.workspace_key);
        for p in [&alice, &bob] {
            scheduler::ready(&db, &p.instance_id, &p.container_name, "/nix/store/test").unwrap();
        }
        scheduler::abort_reservation(&db, &bob.run_id).unwrap();
        let lease = scheduler::start(&mut db, &alice.run_id, 60).unwrap();
        scheduler::delivered(&db, lease.credential.id).unwrap();
        scheduler::mark_executing(&db, &alice.run_id).unwrap();
        let update = |db: &mut Connection, config_revision, port| {
            configure(
                db,
                "alice",
                &ids[&("alice".into(), web)],
                Some(Edit {
                    blueprint_revision: rev,
                    config_revision,
                    overrides: Overrides {
                        ports: [("web".into(), port)].into(),
                        source_ref: Some("other".into()),
                        model: Some("new".into()),
                        environment: [("MODE".into(), "prod".into())].into(),
                        ..Default::default()
                    },
                }),
            )
        };
        assert!(matches!(update(&mut db, 0, 9000), Err(Failure::Conflict)));
        assert!(matches!(update(&mut db, 0, 0), Err(Failure::Invalid)));
        assert_eq!(update(&mut db, 0, 8081).unwrap().config_revision, 1);
        assert!(matches!(update(&mut db, 0, 8082), Err(Failure::Conflict)));
        assert!(scheduler::retired_containers(&db).unwrap().is_empty());
        assert_eq!(
            configure(&mut db, "bob", &ids[&("bob".into(), web)], None)
                .unwrap()
                .config_revision,
            0
        );
        scheduler::stopped_after_exit(&mut db, &alice.run_id).unwrap();
        scheduler::reap(&db).unwrap();
        assert_eq!(
            scheduler::retired_containers(&db).unwrap(),
            vec![(alice.instance_id.clone(), alice.container_name.clone())]
        );
        scheduler::stopped(&db, &alice.instance_id).unwrap();
        drop(db);
        let mut db = Connection::open(&path).unwrap();
        let next = prepare(&mut db, "alice", web, "next");
        assert_eq!(next.workspace_key, alice.workspace_key);
        let v: Value = serde_json::from_str(&next.settings).unwrap();
        assert_eq!(v["environment"]["MODE"], "prod");
        assert_eq!(v["llm"]["model"], "new");
        assert_eq!(
            db.query_row(
                "SELECT port FROM instance_ports WHERE instance_id=?",
                [&next.instance_id],
                |r| r.get::<_, u16>(0)
            )
            .unwrap(),
            8081
        );
        scheduler::ready(
            &db,
            &next.instance_id,
            &next.container_name,
            "/nix/store/test",
        )
        .unwrap();
        scheduler::start(&mut db, &next.run_id, 60).unwrap();
        assert_eq!(
            db.query_row(
                "SELECT profile_id FROM agent_credentials WHERE run_id=?",
                [&next.run_id],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "source:other"
        );
        db.execute(
            "UPDATE task_runs SET state='ended',ended_at=unixepoch() WHERE run_id=?",
            [&next.run_id],
        )
        .unwrap();
        assert_eq!(update(&mut db, 1, 8081).unwrap().config_revision, 1);
        assert!(scheduler::retired_containers(&db).unwrap().is_empty());
        update(&mut db, 1, 8082).unwrap();
        assert_eq!(
            scheduler::retired_containers(&db).unwrap()[0].0,
            next.instance_id
        );
        update(&mut db, 2, 9001).unwrap();
        let building = prepare(&mut db, "alice", web, "building");
        update(&mut db, 3, 9002).unwrap();
        scheduler::ready(
            &db,
            &building.instance_id,
            &building.container_name,
            "/nix/store/test",
        )
        .unwrap();
        assert!(matches!(
            scheduler::start(&mut db, &building.run_id, 60),
            Err(Failure::Conflict)
        ));
        scheduler::abort_reservation(&db, &building.run_id).unwrap();
        scheduler::reap(&db).unwrap();
        assert!(
            scheduler::retired_containers(&db)
                .unwrap()
                .iter()
                .any(|(id, _)| id == &building.instance_id)
        );
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
}
