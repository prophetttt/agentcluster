//! Resolve Codex's absolute daemon symlink inside the guest mount tree.
use std::{io, path::Path};
use tokio::net::UnixStream;

#[cfg(target_os = "linux")]
pub async fn connect(root: &Path, path: &Path) -> io::Result<UnixStream> {
    use std::{
        ffi::CString,
        fs::File,
        os::fd::{AsRawFd, FromRawFd},
        os::unix::ffi::OsStrExt,
    };

    let root = File::open(root)?;
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: all fields of open_how are integers, with zero meaning no flags.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_PATH | libc::O_CLOEXEC) as u64;
    how.resolve = libc::RESOLVE_IN_ROOT | libc::RESOLVE_NO_MAGICLINKS;
    // SAFETY: both pointers remain valid throughout the syscall.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            root.as_raw_fd(),
            path.as_ptr(),
            &how,
            size_of_val(&how),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat2 returned a new owned descriptor. Pin the socket through
    // connect so replacing the guest symlink cannot redirect the host.
    let socket = unsafe { File::from_raw_fd(fd as _) };
    UnixStream::connect(format!("/proc/self/fd/{}", socket.as_raw_fd())).await
}

#[cfg(not(target_os = "linux"))]
pub async fn connect(root: &Path, path: &Path) -> io::Result<UnixStream> {
    // Local Codex protocol tests only. Containers require Linux.
    if root != Path::new("/") {
        return Err(io::ErrorKind::Unsupported.into());
    }
    UnixStream::connect(path).await
}

#[cfg(all(test, target_os = "linux"))]
#[tokio::test]
async fn absolute_daemon_link_connects_only_inside_guest() {
    use std::{fs, os::unix::fs::symlink};
    let root = std::env::temp_dir().join(format!("guest-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("tmp")).unwrap();
    let target = format!("/tmp/codex-test-{}", std::process::id());
    let listener = tokio::net::UnixListener::bind(root.join(&target[1..])).unwrap();
    symlink(&target, root.join("rpc.sock")).unwrap();
    let client = connect(&root, Path::new("rpc.sock")).await;
    fs::remove_dir_all(&root).unwrap();
    client.unwrap();
    drop(listener);
}
