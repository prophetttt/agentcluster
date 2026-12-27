use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "agentcluster-pack-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, content: &str) {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn pack(&self, path: &Path) -> Output {
        Command::new(env!("CARGO_BIN_EXE_agentcluster"))
            .arg("pack")
            .arg(path)
            .output()
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

const MINIMAL_AGENT: &str = r#"{ pkgs, ... }: {
  schemaVersion = 1;
  metadata = { name = "single-agent"; version = "1.0.0"; };
  engine = { type = "codex"; package = pkgs.codex; executable = "codex"; };
}"#;

#[test]
fn pack_accepts_a_single_nix_file() {
    let fixture = Fixture::new();
    fixture.write("agent.nix", MINIMAL_AGENT);

    let output = fixture.pack(&fixture.0.join("agent.nix"));

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let package: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(package["files"]["agent.nix"], MINIMAL_AGENT);
    assert_eq!(package["files"].as_object().unwrap().len(), 1);
}

#[test]
fn pack_accepts_instance_policy_max_concurrent_tasks() {
    let fixture = Fixture::new();
    let agent = r#"{ pkgs, ... }: {
  schemaVersion = 1;
  metadata = { name = "douyin-like"; version = "1.0.0"; };
  engine = { type = "codex"; package = pkgs.codex; executable = "codex"; };
  instancePolicy = {
    mode = "per-user";
    maxInstances = 20;
    maxConcurrentTasks = 8;
    idleTimeoutSeconds = 300;
    destroyOnIdle = true;
  };
}"#;
    fixture.write("agent.nix", agent);

    let output = fixture.pack(&fixture.0.join("agent.nix"));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let package: agentcluster::blueprint::Package = serde_json::from_slice(&output.stdout).unwrap();
    let preview = package.preview().unwrap();
    assert_eq!(preview.settings.instance_policy.max_concurrent_tasks, 8);
}

#[test]
fn pack_accepts_resident_listeners_declaration() {
    let fixture = Fixture::new();
    let agent = r#"{ pkgs, ... }: {
  schemaVersion = 1;
  metadata = { name = "mail-connector"; version = "1.0.0"; };
  engine = { type = "codex"; package = pkgs.codex; executable = "codex"; };
  listeners.inbox = {
    package = pkgs.mailListener;
    executable = "mail-listener";
    events = [ "mail.received.v1" ];
    restartSec = 10;
  };
}"#;
    fixture.write("agent.nix", agent);

    let output = fixture.pack(&fixture.0.join("agent.nix"));
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let package: agentcluster::blueprint::Package = serde_json::from_slice(&output.stdout).unwrap();
    let preview = package.preview().unwrap();
    assert_eq!(
        preview.build.listeners["inbox"].events,
        vec!["mail.received.v1"]
    );
    assert_eq!(preview.build.listeners["inbox"].restart_sec, 10);
}

#[test]
fn pack_preserves_a_complete_agent_directory() {
    let fixture = Fixture::new();
    let agent = MINIMAL_AGENT.replace(
        "executable = \"codex\";",
        "executable = \"codex\"; instructions = ./AGENTS.md;",
    );
    let agent = agent.replace(
        "  engine =",
        "  skills = [ { name = \"review\"; source = ./skills/review; } ];\n  engine =",
    );
    fixture.write("agent.nix", &agent);
    fixture.write("AGENTS.md", "Review the work.\n");
    fixture.write("skills/review/SKILL.md", "# Review\n");
    fixture.write(".env", "SECRET=do-not-pack\n");
    fixture.write(".git/config", "do-not-pack\n");

    let output = fixture.pack(&fixture.0);

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let package: Value = serde_json::from_slice(&output.stdout).unwrap();
    let files = package["files"].as_object().unwrap();
    assert_eq!(files.len(), 3);
    assert_eq!(files["agent.nix"], agent);
    assert_eq!(files["AGENTS.md"], "Review the work.\n");
    assert_eq!(files["skills/review/SKILL.md"], "# Review\n");
}

#[test]
fn pack_rejects_a_missing_referenced_skill() {
    let fixture = Fixture::new();
    fixture.write(
        "agent.nix",
        &MINIMAL_AGENT.replace(
            "  engine =",
            "  skills = [ { name = \"review\"; source = ./skills/review; } ];\n  engine =",
        ),
    );

    let output = fixture.pack(&fixture.0);

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("SKILL.md"));
    assert!(output.stdout.is_empty());
}

#[test]
fn pack_requires_the_directory_when_a_nix_file_references_other_files() {
    let fixture = Fixture::new();
    fixture.write(
        "agent.nix",
        &MINIMAL_AGENT.replace(
            "executable = \"codex\";",
            "executable = \"codex\"; instructions = ./AGENTS.md;",
        ),
    );
    fixture.write("AGENTS.md", "This file belongs to the directory package.\n");

    let output = fixture.pack(&fixture.0.join("agent.nix"));

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("请导入整个目录"));
    assert!(output.stdout.is_empty());
}

#[test]
fn pack_rejects_an_invalid_nix_definition() {
    let fixture = Fixture::new();
    fixture.write("agent.nix", "{ pkgs, ... }: { schemaVersion = 2; }");

    let output = fixture.pack(&fixture.0.join("agent.nix"));

    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
}

#[test]
fn pack_rejects_a_wrongly_named_single_file() {
    let fixture = Fixture::new();
    fixture.write("other.nix", MINIMAL_AGENT);

    let output = fixture.pack(&fixture.0.join("other.nix"));

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("agent.nix"));
    assert!(output.stdout.is_empty());
}

#[cfg(unix)]
#[test]
fn pack_rejects_symlinks_in_an_agent_directory() {
    let fixture = Fixture::new();
    fixture.write("agent.nix", MINIMAL_AGENT);
    std::os::unix::fs::symlink(fixture.0.join("agent.nix"), fixture.0.join("linked.nix")).unwrap();

    let output = fixture.pack(&fixture.0);

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("symbolic link"));
    assert!(output.stdout.is_empty());
}

#[cfg(unix)]
#[test]
fn pack_rejects_a_symlink_passed_as_the_nix_file() {
    let fixture = Fixture::new();
    fixture.write("source.nix", MINIMAL_AGENT);
    std::os::unix::fs::symlink(fixture.0.join("source.nix"), fixture.0.join("agent.nix")).unwrap();

    let output = fixture.pack(&fixture.0.join("agent.nix"));

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("symbolic link"));
    assert!(output.stdout.is_empty());
}
