use super::RuntimeError;
use std::process::Command;
// Nix prints the actual build failure after lock-file warnings and progress.
fn stderr_tail(stderr: &str) -> String {
    match stderr.char_indices().rev().nth(2000) {
        Some((i, ch)) => format!("[earlier output omitted]\n{}", &stderr[i + ch.len_utf8()..]),
        None => stderr.to_owned(),
    }
}

pub(super) fn command(program: &str, args: &[&str]) -> Result<String, RuntimeError> {
    let output = Command::new(program)
        .args(args)
        .env_remove("AGENTCLUSTER_ADMIN_TOKEN")
        .env_remove("AGENTCLUSTER_NODE_TOKEN")
        .output()?;
    command_result(program, output)
}

fn command_result(program: &str, output: std::process::Output) -> Result<String, RuntimeError> {
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("{program} failed: {}", stderr_tail(&stderr)).into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

// The HTTP request can disappear while spawn_blocking is still waiting for Nix.
// Keep progress reporting with the child, without forwarding untrusted build logs.
pub(super) fn build_output(name: &str, cmd: &mut Command) -> Result<String, RuntimeError> {
    use std::{
        process::Stdio,
        sync::mpsc,
        time::{Duration, Instant},
    };
    let started = Instant::now();
    let child = cmd
        .env_remove("AGENTCLUSTER_ADMIN_TOKEN")
        .env_remove("AGENTCLUSTER_NODE_TOKEN")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .inspect_err(|e| {
            eprintln!(
                "instance_startup container={name} stage=nix_build event=spawn_failed kind={:?}",
                e.kind()
            )
        })?;
    let pid = child.id();
    let context =
        format!("instance_startup container={name} scope=provision stage=nix_build pid={pid}");
    eprintln!("{context} event=spawned");
    let output = std::thread::scope(|scope| {
        let (done, rx) = mpsc::channel::<()>();
        let progress = &context;
        let _reporter = std::thread::Builder::new().spawn_scoped(scope, move || {
            while let Err(mpsc::RecvTimeoutError::Timeout) =
                rx.recv_timeout(Duration::from_secs(10))
            {
                eprintln!(
                    "{progress} event=waiting elapsed_ms={}",
                    started.elapsed().as_millis()
                );
            }
        });
        let result = child.wait_with_output();
        drop(done);
        result
    })
    .inspect_err(|e| eprintln!("{context} event=wait_failed kind={:?}", e.kind()))?;
    eprintln!(
        "{context} event=exited status={:?} elapsed_ms={}",
        output.status.to_string(),
        started.elapsed().as_millis()
    );
    command_result("nix", output)
}

pub(super) fn system_flake(flake_ref: &str, system: &str) -> String {
    format!(
        r#"{{
      inputs.agentcluster.url = {flake_ref:?};
      inputs.nixpkgs.follows = "agentcluster/nixpkgs";
      outputs = {{ self, agentcluster, nixpkgs }}:
        let system = {system:?};
            pkgs = import nixpkgs {{ inherit system; }};
            spec = builtins.fromJSON (builtins.readFile ./environment.json);
            bundle = agentcluster.lib.mkEnvironment {{ inherit pkgs; nixpkgsRev = nixpkgs.rev; }} {{
              inherit (spec) schemaVersion metadata;
              software = map (name: builtins.getAttr name pkgs) spec.software;
              stdioMcp = map (m: m // {{ package = builtins.getAttr m.package pkgs; }}) spec.stdioMcp;
            }};
        in {{ packages.${{system}}.system = (nixpkgs.lib.nixosSystem {{
          inherit system;
          modules = [ {{
            boot.isContainer = true;
            system.stateVersion = "25.11";
            networking.useDHCP = false;
            networking.firewall.enable = false;
            networking.nameservers = spec.network.dns;
            users.groups.agent = {{ }};
            users.users.agent = {{ uid = 1000; isNormalUser = true; group = "agent"; home = "/home/agent"; }};
            environment.systemPackages = [ bundle ];
            environment.etc."agentcluster/manifest.json".source = "${{bundle}}/share/agentcluster/manifest.json";
          }} ];
        }}).config.system.build.toplevel; }};
    }}"#
    )
}

#[test]
fn build_failure_preserves_final_error_after_verbose_warnings() {
    let error = "error: 构建失败";
    assert_eq!(stderr_tail(error), error);
    let tail = stderr_tail(&format!("{}\n{error}", "警告".repeat(1500)));
    let (_, retained) = tail.split_once('\n').unwrap();
    assert_eq!(retained.chars().count(), 2000);
    assert!(retained.ends_with(error));
}

#[test]
fn generated_environment_and_checks_parse_as_nix() {
    for source in [
        system_flake("path:/nix/store/test", "aarch64-linux"),
        include_str!("../../../nix/mk-environment.nix").to_owned(),
        include_str!("../../../tests/nix/checks.nix").to_owned(),
    ] {
        let parsed = rnix::Root::parse(&source);
        assert!(parsed.errors().is_empty(), "{:?}", parsed.errors());
    }
}

#[test]
fn build_monitor_preserves_output_and_failure() {
    let ok = build_output(
        "ac-test",
        Command::new("sh").args(["-c", "echo /nix/store/test; echo diagnostic >&2"]),
    )
    .unwrap();
    assert_eq!(ok, "/nix/store/test");
    let err = build_output(
        "ac-test",
        Command::new("sh").args(["-c", "echo diagnostic >&2; exit 7"]),
    )
    .unwrap_err();
    assert_eq!(err.to_string().trim(), "nix failed: diagnostic");
}
