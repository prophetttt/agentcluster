//! 标识符格式校验、ULID 生成、随机令牌、时间戳、URL/路径安全检查与 SHA-256 摘要。

use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
};
use std::time::{SystemTime, UNIX_EPOCH};

const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// 生成带前缀的 26 位 Crockford Base32 ULID（如 `"run_..."`）。
pub fn ulid(prefix: &str) -> String {
    let mut bytes = [0u8; 16];
    let ts = now_millis();
    bytes[0] = (ts >> 40) as u8;
    bytes[1] = (ts >> 32) as u8;
    bytes[2] = (ts >> 24) as u8;
    bytes[3] = (ts >> 16) as u8;
    bytes[4] = (ts >> 8) as u8;
    bytes[5] = ts as u8;
    let rng = SystemRandom::new();
    rng.fill(&mut bytes[6..]).expect("system RNG failed");
    let mut out = String::with_capacity(prefix.len() + 26);
    out.push_str(prefix);
    let val = u128::from_be_bytes(bytes);
    for i in (0..26).rev() {
        let idx = ((val >> (i * 5)) & 0x1f) as usize;
        out.push(CROCKFORD[idx] as char);
    }
    out
}

pub fn random_hex(byte_len: usize) -> Result<String, &'static str> {
    let mut bytes = vec![0u8; byte_len];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "system RNG failed")?;
    let mut out = String::with_capacity(byte_len * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(out)
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id != "."
        && id != ".."
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub fn valid_run_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub fn valid_sha256_hex(hex: &str) -> bool {
    hex.len() == 64
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// 校验安全的相对路径（无前导/尾随斜杠、无 `..`/`.`、无隐藏段或控制字符）。
pub fn valid_relative_path(path: &str) -> bool {
    if path.is_empty() || path.len() > 256 || path.starts_with('/') || path.ends_with('/') {
        return false;
    }
    path.split('/').all(|seg| {
        !seg.is_empty()
            && seg.len() <= 128
            && !seg.starts_with('.')
            && seg != "."
            && seg != ".."
            && seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    })
}

/// 校验单个顶层文件名（不允许路径分隔符或隐藏文件）。
pub fn valid_file_name(name: &str) -> bool {
    !name.contains('/') && valid_relative_path(name)
}

/// 校验 S3 / 对象存储键名（允许 `/` 分段，禁止 `..` 与控制字符）。
pub fn valid_object_key(key: &str) -> bool {
    if key.is_empty() || key.len() > 512 || key.starts_with('/') || key.ends_with('/') {
        return false;
    }
    key.split('/').all(|seg| {
        !seg.is_empty()
            && seg != "."
            && seg != ".."
            && seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    })
}

pub fn valid_http_url(url: &str) -> bool {
    (url.starts_with("http://") || url.starts_with("https://"))
        && url.len() <= 4096
        && url.bytes().all(|b| b > 0x20 && b < 0x7f)
}

pub fn valid_http_header(name: &str, value: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        && value.len() <= 4096
        && value.bytes().all(|b| b >= 0x20 && b != 0x7f)
}

pub fn sha256_hex(data: &[u8]) -> String {
    let hash = digest::digest(&digest::SHA256, data);
    encode_hex(hash.as_ref())
}

pub fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub fn infer_media_type(file_name: &str) -> &'static str {
    let ext = file_name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("txt" | "log") => "text/plain; charset=utf-8",
        Some("md" | "markdown") => "text/markdown; charset=utf-8",
        Some("json") => "application/json",
        Some("csv") => "text/csv; charset=utf-8",
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("xml") => "application/xml",
        Some("yaml" | "yml") => "application/yaml",
        Some("srt") => "application/x-subrip",
        Some("vtt") => "text/vtt; charset=utf-8",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("zip") => "application/zip",
        Some("gz" | "tgz") => "application/gzip",
        Some("tar") => "application/x-tar",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ulid_has_prefix_and_length() {
        let a = ulid("run_");
        let b = ulid("run_");
        assert!(a.starts_with("run_"));
        assert_eq!(a.len(), 30);
        assert_ne!(a, b);
    }

    #[test]
    fn id_and_path_validators_reject_unsafe_values() {
        assert!(valid_id("ws-1.prod_01"));
        assert!(!valid_id(""));
        assert!(!valid_id("."));
        assert!(!valid_id(".."));
        assert!(!valid_id("a/b"));
        assert!(valid_run_id("run_01JABC-xyz"));
        assert!(!valid_run_id("run.1"));
        assert!(!valid_run_id("run/1"));
        assert!(valid_sha256_hex(&sha256_hex(b"hello")));
        assert!(!valid_sha256_hex("ABCDEF"));
        assert!(valid_relative_path("inputs/spec_v2.md"));
        assert!(!valid_relative_path("../escape"));
        assert!(!valid_relative_path("/abs/path"));
        assert!(!valid_relative_path(".hidden"));
        assert!(valid_http_url("https://s3.example.com/bucket/a?sig=1"));
        assert!(!valid_http_url("file:///etc/passwd"));
        assert!(!valid_http_url("http://host/a\r\nEvil: 1"));
        assert!(valid_http_header("Authorization", "Bearer tok"));
        assert!(!valid_http_header("X-Bad\r\n", "v"));
        assert!(!valid_http_header("X-Ok", "v\r\nInjected: 1"));
    }
}
