use crate::blueprint::{Package, Settings};
use ring::digest::{SHA256, digest};
use std::{error::Error, fs, path::PathBuf, process::Command};

type RuntimeError = Box<dyn Error + Send + Sync>;

pub struct Running {
    pub name: String,
    pub system_path: String,
}

fn command(program: &str, args: &[&str]) -> Result<String, RuntimeError> {
    let output = Command::new(program)
        .args(args)
        .env_remove("AGENTCLUSTER_ADMIN_TOKEN")
        .output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "{program} failed: {}",
            stderr.chars().take(2000).collect::<String>()
        )
        .into());
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

pub fn provision(
    id: &str,
    name: &str,
    package: &Package,
    settings: &Settings,
) -> Result<Running, RuntimeError> {
    if name.len() > 11
        || !name.starts_with("ac-")
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err("invalid container name".into());
    }
    let preview = package.preview()?;
    if !preview.build.lifecycle.is_empty() {
        return Err("this container driver does not support lifecycle hooks".into());
    }
    settings.validate()?;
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
        return Err("this container driver does not support the requested runtime bindings".into());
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
    let memory = settings.resources.memory_bytes()?;
    let cpu = settings.resources.cpu_percent()?;
    let pids = settings.resources.pids.to_string();
    let source = serde_json::to_vec(&(&package.files, settings, &flake_ref, system))?;
    let hash = digest(&SHA256, &source);
    let revision = hash.as_ref()[..12]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let artifact_dir = root.join("artifacts");
    fs::create_dir_all(&artifact_dir)?;
    let artifact = artifact_dir.join(&revision);
    let system_path = if artifact.exists() {
        artifact.canonicalize()?.to_string_lossy().into_owned()
    } else {
        let build_dir = root.join("staging").join(format!("{revision}-{id}"));
        fs::create_dir_all(&build_dir)?;
        for (name, content) in &package.files {
            let target = build_dir.join(name);
            fs::create_dir_all(target.parent().ok_or("invalid package path")?)?;
            fs::write(target, content)?;
        }
        fs::write(
            build_dir.join("settings.json"),
            serde_json::to_vec(settings)?,
        )?;
        let flake = format!(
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
          modules = [ {{
            boot.isContainer = true;
            system.stateVersion = "25.11";
            networking.interfaces.eth0.useDHCP = true;
            networking.nameservers = settings.network.dns;
            fileSystems = builtins.listToAttrs (map (t: {{
              name = t.target;
              value = {{ device = "tmpfs"; fsType = "tmpfs"; options = [ "size=${{t.size}}" "mode=1777" ]; }};
            }}) settings.filesystem.tmpfs);
            users.groups.agent = {{ }};
            users.users.agent = {{ isNormalUser = true; group = "agent"; home = "/home/agent"; }};
            environment.systemPackages = [ bundle ];
            environment.sessionVariables = settings.environment;
            environment.etc."agentcluster/manifest.json".source = "${{bundle}}/share/agentcluster/manifest.json";
            environment.etc."agentcluster/settings.json".text = builtins.toJSON settings;
          }} ];
        }}).config.system.build.toplevel; }};
    }}"#
        );
        fs::write(build_dir.join("flake.nix"), flake)?;
        let built = command(
            "nix",
            &[
                "build",
                "--out-link",
                artifact.to_str().ok_or("invalid artifact path")?,
                "--print-out-paths",
                &format!("path:{}#system", build_dir.display()),
            ],
        );
        let _ = fs::remove_dir_all(&build_dir);
        built?
    };
    if !system_path.starts_with("/nix/store/") || system_path.lines().count() != 1 {
        return Err("nix returned an invalid system path".into());
    }
    if let Err(error) = command(
        "nixos-container",
        &[
            "create",
            name,
            "--system-path",
            &system_path,
            "--bridge",
            &bridge,
        ],
    ) {
        return Err(error);
    }
    let unit = format!("container@{name}.service");
    let limits = [
        format!("MemoryMax={memory}"),
        format!("CPUQuota={cpu}%"),
        format!("TasksMax={pids}"),
    ];
    if let Err(err) = command(
        "systemctl",
        &[
            "set-property",
            "--runtime",
            &unit,
            &limits[0],
            &limits[1],
            &limits[2],
        ],
    )
    .and_then(|_| command("nixos-container", &["start", name]))
    .and_then(|_| command("systemctl", &["is-active", "--quiet", &unit]))
    {
        let _ = destroy(name);
        return Err(err);
    }
    Ok(Running {
        name: name.into(),
        system_path,
    })
}

pub fn destroy(name: &str) -> Result<(), RuntimeError> {
    let _ = command("nixos-container", &["stop", name]);
    let result = command("nixos-container", &["destroy", name]);
    let unit = format!("container@{name}.service");
    let _ = command("systemctl", &["revert", &unit]);
    result.map(|_| ())
}

pub fn is_active(name: &str) -> bool {
    let unit = format!("container@{name}.service");
    command("systemctl", &["is-active", "--quiet", &unit]).is_ok()
}
