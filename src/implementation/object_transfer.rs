//! 语言无关的 HTTP/HTTPS 对象传输适配器（支持 S3 预签名 GET/PUT 与带授权头网关）。
//! 纯 `http://` 走原生 Tokio TCP；`https://` 经 `curl -K` 传入私有配置，避免预签名参数或令牌暴露在进程参数表。

use crate::{
    application::runtime::{ObjectTransfer, RuntimeError},
    concept::ids,
};
use futures_util::future::BoxFuture;
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    process::{Command, Stdio},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TRANSFER_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Default)]
pub struct HttpObjectTransfer;

impl ObjectTransfer for HttpObjectTransfer {
    fn get_bytes<'a>(
        &'a self,
        url: &'a str,
        headers: &'a BTreeMap<String, String>,
        max_bytes: u64,
    ) -> BoxFuture<'a, Result<Vec<u8>, RuntimeError>> {
        Box::pin(async move {
            if url.starts_with("http://") {
                tokio::time::timeout(TRANSFER_TIMEOUT, http_get(url, headers, max_bytes))
                    .await
                    .map_err(|_| -> RuntimeError { "object GET timed out".into() })?
            } else if url.starts_with("https://") {
                let url = url.to_owned();
                let headers = headers.clone();
                tokio::task::spawn_blocking(move || https_get_curl(&url, &headers, max_bytes))
                    .await
                    .map_err(|_| -> RuntimeError { "object GET task aborted".into() })?
            } else {
                Err("unsupported object URL scheme".into())
            }
        })
    }

    fn put_bytes<'a>(
        &'a self,
        url: &'a str,
        headers: &'a BTreeMap<String, String>,
        content_type: &'a str,
        sha256: &'a str,
        body: &'a [u8],
    ) -> BoxFuture<'a, Result<(), RuntimeError>> {
        Box::pin(async move {
            if url.starts_with("http://") {
                tokio::time::timeout(
                    TRANSFER_TIMEOUT,
                    http_put(url, headers, content_type, sha256, body),
                )
                .await
                .map_err(|_| -> RuntimeError { "object PUT timed out".into() })?
            } else if url.starts_with("https://") {
                let url = url.to_owned();
                let headers = headers.clone();
                let content_type = content_type.to_owned();
                let sha256 = sha256.to_owned();
                let payload = body.to_vec();
                tokio::task::spawn_blocking(move || {
                    https_put_curl(&url, &headers, &content_type, &sha256, &payload)
                })
                .await
                .map_err(|_| -> RuntimeError { "object PUT task aborted".into() })?
            } else {
                Err("unsupported object URL scheme".into())
            }
        })
    }
}

fn parse_http_parts(url: &str) -> Result<(String, u16, String, String), RuntimeError> {
    let uri: axum::http::Uri = url.parse().map_err(|_| "invalid HTTP URL")?;
    let authority = uri.authority().ok_or("missing authority in HTTP URL")?;
    let host = authority.host().to_owned();
    let port = authority.port_u16().unwrap_or(80);
    let path_and_query = uri
        .path_and_query()
        .map(|pq| pq.as_str())
        .unwrap_or("/")
        .to_owned();
    let host_header = if authority.port_u16().is_some() {
        format!("{host}:{port}")
    } else {
        host.clone()
    };
    Ok((host, port, host_header, path_and_query))
}

async fn http_get(
    url: &str,
    headers: &BTreeMap<String, String>,
    max_bytes: u64,
) -> Result<Vec<u8>, RuntimeError> {
    let (host, port, host_header, path_and_query) = parse_http_parts(url)?;
    let mut stream = tokio::net::TcpStream::connect((host.as_str(), port)).await?;
    let mut req =
        format!("GET {path_and_query} HTTP/1.1\r\nHost: {host_header}\r\nConnection: close\r\n");
    for (k, v) in headers {
        if !k.eq_ignore_ascii_case("host") && !k.eq_ignore_ascii_case("connection") {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await?;
    stream.flush().await?;
    let (status, body) = read_http_response(&mut stream, max_bytes).await?;
    if !(200..300).contains(&status) {
        return Err(format!("object GET failed with HTTP {status}").into());
    }
    Ok(body)
}

async fn http_put(
    url: &str,
    headers: &BTreeMap<String, String>,
    content_type: &str,
    sha256: &str,
    body: &[u8],
) -> Result<(), RuntimeError> {
    let (host, port, host_header, path_and_query) = parse_http_parts(url)?;
    let mut stream = tokio::net::TcpStream::connect((host.as_str(), port)).await?;
    let mut req = format!(
        "PUT {path_and_query} HTTP/1.1\r\nHost: {host_header}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    let mut has_content_type = false;
    let mut has_sha = false;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("host")
            || k.eq_ignore_ascii_case("content-length")
            || k.eq_ignore_ascii_case("connection")
        {
            continue;
        }
        if k.eq_ignore_ascii_case("content-type") {
            has_content_type = true;
        }
        if k.eq_ignore_ascii_case("x-artifact-sha256") {
            has_sha = true;
        }
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !has_content_type {
        req.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    if !has_sha {
        req.push_str(&format!("X-Artifact-Sha256: {sha256}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await?;
    let (status, _) = read_http_response(&mut stream, 64 * 1024).await?;
    if !(200..300).contains(&status) {
        return Err(format!("object PUT failed with HTTP {status}").into());
    }
    Ok(())
}

async fn read_http_response(
    stream: &mut tokio::net::TcpStream,
    max_body_bytes: u64,
) -> Result<(u16, Vec<u8>), RuntimeError> {
    let max_total = max_body_bytes.saturating_add(64 * 1024);
    let mut raw = Vec::new();
    let mut buf = [0u8; 16384];
    loop {
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        if (raw.len() + n) as u64 > max_total {
            return Err("object HTTP response exceeded size limit".into());
        }
        raw.extend_from_slice(&buf[..n]);
    }
    parse_http_response(&raw, max_body_bytes)
}

fn parse_http_response(raw: &[u8], max_body_bytes: u64) -> Result<(u16, Vec<u8>), RuntimeError> {
    let mut slice = raw;
    loop {
        let header_end = slice
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or("incomplete HTTP response")?;
        let head = std::str::from_utf8(&slice[..header_end])?;
        let mut lines = head.split("\r\n");
        let status_line = lines.next().ok_or("missing HTTP status line")?;
        let status: u16 = status_line
            .split_whitespace()
            .nth(1)
            .ok_or("missing HTTP status code")?
            .parse()?;
        let rest = &slice[header_end + 4..];
        if status == 100 {
            slice = rest;
            continue;
        }
        let mut chunked = false;
        for line in lines {
            if let Some((name, val)) = line.split_once(':')
                && name.trim().eq_ignore_ascii_case("transfer-encoding")
                && val.to_ascii_lowercase().contains("chunked")
            {
                chunked = true;
            }
        }
        let body = if chunked {
            decode_chunked(rest, max_body_bytes)?
        } else {
            if rest.len() as u64 > max_body_bytes {
                return Err("object body exceeded size limit".into());
            }
            rest.to_vec()
        };
        return Ok((status, body));
    }
}

fn decode_chunked(mut input: &[u8], max_bytes: u64) -> Result<Vec<u8>, RuntimeError> {
    let mut out = Vec::new();
    while let Some(pos) = input.windows(2).position(|w| w == b"\r\n") {
        let size_str = std::str::from_utf8(&input[..pos])?.trim();
        let size_hex = size_str.split(';').next().unwrap_or("");
        let size = usize::from_str_radix(size_hex, 16)?;
        input = &input[pos + 2..];
        if size == 0 {
            break;
        }
        if input.len() < size || (out.len() + size) as u64 > max_bytes {
            return Err("invalid or oversized chunked body".into());
        }
        out.extend_from_slice(&input[..size]);
        input = &input[size..];
        if input.starts_with(b"\r\n") {
            input = &input[2..];
        }
    }
    Ok(out)
}

fn curl_quote(value: &str) -> String {
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

struct TempConfigFile(PathBuf);

impl TempConfigFile {
    fn create(content: &str) -> Result<Self, RuntimeError> {
        let name = format!("ac-curl-{}.cfg", ids::random_hex(12)?);
        let path = std::env::temp_dir().join(name);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        file.write_all(content.as_bytes())?;
        Ok(Self(path))
    }
}

impl Drop for TempConfigFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn https_get_curl(
    url: &str,
    headers: &BTreeMap<String, String>,
    max_bytes: u64,
) -> Result<Vec<u8>, RuntimeError> {
    let mut cfg = format!("url = {}\n", curl_quote(url));
    for (k, v) in headers {
        cfg.push_str(&format!("header = {}\n", curl_quote(&format!("{k}: {v}"))));
    }
    let cfg_file = TempConfigFile::create(&cfg)?;
    let out = Command::new("curl")
        .args([
            "-sS",
            "--fail",
            "--max-time",
            "60",
            "--max-filesize",
            &max_bytes.to_string(),
            "-K",
        ])
        .arg(&cfg_file.0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()?;
    if !out.status.success() {
        return Err("https object GET failed".into());
    }
    if out.stdout.len() as u64 > max_bytes {
        return Err("https object exceeded size limit".into());
    }
    Ok(out.stdout)
}

fn https_put_curl(
    url: &str,
    headers: &BTreeMap<String, String>,
    content_type: &str,
    sha256: &str,
    body: &[u8],
) -> Result<(), RuntimeError> {
    let mut cfg = format!("url = {}\nrequest = \"PUT\"\n", curl_quote(url));
    let mut has_ct = false;
    let mut has_sha = false;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("content-type") {
            has_ct = true;
        }
        if k.eq_ignore_ascii_case("x-artifact-sha256") {
            has_sha = true;
        }
        cfg.push_str(&format!("header = {}\n", curl_quote(&format!("{k}: {v}"))));
    }
    if !has_ct {
        cfg.push_str(&format!(
            "header = {}\n",
            curl_quote(&format!("Content-Type: {content_type}"))
        ));
    }
    if !has_sha {
        cfg.push_str(&format!(
            "header = {}\n",
            curl_quote(&format!("X-Artifact-Sha256: {sha256}"))
        ));
    }
    let cfg_file = TempConfigFile::create(&cfg)?;
    let mut child = Command::new("curl")
        .args([
            "-sS",
            "--fail",
            "--max-time",
            "60",
            "--data-binary",
            "@-",
            "-K",
        ])
        .arg(&cfg_file.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(body)?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err("https object PUT failed".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_and_chunked_http_responses_with_size_limits() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello";
        let (status, body) = parse_http_response(plain, 16).unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, b"hello");

        let chunked =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let (status, body) = parse_http_response(chunked, 16).unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, b"hello world");

        assert!(parse_http_response(plain, 4).is_err());
    }

    #[tokio::test]
    #[ignore = "requires loopback sockets"]
    async fn loopback_http_put_and_get_roundtrips_with_sha256_header() {
        use axum::{
            Router,
            body::Bytes,
            extract::{Path, State},
            http::{HeaderMap, StatusCode},
            routing::get,
        };
        use std::sync::{Arc, Mutex};

        type MockBucket = Arc<Mutex<BTreeMap<String, (Vec<u8>, String)>>>;

        let store: MockBucket = Arc::default();
        let app = Router::new()
            .route(
                "/bucket/{*key}",
                get(
                    |Path(key): Path<String>, State(store): State<MockBucket>| async move {
                        match store.lock().unwrap().get(&key).cloned() {
                            Some((bytes, _)) => (StatusCode::OK, bytes),
                            None => (StatusCode::NOT_FOUND, Vec::new()),
                        }
                    },
                )
                .put(
                    |Path(key): Path<String>,
                     headers: HeaderMap,
                     State(store): State<MockBucket>,
                     body: Bytes| async move {
                        let sha = headers
                            .get("x-artifact-sha256")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_owned();
                        store.lock().unwrap().insert(key, (body.to_vec(), sha));
                        StatusCode::OK
                    },
                ),
            )
            .with_state(store.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let transfer = HttpObjectTransfer;
        let url = format!("http://{addr}/bucket/runs/r1/report.txt");
        let payload = b"final artifact bytes";
        let sha = ids::sha256_hex(payload);
        transfer
            .put_bytes(
                &url,
                &BTreeMap::new(),
                "text/plain; charset=utf-8",
                &sha,
                payload,
            )
            .await
            .unwrap();
        let fetched = transfer
            .get_bytes(&url, &BTreeMap::new(), 1024)
            .await
            .unwrap();
        assert_eq!(fetched, payload);
        assert_eq!(store.lock().unwrap()["runs/r1/report.txt"].1, sha);
        server.abort();
    }
}
