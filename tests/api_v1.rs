// Integration tests for ADR 0010 / 0011 / 0012 endpoints over real HTTP and SQLite.
use agentcluster::{
    account::{DEFAULT_AUDIENCE, INTERNAL_TOKEN_TTL_SECONDS, ISSUER, InternalClaims, sign_token},
    ids,
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
};

struct Control(Child, std::path::PathBuf);
impl Drop for Control {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = std::fs::remove_dir_all(&self.1);
    }
}

fn spawn_control(name: &str, token: &str, jwt_secret: &str) -> (Control, String) {
    let dir = std::env::temp_dir().join(format!("ac-v1-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_agentcluster"))
        .args(["control", "--host", "127.0.0.1", "--port", "0"])
        .env("AGENTCLUSTER_ADMIN_TOKEN", token)
        .env("AGENTCLUSTER_JWT_SECRET", jwt_secret)
        .env("AGENTCLUSTER_DB", dir.join("test.sqlite"))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut service = Control(child, dir);
    let mut line = String::new();
    let mut log = BufReader::new(service.0.stderr.take().unwrap());
    log.read_line(&mut line).unwrap();
    let addr = line
        .trim()
        .strip_prefix("agentcluster listening on ")
        .expect(&line)
        .to_owned();
    (service, format!("http://{addr}"))
}

fn user_jwt(secret: &str, user_id: &str, roles: Vec<String>, auth_time: Option<i64>) -> String {
    sign_token(
        secret.as_bytes(),
        &InternalClaims {
            iss: ISSUER.into(),
            sub: user_id.into(),
            aud: DEFAULT_AUDIENCE.into(),
            exp: ids::now_secs() + INTERNAL_TOKEN_TTL_SECONDS,
            jti: ids::ulid("jti_"),
            typ: "user".into(),
            act: None,
            scp: vec![],
            roles,
            auth_time,
        },
    )
    .unwrap()
}

#[tokio::test]
async fn accounts_tasks_and_problem_json_flow() {
    let admin_tok = "bootstrap-secret";
    let jwt_sec = "jwt-signing-secret";
    let (_svc, base) = spawn_control("flow", admin_tok, jwt_sec);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // Missing token -> 401 application/problem+json
    let unauth = client.get(format!("{base}/api/v1/me")).send().await.unwrap();
    assert_eq!(unauth.status(), 401);
    assert_eq!(
        unauth
            .headers()
            .get("content-type")
            .unwrap()
            .to_str()
            .unwrap(),
        "application/problem+json"
    );
    assert_eq!(
        unauth.json::<Value>().await.unwrap()["code"],
        "unauthenticated"
    );

    // Admin creates alice and bob
    let alice: Value = client
        .post(format!("{base}/api/v1/admin/users"))
        .bearer_auth(admin_tok)
        .json(&json!({"handle": "alice", "displayName": "Alice"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alice_id = alice["userId"].as_str().unwrap().to_owned();
    assert!(alice_id.starts_with("usr_"));

    let bob: Value = client
        .post(format!("{base}/api/v1/admin/users"))
        .bearer_auth(admin_tok)
        .json(&json!({"handle": "bob", "displayName": "Bob"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bob_id = bob["userId"].as_str().unwrap().to_owned();

    let alice_jwt = user_jwt(jwt_sec, &alice_id, vec![], Some(ids::now_secs() - 600));
    let bob_jwt = user_jwt(jwt_sec, &bob_id, vec![], Some(ids::now_secs()));

    // GET /me works for alice, 403 on /admin/users
    let me = client
        .get(format!("{base}/api/v1/me"))
        .bearer_auth(&alice_jwt)
        .send()
        .await
        .unwrap();
    assert_eq!(me.status(), 200);
    assert_eq!(me.json::<Value>().await.unwrap()["handle"], "alice");

    let forbidden = client
        .get(format!("{base}/api/v1/admin/users"))
        .bearer_auth(&alice_jwt)
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden.status(), 403);
    assert_eq!(forbidden.json::<Value>().await.unwrap()["code"], "forbidden");

    // Self-delete with stale auth_time -> 401 reauthentication_required
    let stale_del = client
        .delete(format!("{base}/api/v1/me"))
        .bearer_auth(&alice_jwt)
        .json(&json!({"confirmHandle": "alice"}))
        .send()
        .await
        .unwrap();
    assert_eq!(stale_del.status(), 401);
    assert_eq!(
        stale_del.json::<Value>().await.unwrap()["code"],
        "reauthentication_required"
    );

    // Promote alice to sole admin, verify last_admin protection
    assert_eq!(
        client
            .put(format!("{base}/api/v1/admin/users/{alice_id}/roles"))
            .bearer_auth(admin_tok)
            .json(&json!({"roles": ["admin"]}))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let bad_confirm = client
        .delete(format!("{base}/api/v1/admin/users/{alice_id}"))
        .bearer_auth(admin_tok)
        .json(&json!({"confirmHandle": "wrong"}))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_confirm.status(), 422);
    assert_eq!(
        bad_confirm.json::<Value>().await.unwrap()["code"],
        "confirmation_mismatch"
    );
    let last_admin = client
        .delete(format!("{base}/api/v1/admin/users/{alice_id}"))
        .bearer_auth(admin_tok)
        .json(&json!({"confirmHandle": "alice"}))
        .send()
        .await
        .unwrap();
    assert_eq!(last_admin.status(), 409);
    assert_eq!(
        last_admin.json::<Value>().await.unwrap()["code"],
        "last_admin"
    );

    // Suspend & restore bob
    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/users/{bob_id}/suspend"))
            .bearer_auth(admin_tok)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    let suspended = client
        .get(format!("{base}/api/v1/me"))
        .bearer_auth(&bob_jwt)
        .send()
        .await
        .unwrap();
    assert_eq!(suspended.status(), 403);
    assert_eq!(
        suspended.json::<Value>().await.unwrap()["code"],
        "user_suspended"
    );
    assert_eq!(
        client
            .post(format!("{base}/api/v1/admin/users/{bob_id}/restore"))
            .bearer_auth(admin_tok)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );

    // Create blueprint (admin), project & installation (alice)
    let bp: Value = client
        .post(format!("{base}/api/v1/agent-blueprints"))
        .bearer_auth(admin_tok)
        .json(&json!({"package": {"files": {"agent.nix": include_str!("nix/runtime/agent.nix")}}}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bp_id = bp["id"].as_i64().unwrap();

    let project: Value = client
        .post(format!("{base}/api/v1/me/projects"))
        .bearer_auth(&alice_jwt)
        .json(&json!({"name": "Kanban v1"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let project_id = project["projectId"].as_i64().unwrap();

    let inst_resp = client
        .post(format!("{base}/api/v1/me/installations"))
        .bearer_auth(&alice_jwt)
        .header("Idempotency-Key", "inst-key-1")
        .json(&json!({"blueprintId": bp_id, "displayName": "Backend Dev"}))
        .send()
        .await
        .unwrap();
    assert_eq!(inst_resp.status(), 201);
    let inst_id = inst_resp.json::<Value>().await.unwrap()["installationId"]
        .as_str()
        .unwrap()
        .to_owned();

    // Idempotency key reused with different payload -> 422
    let reused = client
        .post(format!("{base}/api/v1/me/installations"))
        .bearer_auth(&alice_jwt)
        .header("Idempotency-Key", "inst-key-1")
        .json(&json!({"blueprintId": bp_id, "displayName": "Different Name"}))
        .send()
        .await
        .unwrap();
    assert_eq!(reused.status(), 422);
    assert_eq!(
        reused.json::<Value>().await.unwrap()["code"],
        "idempotency_key_reused"
    );

    // Create task (async 202 + Location + ETag + idempotency replay)
    let task_payload = json!({
        "projectId": project_id,
        "installationId": inst_id,
        "title": "后端 API",
        "goal": "实现任务看板 API"
    });
    let task_resp = client
        .post(format!("{base}/api/v1/me/tasks"))
        .bearer_auth(&alice_jwt)
        .header("Idempotency-Key", "tsk-key-1")
        .json(&task_payload)
        .send()
        .await
        .unwrap();
    assert_eq!(task_resp.status(), 202);
    assert!(task_resp.headers().get("location").is_some());
    let etag = task_resp
        .headers()
        .get("etag")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let task = task_resp.json::<Value>().await.unwrap();
    let task_id = task["taskId"].as_str().unwrap().to_owned();
    assert!(task_id.starts_with("tsk_"));
    assert_eq!(task["state"], "queued");

    let replay: Value = client
        .post(format!("{base}/api/v1/me/tasks"))
        .bearer_auth(&alice_jwt)
        .header("Idempotency-Key", "tsk-key-1")
        .json(&task_payload)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay["taskId"], task_id);

    // Cross-tenant isolation: bob gets 404 on alice's task
    assert_eq!(
        client
            .get(format!("{base}/api/v1/me/tasks/{task_id}"))
            .bearer_auth(&bob_jwt)
            .send()
            .await
            .unwrap()
            .status(),
        404
    );

    // Events timeline
    let events: Value = client
        .get(format!("{base}/api/v1/me/tasks/{task_id}/events?after=0"))
        .bearer_auth(&alice_jwt)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(events.as_array().unwrap().len(), 1);
    assert_eq!(events[0]["type"], "task.created");

    // Cancel with bad If-Match -> 412, matching If-Match -> 202 cancelled
    assert_eq!(
        client
            .post(format!("{base}/api/v1/me/tasks/{task_id}/cancel"))
            .bearer_auth(&alice_jwt)
            .header("If-Match", "\"999\"")
            .send()
            .await
            .unwrap()
            .status(),
        412
    );
    let cancelled = client
        .post(format!("{base}/api/v1/me/tasks/{task_id}/cancel"))
        .bearer_auth(&alice_jwt)
        .header("If-Match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(cancelled.status(), 202);
    assert_eq!(cancelled.json::<Value>().await.unwrap()["state"], "cancelled");

    // Audit log recorded admin mutations
    let audit: Value = client
        .get(format!("{base}/api/v1/admin/audit-log"))
        .bearer_auth(admin_tok)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!audit.as_array().unwrap().is_empty());
}
