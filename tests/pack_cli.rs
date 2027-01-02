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
  schemaVersion = 2;
  metadata = { name = "single-agent"; version = "1.0.0"; };
  software = [ pkgs.jq ];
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
fn pack_only_reads_the_single_declaration() {
    let fixture = Fixture::new();
    fixture.write("agent.nix", MINIMAL_AGENT);
    fixture.write("private.env", "sensitive");
    fixture.write("skills/notes", "not part of a package");
    let output = fixture.pack(&fixture.0);
    let package: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(package["files"].as_object().unwrap().len(), 1);
    assert_eq!(package["files"]["agent.nix"], MINIMAL_AGENT);
}

#[test]
fn pack_rejects_non_environment_packages() {
    let fixture = Fixture::new();
    for invalid in [
        MINIMAL_AGENT.replace("= 2;", "= 1;"),
        MINIMAL_AGENT.replace("software =", "skills ="),
        MINIMAL_AGENT.replace("pkgs.jq", "(import ./private.nix)"),
        MINIMAL_AGENT.replace("pkgs.jq", "pkgs.foo.bar"),
        MINIMAL_AGENT.replace("pkgs.jq", "\"jq\""),
        MINIMAL_AGENT.replace("software =", "network.dns = [ \"invalid\" ]; software ="),
    ] {
        fixture.write("agent.nix", &invalid);
        let output = fixture.pack(&fixture.0);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
    }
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
fn pack_rejects_a_symlink_passed_as_the_nix_file() {
    let fixture = Fixture::new();
    fixture.write("source.nix", MINIMAL_AGENT);
    std::os::unix::fs::symlink(fixture.0.join("source.nix"), fixture.0.join("agent.nix")).unwrap();

    let output = fixture.pack(&fixture.0.join("agent.nix"));

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("regular"));
    assert!(output.stdout.is_empty());
}

#[test]
fn openapi_exposes_only_environment_and_node_management() {
    let result = Command::new(env!("CARGO_BIN_EXE_agentcluster"))
        .arg("openapi")
        .output()
        .unwrap();
    assert!(result.status.success());
    let doc: Value = serde_json::from_slice(&result.stdout).unwrap();
    let paths = doc["paths"].as_object().unwrap();
    assert!(paths.contains_key("/internal/v1/environments"));
    assert!(paths.contains_key("/internal/v1/environments/{runId}/profiles/{name}"));
    for name in [
        "/workspaces",
        "/executions",
        "/llm-credentials",
        "/jwks.json",
        "/revisions",
        "/personal-blueprints",
    ] {
        assert!(!paths.keys().any(|path| path.contains(name)));
    }
    let schemas = doc["components"]["schemas"].as_object().unwrap();
    assert!(schemas.contains_key("EnvironmentInput"));
    assert!(schemas.contains_key("ArtifactUploadTarget"));
    assert!(schemas.contains_key("ProfileMountInput"));
    assert!(!schemas.contains_key("TurnInput"));
    assert!(!schemas.contains_key("WorkspaceView"));
    for cmd in ["serve", "control", "openapi"] {
        let output = Command::new(env!("CARGO_BIN_EXE_agentcluster"))
            .args([cmd, "--unsupported"])
            .output()
            .unwrap();
        assert!(!output.status.success());
    }
}
