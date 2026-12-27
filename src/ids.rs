//! Stable identifiers, validation helpers, timestamps, and base64url/SHA-256 helpers using `ring`.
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

/// Formats Unix epoch seconds as an RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn format_rfc3339_secs(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    format!("{y:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Formats Unix epoch milliseconds as an RFC 3339 UTC timestamp.
pub fn format_rfc3339_millis(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let sub = ms.rem_euclid(1000);
    let base = format_rfc3339_secs(secs);
    if sub == 0 {
        base
    } else {
        format!("{}.{sub:03}Z", &base[..base.len() - 1])
    }
}

/// Parses an RFC 3339 timestamp into Unix epoch milliseconds and canonical UTC string.
pub fn parse_rfc3339_millis(input: &str) -> Option<(i64, String)> {
    let b = input.as_bytes();
    if b.len() < 20 || b.len() > 64 {
        return None;
    }
    if b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let year: i64 = input.get(0..4)?.parse().ok()?;
    let month: u32 = input.get(5..7)?.parse().ok()?;
    let day: u32 = input.get(8..10)?.parse().ok()?;
    let hour: u32 = input.get(11..13)?.parse().ok()?;
    let minute: u32 = input.get(14..16)?.parse().ok()?;
    let second: u32 = input.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if day == 0 || day > max_day {
        return None;
    }
    let mut idx = 19;
    let mut millis: i64 = 0;
    if b.get(idx) == Some(&b'.') {
        idx += 1;
        let start = idx;
        while idx < b.len() && b[idx].is_ascii_digit() {
            idx += 1;
        }
        let digits = idx - start;
        if digits == 0 || digits > 9 {
            return None;
        }
        let mut acc = 0i64;
        for i in 0..3 {
            let d = if start + i < idx {
                (b[start + i] - b'0') as i64
            } else {
                0
            };
            acc = acc * 10 + d;
        }
        millis = acc;
    }
    let offset_secs: i64 = match b.get(idx)? {
        b'Z' | b'z' => {
            if idx + 1 != b.len() {
                return None;
            }
            0
        }
        sign @ (b'+' | b'-') => {
            if idx + 6 != b.len() || b[idx + 3] != b':' {
                return None;
            }
            let oh: i64 = input.get(idx + 1..idx + 3)?.parse().ok()?;
            let om: i64 = input.get(idx + 4..idx + 6)?.parse().ok()?;
            if oh > 23 || om > 59 {
                return None;
            }
            let total = oh * 3600 + om * 60;
            if *sign == b'+' { total } else { -total }
        }
        _ => return None,
    };

    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = month as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + (day as u64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + (doe as i64) - 719_468;
    let utc_secs =
        days * 86_400 + i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second)
            - offset_secs;
    let total_ms = utc_secs.checked_mul(1000)?.checked_add(millis)?;
    Some((total_ms, format_rfc3339_millis(total_ms)))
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

pub fn base64url_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        }
    }
    out
}

pub fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u32> {
        match b {
            b'A'..=b'Z' => Some((b - b'A') as u32),
            b'a'..=b'z' => Some((b - b'a' + 26) as u32),
            b'0'..=b'9' => Some((b - b'0' + 52) as u32),
            b'-' => Some(62),
            b'_' => Some(63),
            _ => None,
        }
    }
    let bytes = input.as_bytes();
    if bytes.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        let c = if chunk.len() > 2 { val(chunk[2])? } else { 0 };
        let d = if chunk.len() > 3 { val(chunk[3])? } else { 0 };
        let n = (a << 18) | (b << 12) | (c << 6) | d;
        out.push(((n >> 16) & 0xff) as u8);
        if chunk.len() > 2 {
            out.push(((n >> 8) & 0xff) as u8);
        }
        if chunk.len() > 3 {
            out.push((n & 0xff) as u8);
        }
    }
    Some(out)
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

    #[test]
    fn base64url_roundtrip() {
        for data in [&b""[..], b"a", b"ab", b"abc", b"{\"sub\":\"run_1\"}"] {
            let encoded = base64url_encode(data);
            assert_eq!(base64url_decode(&encoded).as_deref(), Some(data));
        }
    }

    #[test]
    fn rfc3339_parse_and_format_roundtrip() {
        assert_eq!(format_rfc3339_secs(0), "1970-01-01T00:00:00Z");
        let (ms, norm) = parse_rfc3339_millis("2026-12-27T08:01:30Z").unwrap();
        assert_eq!(norm, "2026-12-27T08:01:30Z");
        assert_eq!(format_rfc3339_secs(ms / 1000), "2026-12-27T08:01:30Z");

        let (ms_off, norm_off) = parse_rfc3339_millis("2026-12-27T16:01:30.250+08:00").unwrap();
        assert_eq!(ms_off, ms + 250);
        assert_eq!(norm_off, "2026-12-27T08:01:30.250Z");

        // Leap day check
        assert!(parse_rfc3339_millis("2024-02-29T23:59:59Z").is_some());
        assert!(parse_rfc3339_millis("2026-02-29T00:00:00Z").is_none());
        assert!(parse_rfc3339_millis("not-a-timestamp").is_none());
    }
}
