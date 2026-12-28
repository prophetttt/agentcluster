use crate::{blueprint::Environment, resources::Limits, scheduler::UserNetwork};
use ring::digest::{SHA256, digest};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{error::Error, fs, path::PathBuf, process::Command};

mod startup;
pub(crate) use startup::StartupLog;
mod user_network;
type RuntimeError = Box<dyn Error + Send + Sync>;

// Nix prints the actual build failure after lock-file warnings and progress.
fn stderr_tail(stderr: &str) -> String {
    match stderr.char_indices().rev().nth(2000) {
        Some((i, ch)) => format!("[earlier output omitted]\n{}", &stderr[i + ch.len_utf8()..]),
        None => stderr.to_owned(),
    }
}

fn command(program: &str, args: &[&str]) -> Result<String, RuntimeError> {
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
fn build_output(name: &str, cmd: &mut Command) -> Result<String, RuntimeError> {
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

// Run mount checks and directory creation as the same UID as the tools.
fn guest_command(name: &str, tool: &str, args: &[&str]) -> Result<String, RuntimeError> {
    let machine = format!("--machine={name}");
    let executable = format!("/run/current-system/sw/bin/{tool}");
    let mut flags = vec![
        machine.as_str(),
        "--quiet",
        "--wait",
        "--collect",
        "--pipe",
        "--setenv=PATH=/run/current-system/sw/bin",
    ];
    flags.push("--uid=agent");
    flags.extend(["--", &executable]);
    flags.extend_from_slice(args);
    command("systemd-run", &flags).map_err(|err| format!("container {name}: {tool}: {err}").into())
}

fn system_flake(flake_ref: &str, system: &str) -> String {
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

pub fn purge_workspace_dir(root: &std::path::Path, key: &str) -> Result<(), RuntimeError> {
    if !crate::ids::valid_storage_key(key) {
        return Err("invalid workspace key".into());
    }
    if !root.try_exists()? {
        return Ok(());
    }
    let root = root.canonicalize()?;
    let base = root.join("workspaces");
    if !base.try_exists()? {
        return Ok(());
    }
    if base.is_symlink() {
        return Err("invalid workspace base directory".into());
    }
    let target = base.join(key);
    if target.is_symlink() {
        return Err("invalid workspace directory".into());
    }
    if target.try_exists()? {
        fs::remove_dir_all(&target)?;
    }
    Ok(())
}

pub struct Provision {
    pub id: String,
    pub name: String,
    pub environment: Environment,
    pub limits: Limits,
    pub network: UserNetwork,
    pub workspace_key: String,
}
pub trait RuntimeDriver: Send + Sync {
    /// Never fall back to running a requested tool on the node.
    fn spawn_stdio(&self, _spec: &StdioProcess) -> std::io::Result<tokio::process::Child> {
        Err(std::io::ErrorKind::Unsupported.into())
    }
    fn provision(&self, request: Provision, run_id: &str) -> Result<String, RuntimeError>;
    fn set_limits(&self, name: &str, limits: Limits) -> Result<(), RuntimeError>;
    fn destroy(&self, name: &str) -> Result<(), RuntimeError>;
    fn stop_service(&self, name: &str, unit: &str) -> Result<(), RuntimeError>;
}

fn workspace_path(root: &std::path::Path, key: &str) -> Result<PathBuf, RuntimeError> {
    if key.len() != 32 || !key.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err("invalid workspace key".into());
    }
    let root = root.canonicalize()?;
    if !root.to_str().is_some_and(|s| {
        s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/_.-".contains(&c))
    }) {
        return Err("unsupported workspace path".into());
    }
    let base = root.join("workspaces");
    fs::create_dir_all(&base)?;
    let path = base.join(key);
    if base.is_symlink() || path.is_symlink() {
        return Err("invalid workspace directory".into());
    }
    if !path.try_exists()? {
        command(
            "install",
            &["-d", "-m", "0700", "-o", "1000", path.to_str().unwrap()],
        )?;
    }
    if !path.is_dir() {
        return Err("invalid workspace".into());
    }
    Ok(path)
}
// Check the actual mount sources before the scheduler can issue a Run.
fn verify_mounts(
    name: &str,
    workspace: &std::path::Path,
    output: &std::path::Path,
) -> Result<(), RuntimeError> {
    use std::os::unix::fs::MetadataExt;
    let pid = command(
        "machinectl",
        &["show", name, "--property=Leader", "--value"],
    )?
    .parse::<u32>()?;
    let root = PathBuf::from(format!("/proc/{pid}/root"));
    let output_target = format!("workspace/out/{name}");
    for (host, guest) in [
        (workspace, "workspace/shared"),
        (output, output_target.as_str()),
    ] {
        let a = fs::metadata(host)?;
        let b = fs::metadata(root.join(guest))?;
        if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
            return Err(format!("incorrect guest mount: /{guest}").into());
        }
    }
    Ok(())
}

fn verify_append_only_access(name: &str) -> Result<(), RuntimeError> {
    let pid = command(
        "machinectl",
        &["show", name, "--property=Leader", "--value"],
    )?
    .parse::<u32>()?;
    let mounts = fs::read_to_string(format!("/proc/{pid}/mountinfo"))?;
    let output = format!("/workspace/out/{name}");
    for (target, mode) in [("/workspace/shared", "ro"), (output.as_str(), "rw")] {
        let modes: Vec<_> = mounts
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace().skip(4);
                let mount_point = fields.next()?;
                (mount_point == target).then(|| fields.next()).flatten()
            })
            .collect();
        if modes.len() != 1 || !modes[0].split(',').any(|option| option == mode) {
            return Err(format!("expected {mode} guest mount at {target}").into());
        }
    }
    guest_command(name, "test", &["-r", "/workspace/shared"])?;
    guest_command(name, "test", &["-x", "/workspace/shared"])?;
    guest_command(name, "test", &["-w", &output])?;
    guest_command(name, "test", &["-x", &output])?;
    Ok(())
}

fn prepare_guest(name: &str, cidr: &str, run_id: &str) -> Result<(), RuntimeError> {
    user_network::verify(name, cidr)?;
    // A running machine can still be starting its system bus.
    for attempt in 1..=10 {
        match verify_append_only_access(name) {
            Ok(()) => break,
            Err(err) if attempt == 10 => return Err(err),
            Err(_) => {
                eprintln!(
                    "instance_startup container={name} stage=verify_workspace_access event=retry attempt={attempt}"
                );
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }
    }
    let directory = format!("/workspace/out/{name}/runs/{run_id}");
    let artifacts = format!("{directory}/artifacts");
    guest_command(
        name,
        "install",
        &["-d", "-m", "0700", &directory, &artifacts],
    )?;
    Ok(())
}

pub struct StdioProcess {
    pub container: String,
    pub unit: String,
    pub directory: String,
    pub program: String,
    pub args: Vec<String>,
    pub seconds: i64,
}

pub struct LocalNixos;
impl RuntimeDriver for LocalNixos {
    fn spawn_stdio(&self, s: &StdioProcess) -> std::io::Result<tokio::process::Child> {
        use std::process::Stdio;
        if !cfg!(target_os = "linux") {
            return Err(std::io::ErrorKind::Unsupported.into());
        }
        tokio::process::Command::new("systemd-run")
            .env_clear()
            .env("PATH", "/run/current-system/sw/bin")
            .arg(format!("--machine={}", s.container))
            .arg(format!("--unit={}", s.unit))
            .args([
                "--quiet",
                "--wait",
                "--collect",
                "--pipe",
                "--uid=agent",
                "--expand-environment=no",
                "--property=NoNewPrivileges=yes",
                "--property=KillMode=control-group",
                "--property=TimeoutStopSec=5s",
                "--setenv=PATH=/run/current-system/sw/bin",
                "--setenv=HOME=/home/agent",
            ])
            .arg(format!("--working-directory={}", s.directory))
            .arg(format!("--setenv=ARTIFACT_DIR={}/artifacts", s.directory))
            .arg(format!("--property=RuntimeMaxSec={}s", s.seconds))
            .arg("--")
            .arg(format!("/run/current-system/sw/bin/{}", s.program))
            .args(&s.args)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    }

    fn provision(&self, request: Provision, run_id: &str) -> Result<String, RuntimeError> {
        let Provision {
            id,
            ref name,
            ref environment,
            limits,
            ref network,
            ref workspace_key,
        } = request;
        let name = name.as_str();
        if name.len() > 11
            || !name.starts_with("ac-")
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err("invalid container name".into());
        }
        let context = format!("container={name} scope=provision");
        let mut log = StartupLog::new(context.clone(), "validate_environment");
        if !crate::ids::valid_run_id(run_id) || !crate::ids::valid_id(&id) {
            return Err("invalid run or instance id".into());
        }
        if !cfg!(target_os = "linux") {
            return Err("NixOS containers require a Linux host".into());
        }
        let system = match std::env::consts::ARCH {
            "x86_64" => "x86_64-linux",
            "aarch64" => "aarch64-linux",
            _ => return Err("unsupported Linux architecture".into()),
        };
        let bridge = std::env::var("AGENTCLUSTER_BRIDGE")?;
        if bridge.is_empty()
            || !bridge
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            return Err("invalid AGENTCLUSTER_BRIDGE".into());
        }
        let flake_ref = std::env::var("AGENTCLUSTER_FLAKE_REF")?;
        if !flake_ref.starts_with("path:/nix/store/")
            || !flake_ref
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_:/.".contains(&b))
        {
            return Err("AGENTCLUSTER_FLAKE_REF must be an immutable Nix store path".into());
        }
        let root = PathBuf::from(std::env::var("AGENTCLUSTER_INSTANCE_ROOT")?);
        if !root.is_absolute() {
            return Err("AGENTCLUSTER_INSTANCE_ROOT must be absolute".into());
        }
        log.next("prepare_workspace");
        let workspace = workspace_path(&root, workspace_key)?;
        log.next("build_inputs");
        let flake = system_flake(&flake_ref, system);
        let source = serde_json::to_vec(&(environment, &flake))?;
        let hash = digest(&SHA256, &source);
        let revision = hash.as_ref()[..12]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let artifact_dir = root.join("artifacts");
        fs::create_dir_all(&artifact_dir)?;
        let artifact = artifact_dir.join(&revision);
        let cache = match artifact.try_exists() {
            Ok(true) => "hit",
            Ok(false) if artifact.is_symlink() => "broken_link",
            Ok(false) => "miss",
            Err(err) => {
                eprintln!(
                    "instance_startup container={name} stage=cache_lookup revision={revision} event=lookup_error kind={:?}",
                    err.kind()
                );
                return Err(err.into());
            }
        };
        eprintln!(
            "instance_startup container={name} scope=provision stage=cache_lookup revision={revision} event={cache}"
        );
        let system_path = if cache == "hit" {
            log.next("cache_hit");
            artifact.canonicalize()?.to_string_lossy().into_owned()
        } else {
            log.next("stage_build");
            let build_dir = root.join("staging").join(format!("{revision}-{id}"));
            fs::create_dir_all(&build_dir)?;
            fs::write(
                build_dir.join("environment.json"),
                serde_json::to_vec(environment)?,
            )?;
            fs::write(build_dir.join("flake.nix"), flake)?;
            log.next("nix_build");
            let built = build_output(
                name,
                Command::new("nix").args([
                    "build",
                    "--out-link",
                    artifact.to_str().ok_or("invalid artifact path")?,
                    "--print-out-paths",
                    &format!("path:{}#system", build_dir.display()),
                ]),
            );
            let _ = fs::remove_dir_all(&build_dir);
            built?
        };
        if !system_path.starts_with("/nix/store/") || system_path.lines().count() != 1 {
            return Err("nix returned an invalid system path".into());
        }
        // Create scratch only after the immutable system is available. A build
        // timeout must not leave a per-Run output directory behind.
        let permissions = fs::metadata(&workspace)?.permissions();
        fs::set_permissions(
            &workspace,
            fs::Permissions::from_mode(permissions.mode() | 0o1000),
        )?;
        let base = root.canonicalize()?.join("workspace-outputs");
        if base.is_symlink() {
            return Err("invalid workspace output root".into());
        }
        fs::create_dir_all(&base)?;
        let output = base.join(&id);
        fs::create_dir(&output)?;
        let created = (|| -> Result<(), RuntimeError> {
            command(
                "install",
                &[
                    "-d",
                    "-m",
                    "0700",
                    "-o",
                    "1000",
                    output.to_str().ok_or("invalid output path")?,
                ],
            )?;
            log.next("container_create");
            command(
                "nixos-container",
                &[
                    "create",
                    name,
                    "--system-path",
                    &system_path,
                    "--bridge",
                    &bridge,
                ],
            )?;
            Ok(())
        })();
        if let Err(err) = created {
            let _ = fs::remove_dir(&output);
            return Err(err);
        }
        let startup = (|| -> Result<(), RuntimeError> {
            let unit = format!("container@{name}.service");
            log.next("network_lock");
            let _guard = user_network::lock(&network.cidr)?;
            log.next("network_attach");
            user_network::attach(name, network, &bridge, &workspace, &output)?;
            log.next("set_limits");
            self.set_limits(name, limits)?;
            log.next("container_start");
            command("nixos-container", &["start", name])?;
            log.next("check_active");
            command("systemctl", &["is-active", "--quiet", &unit])?;
            log.next("verify_mounts");
            verify_mounts(name, &workspace, &output)?;
            log.next("prepare_guest");
            prepare_guest(name, &network.cidr, run_id)
        })();
        log.finish(startup.is_ok());
        if let Err(err) = startup {
            let cleanup = StartupLog::new(context, "rollback_destroy");
            if self.destroy(name).is_ok() {
                let _ = fs::remove_dir_all(output);
                cleanup.finish(true);
            } else {
                cleanup.finish(false);
            }
            return Err(err);
        }
        Ok(system_path)
    }

    fn set_limits(&self, name: &str, limits: Limits) -> Result<(), RuntimeError> {
        let unit = format!("container@{name}.service");
        command(
            "systemctl",
            &[
                "set-property",
                "--runtime",
                &unit,
                &format!("MemoryMax={}", limits.memory_bytes),
                &format!("CPUQuota={}%", limits.cpu_percent),
                &format!("TasksMax={}", limits.tasks_max),
            ],
        )?;
        Ok(())
    }

    fn destroy(&self, name: &str) -> Result<(), RuntimeError> {
        let _ = command("nixos-container", &["stop", name]);
        let result = command("nixos-container", &["destroy", name]);
        let unit = format!("container@{name}.service");
        let _ = command("systemctl", &["revert", &unit]);
        result?;
        user_network::release(name)
    }

    fn stop_service(&self, name: &str, unit: &str) -> Result<(), RuntimeError> {
        validate_unit_name(unit)?;
        let stop = command("systemctl", &["--machine", name, "stop", unit]);
        if let Err(error) = stop {
            // A pre-upgrade container may not have the template. Never infer
            // exit from a failed control command alone.
            let container = format!("container@{name}.service");
            let inactive = command(
                "systemctl",
                &["show", &container, "-p", "ActiveState", "--value"],
            );
            if matches!(inactive.as_deref(), Ok("inactive" | "failed")) {
                return Ok(());
            }
            let load = command(
                "systemctl",
                &[
                    "--machine",
                    name,
                    "show",
                    unit,
                    "-p",
                    "LoadState",
                    "--value",
                ],
            );
            if !matches!(load.as_deref(), Ok("not-found")) {
                return Err(error);
            }
        }
        Ok(())
    }
}

fn validate_unit_name(unit: &str) -> Result<(), RuntimeError> {
    if unit.is_empty()
        || unit.len() > 128
        || unit.starts_with('-')
        || !unit.ends_with(".service")
        || !unit
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'@' | b'-' | b'_' | b'.'))
    {
        return Err("invalid guest service unit".into());
    }
    Ok(())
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
        include_str!("../nix/mk-environment.nix").to_owned(),
        include_str!("../tests/nix/checks.nix").to_owned(),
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
