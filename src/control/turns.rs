use super::*;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Turn {
    goal: String,
    model: Option<String>,
}

#[derive(Clone)]
pub(super) struct Job {
    run: String,
    name: String,
    credential: i64,
}

fn internal(_: impl std::fmt::Display) -> StatusCode {
    StatusCode::INTERNAL_SERVER_ERROR
}

pub(super) async fn submit(
    State(state): State<Arc<Control>>,
    RoutePath(run): RoutePath<String>,
    headers: HeaderMap,
    Json(input): Json<Turn>,
) -> Result<StatusCode, StatusCode> {
    authorized(&headers, &state, true)?;
    let user = project_user(&headers)?;
    if input.goal.trim().is_empty() || input.goal.len() > 128 * 1024 {
        return Err(StatusCode::BAD_REQUEST);
    }
    let (job, model) = {
        let mut db = state.db.lock().map_err(internal)?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(internal)?;
        let (name,credential,package,settings,protocol):(String,i64,String,String,String)=tx.query_row(
            "SELECT i.container_name,c.id,b.package_files,i.runtime_snapshot,p.protocol FROM task_runs r
             JOIN agent_instances i ON i.id=r.instance_id
             JOIN blueprint_revisions b ON b.id=r.revision_id
             JOIN agent_credentials c ON c.run_id=r.run_id AND c.instance_id=i.id AND c.user_id=r.user_id
             JOIN provider_profiles p ON p.id=c.profile_id
             WHERE r.run_id=? AND r.user_id=? AND i.node_id='local' AND i.state='running'
             AND i.retired_at IS NULL AND c.revoked_at IS NULL AND c.delivered_at IS NOT NULL
             AND c.expires_at>unixepoch() AND p.status='active'",
             params![run,user],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))
             .optional().map_err(internal)?.ok_or(StatusCode::NOT_FOUND)?;
        let engine = serde_json::from_str::<Package>(&package)
            .map_err(internal)?
            .preview()
            .map_err(internal)?
            .build
            .engine;
        if protocol != "openai-responses"
            || engine.r#type != "codex"
            || engine.executable != "codex"
        {
            return Err(StatusCode::UNPROCESSABLE_ENTITY);
        }
        let settings: Settings = serde_json::from_str(&settings).map_err(internal)?;
        let model = settings
            .llm
            .model
            .or(input.model)
            .filter(|m| !m.trim().is_empty() && m.len() <= 128 && !m.chars().any(char::is_control))
            .ok_or(StatusCode::BAD_REQUEST)?;
        scheduler::mark_executing(&tx, &run).map_err(|_| StatusCode::CONFLICT)?;
        tx.execute(
            "INSERT INTO codex_turns(run_id,status) VALUES (?,'running')",
            [&run],
        )
        .map_err(internal)?;
        tx.commit().map_err(internal)?;
        (
            Job {
                run,
                name,
                credential,
            },
            model,
        )
    };
    tokio::spawn(async move {
        let result = execute(&state, &job, &model, &input.goal).await;
        finish(state, job, result).await;
    });
    Ok(StatusCode::ACCEPTED)
}

pub(super) async fn result(
    State(state): State<Arc<Control>>,
    RoutePath(run): RoutePath<String>,
    headers: HeaderMap,
) -> Result<impl axum::response::IntoResponse, StatusCode> {
    authorized(&headers, &state, false)?;
    let user = project_user(&headers)?;
    let db = state.db.lock().map_err(internal)?;
    let data:Value=db.query_row("SELECT t.status,t.output,t.error,r.state FROM codex_turns t
        JOIN task_runs r USING(run_id) WHERE r.run_id=? AND r.user_id=?",params![run,user],
        |r|Ok(json!({"runId":run,"status":r.get::<_,String>(0)?,"output":r.get::<_,Option<String>>(1)?,
        "error":r.get::<_,Option<String>>(2)?,"runState":r.get::<_,String>(3)?})))
        .optional().map_err(internal)?.ok_or(StatusCode::NOT_FOUND)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(data)))
}

type Outcome = Result<String, &'static str>;

fn check(state: &Control, job: &Job) -> Result<(), &'static str> {
    let db = state.db.lock().map_err(|_| "storage")?;
    let (active,valid):(bool,bool)=db.query_row("SELECT r.state='executing' AND c.revoked_at IS NULL,
        min(r.deadline,c.expires_at)>unixepoch() FROM task_runs r JOIN agent_credentials c USING(run_id)
        WHERE r.run_id=? AND c.id=?",params![job.run,job.credential],|r|Ok((r.get(0)?,r.get(1)?))).map_err(|_|"storage")?;
    if !active {
        Err("cancelled")
    } else if !valid {
        Err("expired")
    } else {
        Ok(())
    }
}

async fn execute(state: &Control, job: &Job, model: &str, goal: &str) -> Outcome {
    check(state, job)?;
    let driver = state.runtime.clone();
    let target = job.clone();
    let root = tokio::task::spawn_blocking(move || driver.start_codex(&target.name, &target.run))
        .await
        .map_err(|_| "driver stopped")?
        .map_err(|e| {
            eprintln!("Codex startup failed for {}: {e}", job.run);
            "service start failed"
        })?;
    let path = std::path::PathBuf::from(format!("run/ac-{}/rpc.sock", job.run));
    let turn = crate::codex::execute(&root, &path, "/workspace", model, goal);
    tokio::pin!(turn);
    let mut poll = tokio::time::interval(Duration::from_millis(500));
    let mut probe = tokio::time::interval(Duration::from_secs(2));
    let health = async {
        while root.join(&path).symlink_metadata().is_err() {
            probe.tick().await;
            let driver = state.runtime.clone();
            let target = job.clone();
            if let Ok(Some(reason)) =
                tokio::task::spawn_blocking(move || driver.codex_exit(&target.name, &target.run))
                    .await
            {
                return reason;
            }
        }
        std::future::pending::<&'static str>().await
    };
    tokio::pin!(health);
    loop {
        tokio::select! {
            biased;
            _=poll.tick()=>check(state,job)?,
            reason=&mut health=>return Err(reason),
            result=&mut turn=>return result,
        }
    }
}

// Keep the unique instance reservation until systemd has stopped the whole cgroup.
async fn finish(state: Arc<Control>, job: Job, result: Outcome) {
    let mut stopped = false;
    loop {
        if !stopped {
            let driver = state.runtime.clone();
            let target = job.clone();
            stopped = matches!(
                tokio::task::spawn_blocking(move || driver.stop_codex(&target.name, &target.run))
                    .await,
                Ok(Ok(()))
            );
        }
        if stopped {
            let saved = state
                .db
                .lock()
                .ok()
                .is_some_and(|mut db| save(&mut db, &job, &result).is_ok());
            if saved {
                state.cleanup.notify_one();
                return;
            }
        }
        eprintln!("Retrying Codex cleanup for {}", job.run);
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

fn save(db: &mut Connection, job: &Job, result: &Outcome) -> rusqlite::Result<()> {
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let (cancelled, expired): (bool, bool) = tx.query_row(
        "SELECT state='stopping',deadline<=unixepoch() FROM task_runs WHERE run_id=?",
        [&job.run],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let status = match result {
        Err("interrupted") => "interrupted",
        _ if cancelled => "cancelled",
        _ if expired => "expired",
        Ok(_) => "succeeded",
        Err(_) => "failed",
    };
    tx.execute(
        "UPDATE codex_turns SET status=?,output=?,error=?,finished_at=unixepoch() WHERE run_id=?",
        params![
            status,
            result.as_ref().ok().filter(|_| status == "succeeded"),
            result.as_ref().err(),
            job.run
        ],
    )?;
    scheduler::record_exit(&tx, &job.run)?;
    tx.commit()
}

pub(super) fn recover(state: &Arc<Control>, db: &Connection) -> rusqlite::Result<()> {
    let mut stmt=db.prepare("SELECT r.run_id,i.container_name,c.id FROM codex_turns t JOIN task_runs r USING(run_id)
        JOIN agent_instances i ON i.id=r.instance_id JOIN agent_credentials c ON c.run_id=r.run_id AND c.user_id=r.user_id
        WHERE t.status='running' AND i.node_id='local' AND r.ended_at IS NULL")?;
    let jobs = stmt
        .query_map([], |r| {
            Ok(Job {
                run: r.get(0)?,
                name: r.get(1)?,
                credential: r.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for job in jobs {
        scheduler::cancel(db, job.credential)?;
        tokio::spawn(finish(state.clone(), job, Err("interrupted")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn turn_is_exclusive_and_cancel_waits_for_exit() {
        let path = std::env::temp_dir().join(format!("turn-{}.db", std::process::id()));
        source_store::save(
            &path,
            SourceInput {
                id: "test".into(),
                name: "test".into(),
                protocol: "openai-responses".into(),
                upstream_base: "https://example.invalid/v1".into(),
                provider_key: Some("test".into()),
            },
        )
        .unwrap();
        let mut db = Connection::open(&path).unwrap();
        let package = Package {
            files: [(
                "agent.nix".into(),
                r#"{ pkgs, ... }: {
          schemaVersion = 1;
          metadata = { name = "codex"; version = "1"; };
          engine = { type = "codex"; package = pkgs.codex; executable = "codex"; };
        }"#
                .into(),
            )]
            .into(),
        };
        let settings = package.preview().unwrap().settings;
        db.execute("INSERT INTO agent_blueprints(name,nix_file_name,nix_source,stream_loop_engine,llm_source_id,network_mode,filesystem_mode,instance_policy,package_files,runtime_settings)
        VALUES ('a','agent.nix','{}','codex','source:test','bridge','isolated','{}',?,?)",
        params![serde_json::to_string(&package).unwrap(),serde_json::to_string(&settings).unwrap()]).unwrap();
        let id = db.last_insert_rowid();
        agentcluster::revisions::publish(&db, id).unwrap();
        let input = scheduler::Start {
            user_agent_id: agentcluster::installations::install(
                &mut db,
                "alice",
                agentcluster::installations::Install {
                    blueprint_id: id,
                    display_name: "test".into(),
                    revision_id: None,
                },
            )
            .unwrap()
            .user_agent_id,
            user_id: "alice".into(),
            task_id: "one".into(),
            project_id: None,
            ttl_seconds: 60,
        };
        let pending = scheduler::prepare(&mut db, &input, Some("10.247.0.128/25")).unwrap();
        scheduler::ready(
            &db,
            &pending.instance_id,
            &pending.container_name,
            "/nix/store/test",
        )
        .unwrap();
        let lease = scheduler::start(&mut db, &pending.run_id, 60).unwrap();
        scheduler::delivered(&db, lease.credential.id).unwrap();
        let run = lease.run_id;
        let state = Arc::new(Control {
            cleanup: Default::default(),
            runtime: Arc::new(instance_runtime::LocalNixos),
            db: Mutex::new(db),
            db_path: path.clone(),
            token: "test".into(),
            no_auth_user_id: None,
        });
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "Bearer test".parse().unwrap());
        let request = |headers| {
            submit(
                State(state.clone()),
                RoutePath(run.clone()),
                headers,
                Json(Turn {
                    goal: "hi".into(),
                    model: Some("test".into()),
                }),
            )
        };
        assert_eq!(request(headers.clone()).await, Err(StatusCode::NOT_FOUND));
        headers.insert("x-agentcluster-user", "alice".parse().unwrap());
        // These futures complete synchronously on this single-threaded runtime.
        assert_eq!(request(headers.clone()).await, Ok(StatusCode::ACCEPTED));
        assert_eq!(request(headers).await, Err(StatusCode::CONFLICT));
        let mut db = state.db.lock().unwrap();
        scheduler::cancel(&db, lease.credential.id).unwrap();
        assert!(scheduler::prepare(&mut db, &input, Some("10.247.0.128/25")).is_err());
        let job = Job {
            run: run.clone(),
            name: pending.container_name,
            credential: lease.credential.id,
        };
        save(&mut db, &job, &Ok("late result".into())).unwrap();
        let row: (String, Option<String>) = db
            .query_row(
                "SELECT status,output FROM codex_turns WHERE run_id=?",
                [run],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(row, ("cancelled".into(), None));
        assert!(scheduler::prepare(&mut db, &input, Some("10.247.0.128/25")).is_ok());
        drop(db);
        std::fs::remove_file(path).unwrap();
    }
}
