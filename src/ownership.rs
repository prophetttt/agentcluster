// Local deployments allow one recovery owner per service and database.
// OS locks survive neither a crash nor a clean shutdown. Never unlink a held lock.
use std::{fs::File, io, path::Path};

pub enum Service {
    Control,
    Gateway,
}

pub fn acquire(db: &Path, role: Service) -> io::Result<File> {
    if let Some(parent) = db.parent() {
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
        Service::Control => ".control.lock",
        Service::Gateway => ".gateway.lock",
    });
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    lock.try_lock().map_err(|e| {
        io::Error::other(format!("cannot acquire exclusive service ownership: {e}"))
    })?;
    Ok(lock)
}

#[test]
fn roles_are_exclusive_and_released_on_drop() {
    let dir = std::env::temp_dir().join(format!("roles-{}", std::process::id()));
    let db = dir.join("db");
    let a = acquire(&db, Service::Control).unwrap();
    assert!(acquire(&db, Service::Control).is_err());
    let b = acquire(&db, Service::Gateway).unwrap();
    drop(a);
    drop(acquire(&db, Service::Control).unwrap());
    drop(b);
    std::fs::remove_dir_all(dir).unwrap();
}
