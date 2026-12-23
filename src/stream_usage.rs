use crate::gateway_store::{ExchangeOutcome, GatewayStore};
use axum::body::Bytes;
use futures_util::Stream;
use serde_json::{Map, Value, json};
use std::{
    path::PathBuf,
    pin::Pin,
    task::{Context, Poll},
    time::Instant,
};

pub struct Tracking {
    path: PathBuf,
    request_id: String,
    attempt_id: String,
    started: Instant,
    http_status: Option<i32>,
}

impl Tracking {
    pub fn new(path: PathBuf, request_id: String, attempt_id: String) -> Self {
        Self {
            path,
            request_id,
            attempt_id,
            started: Instant::now(),
            http_status: None,
        }
    }

    pub fn set_http_status(&mut self, status: u16) {
        self.http_status = Some(status.into());
        match GatewayStore::open(&self.path).and_then(|mut store| {
            Ok(store.mark_response(&self.request_id, &self.attempt_id, status.into())?)
        }) {
            Ok(()) => {}
            Err(error) => eprintln!("cannot persist LLM response status: {error}"),
        }
    }

    pub fn transport_error(self) {
        self.finish(
            "failed",
            "transport_error",
            false,
            false,
            None,
            UsageObserver::new(false),
            Some("transport"),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn finish(
        self,
        request_status: &'static str,
        attempt_status: &'static str,
        protocol_complete: bool,
        downstream_committed: bool,
        first_byte_ms: Option<i32>,
        usage: UsageObserver,
        error_category: Option<&'static str>,
    ) {
        let duration_ms = self.started.elapsed().as_millis().min(i32::MAX as u128) as i32;
        let outcome = ExchangeOutcome {
            request_status,
            attempt_status,
            http_status: self.http_status,
            protocol_complete,
            downstream_committed,
            first_byte_ms,
            duration_ms,
            input_tokens: usage.input_tokens,
            input_uncached_tokens: usage
                .input_tokens
                .and_then(|total| {
                    usage
                        .cache_read_tokens
                        .map(|cached| total.checked_sub(cached))
                })
                .flatten(),
            cache_read_tokens: usage.cache_read_tokens,
            output_tokens: usage.output_tokens,
            reasoning_tokens: usage.reasoning_tokens,
            raw_usage_json: usage.raw_usage_json,
            error_category,
        };
        match GatewayStore::open(&self.path).and_then(|mut store| {
            Ok(store.finish_exchange(&self.request_id, &self.attempt_id, outcome)?)
        }) {
            Ok(()) => {}
            Err(error) => eprintln!("cannot persist LLM request outcome: {error}"),
        }
    }
}

pub struct TrackedStream {
    inner: Pin<Box<dyn Stream<Item = Result<Bytes, reqwest::Error>> + Send>>,
    tracking: Option<Tracking>,
    observer: UsageObserver,
    first_byte_ms: Option<i32>,
    upstream_ok: bool,
    is_stream: bool,
}

impl TrackedStream {
    pub fn new<S>(
        inner: S,
        tracking: Option<Tracking>,
        upstream_ok: bool,
        is_stream: bool,
        responses: bool,
    ) -> Self
    where
        S: Stream<Item = Result<Bytes, reqwest::Error>> + Send + 'static,
    {
        Self {
            inner: Box::pin(inner),
            tracking,
            observer: UsageObserver {
                responses,
                ..UsageObserver::new(is_stream)
            },
            first_byte_ms: None,
            upstream_ok,
            is_stream,
        }
    }

    fn finish(&mut self, transport_error: bool, cancelled: bool) {
        let Some(tracking) = self.tracking.take() else {
            return;
        };
        self.observer.finish_input();
        let complete = !transport_error && !cancelled && (!self.is_stream || self.observer.done);
        let (request_status, attempt_status, error_category) = if cancelled {
            ("cancelled", "cancelled", Some("downstream_cancelled"))
        } else if transport_error {
            ("failed", "transport_error", Some("transport"))
        } else if !self.upstream_ok {
            ("failed", "upstream_error", Some("upstream_status"))
        } else if complete {
            ("succeeded", "completed", None)
        } else {
            ("interrupted", "interrupted", Some("incomplete_stream"))
        };
        let usage = std::mem::replace(&mut self.observer, UsageObserver::new(self.is_stream));
        tracking.finish(
            request_status,
            attempt_status,
            complete,
            true,
            self.first_byte_ms,
            usage,
            error_category,
        );
    }
}

impl Stream for TrackedStream {
    type Item = Result<Bytes, reqwest::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.inner.as_mut().poll_next(cx) {
            Poll::Ready(Some(Ok(bytes))) => {
                if self.first_byte_ms.is_none() {
                    self.first_byte_ms = self.tracking.as_ref().map(|tracking| {
                        tracking.started.elapsed().as_millis().min(i32::MAX as u128) as i32
                    });
                }
                self.observer.observe(&bytes);
                Poll::Ready(Some(Ok(bytes)))
            }
            Poll::Ready(Some(Err(error))) => {
                self.finish(true, false);
                Poll::Ready(Some(Err(error)))
            }
            Poll::Ready(None) => {
                self.finish(false, false);
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for TrackedStream {
    fn drop(&mut self) {
        self.finish(false, true);
    }
}

struct UsageObserver {
    is_stream: bool,
    responses: bool,
    line: Vec<u8>,
    data: Vec<u8>,
    body: Vec<u8>,
    disabled: bool,
    done: bool,
    input_tokens: Option<i64>,
    cache_read_tokens: Option<i64>,
    output_tokens: Option<i64>,
    reasoning_tokens: Option<i64>,
    raw_usage_json: Option<String>,
}

impl UsageObserver {
    const LIMIT: usize = 256 * 1024;

    fn new(is_stream: bool) -> Self {
        Self {
            is_stream,
            responses: false,
            line: Vec::new(),
            data: Vec::new(),
            body: Vec::new(),
            disabled: false,
            done: false,
            input_tokens: None,
            cache_read_tokens: None,
            output_tokens: None,
            reasoning_tokens: None,
            raw_usage_json: None,
        }
    }

    fn observe(&mut self, bytes: &[u8]) {
        if self.disabled {
            return;
        }
        if !self.is_stream {
            if self.body.len() + bytes.len() > Self::LIMIT {
                self.disabled = true;
                self.body.clear();
            } else {
                self.body.extend_from_slice(bytes);
            }
            return;
        }
        for &byte in bytes {
            if byte == b'\n' {
                if self.line.last() == Some(&b'\r') {
                    self.line.pop();
                }
                if self.line.is_empty() {
                    self.parse_event();
                } else if let Some(data) = self.line.strip_prefix(b"data:") {
                    if !self.data.is_empty() {
                        self.data.push(b'\n');
                    }
                    self.data.extend_from_slice(data.trim_ascii_start());
                }
                self.line.clear();
            } else {
                self.line.push(byte);
            }
            if self.line.len() + self.data.len() > Self::LIMIT {
                self.disabled = true;
                self.line.clear();
                self.data.clear();
                break;
            }
        }
    }

    fn parse_event(&mut self) {
        if !self.responses && self.data == b"[DONE]" {
            self.done = true;
        } else if let Ok(value) = serde_json::from_slice::<Value>(&self.data) {
            if self.responses {
                self.done |= value["type"] == "response.completed";
                self.read_usage(&value["response"]);
            } else {
                self.read_usage(&value);
            }
        }
        self.data.clear();
    }

    fn parse_non_stream(&mut self) {
        if let Ok(value) = serde_json::from_slice::<Value>(&self.body) {
            self.read_usage(&value);
        }
    }

    fn finish_input(&mut self) {
        if self.is_stream {
            if let Some(data) = self.line.strip_prefix(b"data:") {
                if !self.data.is_empty() {
                    self.data.push(b'\n');
                }
                self.data.extend_from_slice(data.trim_ascii_start());
            }
            if !self.data.is_empty() {
                self.parse_event();
            }
        } else {
            self.parse_non_stream();
        }
    }

    fn read_usage(&mut self, value: &Value) {
        let Some(usage) = value.get("usage") else {
            return;
        };
        let count = |key: &str| usage.get(key).and_then(Value::as_i64).filter(|n| *n >= 0);
        self.input_tokens = count("input_tokens")
            .or_else(|| count("prompt_tokens"))
            .or(self.input_tokens);
        self.output_tokens = count("output_tokens")
            .or_else(|| count("completion_tokens"))
            .or(self.output_tokens);
        self.cache_read_tokens = usage
            .pointer("/input_tokens_details/cached_tokens")
            .or_else(|| usage.pointer("/prompt_tokens_details/cached_tokens"))
            .and_then(Value::as_i64)
            .filter(|n| *n >= 0)
            .or(self.cache_read_tokens);
        self.reasoning_tokens = usage
            .pointer("/output_tokens_details/reasoning_tokens")
            .or_else(|| usage.pointer("/completion_tokens_details/reasoning_tokens"))
            .and_then(Value::as_i64)
            .filter(|n| *n >= 0)
            .or(self.reasoning_tokens);
        let mut raw = Map::new();
        if let Some(n) = self.input_tokens {
            raw.insert("prompt_tokens".into(), json!(n));
        }
        if let Some(n) = self.output_tokens {
            raw.insert("completion_tokens".into(), json!(n));
        }
        if let Some(n) = self.cache_read_tokens {
            raw.insert("cached_tokens".into(), json!(n));
        }
        if let Some(n) = self.reasoning_tokens {
            raw.insert("reasoning_tokens".into(), json!(n));
        }
        if !raw.is_empty() {
            self.raw_usage_json = Some(Value::Object(raw).to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn responses_requires_completion_even_if_chat_terminator_is_present() {
        let mut observer = UsageObserver {
            responses: true,
            ..UsageObserver::new(true)
        };
        observer.observe(b"data: {\"type\":\"response.failed\"}\n\ndata: [DONE]\n\n");
        assert!(!observer.done);
    }

    #[test]
    fn parses_split_sse_usage_without_counting_twice() {
        let mut observer = UsageObserver::new(true);
        observer.observe(b"data: {\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":4,\"prompt_tokens_details\":{\"cached_tokens\":3}}}\n");
        observer.observe(b"\ndata: [DONE]\n\n");
        assert_eq!(observer.input_tokens, Some(12));
        assert_eq!(observer.cache_read_tokens, Some(3));
        assert_eq!(observer.output_tokens, Some(4));
        assert!(observer.done);
        assert!(!observer.raw_usage_json.unwrap().contains("choices"));
    }

    #[test]
    fn parses_non_stream_usage_and_keeps_missing_values_unknown() {
        let mut observer = UsageObserver::new(false);
        observer.observe(b"{\"usage\":{\"prompt_tokens\":8,\"completion_tokens\":2},\"choices\":[{\"message\":{\"content\":\"private\"}}]}");
        observer.finish_input();
        assert_eq!(observer.input_tokens, Some(8));
        assert_eq!(observer.output_tokens, Some(2));
        assert_eq!(observer.cache_read_tokens, None);
        assert!(!observer.raw_usage_json.unwrap().contains("private"));
    }
}
