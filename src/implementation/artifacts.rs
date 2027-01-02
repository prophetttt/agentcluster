//! 最终产物防逃逸收集适配器（Linux `openat2` + 单遍 SHA-256 + MIME 推断）。
//! 仅收集 `$ARTIFACT_DIR` 顶层可见普通文件，绝不持久化到宿主机本地工作区，也绝不收集临时草稿目录。

use crate::{
    application::runtime::CollectedArtifact,
    concept::ids::{self, valid_file_name},
};
use ring::digest;
use std::{
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
};

pub const MAX_ARTIFACT_BYTES: u64 = 256 << 20;

/// 列出目录下的非隐藏常规文件。
pub fn visible_files(directory: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if !entry.file_name().as_encoded_bytes().starts_with(b".") && entry.file_type()?.is_file() {
            files.push(entry.path());
        }
    }
    files.sort_unstable();
    Ok(files)
}

/// 单遍流式读取并计算 SHA-256，防止超出上限或中途文件变化。
fn read_and_hash(mut reader: impl Read, max_bytes: u64) -> io::Result<(Vec<u8>, String)> {
    let mut ctx = digest::Context::new(&digest::SHA256);
    let mut out = Vec::new();
    let mut buf = [0u8; 16384];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if (out.len() + n) as u64 > max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "artifact exceeds maximum allowed size",
            ));
        }
        ctx.update(&buf[..n]);
        out.extend_from_slice(&buf[..n]);
    }
    let hash = ctx.finish();
    Ok((out, ids::encode_hex(hash.as_ref())))
}

/// 从指定实例的 `$ARTIFACT_DIR` 安全收集最终产物并计算单遍 SHA-256。
#[cfg(target_os = "linux")]
pub fn collect_run_artifacts(
    root: &Path,
    instance_id: &str,
    run_id: &str,
) -> io::Result<Vec<CollectedArtifact>> {
    use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
    if !ids::valid_id(instance_id) || !ids::valid_run_id(run_id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid Run artifact location",
        ));
    }
    let root = root.canonicalize()?;
    let runs_root = root.join("runs");
    if !runs_root.try_exists()? {
        return Ok(Vec::new());
    }
    let base = File::open(&runs_root)?;
    let relative = PathBuf::from(instance_id)
        .join("out")
        .join("runs")
        .join(run_id)
        .join("artifacts");
    let source = match open_artifact_path(&base, &relative, libc::O_DIRECTORY) {
        Ok(dir) => dir,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let entries = visible_files(Path::new(&format!("/proc/self/fd/{}", source.as_raw_fd())))?;
    let mut collected = Vec::with_capacity(entries.len());
    for entry in entries {
        let name = entry
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| valid_file_name(s))
            .ok_or_else(|| io::Error::other("invalid artifact filename"))?;
        let file = open_artifact_path(&source, Path::new(name), 0)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.nlink() != 1 {
            return Err(io::Error::other(
                "artifact must be a regular file with one link",
            ));
        }
        if metadata.len() > MAX_ARTIFACT_BYTES {
            return Err(io::Error::other("artifact exceeds size limit"));
        }
        let input = File::open(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
        let mut limited = input.take(metadata.len());
        let (bytes, sha256) = read_and_hash(&mut limited, MAX_ARTIFACT_BYTES)?;
        let after = file.metadata()?;
        if limited.limit() != 0
            || metadata.len() != after.len()
            || metadata.mtime() != after.mtime()
            || metadata.mtime_nsec() != after.mtime_nsec()
        {
            return Err(io::Error::other("artifact changed during collection"));
        }
        collected.push(CollectedArtifact {
            original_name: name.to_owned(),
            sha256,
            media_type: ids::infer_media_type(name).to_owned(),
            size_bytes: bytes.len() as u64,
            bytes,
        });
    }
    Ok(collected)
}

#[cfg(not(target_os = "linux"))]
pub fn collect_run_artifacts(
    root: &Path,
    instance_id: &str,
    run_id: &str,
) -> io::Result<Vec<CollectedArtifact>> {
    if !ids::valid_id(instance_id) || !ids::valid_run_id(run_id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid Run artifact location",
        ));
    }
    let dir = root
        .join("runs")
        .join(instance_id)
        .join("out")
        .join("runs")
        .join(run_id)
        .join("artifacts");
    if !dir.try_exists()? {
        return Ok(Vec::new());
    }
    let entries = visible_files(&dir)?;
    let mut collected = Vec::with_capacity(entries.len());
    for entry in entries {
        let name = entry
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| valid_file_name(s))
            .ok_or_else(|| io::Error::other("invalid artifact filename"))?;
        let meta = fs::symlink_metadata(&entry)?;
        if !meta.is_file() || meta.file_type().is_symlink() {
            return Err(io::Error::other("artifact must be a regular file"));
        }
        if meta.len() > MAX_ARTIFACT_BYTES {
            return Err(io::Error::other("artifact exceeds size limit"));
        }
        let file = File::open(&entry)?;
        let (bytes, sha256) = read_and_hash(file.take(meta.len()), MAX_ARTIFACT_BYTES)?;
        collected.push(CollectedArtifact {
            original_name: name.to_owned(),
            sha256,
            media_type: ids::infer_media_type(name).to_owned(),
            size_bytes: bytes.len() as u64,
            bytes,
        });
    }
    Ok(collected)
}

#[cfg(target_os = "linux")]
fn open_artifact_path(parent: &File, path: &Path, flags: libc::c_int) -> io::Result<File> {
    use std::{
        ffi::CString,
        os::fd::{AsRawFd, FromRawFd},
    };
    let path = CString::new(path.as_os_str().as_encoded_bytes())?;
    // SAFETY: open_how 允许全零初始化。
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_PATH | libc::O_CLOEXEC | flags) as u64;
    how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_XDEV;
    // SAFETY: parent fd 与指针在系统调用期间保持有效。
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            parent.as_raw_fd(),
            path.as_ptr(),
            &how,
            size_of_val(&how),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat2 返回新分配的文件描述符所有权。
    Ok(unsafe { File::from_raw_fd(fd as _) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_only_visible_regular_artifacts_with_single_pass_sha256() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("ac-collect-{}", ids::random_hex(8).unwrap()));
        let run_dir = root.join("runs/inst_1/out/runs/run_1");
        let artifacts = run_dir.join("artifacts");
        fs::create_dir_all(&artifacts)?;
        let result = (|| {
            fs::write(run_dir.join("scratch.tmp"), b"never collect")?;
            fs::write(artifacts.join("report.txt"), b"final output")?;
            fs::write(artifacts.join(".partial"), b"hidden")?;
            std::os::unix::fs::symlink("/etc/hosts", artifacts.join("link.txt"))?;

            let collected = collect_run_artifacts(&root, "inst_1", "run_1")?;
            assert_eq!(collected.len(), 1);
            assert_eq!(collected[0].original_name, "report.txt");
            assert_eq!(collected[0].bytes, b"final output");
            assert_eq!(collected[0].size_bytes, 12);
            assert_eq!(collected[0].sha256, ids::sha256_hex(b"final output"));
            assert_eq!(collected[0].media_type, "text/plain; charset=utf-8");
            Ok(())
        })();
        let _ = fs::remove_dir_all(&root);
        result
    }
}
