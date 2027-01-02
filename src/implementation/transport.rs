//! 出站事件 HTTP / mTLS `curl` 传输适配器。

use crate::{application::outbox::OutboxTransport, concept::events::OutboxHttpResponse};
use futures_util::future::BoxFuture;
use std::{path::PathBuf, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Default)]
pub struct DefaultOutboxTransport {
    pub bearer_token: Option<String>,
    pub mtls_cert: Option<PathBuf>,
    pub mtls_key: Option<PathBuf>,
    pub mtls_ca: Option<PathBuf>,
}

impl DefaultOutboxTransport {
    pub fn from_env() -> Self {
        let non_empty = |k: &str| {
            std::env::var(k)
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        };
        Self {
            bearer_token: non_empty("AGENTCLUSTER_OUTBOUND_TOKEN"),
            mtls_cert: non_empty("AGENTCLUSTER_MTLS_CERT_FILE").map(PathBuf::from),
            mtls_key: non_empty("AGENTCLUSTER_MTLS_KEY_FILE").map(PathBuf::from),
            mtls_ca: non_empty("AGENTCLUSTER_MTLS_CA_FILE").map(PathBuf::from),
        }
    }

    async fn post_http_plain(
        &self,
        url: &str,
        node_id: &str,
        body: &[u8],
    ) -> Result<OutboxHttpResponse, String> {
        let uri: axum::http::Uri = url.parse().map_err(|_| "invalid target URL".to_owned())?;
        let authority = uri
            .authority()
            .ok_or_else(|| "missing host in target URL".to_owned())?;
        let host = authority.host();
        let port = authority.port_u16().unwrap_or(80);
        let path_and_query = uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("/");
        let host_header = if authority.port_u16().is_some() {
            format!("{host}:{port}")
        } else {
            host.to_owned()
        };

        let mut stream = tokio::net::TcpStream::connect((host, port))
            .await
            .map_err(|e| format!("connect error: {e}"))?;
        let mut req = format!(
            "POST {path_and_query} HTTP/1.1\r\nHost: {host_header}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-Agentcluster-Node-Id: {node_id}\r\nConnection: close\r\n",
            body.len()
        );
        if let Some(ref tok) = self.bearer_token {
            req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
        }
        req.push_str("\r\n");
        stream
            .write_all(req.as_bytes())
            .await
            .map_err(|e| format!("write header error: {e}"))?;
        stream
            .write_all(body)
            .await
            .map_err(|e| format!("write body error: {e}"))?;
        stream
            .flush()
            .await
            .map_err(|e| format!("flush error: {e}"))?;

        let mut raw = Vec::with_capacity(1024);
        let mut buf = [0u8; 4096];
        loop {
            let n = stream
                .read(&mut buf)
                .await
                .map_err(|e| format!("read error: {e}"))?;
            if n == 0 {
                break;
            }
            if raw.len() + n > 512 * 1024 {
                return Err("response exceeded 512 KiB".into());
            }
            raw.extend_from_slice(&buf[..n]);
        }
        parse_raw_http_response(&raw)
    }

    async fn post_https_curl(
        &self,
        url: &str,
        node_id: &str,
        body: &[u8],
    ) -> Result<OutboxHttpResponse, String> {
        let url = url.to_owned();
        let node_id = node_id.to_owned();
        let payload = body.to_vec();
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            use std::io::Write;
            use std::process::{Command, Stdio};

            let mut cmd = Command::new("curl");
            cmd.args([
                "-sS",
                "-i",
                "--http1.1",
                "--max-time",
                "5",
                "-X",
                "POST",
                "-H",
                "Content-Type: application/json",
                "-H",
                &format!("X-Agentcluster-Node-Id: {node_id}"),
                "--data-binary",
                "@-",
            ]);
            if let Some(ref cert) = this.mtls_cert {
                cmd.arg("--cert").arg(cert);
            }
            if let Some(ref key) = this.mtls_key {
                cmd.arg("--key").arg(key);
            }
            if let Some(ref ca) = this.mtls_ca {
                cmd.arg("--cacert").arg(ca);
            }
            if let Some(ref tok) = this.bearer_token {
                cmd.arg("-H").arg(format!("Authorization: Bearer {tok}"));
            }
            cmd.arg(&url);
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            let mut child = cmd
                .spawn()
                .map_err(|e| format!("failed to invoke curl for https delivery: {e}"))?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin
                    .write_all(&payload)
                    .map_err(|e| format!("failed writing payload to curl: {e}"))?;
            }
            let out = child
                .wait_with_output()
                .map_err(|e| format!("curl wait failed: {e}"))?;
            if !out.status.success() {
                return Err("https transport request failed".into());
            }
            parse_raw_http_response(&out.stdout)
        })
        .await
        .map_err(|_| "https delivery task interrupted".to_owned())?
    }
}

impl OutboxTransport for DefaultOutboxTransport {
    fn post_json<'a>(
        &'a self,
        url: &'a str,
        node_id: &'a str,
        body: &'a [u8],
    ) -> BoxFuture<'a, Result<OutboxHttpResponse, String>> {
        Box::pin(async move {
            if url.starts_with("https://") {
                self.post_https_curl(url, node_id, body).await
            } else if url.starts_with("http://") {
                tokio::time::timeout(REQUEST_TIMEOUT, self.post_http_plain(url, node_id, body))
                    .await
                    .map_err(|_| "request timed out after 5s".to_owned())?
            } else {
                Err("unsupported outbox URL scheme".into())
            }
        })
    }
}

fn parse_raw_http_response(raw: &[u8]) -> Result<OutboxHttpResponse, String> {
    let mut slice = raw;
    loop {
        let header_end = slice
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or_else(|| "incomplete HTTP response".to_owned())?;
        let head = std::str::from_utf8(&slice[..header_end])
            .map_err(|_| "non-UTF8 HTTP response headers".to_owned())?;
        let mut lines = head.split("\r\n");
        let status_line = lines.next().ok_or("missing HTTP status line")?;
        let code: u16 = status_line
            .split_whitespace()
            .nth(1)
            .ok_or("missing HTTP status code")?
            .parse()
            .map_err(|_| "invalid HTTP status code")?;
        let rest = &slice[header_end + 4..];
        if code == 100 {
            slice = rest;
            continue;
        }
        let mut retry_after_secs = None;
        let mut chunked = false;
        for line in lines {
            if let Some((name, val)) = line.split_once(':') {
                let name = name.trim();
                let val = val.trim();
                if name.eq_ignore_ascii_case("retry-after")
                    && let Ok(secs) = val.parse::<u64>()
                {
                    retry_after_secs = Some(secs);
                }
                if name.eq_ignore_ascii_case("transfer-encoding")
                    && val.to_ascii_lowercase().contains("chunked")
                {
                    chunked = true;
                }
            }
        }
        let body = if chunked {
            decode_chunked(rest)
        } else {
            rest.to_vec()
        };
        return Ok(OutboxHttpResponse {
            status: code,
            retry_after_secs,
            body,
        });
    }
}

fn decode_chunked(mut input: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(pos) = input.windows(2).position(|w| w == b"\r\n") {
        let size_str = std::str::from_utf8(&input[..pos]).unwrap_or("").trim();
        let size_hex = size_str.split(';').next().unwrap_or("");
        let Ok(size) = usize::from_str_radix(size_hex, 16) else {
            break;
        };
        input = &input[pos + 2..];
        if size == 0 || input.len() < size {
            break;
        }
        out.extend_from_slice(&input[..size]);
        input = &input[size..];
        if input.starts_with(b"\r\n") {
            input = &input[2..];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::concept::events::{compute_backoff_secs, extract_error_code};

    #[test]
    fn parses_http_responses_and_retry_after() {
        let raw = b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 42\r\nContent-Type: application/problem+json\r\n\r\n{\"code\":\"rate_limited\"}";
        let parsed = parse_raw_http_response(raw).unwrap();
        assert_eq!(parsed.status, 429);
        assert_eq!(parsed.retry_after_secs, Some(42));
        assert_eq!(
            extract_error_code(parsed.status, &parsed.body),
            "rate_limited"
        );
        assert!(compute_backoff_secs(1, parsed.retry_after_secs) >= 42);
    }
}
