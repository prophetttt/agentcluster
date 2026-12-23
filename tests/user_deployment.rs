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
    let url = |user: &str| format!("{base}/users/{user}/agents/{id}/settings");
    assert_eq!(client.get(url("alice")).send().await.unwrap().status(), 401);
    let get = |user: &str| client.get(url(user)).bearer_auth("test").send();
    let initial = get("alice").await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(
        initial["defaults"]["network"]["ports"][0]["container"],
        8080
    );
    let put = |port: u16| {
        client.put(url("alice")).bearer_auth("test").json(&json!({
        "blueprintRevision":initial["blueprintRevision"],"configRevision":0,"overrides":{"ports":{"web":port}}
    })).send()
    };
    assert_eq!(put(0).await.unwrap().status(), 422);
    assert_eq!(put(8081).await.unwrap().status(), 200);
    assert_eq!(put(8082).await.unwrap().status(), 409);
    for (user, port) in [("alice", 8081), ("bob", 8080)] {
        let current = get(user).await.unwrap().json::<Value>().await.unwrap();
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
