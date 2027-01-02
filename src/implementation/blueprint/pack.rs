use super::preview;
use crate::concept::environment::{Files, Package};
use std::{error::Error, fs, path::Path};

/// 仅读取单个 `agent.nix` 声明文件，绝不打包同目录下的用户私密文件或指令。
pub fn pack(root: &Path) -> Result<(), Box<dyn Error>> {
    let kind = fs::symlink_metadata(root)?.file_type();
    let path = if kind.is_dir() {
        root.join("agent.nix")
    } else if kind.is_file() && root.file_name().is_some_and(|n| n == "agent.nix") {
        root.to_owned()
    } else {
        return Err("expected an environment directory or regular agent.nix".into());
    };
    let meta = fs::symlink_metadata(&path)?;
    if !meta.is_file() || meta.len() > 256 * 1024 {
        return Err("expected a regular agent.nix of at most 256 KiB".into());
    }
    let package = Package {
        files: Files::from([("agent.nix".into(), fs::read_to_string(path)?)]),
    };
    let spec = preview(&package)?;
    eprintln!("{} {}", spec.metadata.name, spec.metadata.version);
    serde_json::to_writer(std::io::stdout().lock(), &package)?;
    Ok(())
}
