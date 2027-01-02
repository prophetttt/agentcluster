//! 终态事件出站（`run.ended.v1`）投递、重放与显式处置用例。

pub use crate::concept::events::OutboxHttpResponse;

use crate::concept::{
    Failure,
    events::{DeliveryDecision, DueRunEvent, OutboxEventView, OutboxQueue, decide_delivery},
    ids,
};
use futures_util::future::BoxFuture;
use std::sync::Arc;
use tokio::sync::Notify;

pub trait OutboxTransport: Send + Sync {
    fn post_json<'a>(
        &'a self,
        url: &'a str,
        node_id: &'a str,
        body: &'a [u8],
    ) -> BoxFuture<'a, Result<OutboxHttpResponse, String>>;
}

pub trait OutboxStore: Send + Sync {
    fn list_events(
        &self,
        queue: Option<OutboxQueue>,
        state_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<OutboxEventView>, Failure>;
    fn replay_event(&self, event_id: &str) -> Result<OutboxEventView, Failure>;
    fn dispose_event(&self, event_id: &str) -> Result<(), Failure>;
    fn due_events(&self, now: i64, limit: usize) -> Vec<DueRunEvent>;
    fn record_decision(&self, event_id: &str, attempts: u32, now: i64, decision: &DeliveryDecision);
}

/// 将到期的 `run.ended.v1` 事件投递至 `{webhook_url}/internal/v1/run-events`。
pub async fn flush_run_events(
    store: &dyn OutboxStore,
    transport: &Arc<dyn OutboxTransport>,
    webhook_url: &str,
) -> usize {
    let endpoint = format!(
        "{}/internal/v1/run-events",
        webhook_url.trim_end_matches('/')
    );
    let due = store.due_events(ids::now_secs(), 32);
    let mut delivered = 0usize;
    for item in due {
        let res = transport
            .post_json(&endpoint, &item.node_id, item.payload_json.as_bytes())
            .await;
        let now_after = ids::now_secs();
        let next_attempts = item.attempts.saturating_add(1);
        let decision = decide_delivery(next_attempts, item.created_at, now_after, res);
        match &decision {
            DeliveryDecision::Delivered => delivered += 1,
            DeliveryDecision::Quarantine {
                error,
                rejected_status: Some(status),
            } => eprintln!(
                "ALERT: run outbox event {} rejected by webhook ({status}): {error}",
                item.event_id
            ),
            DeliveryDecision::Quarantine {
                error,
                rejected_status: None,
            } => eprintln!(
                "ALERT: run outbox event {} exceeded 24h retry window: {error}",
                item.event_id
            ),
            DeliveryDecision::Retry { .. } => {}
        }
        store.record_decision(&item.event_id, next_attempts, now_after, &decision);
    }
    delivered
}

pub struct OutboxService {
    store: Arc<dyn OutboxStore>,
    transport: Arc<dyn OutboxTransport>,
    webhook_url: Option<String>,
    notify: Arc<Notify>,
}

impl OutboxService {
    pub fn new(
        store: Arc<dyn OutboxStore>,
        transport: Arc<dyn OutboxTransport>,
        webhook_url: Option<String>,
        notify: Arc<Notify>,
    ) -> Self {
        Self {
            store,
            transport,
            webhook_url,
            notify,
        }
    }

    pub fn has_scheduler(&self) -> bool {
        self.webhook_url.is_some()
    }

    pub fn notify(&self) -> Arc<Notify> {
        self.notify.clone()
    }

    pub async fn flush_once(&self) -> usize {
        match self.webhook_url {
            Some(ref url) => flush_run_events(self.store.as_ref(), &self.transport, url).await,
            None => 0,
        }
    }

    pub fn list(
        &self,
        queue: Option<OutboxQueue>,
        state: Option<&str>,
        limit: usize,
    ) -> Result<Vec<OutboxEventView>, Failure> {
        self.store.list_events(queue, state, limit)
    }

    pub fn replay(&self, event_id: &str) -> Result<OutboxEventView, Failure> {
        let view = self.store.replay_event(event_id)?;
        self.notify.notify_one();
        Ok(view)
    }

    pub fn dispose(&self, event_id: &str) -> Result<(), Failure> {
        self.store.dispose_event(event_id)
    }
}
