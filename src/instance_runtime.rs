use crate::blueprint::{LlmMode, Package, Settings};
use crate::{
    resources::Limits,
    scheduler::{ResolvedLlmCredential, UserNetwork},
};
use ring::digest::{SHA256, digest};
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::{error::Error, fs, io::Write, path::PathBuf, process::Command};

mod startup;
pub(crate) use startup::StartupLog;
mod user_network;
type RuntimeError = Box<dyn Error + Send + Sync>;

pub struct Running {
    pub name: String,
    pub system_path: String,
}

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

// nixos-container run starts a PAM login via su. Service management and
// credential maintenance need no login session or shell environment.
fn guest_command(name: &str, tool: &str, args: &[&str]) -> Result<String, RuntimeError> {
    guest_command_as(name, None, tool, args)
}

fn guest_command_as(
    name: &str,
    uid: Option<&str>,
    tool: &str,
    args: &[&str],
) -> Result<String, RuntimeError> {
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
    flags.extend(uid);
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
            bundle = agentcluster.lib.mkAgent {{ inherit pkgs; nixpkgsRev = nixpkgs.rev; }}
              (import ./agent.nix {{ inherit pkgs; }});
            settings = builtins.fromJSON (builtins.readFile ./settings.json);
        in {{ packages.${{system}}.system = (nixpkgs.lib.nixosSystem {{
          inherit system;
          modules = [ (if builtins.pathExists ./engine-service.nix && (settings ? llmMode || settings ? gatewayUrl || settings ? listener) then
            (import ./engine-service.nix {{ inherit pkgs bundle settings; }}) else {{}}) {{
            boot.isContainer = true;
            system.stateVersion = "25.11";
            networking.useDHCP = false;
            networking.firewall.enable = false;
            networking.nameservers = settings.network.dns;
            fileSystems = builtins.listToAttrs (map (t: {{
              name = t.target;
              value = {{ device = "tmpfs"; fsType = "tmpfs"; options = [ "size=${{t.size}}" "mode=1777" ]; }};
            }}) settings.filesystem.tmpfs);
            users.groups.agent = {{ }};
            users.users.agent = {{ uid = 1000; isNormalUser = true; group = "agent"; home = "/home/agent"; }};
            environment.systemPackages = [ bundle ];
            environment.extraInit = ''
              if [ "$(id -u)" = 1000 ] && [ -r /opt/agentcluster.env ]; then
                set -a
                . /opt/agentcluster.env
                set +a
              fi
            '';
            environment.etc."agentcluster/manifest.json".source = "${{bundle}}/share/agentcluster/manifest.json";
            environment.etc."agentcluster/settings.json".text = builtins.toJSON settings;
          }} ];
        }}).config.system.build.toplevel; }};
    }}"#
    )
}

fn run_token_path(run_id: &str) -> Result<String, RuntimeError> {
    if !crate::ids::valid_run_id(run_id) {
        return Err("invalid run id".into());
    }
    Ok(format!("/run/agentcluster/runs/{run_id}.token"))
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

#[derive(Clone, Debug)]
pub struct ListenerRuntimeConfig {
    pub key: String,
    pub executable: String,
    pub args: Vec<String>,
    pub restart_sec: u32,
    pub ipc_host_dir: PathBuf,
}

pub struct Provision {
    pub id: String,
    pub name: String,
    pub package: Package,
    pub settings: Settings,
    pub llm_credential: Option<ResolvedLlmCredential>,
    pub service_module: Option<String>,
    pub listener: Option<ListenerRuntimeConfig>,
    pub limits: Limits,
    pub network: UserNetwork,
    pub workspace_key: String,
}
pub trait RuntimeDriver: Send + Sync {
    fn provision(&self, request: Provision) -> Result<Running, RuntimeError>;
    fn memory_current(&self, name: &str) -> Result<i64, RuntimeError>;
    fn set_limits(&self, name: &str, limits: Limits) -> Result<(), RuntimeError>;
    fn destroy(&self, name: &str) -> Result<(), RuntimeError>;
    fn is_active(&self, name: &str) -> bool;
    fn prepare_run(&self, name: &str, assigned_cidr: &str) -> Result<(), RuntimeError>;
    fn deliver_run_token(
        &self,
        name: &str,
        run_id: &str,
        token: &str,
        assigned_cidr: &str,
    ) -> Result<(), RuntimeError>;
    fn read_run_token(&self, name: &str, run_id: &str) -> Result<String, RuntimeError>;
    fn remove_run_token(&self, name: &str, run_id: &str) -> Result<(), RuntimeError>;
    fn ensure_run_workdir(&self, name: &str, run_id: &str) -> Result<String, RuntimeError>;
    fn start_service(&self, name: &str, unit: &str) -> Result<PathBuf, RuntimeError>;
    fn service_exit(&self, name: &str, unit: &str) -> Option<&'static str>;
    fn stop_service(&self, name: &str, unit: &str) -> Result<(), RuntimeError>;
    fn prepare_artifact_output(
        &self,
        _name: &str,
        _run_id: &str,
    ) -> Result<Option<String>, RuntimeError> {
        Ok(None)
    }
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
    output: Option<&std::path::Path>,
    listener_ipc: Option<&std::path::Path>,
) -> Result<(), RuntimeError> {
    use std::os::unix::fs::MetadataExt;
    let pid = command(
        "machinectl",
        &["show", name, "--property=Leader", "--value"],
    )?
    .parse::<u32>()?;
    let root = PathBuf::from(format!("/proc/{pid}/root"));
    let env = PathBuf::from(format!("/run/agentcluster-links/{name}.env"));
    let shared = if output.is_some() {
        "workspace/shared"
    } else {
        "workspace"
    };
    let output_target = format!("workspace/out/{name}");
    let mounts = [(workspace, shared), (env.as_path(), "opt/agentcluster.env")];
    for (host, guest) in mounts
        .into_iter()
        .chain(output.map(|dir| (dir, output_target.as_str())))
        .chain(listener_ipc.map(|dir| (dir, "run/agentcluster")))
    {
        let a = fs::metadata(host)?;
        let b = fs::metadata(root.join(guest))?;
        if (a.dev(), a.ino()) != (b.dev(), b.ino()) {
            return Err(format!("incorrect guest mount: /{guest}").into());
        }
    }
    Ok(())
}

pub(crate) fn append_only_workspace() -> bool {
    std::env::var("AGENTCLUSTER_WORKSPACE_MODE").as_deref() == Ok("append-only")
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
    let agent = Some("--uid=agent");
    guest_command_as(name, agent, "test", &["-r", "/workspace/shared"])?;
    guest_command_as(name, agent, "test", &["-x", "/workspace/shared"])?;
    guest_command_as(name, agent, "test", &["-w", &output])?;
    guest_command_as(name, agent, "test", &["-x", &output])?;
    Ok(())
}
fn prepare_guest_run_env(name: &str, assigned_cidr: &str) -> Result<(), RuntimeError> {
    if !cfg!(target_os = "linux") {
        return Err("run preparation requires Linux".into());
    }
    let mut log = StartupLog::new(format!("container={name} scope=guest"), "verify_network");
    user_network::verify(name, assigned_cidr)?;
    log.next("guest_run_directory");
    let mut last_err = None;
    for attempt in 0..10 {
        match guest_command(
            name,
            "install",
            &[
                "-d",
                "-m",
                "0711",
                "-o",
                "root",
                "-g",
                "root",
                "/run/agentcluster/runs",
            ],
        ) {
            Ok(_) => {
                last_err = None;
                break;
            }
            Err(err) => {
                eprintln!(
                    "instance_startup container={name} stage=guest_run_directory event=attempt_failed attempt={}/10",
                    attempt + 1
                );
                last_err = Some(err);
                if attempt < 9 {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            }
        }
    }
    if let Some(err) = last_err {
        return Err(err);
    }
    if append_only_workspace() {
        log.next("verify_workspace_access");
        verify_append_only_access(name)?;
    }
    log.next("publish_cidr");
    // Keep the control DB on the host. Publish only this instance's
    // non-secret allocation, including after a guest /run reset.
    guest_command(
        name,
        "bash",
        &[
            "-c",
            r#"set -eu
umask 022
echo "$1" > "/run/agentcluster/assigned-cidr.$$.tmp"
/run/current-system/sw/bin/mv -f "/run/agentcluster/assigned-cidr.$$.tmp" /run/agentcluster/assigned-cidr"#,
            "assigned-cidr",
            assigned_cidr,
        ],
    )?;
    log.finish(true);
    Ok(())
}

pub struct LocalNixos;
impl RuntimeDriver for LocalNixos {
    fn provision(&self, request: Provision) -> Result<Running, RuntimeError> {
        let Provision {
            id,
            ref name,
            ref package,
            ref settings,
            ref llm_credential,
            ref service_module,
            ref listener,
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
        let mut log = StartupLog::new(context.clone(), "package_preview");
        let preview = package.preview()?;
        log.next("validate_settings");
        if !settings.matches_declaration(&preview.settings) {
            return Err("listener declarations must match agent.nix".into());
        }
        if !preview.build.lifecycle.is_empty() {
            return Err("this container driver does not support lifecycle hooks".into());
        }
        settings.validate()?;
        if listener.is_none() && settings.llm.mode == LlmMode::Runtime && llm_credential.is_none() {
            return Err("runtime LLM mode requires a resolved credential".into());
        }
        if !cfg!(target_os = "linux") {
            return Err("NixOS containers require a Linux host".into());
        }
        let system = match std::env::consts::ARCH {
            "x86_64" => "x86_64-linux",
            "aarch64" => "aarch64-linux",
            _ => return Err("unsupported Linux architecture".into()),
        };
        if !settings.bridge_runtime_supported()
            || !settings.filesystem.mounts.is_empty()
            || !settings.secrets.is_empty()
            || !settings.databases.is_empty()
        {
            return Err(
                "this container driver does not support the requested runtime bindings".into(),
            );
        }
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
        let output = if append_only_workspace() {
            if !crate::ids::valid_id(&id) {
                return Err("invalid instance ID".into());
            }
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
            command(
                "install",
                &["-d", "-m", "0700", "-o", "1000", output.to_str().unwrap()],
            )?;
            Some(output)
        } else {
            None
        };
        log.next("build_inputs");
        let flake = system_flake(&flake_ref, system);
        let mut build_inputs = settings.build_inputs();
        if let Some(lst) = listener {
            build_inputs["listener"] = serde_json::json!({
                "key": lst.key,
                "executable": lst.executable,
                "args": lst.args,
                "restartSec": lst.restart_sec,
            });
        } else if service_module.is_some() {
            match settings.llm.mode {
                LlmMode::Gateway => {
                    let base = std::env::var("AGENTCLUSTER_GATEWAY_URL").map_err(|_| {
                        "gateway LLM mode requires AGENTCLUSTER_GATEWAY_URL (container-reachable base URL)"
                    })?;
                    let normalized = validate_gateway_url(&base)?;
                    build_inputs["llmMode"] = "gateway".into();
                    build_inputs["gatewayUrl"] = normalized.into();
                }
                LlmMode::Runtime => {
                    build_inputs["llmMode"] = "runtime".into();
                }
                LlmMode::Builtin => {
                    build_inputs["llmMode"] = "builtin".into();
                }
            }
        }
        let source = serde_json::to_vec(&(
            &package.files,
            &build_inputs,
            &flake,
            service_module.as_deref(),
        ))?;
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
            for (name, content) in &package.files {
                let target = build_dir.join(name);
                fs::create_dir_all(target.parent().ok_or("invalid package path")?)?;
                fs::write(target, content)?;
            }
            fs::write(
                build_dir.join("settings.json"),
                serde_json::to_vec(&build_inputs)?,
            )?;
            fs::write(build_dir.join("flake.nix"), flake)?;
            if let Some(service) = service_module {
                fs::write(build_dir.join("engine-service.nix"), service)?;
            }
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
        log.next("prepare_ipc");
        let listener_ipc = listener.as_ref().map(|l| l.ipc_host_dir.as_path());
        if let Some(ipc) = listener_ipc {
            fs::create_dir_all(ipc)?;
            #[cfg(unix)]
            fs::set_permissions(ipc, fs::Permissions::from_mode(0o755))?;
        }
        let unit = format!("container@{name}.service");
        log.next("network_lock");
        let guard = user_network::lock(&network.cidr)?;
        let startup = (|| -> Result<(), RuntimeError> {
            log.next("network_attach");
            user_network::attach(
                name,
                network,
                &bridge,
                &workspace,
                output.as_deref(),
                listener_ipc,
                settings,
                if listener.is_some() {
                    None
                } else {
                    llm_credential.as_ref()
                },
            )?;
            log.next("set_limits");
            self.set_limits(name, limits)?;
            log.next("container_start");
            command("nixos-container", &["start", name])?;
            log.next("check_active");
            command("systemctl", &["is-active", "--quiet", &unit])?;
            log.next("verify_mounts");
            verify_mounts(name, &workspace, output.as_deref(), listener_ipc)
        })();
        log.finish(startup.is_ok());
        if let Err(err) = startup {
            drop(guard);
            let cleanup = StartupLog::new(context, "rollback_destroy");
            cleanup.finish(self.destroy(name).is_ok());
            return Err(err);
        }
        Ok(Running {
            name: name.into(),
            system_path,
        })
    }

    fn memory_current(&self, name: &str) -> Result<i64, RuntimeError> {
        Ok(command(
            "systemctl",
            &[
                "show",
                &format!("container@{name}.service"),
                "--property=MemoryCurrent",
                "--value",
            ],
        )?
        .parse()?)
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

    fn is_active(&self, name: &str) -> bool {
        let unit = format!("container@{name}.service");
        command("systemctl", &["is-active", "--quiet", &unit]).is_ok()
    }

    fn prepare_run(&self, name: &str, assigned_cidr: &str) -> Result<(), RuntimeError> {
        prepare_guest_run_env(name, assigned_cidr)
    }

    fn deliver_run_token(
        &self,
        name: &str,
        run_id: &str,
        token: &str,
        assigned_cidr: &str,
    ) -> Result<(), RuntimeError> {
        if !cfg!(target_os = "linux") {
            return Err("credential delivery requires Linux".into());
        }
        let guest_path = run_token_path(run_id)?;
        if !valid_jwt_token(token) {
            return Err("invalid run JWT token".into());
        }
        let _ = self.remove_run_token(name, run_id);
        prepare_guest_run_env(name, assigned_cidr)?;
        let staging = PathBuf::from("/run/agentcluster/credential-staging");
        fs::create_dir_all(&staging)
            .map_err(|e| format!("create staging dir {}: {e}", staging.display()))?;
        #[cfg(unix)]
        fs::set_permissions(&staging, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("set permissions on staging dir {}: {e}", staging.display()))?;
        let host_path = staging.join(format!("{name}-{run_id}"));
        let _ = fs::remove_file(&host_path);
        let mut file = fs::OpenOptions::new();
        file.write(true).create_new(true);
        #[cfg(unix)]
        file.mode(0o600);
        let mut file = file
            .open(&host_path)
            .map_err(|e| format!("open staging token file {}: {e}", host_path.display()))?;
        let copied = (|| {
            file.write_all(token.as_bytes())
                .map_err(|e| format!("write staging token file: {e}"))?;
            drop(file);
            command(
                "machinectl",
                &[
                    "copy-to",
                    name,
                    host_path.to_str().ok_or("invalid staging path")?,
                    &guest_path,
                ],
            )
        })();
        let _ = fs::remove_file(&host_path);
        if let Err(error) = copied {
            let _ = self.remove_run_token(name, run_id);
            return Err(error);
        }
        let configured = guest_command(name, "chmod", &["0600", &guest_path])
            .and_then(|_| guest_command(name, "chown", &["agent:agent", &guest_path]));
        if configured.is_err() {
            let _ = self.remove_run_token(name, run_id);
        }
        configured.map(|_| ())
    }

    fn read_run_token(&self, name: &str, run_id: &str) -> Result<String, RuntimeError> {
        if !cfg!(target_os = "linux") {
            return Err("credential read requires Linux".into());
        }
        let path = run_token_path(run_id)?;
        let token = guest_command(name, "cat", &[&path])?;
        if !valid_jwt_token(&token) {
            return Err("invalid run JWT token".into());
        }
        Ok(token)
    }

    fn remove_run_token(&self, name: &str, run_id: &str) -> Result<(), RuntimeError> {
        let path = run_token_path(run_id)?;
        guest_command(name, "rm", &["-f", &path]).map(|_| ())
    }

    fn ensure_run_workdir(&self, name: &str, run_id: &str) -> Result<String, RuntimeError> {
        run_token_path(run_id)?;
        if append_only_workspace() {
            let run_dir = format!("/workspace/out/{name}/runs/{run_id}");
            guest_command_as(
                name,
                Some("--uid=agent"),
                "install",
                &["-d", "-m", "0700", &run_dir],
            )?;
            return Ok(run_dir);
        }
        let run_dir = format!("/workspace/runs/{run_id}");
        guest_command(
            name,
            "install",
            &[
                "-d",
                "-m",
                "0750",
                "-o",
                "agent",
                "-g",
                "agent",
                "/workspace/runs",
                &run_dir,
            ],
        )?;
        Ok(run_dir)
    }

    fn prepare_artifact_output(
        &self,
        name: &str,
        run_id: &str,
    ) -> Result<Option<String>, RuntimeError> {
        if !append_only_workspace() {
            return Ok(None);
        }
        let path = format!("{}/artifacts", self.ensure_run_workdir(name, run_id)?);
        guest_command_as(
            name,
            Some("--uid=agent"),
            "install",
            &["-d", "-m", "0700", &path],
        )?;
        Ok(Some(path))
    }

    fn start_service(&self, name: &str, unit: &str) -> Result<PathBuf, RuntimeError> {
        validate_unit_name(unit)?;
        command("systemctl", &["--machine", name, "start", unit])?;
        let pid: u32 = command(
            "machinectl",
            &["show", name, "--property=Leader", "--value"],
        )?
        .parse()?;
        Ok(format!("/proc/{pid}/root").into())
    }

    fn service_exit(&self, name: &str, unit: &str) -> Option<&'static str> {
        validate_unit_name(unit).ok()?;
        let status = command(
            "systemctl",
            &[
                "--machine",
                name,
                "show",
                unit,
                "--property=ActiveState,Result,ExecMainCode,ExecMainStatus",
            ],
        )
        .ok()?;
        service_exit_reason(&status).inspect(|_| {
            eprintln!("guest service {name} {unit}: {}", status.replace('\n', " "));
        })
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

fn valid_jwt_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 4096
        && token.split('.').count() == 3
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn validate_gateway_url(base: &str) -> Result<String, RuntimeError> {
    if base.contains('#') {
        return Err("invalid AGENTCLUSTER_GATEWAY_URL".into());
    }
    let uri: axum::http::Uri = base
        .parse()
        .map_err(|_| "invalid AGENTCLUSTER_GATEWAY_URL")?;
    if !matches!(uri.scheme_str(), Some("http" | "https")) {
        return Err("invalid AGENTCLUSTER_GATEWAY_URL".into());
    }
    let auth = uri.authority().ok_or("invalid AGENTCLUSTER_GATEWAY_URL")?;
    if auth.as_str().contains('@') || auth.host().is_empty() {
        return Err("invalid AGENTCLUSTER_GATEWAY_URL".into());
    }
    if uri.query().is_some() || uri.path().is_empty() || uri.path() == "/" {
        return Err("invalid AGENTCLUSTER_GATEWAY_URL".into());
    }
    Ok(base.trim_end_matches('/').to_owned())
}

fn service_exit_reason(status: &str) -> Option<&'static str> {
    if !status
        .lines()
        .any(|line| matches!(line, "ActiveState=failed" | "ActiveState=inactive"))
    {
        return None;
    }
    Some(if status.lines().any(|line| line == "Result=oom-kill") {
        "agent service killed by OOM before readiness"
    } else if status.lines().any(|line| line == "ExecMainStatus=200") {
        "agent service failed to enter working directory"
    } else if status.lines().any(|line| line == "ExecMainStatus=203") {
        "agent service failed to execute startup program"
    } else {
        "agent service exited before readiness; inspect container journal"
    })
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
fn detects_early_service_exit_without_rejecting_startup() {
    assert_eq!(
        service_exit_reason("ActiveState=activating\nResult=success"),
        None
    );
    assert_eq!(
        service_exit_reason("ActiveState=failed\nResult=oom-kill\nExecMainStatus=9"),
        Some("agent service killed by OOM before readiness")
    );
}

#[test]
fn gateway_url_and_jwt_validation() {
    assert_eq!(
        validate_gateway_url("http://10.247.0.1:8787/providers/openai/v1/").unwrap(),
        "http://10.247.0.1:8787/providers/openai/v1"
    );
    assert_eq!(
        validate_gateway_url("https://gw.example.internal/v1").unwrap(),
        "https://gw.example.internal/v1"
    );
    for bad in [
        "ftp://gw.internal/v1",
        "http://user:pass@gw.internal/v1",
        "http://gw.internal/",
        "http://gw.internal/v1?foo=1",
        "http://gw.internal/v1#frag",
    ] {
        assert!(validate_gateway_url(bad).is_err(), "{bad}");
    }
    assert!(valid_jwt_token("aaa.bbb.ccc"));
    assert!(!valid_jwt_token("not-a-jwt"));
    assert!(!valid_jwt_token("a.b.c.d"));
    assert!(!valid_jwt_token("a.b.c$"));
}

#[test]
fn generated_system_and_codex_unit_parse_as_nix() {
    for source in [
        system_flake("path:/nix/store/test", "aarch64-linux"),
        include_str!("codex-service.nix").to_owned(),
        include_str!("listener-service.nix").to_owned(),
        include_str!("../nix/mk-agent.nix").to_owned(),
        include_str!("../nix/mk-agent-container.nix").to_owned(),
        include_str!("../nix/agent-module.nix").to_owned(),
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
