//! 单次 Run 独占临时目录（只读 inputs、内存盘 profiles、可写 scratch）的准备、动态挂载与彻底清理。

use crate::{
    application::runtime::{HydratedInput, MaterializedProfile, RuntimeError},
    concept::ids,
};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

pub struct RunDirs {
    pub inputs: PathBuf,
    pub profiles: PathBuf,
    pub output: PathBuf,
}

fn instance_root(root: &Path, instance_id: &str) -> Result<PathBuf, RuntimeError> {
    if !ids::valid_id(instance_id) || !instance_id.starts_with("inst_") {
        return Err("invalid instance id".into());
    }
    let runs = root.join("runs");
    if runs.is_symlink() {
        return Err("invalid runs directory".into());
    }
    fs::create_dir_all(&runs)?;
    let target = runs.join(instance_id);
    if target.is_symlink() {
        return Err("invalid instance run directory".into());
    }
    Ok(target)
}

/// 为单次 Run 创建隔离的 `inputs`、`profiles`（Linux 下优先挂 tmpfs）与 `out` 目录。
pub fn prepare_run_dirs(
    root: &Path,
    instance_id: &str,
    inputs: &[HydratedInput],
    profiles: &[MaterializedProfile],
) -> Result<RunDirs, RuntimeError> {
    let run_root = instance_root(root, instance_id)?;
    fs::DirBuilder::new().mode(0o755).create(&run_root)?;
    let dirs = RunDirs {
        inputs: run_root.join("inputs"),
        profiles: run_root.join("profiles"),
        output: run_root.join("out"),
    };
    let setup = (|| -> Result<(), RuntimeError> {
        fs::DirBuilder::new().mode(0o755).create(&dirs.inputs)?;
        fs::DirBuilder::new().mode(0o755).create(&dirs.profiles)?;
        mount_profiles_tmpfs(&dirs.profiles);
        fs::DirBuilder::new().mode(0o700).create(&dirs.output)?;
        for item in inputs {
            write_readonly_tree(&dirs.inputs, &item.mount_name, &item.bytes)?;
        }
        for profile in profiles {
            write_profile_dir(&dirs.profiles, profile)?;
        }
        Ok(())
    })();
    if let Err(err) = setup {
        let _ = remove_run_dirs(root, instance_id);
        return Err(err);
    }
    Ok(dirs)
}

pub fn mount_profile_into_run(
    root: &Path,
    instance_id: &str,
    profile: &MaterializedProfile,
) -> Result<String, RuntimeError> {
    let run_root = instance_root(root, instance_id)?;
    let profiles_dir = run_root.join("profiles");
    if !profiles_dir.is_dir() || profiles_dir.is_symlink() {
        return Err("run profile mount directory missing".into());
    }
    write_profile_dir(&profiles_dir, profile)?;
    Ok(format!("/run/profiles/{}", profile.name))
}

pub fn unmount_profile_from_run(
    root: &Path,
    instance_id: &str,
    name: &str,
) -> Result<(), RuntimeError> {
    if !crate::concept::profile::valid_profile_name(name) {
        return Err("invalid profile name".into());
    }
    let run_root = instance_root(root, instance_id)?;
    let target = run_root.join("profiles").join(name);
    if target.is_symlink() {
        return Err("invalid profile path".into());
    }
    if target.try_exists()? {
        make_tree_writable(&target);
    }
    match fs::remove_dir_all(&target) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err.into()),
    }
}

pub fn remove_run_dirs(root: &Path, instance_id: &str) -> io::Result<()> {
    if !ids::valid_id(instance_id) || !instance_id.starts_with("inst_") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid instance id",
        ));
    }
    let base = root.join("runs");
    if !base.try_exists()? {
        return Ok(());
    }
    if base.is_symlink() {
        return Err(io::Error::other("invalid runs root"));
    }
    let target = base.join(instance_id);
    if target.is_symlink() {
        return Err(io::Error::other("invalid instance run directory"));
    }
    if !target.try_exists()? {
        return Ok(());
    }
    unmount_profiles_tmpfs(&target.join("profiles"));
    // 确保只读文件与目录可被宿主机回收删除。
    make_tree_writable(&target);
    fs::remove_dir_all(&target)
}

fn write_readonly_tree(base: &Path, rel_path: &str, bytes: &[u8]) -> Result<(), RuntimeError> {
    if !ids::valid_relative_path(rel_path) {
        return Err("invalid relative mount path".into());
    }
    let dest = base.join(rel_path);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o444)
        .open(&dest)?;
    file.write_all(bytes)?;
    file.set_permissions(fs::Permissions::from_mode(0o444))?;
    Ok(())
}

fn write_profile_dir(
    profiles_root: &Path,
    profile: &MaterializedProfile,
) -> Result<(), RuntimeError> {
    let stage = profiles_root.join(format!(".tmp.{}.{}", profile.name, ids::random_hex(6)?));
    let final_dir = profiles_root.join(&profile.name);
    fs::DirBuilder::new().mode(0o700).create(&stage)?;
    let write_res = (|| -> Result<(), RuntimeError> {
        let file_mode = if profile.read_only { 0o444 } else { 0o666 };
        let dir_mode = if profile.read_only { 0o555 } else { 0o777 };
        for (rel, bytes) in &profile.files {
            if !ids::valid_relative_path(rel) {
                return Err("invalid profile file path".into());
            }
            let path = stage.join(rel);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?;
            file.write_all(bytes)?;
            file.set_permissions(fs::Permissions::from_mode(file_mode))?;
        }
        fs::set_permissions(&stage, fs::Permissions::from_mode(dir_mode))?;
        Ok(())
    })();
    if let Err(err) = write_res {
        make_tree_writable(&stage);
        let _ = fs::remove_dir_all(&stage);
        return Err(err);
    }
    if final_dir.try_exists()? {
        let old = profiles_root.join(format!(".old.{}.{}", profile.name, ids::random_hex(6)?));
        fs::rename(&final_dir, &old)?;
        if let Err(err) = fs::rename(&stage, &final_dir) {
            let _ = fs::rename(&old, &final_dir);
            make_tree_writable(&stage);
            let _ = fs::remove_dir_all(&stage);
            return Err(err.into());
        }
        make_tree_writable(&old);
        let _ = fs::remove_dir_all(&old);
    } else {
        fs::rename(&stage, &final_dir)?;
    }
    Ok(())
}

fn make_tree_writable(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return;
        }
        if meta.is_dir() {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
            if let Ok(entries) = fs::read_dir(path) {
                for entry in entries.flatten() {
                    make_tree_writable(&entry.path());
                }
            }
        } else {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }
    }
}

#[cfg(target_os = "linux")]
fn mount_profiles_tmpfs(dir: &Path) {
    // 具备特权时将 profiles 目录挂为内存盘 tmpfs（不落盘、重启清零）；非特权单测环境静默回退。
    // SAFETY: geteuid 无入参且无内存副作用。
    if unsafe { libc::geteuid() } == 0 {
        let _ = std::process::Command::new("mount")
            .args([
                "-t",
                "tmpfs",
                "-o",
                "mode=0755,size=64m,noexec,nosuid,nodev",
                "tmpfs",
            ])
            .arg(dir)
            .status();
    }
}

#[cfg(not(target_os = "linux"))]
fn mount_profiles_tmpfs(_dir: &Path) {}

#[cfg(target_os = "linux")]
fn unmount_profiles_tmpfs(dir: &Path) {
    // SAFETY: geteuid 无入参且无内存副作用。
    if unsafe { libc::geteuid() } == 0 && dir.is_dir() {
        let _ = std::process::Command::new("umount")
            .arg("-l")
            .arg(dir)
            .status();
    }
}

#[cfg(not(target_os = "linux"))]
fn unmount_profiles_tmpfs(_dir: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn prepares_ephemeral_inputs_dynamic_profiles_and_cleans_up_completely() {
        let root =
            std::env::temp_dir().join(format!("ac-run-dirs-{}", ids::random_hex(8).unwrap()));
        fs::create_dir_all(&root).unwrap();
        let inputs = vec![HydratedInput {
            mount_name: "docs/spec.md".into(),
            sha256: ids::sha256_hex(b"spec v1"),
            bytes: b"spec v1".to_vec(),
        }];
        let mut init_files = BTreeMap::new();
        init_files.insert("cookies.json".into(), b"[{\"k\":\"v\"}]".to_vec());
        let profiles = vec![MaterializedProfile {
            name: "browser".into(),
            read_only: true,
            files: init_files,
        }];
        let dirs = prepare_run_dirs(&root, "inst_demo", &inputs, &profiles).unwrap();
        assert_eq!(
            fs::read(dirs.inputs.join("docs/spec.md")).unwrap(),
            b"spec v1"
        );
        assert_eq!(
            fs::read(dirs.profiles.join("browser/cookies.json")).unwrap(),
            b"[{\"k\":\"v\"}]"
        );

        let mut dyn_files = BTreeMap::new();
        dyn_files.insert("token".into(), b"secret-token".to_vec());
        let mount_path = mount_profile_into_run(
            &root,
            "inst_demo",
            &MaterializedProfile {
                name: "auth".into(),
                read_only: true,
                files: dyn_files,
            },
        )
        .unwrap();
        assert_eq!(mount_path, "/run/profiles/auth");
        assert_eq!(
            fs::read(dirs.profiles.join("auth/token")).unwrap(),
            b"secret-token"
        );

        unmount_profile_from_run(&root, "inst_demo", "auth").unwrap();
        assert!(!dirs.profiles.join("auth").exists());

        remove_run_dirs(&root, "inst_demo").unwrap();
        assert!(!root.join("runs/inst_demo").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn scratch_removal_never_follows_a_link_out_of_the_instance() {
        let root = std::env::temp_dir().join(format!("ac-link-{}", ids::random_hex(8).unwrap()));
        fs::create_dir_all(root.join("runs")).unwrap();
        let outside = root.join("keep");
        fs::write(&outside, "important").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("runs/inst_escape")).unwrap();
        assert!(remove_run_dirs(&root, "inst_escape").is_err());
        assert!(outside.exists());
        let _ = fs::remove_dir_all(&root);
    }
}
