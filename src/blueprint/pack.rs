use super::{Files, Package};
use std::{error::Error, fs, path::Path};

/// Pack a dedicated agent directory. Ignore VCS metadata and local environment files.
pub fn pack(root: &Path) -> Result<(), Box<dyn Error>> {
    let mut files = Files::new();
    let mut remaining = 1024 * 1024;
    let kind = fs::symlink_metadata(root)?.file_type();
    if kind.is_symlink() {
        return Err("unsupported file or symbolic link: agent.nix".into());
    }
    if kind.is_file() {
        if root.file_name().is_none_or(|name| name != "agent.nix") {
            return Err("single-file package must be named agent.nix".into());
        }
        let text = fs::read_to_string(root)?;
        files.insert("agent.nix".into(), text);
    } else {
        collect(root, root, &mut files, &mut remaining)?;
    }
    let package = Package { files };
    let preview = package.preview()?;
    eprintln!(
        "{} {} ({} files)",
        preview.build.metadata.name,
        preview.build.metadata.version,
        package.files.len()
    );
    serde_json::to_writer(std::io::stdout().lock(), &package)?;
    Ok(())
}

fn collect(
    root: &Path,
    dir: &Path,
    files: &mut Files,
    remaining: &mut usize,
) -> Result<(), Box<dyn Error>> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let key = path
            .strip_prefix(root)?
            .to_str()
            .ok_or("expected UTF-8 filename")?;
        let name = key.rsplit('/').next().unwrap_or_default();
        if name.starts_with('.')
            || name.ends_with(".env")
            || name.ends_with(".agent.json")
            || name.ends_with(".settings.json")
        {
            continue;
        }
        if key.len() > 256 {
            return Err("package path exceeds 256 bytes".into());
        }
        let kind = entry.file_type()?;
        if kind.is_dir() {
            collect(root, &path, files, remaining)?
        } else if kind.is_file() {
            if files.len() >= 128 || entry.metadata()?.len() > *remaining as u64 {
                return Err("package exceeds 128 files or 1 MiB".into());
            }
            let text = fs::read_to_string(&path)?;
            *remaining = remaining
                .checked_sub(text.len())
                .ok_or("package exceeds 1 MiB")?;
            files.insert(key.into(), text);
        } else {
            return Err(format!("unsupported file or symbolic link: {key}").into());
        }
    }
    Ok(())
}
