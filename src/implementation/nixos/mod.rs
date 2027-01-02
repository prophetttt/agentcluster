//! 无状态 NixOS `systemd-nspawn` 容器生命周期驱动。
//! 实现后端无关的 `RuntimeDriver` / `GuestProcess`，未来可直接并列扩展 `FirecrackerDriver`。

use crate::{
    application::{
        runtime::{
            CollectedArtifact, GuestProcess, GuestProcessControl, InstanceHandle,
            MaterializedProfile, Provision, ProvisionedRun, RuntimeDriver, RuntimeError,
            StdioProcess,
        },
        startup::StartupLog,
    },
    concept::{network::UserNetwork, resources::Limits},
    implementation::artifacts,
};
use futures_util::future::BoxFuture;
use ring::digest::{SHA256, digest};
use std::{fs, path::PathBuf, process::Command, sync::Arc};
use tokio::sync::Mutex as AsyncMutex;

mod build;
mod scratch;
mod user_network;
mod workspace;

use build::{build_output, command, system_flake};
use workspace::{prepare_guest, verify_mounts};

pub struct LocalNixos {
    root: PathBuf,
}

impl LocalNixos {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }
}

struct NspawnProcessControl {
    container: String,
    unit: String,
    child_pid: Arc<AsyncMutex<Option<u32>>>,
}

impl GuestProcessControl for NspawnProcessControl {
    fn kill(&self) -> BoxFuture<'_, ()> {
        let container = self.container.clone();
        let unit = self.unit.clone();
        let child_pid = self.child_pid.clone();
        Box::pin(async move {
            #[cfg(target_os = "linux")]
            if let Some(pid) = child_pid.lock().await.take() {
                // SAFETY: 向已派生且仍在运行表中的子进程发送 SIGKILL。
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGKILL);
                }
            }
            #[cfg(not(target_os = "linux"))]
            let _ = child_pid.lock().await.take();
            let _ = tokio::task::spawn_blocking(move || stop_systemd_unit(&container, &unit)).await;
        })
    }
}

impl RuntimeDriver for LocalNixos {
    fn driver_kind(&self) -> &'static str {
        "nspawn"
    }

    fn spawn_stdio(&self, s: &StdioProcess) -> std::io::Result<GuestProcess> {
        use std::process::Stdio;
        if !cfg!(target_os = "linux") {
            return Err(std::io::ErrorKind::Unsupported.into());
        }
        let mut child = tokio::process::Command::new("systemd-run")
            .env_clear()
            .env("PATH", "/run/current-system/sw/bin")
            .arg(format!("--machine={}", s.instance.container_name))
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
                "--setenv=INPUT_DIR=/workspace/inputs",
                "--setenv=PROFILE_DIR=/run/profiles",
            ])
            .arg(format!("--working-directory={}", s.directory))
            .arg(format!("--setenv=ARTIFACT_DIR={}", s.artifact_dir))
            .arg(format!("--property=RuntimeMaxSec={}s", s.seconds))
            .arg("--")
            .arg(format!("/run/current-system/sw/bin/{}", s.program))
            .args(&s.args)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("missing stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("missing stdout"))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| std::io::Error::other("missing stderr"))?;
        let pid = Arc::new(AsyncMutex::new(child.id()));
        let control = Arc::new(NspawnProcessControl {
            container: s.instance.container_name.clone(),
            unit: s.unit.clone(),
            child_pid: pid.clone(),
        });
        let wait = Box::pin(async move {
            let status = child.wait().await?;
            *pid.lock().await = None;
            Ok(status.code().unwrap_or(-1))
        });
        Ok(GuestProcess {
            stdin: Box::pin(stdin),
            stdout: Box::pin(stdout),
            stderr: Box::pin(stderr),
            wait,
            control,
        })
    }

    fn provision(&self, request: Provision) -> Result<ProvisionedRun, RuntimeError> {
        let Provision {
            instance,
            run_id,
            ref environment,
            limits,
            ref network,
            ref inputs,
            ref profiles,
        } = request;
        let name = instance.container_name.as_str();
        let id = instance.instance_id.as_str();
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
        if !crate::concept::ids::valid_run_id(&run_id) || !crate::concept::ids::valid_id(id) {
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
        let root = self.root.canonicalize()?;
        log.next("build_inputs");
        let flake = system_flake(&flake_ref, system);
        let source = serde_json::to_vec(&(environment, &flake))?;
        let hash = digest(&SHA256, &source);
        let revision = hash.as_ref()[..12]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let artifact_cache_dir = root.join("revisions");
        fs::create_dir_all(&artifact_cache_dir)?;
        let cached = artifact_cache_dir.join(&revision);
        let cache = match cached.try_exists() {
            Ok(true) => "hit",
            Ok(false) if cached.is_symlink() => "broken_link",
            Ok(false) => "miss",
            Err(err) => return Err(err.into()),
        };
        eprintln!(
            "instance_startup container={name} scope=provision stage=cache_lookup revision={revision} event={cache}"
        );
        let system_path = if cache == "hit" {
            log.next("cache_hit");
            cached.canonicalize()?.to_string_lossy().into_owned()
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
                    cached.to_str().ok_or("invalid revision cache path")?,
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

        log.next("prepare_ephemeral_dirs");
        let run_dirs = scratch::prepare_run_dirs(&root, id, inputs, profiles)?;
        let created = (|| -> Result<(), RuntimeError> {
            command(
                "install",
                &[
                    "-d",
                    "-m",
                    "0700",
                    "-o",
                    "1000",
                    run_dirs.output.to_str().ok_or("invalid output path")?,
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
            let _ = scratch::remove_run_dirs(&root, id);
            return Err(err);
        }

        let startup = (|| -> Result<(), RuntimeError> {
            let unit = format!("container@{name}.service");
            log.next("network_lock");
            let _guard = user_network::lock(&network.cidr)?;
            log.next("network_attach");
            user_network::attach(
                name,
                network,
                &bridge,
                &run_dirs.inputs,
                &run_dirs.profiles,
                &run_dirs.output,
            )?;
            log.next("set_limits");
            self.set_limits(&instance, limits)?;
            log.next("container_start");
            command("nixos-container", &["start", name])?;
            log.next("check_active");
            command("systemctl", &["is-active", "--quiet", &unit])?;
            log.next("verify_mounts");
            verify_mounts(name, &run_dirs.inputs, &run_dirs.profiles, &run_dirs.output)?;
            log.next("prepare_guest");
            prepare_guest(name, &network.cidr, &run_id)
        })();
        log.finish(startup.is_ok());
        if let Err(err) = startup {
            let cleanup = StartupLog::new(context, "rollback_destroy");
            let ok = self.destroy(&instance).is_ok();
            cleanup.finish(ok);
            return Err(err);
        }
        let work_dir = format!("/workspace/out/{name}/runs/{run_id}");
        Ok(ProvisionedRun {
            system_path,
            artifact_dir: format!("{work_dir}/artifacts"),
            work_dir,
            input_dir: "/workspace/inputs".to_owned(),
            profile_dir: "/run/profiles".to_owned(),
        })
    }

    fn set_limits(&self, instance: &InstanceHandle, limits: Limits) -> Result<(), RuntimeError> {
        let unit = format!("container@{}.service", instance.container_name);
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

    fn mount_profile(
        &self,
        instance: &InstanceHandle,
        profile: &MaterializedProfile,
    ) -> Result<String, RuntimeError> {
        scratch::mount_profile_into_run(&self.root, &instance.instance_id, profile)
    }

    fn unmount_profile(&self, instance: &InstanceHandle, name: &str) -> Result<(), RuntimeError> {
        scratch::unmount_profile_from_run(&self.root, &instance.instance_id, name)
    }

    fn collect_artifacts(
        &self,
        instance: &InstanceHandle,
        run_id: &str,
    ) -> Result<Vec<CollectedArtifact>, RuntimeError> {
        Ok(artifacts::collect_run_artifacts(
            &self.root,
            &instance.instance_id,
            run_id,
        )?)
    }

    fn destroy(&self, instance: &InstanceHandle) -> Result<(), RuntimeError> {
        let name = &instance.container_name;
        let _ = command("nixos-container", &["stop", name]);
        let result = command("nixos-container", &["destroy", name]);
        let unit = format!("container@{name}.service");
        let _ = command("systemctl", &["revert", &unit]);
        result?;
        user_network::release(name)?;
        if let Err(err) = scratch::remove_run_dirs(&self.root, &instance.instance_id) {
            eprintln!(
                "ephemeral run cleanup failed instance={} kind={:?}",
                instance.instance_id,
                err.kind()
            );
        }
        Ok(())
    }
}

fn stop_systemd_unit(name: &str, unit: &str) -> Result<(), RuntimeError> {
    validate_unit_name(unit)?;
    let stop = command("systemctl", &["--machine", name, "stop", unit]);
    if let Err(error) = stop {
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
