//! 终态事件出站模型与重试/24 小时隔离决策策略。

use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};

const MAX_BACKOFF_SECS: u64 = 300;
const QUARANTINE_AFTER_SECS: i64 = 86_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutboxQueue {
    Run,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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

#[derive(Debug, Clone)]
pub struct DueRunEvent {
    pub event_id: String,
    pub node_id: String,
    pub payload_json: String,
    pub attempts: u32,
    pub created_at: i64,
}

#[derive(Debug, Clone)]
pub struct OutboxHttpResponse {
    pub status: u16,
    pub retry_after_secs: Option<u64>,
    pub body: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum DeliveryDecision {
    Delivered,
    Retry {
        next_attempt_at: i64,
        error: String,
    },
    Quarantine {
        error: String,
        rejected_status: Option<u16>,
    },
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

pub fn extract_error_code(status: u16, body: &[u8]) -> String {
    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(body)
        && let Some(code) = val.get("code").and_then(|c| c.as_str())
        && !code.is_empty()
    {
        return code.chars().take(64).collect();
    }
    format!("http_{status}")
}

/// 根据单次投递响应与存活时长判定投递成功、退避重试或转入隔离。
pub fn decide_delivery(
    attempts: u32,
    created_at: i64,
    now: i64,
    result: Result<OutboxHttpResponse, String>,
) -> DeliveryDecision {
    let (retry_after, error) = match result {
        Ok(resp) if matches!(resp.status, 200 | 202) => return DeliveryDecision::Delivered,
        Ok(resp) if resp.status == 429 || resp.status >= 500 => (
            resp.retry_after_secs,
            extract_error_code(resp.status, &resp.body),
        ),
        Ok(resp) => {
            return DeliveryDecision::Quarantine {
                error: extract_error_code(resp.status, &resp.body),
                rejected_status: Some(resp.status),
            };
        }
        Err(err) => (None, err),
    };
    if now - created_at >= QUARANTINE_AFTER_SECS {
        DeliveryDecision::Quarantine {
            error,
            rejected_status: None,
        }
    } else {
        DeliveryDecision::Retry {
            next_attempt_at: now + compute_backoff_secs(attempts, retry_after),
            error,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_permanent_failures_and_exhausted_retries() {
        let http = |status| {
            Ok(OutboxHttpResponse {
                status,
                body: vec![],
                retry_after_secs: Some(42),
            })
        };
        assert_eq!(
            decide_delivery(1, 0, 1, http(202)),
            DeliveryDecision::Delivered
        );
        assert_eq!(
            decide_delivery(1, 0, 1, http(429)),
            DeliveryDecision::Retry {
                next_attempt_at: 43,
                error: "http_429".into(),
            }
        );
        assert_eq!(
            decide_delivery(1, 0, 1, http(400)),
            DeliveryDecision::Quarantine {
                error: "http_400".into(),
                rejected_status: Some(400),
            }
        );
        assert_eq!(
            decide_delivery(9, 0, 86_400, http(503)),
            DeliveryDecision::Quarantine {
                error: "http_503".into(),
                rejected_status: None,
            }
        );
    }

    #[test]
    fn backoff_is_bounded_at_five_minutes() {
        for attempt in 1..=20 {
            let secs = compute_backoff_secs(attempt, None);
            assert!((1..=300).contains(&secs), "attempt {attempt}: {secs}");
        }
    }
}
