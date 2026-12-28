// Local node agents allow one recovery owner per SQLite database.
// OS locks survive neither a crash nor a clean shutdown. Never unlink a held lock.
use std::{fs::File, io, path::Path};

pub enum Service {
    Node,
}

pub fn database_path() -> String {
    std::env::var("AGENTCLUSTER_DB").unwrap_or_else(|_| "./agentcluster.sqlite3".into())
}

pub struct NodeLock(File);

impl Drop for NodeLock {
    fn drop(&mut self) {
        // Closing our fd alone can leave the lock held by a concurrent fork until exec.
        let _ = self.0.unlock();
    }
}

pub fn acquire(db: &Path, role: Service) -> io::Result<NodeLock> {
    if let Some(parent) = db.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let mut options = File::options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(db)?;
    let mut path = db.canonicalize()?.into_os_string();
    drop(file);
    path.push(match role {
        Service::Node => ".node.lock",
    });
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    lock.try_lock()
        .map_err(|e| io::Error::other(format!("cannot acquire exclusive node ownership: {e}")))?;
    Ok(NodeLock(lock))
}

#[test]
fn node_lock_is_exclusive_and_released_on_drop() {
    let dir = std::env::temp_dir().join(format!("node-lock-{}", std::process::id()));
    let db = dir.join("db");
    let a = acquire(&db, Service::Node).unwrap();
    assert!(acquire(&db, Service::Node).is_err());
    drop(a);
    drop(acquire(&db, Service::Node).unwrap());
    std::fs::remove_dir_all(dir).unwrap();
}
