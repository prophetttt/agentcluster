// Exercise the actual HTTP router and SQLite migrations without Nix or a provider.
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

#[tokio::test]
async fn per_user_settings_over_http() {
    let dir = std::env::temp_dir().join(format!("ac-http-deploy-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_agentcluster"))
        .args(["control", "--host", "127.0.0.1", "--port", "0"])
        .env("AGENTCLUSTER_ADMIN_TOKEN", "test")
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
        .expect(&line);
    let base = format!("http://{addr}/api/v1");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let data = json!({"package":{"files":{"agent.nix":include_str!("nix/runtime/agent.nix")}}});
    let created = client
        .post(format!("{base}/agent-blueprints"))
        .bearer_auth("test")
        .json(&data)
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 201);
    let id = created.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();
    let install = async |user: &str| {
        let resp = client
            .post(format!("{base}/users/{user}/agents"))
            .bearer_auth("test")
            .json(&json!({"blueprintId": id, "displayName": "test-agent"}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 201);
        resp.json::<Value>().await.unwrap()["userAgentId"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let alice_agent = install("alice").await;
    let bob_agent = install("bob").await;
    let url = |user: &str, agent_id: &str| format!("{base}/users/{user}/agents/{agent_id}/settings");
    assert_eq!(
        client
            .get(url("alice", &alice_agent))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let get = |user: &str, agent_id: &str| client.get(url(user, agent_id)).bearer_auth("test").send();
    let initial_resp = get("alice", &alice_agent).await.unwrap();
    assert_eq!(initial_resp.status(), 200);
    let initial = initial_resp.json::<Value>().await.unwrap();
    assert_eq!(
        initial["defaults"]["network"]["ports"][0]["container"],
        8080
    );
    let put = |port: u16| {
        client.put(url("alice", &alice_agent)).bearer_auth("test").json(&json!({
        "blueprintRevision":initial["blueprintRevision"],"configRevision":0,"overrides":{"ports":{"web":port}}
    })).send()
    };
    assert_eq!(put(0).await.unwrap().status(), 422);
    assert_eq!(put(8081).await.unwrap().status(), 200);
    assert_eq!(put(8082).await.unwrap().status(), 409);
    for (user, agent_id, port) in [
        ("alice", alice_agent.as_str(), 8081),
        ("bob", bob_agent.as_str(), 8080),
    ] {
        let resp = get(user, agent_id).await.unwrap();
        assert_eq!(resp.status(), 200);
        let current = resp.json::<Value>().await.unwrap();
        assert_eq!(
            current["effective"]["network"]["ports"][0]["container"],
            port
        );
        assert_eq!(
            current["defaults"]["network"]["ports"][0]["container"],
            8080
        );
    }
}
