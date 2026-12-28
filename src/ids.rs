//! Stable identifiers, validation helpers, timestamps, and SHA-256 helpers using `ring`.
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

/// Generates a 26-character Crockford Base32 ULID prefixed with `prefix` (e.g. `"run_"`).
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

pub fn valid_storage_key(key: &str) -> bool {
    key.len() == 32
        && key
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn sha256_hex(data: &[u8]) -> String {
    let hash = digest::digest(&digest::SHA256, data);
    let mut out = String::with_capacity(hash.as_ref().len() * 2);
    for b in hash.as_ref() {
        out.push_str(&format!("{b:02x}"));
    }
    out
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
    fn id_validators_reject_unsafe_values() {
        assert!(valid_id("ws-1.prod_01"));
        assert!(!valid_id(""));
        assert!(!valid_id("."));
        assert!(!valid_id(".."));
        assert!(!valid_id("a/b"));
        assert!(valid_run_id("run_01JABC-xyz"));
        assert!(!valid_run_id("run.1"));
        assert!(!valid_run_id("run/1"));
        assert!(valid_storage_key(&random_hex(16).unwrap()));
        assert!(!valid_storage_key("ABCDEF0123456789abcdef0123456789"));
    }
}
