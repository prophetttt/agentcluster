//! Publish a new file into a directory controlled by the publisher.
use crate::ids;
use ring::rand::{SecureRandom, SystemRandom};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

fn uuid_v4() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| io::Error::other("cannot generate artifact UUID"))?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut uuid = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        use std::fmt::Write;
        if matches!(index, 4 | 6 | 8 | 10) {
            uuid.push('-');
        }
        write!(&mut uuid, "{byte:02x}").expect("writing to String cannot fail");
    }
    Ok(uuid)
}

/// Streams a file to a hidden staging name, then publishes it with mode 0444.
/// The destination and its ancestors must be controlled by the publisher.
/// If syncing the directory fails, the final name may already be visible.
pub fn publish_readonly(
    directory: &Path,
    container_id: &str,
    extension: &str,
    mut input: impl Read,
) -> io::Result<PathBuf> {
    if !ids::valid_id(container_id)
        || container_id.starts_with('.')
        || extension.is_empty()
        || extension.len() > 16
        || !extension.bytes().all(|byte| byte.is_ascii_alphanumeric())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid artifact name component",
        ));
    }
    let parent = File::open(directory)?;
    let uuid = uuid_v4()?;
    let temporary = directory.join(format!(".tmp.{uuid}"));
    let published = directory.join(format!(
        "{container_id}-{}-{uuid}.{extension}",
        ids::now_millis()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temporary)?;
    let result = (|| {
        io::copy(&mut input, &mut file)?;
        file.set_permissions(fs::Permissions::from_mode(0o444))?;
        file.sync_all()?;
        drop(file);
        rename_new(&temporary, &published)?;
        parent.sync_all()
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.map(|()| published)
}

/// Lists visible regular files. Use this on publisher-controlled directories.
pub fn published_files(directory: &Path) -> io::Result<Vec<PathBuf>> {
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

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct PublishedArtifact {
    /// Original producer filename, for display only.
    pub original_name: String,
    /// Read-only absolute path inside containers sharing this workspace.
    pub path: String,
    /// File length at publication.
    pub size_bytes: u64,
}

pub(crate) struct StagedRun {
    temporary: PathBuf,
    published: PathBuf,
    parent: File,
    artifacts: Vec<PublishedArtifact>,
}

impl StagedRun {
    pub(crate) fn commit(mut self) -> io::Result<Vec<PublishedArtifact>> {
        let directory = File::open(&self.temporary)?;
        directory.set_permissions(fs::Permissions::from_mode(0o755))?;
        directory.sync_all()?;
        rename_new(&self.temporary, &self.published)?;
        self.parent.sync_all()?;
        Ok(std::mem::take(&mut self.artifacts))
    }
}

impl Drop for StagedRun {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.temporary);
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn stage_run(
    root: &Path,
    instance_id: &str,
    storage_key: &str,
    container_name: &str,
    run_id: &str,
) -> io::Result<Option<StagedRun>> {
    use std::os::{fd::AsRawFd, unix::fs::MetadataExt};
    if !ids::valid_id(instance_id)
        || !ids::valid_storage_key(storage_key)
        || !ids::valid_run_id(run_id)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid Run artifact location",
        ));
    }
    let root = root.canonicalize()?;
    let output = File::open(root.join("workspace-outputs"))?;
    let relative = PathBuf::from(instance_id)
        .join("runs")
        .join(run_id)
        .join("artifacts");
    let source = open_artifact_path(&output, &relative, libc::O_DIRECTORY)?;
    let entries = published_files(Path::new(&format!("/proc/self/fd/{}", source.as_raw_fd())))?;
    if entries.is_empty() {
        return Ok(None);
    }

    let workspace = root.join("workspaces").join(storage_key);
    let published = workspace.join("published");
    match fs::create_dir(&published) {
        Ok(()) => {
            fs::set_permissions(&published, fs::Permissions::from_mode(0o755))?;
            File::open(&workspace)?.sync_all()?;
        }
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
        Err(err) => return Err(err),
    }
    let metadata = fs::symlink_metadata(&published)?;
    // SAFETY: geteuid has no arguments and no memory side effects.
    let publisher_uid = unsafe { libc::geteuid() };
    if !metadata.is_dir() || metadata.uid() != publisher_uid || metadata.mode() & 0o022 != 0 {
        return Err(io::Error::other(
            "publication directory is not controlled by the node",
        ));
    }
    let parent = File::open(&published)?;
    let temporary = published.join(format!(".tmp.{run_id}.{}", uuid_v4()?));
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(&temporary)?;
    let mut staged = StagedRun {
        temporary,
        published: published.join(run_id),
        parent,
        artifacts: Vec::with_capacity(entries.len()),
    };
    for entry in entries {
        let name = entry
            .file_name()
            .ok_or_else(|| io::Error::other("missing artifact name"))?;
        let file = open_artifact_path(&source, Path::new(name), 0)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.nlink() != 1 {
            return Err(io::Error::other(
                "artifact must be a regular file with one link",
            ));
        }
        let extension = entry
            .extension()
            .and_then(|ext| ext.to_str())
            .filter(|ext| {
                !ext.is_empty()
                    && ext.len() <= 16
                    && ext.bytes().all(|byte| byte.is_ascii_alphanumeric())
            })
            .unwrap_or("bin");
        let input = File::open(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
        // Bound the stream to the file size observed at collection time.
        let mut input = input.take(metadata.len());
        let path = publish_readonly(&staged.temporary, container_name, extension, &mut input)?;
        let after = file.metadata()?;
        if input.limit() != 0
            || metadata.len() != after.len()
            || metadata.mtime() != after.mtime()
            || metadata.mtime_nsec() != after.mtime_nsec()
        {
            return Err(io::Error::other("artifact changed during collection"));
        }
        let filename = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| io::Error::other("invalid published filename"))?;
        staged.artifacts.push(PublishedArtifact {
            original_name: name.to_string_lossy().into_owned(),
            path: format!("/workspace/shared/published/{run_id}/{filename}"),
            size_bytes: metadata.len(),
        });
    }
    Ok(Some(staged))
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn stage_run(
    _: &Path,
    _: &str,
    _: &str,
    _: &str,
    _: &str,
) -> io::Result<Option<StagedRun>> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(target_os = "linux")]
fn open_artifact_path(parent: &File, path: &Path, flags: libc::c_int) -> io::Result<File> {
    use std::{
        ffi::CString,
        os::fd::{AsRawFd, FromRawFd},
    };
    let path = CString::new(path.as_os_str().as_encoded_bytes())?;
    // SAFETY: open_how permits an all-zero value.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_PATH | libc::O_CLOEXEC | flags) as u64;
    how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_XDEV;
    // SAFETY: the parent and both pointers remain valid for the syscall.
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
    // SAFETY: openat2 returned a fresh owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd as _) })
}

#[cfg(target_os = "linux")]
fn rename_new(source: &Path, destination: &Path) -> io::Result<()> {
    use std::ffi::CString;
    let source = CString::new(source.as_os_str().as_encoded_bytes())?;
    let destination = CString::new(destination.as_os_str().as_encoded_bytes())?;
    // Both C strings remain valid for the duration of the syscall.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            source.as_ptr(),
            libc::AT_FDCWD,
            destination.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "linux"))]
fn rename_new(source: &Path, destination: &Path) -> io::Result<()> {
    fs::hard_link(source, destination)?;
    fs::remove_file(source)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[cfg(target_os = "linux")]
    #[test]
    fn run_collection_publishes_only_after_commit() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("ac-run-artifacts-{}", uuid_v4()?));
        let key = "0123456789abcdef0123456789abcdef";
        let run = "run_example";
        let producer = root.join("workspace-outputs/ins_example/runs/run_example/artifacts");
        fs::create_dir_all(&producer)?;
        fs::create_dir_all(root.join("workspaces").join(key))?;
        let result = (|| {
            fs::write(producer.join("report.txt"), b"report")?;
            fs::write(producer.join(".tmp.partial"), b"partial")?;
            std::os::unix::fs::symlink("/etc/passwd", producer.join("link.txt"))?;
            let dest = root
                .join("workspaces")
                .join(key)
                .join("published")
                .join(run);
            let stage = || stage_run(&root, "ins_example", key, "ac-example", run);
            let staged = stage()?.expect("one regular artifact");
            assert!(!dest.exists());
            drop(staged);
            assert_eq!(fs::read_dir(dest.parent().unwrap())?.count(), 0);
            let manifest = stage()?.unwrap().commit()?;
            let files = published_files(&dest)?;
            assert_eq!(files.len(), 1);
            assert_eq!(manifest.len(), 1);
            assert_eq!(manifest[0].original_name, "report.txt");
            assert_eq!(manifest[0].size_bytes, 6);
            assert_eq!(
                manifest[0].path,
                format!(
                    "/workspace/shared/published/{run}/{}",
                    files[0].file_name().unwrap().to_str().unwrap()
                )
            );
            assert_eq!(fs::read(&files[0])?, b"report");
            assert_eq!(fs::metadata(&files[0])?.permissions().mode() & 0o777, 0o444);
            assert_eq!(
                stage()?.unwrap().commit().unwrap_err().kind(),
                io::ErrorKind::AlreadyExists
            );
            assert_eq!(published_files(&dest)?, files);
            Ok(())
        })();
        fs::remove_dir_all(&root)?;
        result
    }

    #[test]
    fn publishes_readonly_and_ignores_hidden_or_partial_files() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("ac-artifact-{}", uuid_v4()?));
        fs::create_dir(&dir)?;
        let result = (|| {
            fs::write(dir.join(".tmp.other"), b"in progress")?;
            let input = io::Cursor::new(b"video bytes");
            let path = publish_readonly(&dir, "ac-example", "mp4", input)?;
            assert_eq!(fs::read(&path)?, b"video bytes");
            assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o444);
            let visible = published_files(&dir)?;
            assert_eq!(visible.as_slice(), std::slice::from_ref(&path));

            let collision = dir.join(".tmp.collision");
            File::create(&collision)?.write_all(b"must not replace")?;
            let err = rename_new(&collision, &path).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(fs::read(&path)?, b"video bytes");

            let failed = io::repeat(1).take(4).chain(FailingInput);
            assert!(publish_readonly(&dir, "ac-example", "mp4", failed).is_err());
            assert_eq!(fs::read_dir(&dir)?.count(), 3);
            Ok(())
        })();
        fs::remove_dir_all(&dir)?;
        result
    }

    struct FailingInput;

    impl Read for FailingInput {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("input interrupted"))
        }
    }
}
