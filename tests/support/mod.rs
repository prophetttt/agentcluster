use ring::rand::{SecureRandom, SystemRandom};
use std::{fs, os::unix::fs::DirBuilderExt, path::PathBuf};

/// Keep space for the socket filename even inside deeply nested Nix shells.
pub struct SocketDir(pub PathBuf);

impl SocketDir {
    pub fn create() -> Self {
        let mut base = std::env::temp_dir();
        if !base.is_absolute() || base.as_os_str().len() > 40 {
            base = PathBuf::from("/tmp");
        }
        let mut nonce = [0; 8];
        SystemRandom::new().fill(&mut nonce).unwrap();
        let path = base.join(format!("ac-{:016x}", u64::from_ne_bytes(nonce)));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }
}

impl Drop for SocketDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
