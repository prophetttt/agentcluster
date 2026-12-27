//! At-least-once outbox delivery for `run.ended.v1` (Runtime -> Scheduler)
//! and `listener-events` (Runtime -> Trigger), with exponential backoff, jitter,
//! `Retry-After` handling, 24-hour quarantine, and manual replay preserving `eventId`.
use crate::{
    engine::BoxFuture,
    ids::{self, valid_id},
    problem::Failure,
};
use ring::rand::{SecureRandom, SystemRandom};
use rusqlite::{Connection, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_BACKOFF_SECS: u64 = 300;
const QUARANTINE_AFTER_SECS: i64 = 86_400;

#[derive(Debug, Clone)]
pub struct OutboxHttpResponse {
    pub status: u16,
    pub retry_after_secs: Option<u64>,
    pub body: Vec<u8>,
}

pub trait OutboxTransport: Send + Sync {
    fn post_json<'a>(
        &'a self,
        url: &'a str,
        node_id: &'a str,
        body: &'a [u8],
    ) -> BoxFuture<'a, Result<OutboxHttpResponse, String>>;
}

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

pub(crate) fn parse_raw_http_response(raw: &[u8]) -> Result<OutboxHttpResponse, String> {
    // Handle optional HTTP/1.1 100 Continue prefix from curl -i.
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

pub fn compute_backoff_secs(attempts: u32, retry_after: Option<u64>) -> i64 {
    let shift = attempts.saturating_sub(1).min(9);
    let base = (1u64 << shift).min(MAX_BACKOFF_SECS);
    let mut rnd = [0u8; 2];
    let jitter_pct = if SystemRandom::new().fill(&mut rnd).is_ok() {
        u64::from(u16::from_le_bytes(rnd) % 21)
    } else {
        0
    };
    let with_jitter = (base + (base * jitter_pct) / 100).min(MAX_BACKOFF_SECS);
    let effective = match retry_after {
        Some(ra) => with_jitter.max(ra.min(3600)),
        None => with_jitter,
    };
    effective.max(1) as i64
}

fn extract_error_code(status: u16, body: &[u8]) -> String {
    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(body)
        && let Some(code) = val.get("code").and_then(|c| c.as_str())
        && !code.is_empty()
    {
        return code.chars().take(64).collect();
    }
    format!("http_{status}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum OutboxQueue {
    Run,
    Listener,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OutboxEventView {
    pub queue: OutboxQueue,
    pub event_id: String,
    pub event_type: String,
    pub tenant_id: String,
    pub target_id: String,
    pub delivery_state: String,
    pub attempts: u32,
    pub next_attempt_at: i64,
    pub last_error: Option<String>,
    pub created_at: i64,
    pub delivered_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct OutboxListView {
    pub events: Vec<OutboxEventView>,
}

pub fn has_unconfirmed_run_events(db: &Connection, workspace_id: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM run_event_outbox WHERE workspace_id = ?1 AND status <> 'delivered')",
        [workspace_id],
        |r| r.get(0),
    )
}

pub fn list_events(
    db: &Connection,
    queue: Option<OutboxQueue>,
    state_filter: Option<&str>,
    limit: usize,
) -> Result<Vec<OutboxEventView>, Failure> {
    let limit = limit.clamp(1, 200) as i64;
    if let Some(st) = state_filter
        && !matches!(st, "pending" | "delivered" | "quarantined" | "halted")
    {
        return Err(Failure::Invalid);
    }
    let mut out = Vec::new();
    if matches!(queue, None | Some(OutboxQueue::Run)) {
        let mut stmt = db.prepare(
            "SELECT event_id, event_type, tenant_id, run_id, status, attempts,
                    next_attempt_at, last_error, created_at, delivered_at
             FROM run_event_outbox
             WHERE (?1 IS NULL OR status = ?1)
             ORDER BY seq DESC LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![state_filter, limit], |r| {
                Ok(OutboxEventView {
                    queue: OutboxQueue::Run,
                    event_id: r.get(0)?,
                    event_type: r.get(1)?,
                    tenant_id: r.get(2)?,
                    target_id: r.get(3)?,
                    delivery_state: r.get(4)?,
                    attempts: r.get(5)?,
                    next_attempt_at: r.get(6)?,
                    last_error: r.get(7)?,
                    created_at: r.get(8)?,
                    delivered_at: r.get(9)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        out.extend(rows);
    }
    if matches!(queue, None | Some(OutboxQueue::Listener)) {
        let mut stmt = db.prepare(
            "SELECT event_id, event_type, tenant_id, listener_id, delivery_state, attempts,
                    next_attempt_at, last_error, created_at, delivered_at
             FROM listener_event_outbox
             WHERE (?1 IS NULL OR delivery_state = ?1)
             ORDER BY seq DESC LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![state_filter, limit], |r| {
                Ok(OutboxEventView {
                    queue: OutboxQueue::Listener,
                    event_id: r.get(0)?,
                    event_type: r.get(1)?,
                    tenant_id: r.get(2)?,
                    target_id: r.get(3)?,
                    delivery_state: r.get(4)?,
                    attempts: r.get(5)?,
                    next_attempt_at: r.get(6)?,
                    last_error: r.get(7)?,
                    created_at: r.get(8)?,
                    delivered_at: r.get(9)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        out.extend(rows);
    }
    out.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| a.event_id.cmp(&b.event_id))
    });
    out.truncate(limit as usize);
    Ok(out)
}

/// Re-queues a quarantined outbox record while preserving its original `eventId` (ADR 0014 Section 7).
pub fn replay_event(db: &mut Connection, event_id: &str) -> Result<OutboxEventView, Failure> {
    if !valid_id(event_id) {
        return Err(Failure::Invalid);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let now = ids::now_secs();
    let run_updated = tx.execute(
        "UPDATE run_event_outbox
         SET status = 'pending', next_attempt_at = ?1, created_at = ?1, last_error = NULL
         WHERE event_id = ?2 AND status IN ('quarantined', 'pending')",
        params![now, event_id],
    )?;
    if run_updated == 1 {
        let view = tx.query_row(
            "SELECT event_id, event_type, tenant_id, run_id, status, attempts,
                    next_attempt_at, last_error, created_at, delivered_at
             FROM run_event_outbox WHERE event_id = ?1",
            [event_id],
            |r| {
                Ok(OutboxEventView {
                    queue: OutboxQueue::Run,
                    event_id: r.get(0)?,
                    event_type: r.get(1)?,
                    tenant_id: r.get(2)?,
                    target_id: r.get(3)?,
                    delivery_state: r.get(4)?,
                    attempts: r.get(5)?,
                    next_attempt_at: r.get(6)?,
                    last_error: r.get(7)?,
                    created_at: r.get(8)?,
                    delivered_at: r.get(9)?,
                })
            },
        )?;
        tx.commit()?;
        return Ok(view);
    }

    let lst_updated = tx.execute(
        "UPDATE listener_event_outbox
         SET status = 'pending', delivery_state = 'pending',
             next_attempt_at = ?1, created_at = ?1, last_error = NULL
         WHERE event_id = ?2 AND delivery_state IN ('quarantined', 'pending')",
        params![now, event_id],
    )?;
    if lst_updated == 1 {
        let view = tx.query_row(
            "SELECT event_id, event_type, tenant_id, listener_id, delivery_state, attempts,
                    next_attempt_at, last_error, created_at, delivered_at
             FROM listener_event_outbox WHERE event_id = ?1",
            [event_id],
            |r| {
                Ok(OutboxEventView {
                    queue: OutboxQueue::Listener,
                    event_id: r.get(0)?,
                    event_type: r.get(1)?,
                    tenant_id: r.get(2)?,
                    target_id: r.get(3)?,
                    delivery_state: r.get(4)?,
                    attempts: r.get(5)?,
                    next_attempt_at: r.get(6)?,
                    last_error: r.get(7)?,
                    created_at: r.get(8)?,
                    delivered_at: r.get(9)?,
                })
            },
        )?;
        tx.commit()?;
        return Ok(view);
    }

    let exists: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM run_event_outbox WHERE event_id = ?1)
             OR EXISTS(SELECT 1 FROM listener_event_outbox WHERE event_id = ?1)",
        [event_id],
        |r| r.get(0),
    )?;
    if exists {
        Err(Failure::Conflict)
    } else {
        Err(Failure::NotFound)
    }
}

/// Explicitly disposes an unconfirmed outbox event after manual reconciliation.
pub fn dispose_event(db: &mut Connection, event_id: &str) -> Result<(), Failure> {
    if !valid_id(event_id) {
        return Err(Failure::Invalid);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let n1 = tx.execute(
        "DELETE FROM run_event_outbox WHERE event_id = ?1",
        [event_id],
    )?;
    let n2 = if n1 == 0 {
        tx.execute(
            "DELETE FROM listener_event_outbox WHERE event_id = ?1",
            [event_id],
        )?
    } else {
        0
    };
    if n1 == 0 && n2 == 0 {
        return Err(Failure::NotFound);
    }
    tx.commit()?;
    Ok(())
}

struct DueRunEvent {
    event_id: String,
    node_id: String,
    payload_json: String,
    attempts: u32,
    created_at: i64,
}

/// Flushes due `run.ended.v1` events to `{scheduler_url}/internal/v1/run-events`.
pub async fn flush_run_events(
    db: &Mutex<Connection>,
    transport: &Arc<dyn OutboxTransport>,
    scheduler_url: &str,
) -> usize {
    let endpoint = format!(
        "{}/internal/v1/run-events",
        scheduler_url.trim_end_matches('/')
    );
    let now = ids::now_secs();
    let due: Vec<DueRunEvent> = {
        let Ok(conn) = db.lock() else { return 0 };
        let Ok(mut stmt) = conn.prepare(
            "SELECT event_id, node_id, payload_json, attempts, created_at
             FROM run_event_outbox
             WHERE status = 'pending' AND next_attempt_at <= ?1
             ORDER BY seq ASC LIMIT 32",
        ) else {
            return 0;
        };
        stmt.query_map([now], |r| {
            Ok(DueRunEvent {
                event_id: r.get(0)?,
                node_id: r.get(1)?,
                payload_json: r.get(2)?,
                attempts: r.get(3)?,
                created_at: r.get(4)?,
            })
        })
        .ok()
        .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>().ok())
        .unwrap_or_default()
    };

    let mut delivered = 0usize;
    for item in due {
        let res = transport
            .post_json(&endpoint, &item.node_id, item.payload_json.as_bytes())
            .await;
        let now_after = ids::now_secs();
        let next_attempts = item.attempts.saturating_add(1);
        let Ok(conn) = db.lock() else { break };
        match res {
            Ok(resp) if matches!(resp.status, 200 | 202) => {
                let _ = conn.execute(
                    "UPDATE run_event_outbox
                     SET status = 'delivered', attempts = ?1, delivered_at = ?2, last_error = NULL
                     WHERE event_id = ?3 AND status = 'pending'",
                    params![next_attempts, now_after, item.event_id],
                );
                delivered += 1;
            }
            Ok(resp) if resp.status == 429 || resp.status >= 500 => {
                let code = extract_error_code(resp.status, &resp.body);
                record_run_retry(
                    &conn,
                    &item.event_id,
                    next_attempts,
                    item.created_at,
                    now_after,
                    resp.retry_after_secs,
                    &code,
                );
            }
            Ok(resp) => {
                let code = extract_error_code(resp.status, &resp.body);
                eprintln!(
                    "ALERT: run outbox event {} rejected by scheduler ({}): {}",
                    item.event_id, resp.status, code
                );
                let _ = conn.execute(
                    "UPDATE run_event_outbox
                     SET status = 'quarantined', attempts = ?1, last_error = ?2
                     WHERE event_id = ?3 AND status = 'pending'",
                    params![next_attempts, code, item.event_id],
                );
            }
            Err(err) => {
                record_run_retry(
                    &conn,
                    &item.event_id,
                    next_attempts,
                    item.created_at,
                    now_after,
                    None,
                    &err,
                );
            }
        }
    }
    delivered
}

fn record_run_retry(
    conn: &Connection,
    event_id: &str,
    attempts: u32,
    created_at: i64,
    now: i64,
    retry_after: Option<u64>,
    err: &str,
) {
    if now - created_at >= QUARANTINE_AFTER_SECS {
        eprintln!("ALERT: run outbox event {event_id} exceeded 24h retry window: {err}");
        let _ = conn.execute(
            "UPDATE run_event_outbox
             SET status = 'quarantined', attempts = ?1, last_error = ?2
             WHERE event_id = ?3 AND status = 'pending'",
            params![attempts, err, event_id],
        );
    } else {
        let delay = compute_backoff_secs(attempts, retry_after);
        let _ = conn.execute(
            "UPDATE run_event_outbox
             SET attempts = ?1, next_attempt_at = ?2, last_error = ?3
             WHERE event_id = ?4 AND status = 'pending'",
            params![attempts, now + delay, err, event_id],
        );
    }
}

struct DueListenerEvent {
    seq: i64,
    event_id: String,
    listener_id: String,
    generation: i64,
    node_id: String,
    payload_json: String,
    attempts: u32,
    created_at: i64,
}

/// Flushes listener events strictly one-at-a-time in FIFO order per `(listener_id, generation)` lane.
/// Returns `(delivered_count, stale_halted_lanes)` where `stale_halted_lanes` lists any
/// `(listener_id, generation)` rejected with `409 stale_generation` so the supervisor can stop them.
pub async fn flush_listener_events(
    db: &Mutex<Connection>,
    transport: &Arc<dyn OutboxTransport>,
    trigger_url: &str,
) -> (usize, Vec<(String, i64)>) {
    let endpoint = format!(
        "{}/internal/v1/listener-events",
        trigger_url.trim_end_matches('/')
    );
    let mut delivered = 0usize;
    let mut halted = Vec::new();

    // Up to 64 consecutive FIFO advancements across ready lanes per wakeup.
    for _ in 0..64 {
        let now = ids::now_secs();
        let heads: Vec<DueListenerEvent> = {
            let Ok(conn) = db.lock() else { break };
            // Select the earliest un-delivered record per (listener_id, generation) lane,
            // and only emit it if that head record is currently 'pending' and due.
            let Ok(mut stmt) = conn.prepare(
                "SELECT o.seq, o.event_id, o.listener_id, o.generation, o.node_id,
                        o.payload_json, o.attempts, o.created_at
                 FROM listener_event_outbox o
                 JOIN (
                     SELECT listener_id, generation, MIN(seq) AS head_seq
                     FROM listener_event_outbox
                     WHERE delivery_state <> 'delivered'
                     GROUP BY listener_id, generation
                 ) h ON o.seq = h.head_seq
                 WHERE o.delivery_state = 'pending' AND o.next_attempt_at <= ?1
                 ORDER BY o.seq ASC LIMIT 16",
            ) else {
                break;
            };
            stmt.query_map([now], |r| {
                Ok(DueListenerEvent {
                    seq: r.get(0)?,
                    event_id: r.get(1)?,
                    listener_id: r.get(2)?,
                    generation: r.get(3)?,
                    node_id: r.get(4)?,
                    payload_json: r.get(5)?,
                    attempts: r.get(6)?,
                    created_at: r.get(7)?,
                })
            })
            .ok()
            .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>().ok())
            .unwrap_or_default()
        };
        if heads.is_empty() {
            break;
        }

        let mut progressed = false;
        for item in heads {
            let res = transport
                .post_json(&endpoint, &item.node_id, item.payload_json.as_bytes())
                .await;
            let now_after = ids::now_secs();
            let next_attempts = item.attempts.saturating_add(1);
            let Ok(conn) = db.lock() else {
                return (delivered, halted);
            };
            match res {
                Ok(resp) if matches!(resp.status, 200 | 202) => {
                    let _ = conn.execute(
                        "UPDATE listener_event_outbox
                         SET status = 'accepted', delivery_state = 'delivered',
                             attempts = ?1, delivered_at = ?2, last_error = NULL
                         WHERE seq = ?3 AND delivery_state = 'pending'",
                        params![next_attempts, now_after, item.seq],
                    );
                    delivered += 1;
                    progressed = true;
                }
                Ok(resp) if resp.status == 409 => {
                    let code = extract_error_code(resp.status, &resp.body);
                    let err_label = if code == "http_409" {
                        "stale_generation".to_owned()
                    } else {
                        code
                    };
                    // Halt this generation lane while retaining all records for reconciliation.
                    let _ = conn.execute(
                        "UPDATE listener_event_outbox
                         SET status = 'rejected', delivery_state = 'halted',
                             attempts = CASE WHEN seq = ?1 THEN ?2 ELSE attempts END,
                             last_error = ?3
                         WHERE listener_id = ?4 AND generation = ?5 AND delivery_state = 'pending'",
                        params![
                            item.seq,
                            next_attempts,
                            err_label,
                            item.listener_id,
                            item.generation
                        ],
                    );
                    let _ = conn.execute(
                        "UPDATE listeners
                         SET generation_halted = 1, last_error_code = ?1, updated_at = unixepoch()
                         WHERE listener_id = ?2 AND generation = ?3",
                        params![err_label, item.listener_id, item.generation],
                    );
                    halted.push((item.listener_id, item.generation));
                }
                Ok(resp) if resp.status == 429 || resp.status >= 500 => {
                    let code = extract_error_code(resp.status, &resp.body);
                    record_listener_retry(
                        &conn,
                        item.seq,
                        &item.event_id,
                        next_attempts,
                        item.created_at,
                        now_after,
                        resp.retry_after_secs,
                        &code,
                    );
                }
                Ok(resp) => {
                    let code = extract_error_code(resp.status, &resp.body);
                    eprintln!(
                        "ALERT: listener outbox event {} rejected by trigger ({}): {}",
                        item.event_id, resp.status, code
                    );
                    let _ = conn.execute(
                        "UPDATE listener_event_outbox
                         SET status = 'rejected', delivery_state = 'quarantined',
                             attempts = ?1, last_error = ?2
                         WHERE seq = ?3 AND delivery_state = 'pending'",
                        params![next_attempts, code, item.seq],
                    );
                }
                Err(err) => {
                    record_listener_retry(
                        &conn,
                        item.seq,
                        &item.event_id,
                        next_attempts,
                        item.created_at,
                        now_after,
                        None,
                        &err,
                    );
                }
            }
        }
        if !progressed {
            break;
        }
    }
    (delivered, halted)
}

#[allow(clippy::too_many_arguments)]
fn record_listener_retry(
    conn: &Connection,
    seq: i64,
    event_id: &str,
    attempts: u32,
    created_at: i64,
    now: i64,
    retry_after: Option<u64>,
    err: &str,
) {
    if now - created_at >= QUARANTINE_AFTER_SECS {
        eprintln!("ALERT: listener outbox event {event_id} exceeded 24h retry window: {err}");
        let _ = conn.execute(
            "UPDATE listener_event_outbox
             SET delivery_state = 'quarantined', attempts = ?1, last_error = ?2
             WHERE seq = ?3 AND delivery_state = 'pending'",
            params![attempts, err, seq],
        );
    } else {
        let delay = compute_backoff_secs(attempts, retry_after);
        let _ = conn.execute(
            "UPDATE listener_event_outbox
             SET attempts = ?1, next_attempt_at = ?2, last_error = ?3
             WHERE seq = ?4 AND delivery_state = 'pending'",
            params![attempts, now + delay, err, seq],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn backoff_is_bounded_at_five_minutes() {
        for attempt in 1..=20 {
            let secs = compute_backoff_secs(attempt, None);
            assert!((1..=300).contains(&secs), "attempt {attempt}: {secs}");
        }
    }
}
