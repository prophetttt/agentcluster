//! 验证容器内的只读输入挂载、Profile 挂载与可写暂存目录，并初始化 `$ARTIFACT_DIR`。

use super::{RuntimeError, command, user_network};
use std::{fs, path::PathBuf};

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
        "--uid=agent",
        "--",
        &executable,
    ];
    flags.extend_from_slice(args);
    command("systemd-run", &flags).map_err(|err| format!("container {name}: {tool}: {err}").into())
}

pub(super) fn verify_mounts(
    name: &str,
    inputs: &std::path::Path,
    profiles: &std::path::Path,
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
        (inputs, "workspace/inputs"),
        (profiles, "run/profiles"),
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

fn verify_mount_modes(name: &str) -> Result<(), RuntimeError> {
    let pid = command(
        "machinectl",
        &["show", name, "--property=Leader", "--value"],
    )?
    .parse::<u32>()?;
    let mounts = fs::read_to_string(format!("/proc/{pid}/mountinfo"))?;
    let output = format!("/workspace/out/{name}");
    for (target, mode) in [
        ("/workspace/inputs", "ro"),
        ("/run/profiles", "rw"),
        (output.as_str(), "rw"),
    ] {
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
    guest_command(name, "test", &["-r", "/workspace/inputs"])?;
    guest_command(name, "test", &["-x", "/workspace/inputs"])?;
    guest_command(name, "test", &["-r", "/run/profiles"])?;
    guest_command(name, "test", &["-w", &output])?;
    guest_command(name, "test", &["-x", &output])?;
    Ok(())
}

pub(super) fn prepare_guest(name: &str, cidr: &str, run_id: &str) -> Result<(), RuntimeError> {
    user_network::verify(name, cidr)?;
    for attempt in 1..=10 {
        match verify_mount_modes(name) {
            Ok(()) => break,
            Err(err) if attempt == 10 => return Err(err),
            Err(_) => {
                eprintln!(
                    "instance_startup container={name} stage=verify_mounts event=retry attempt={attempt}"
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
