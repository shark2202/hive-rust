//! Server-Sent Events transport: frame encoding, headers, heartbeats,
//! backpressure and disconnect cleanup.
//!
//! Trace: SRV-01, SRV-08. Parity: `framework/server/sse.py` (`SSEResponse`);
//! reference `go_hive/go-hive/internal/server/routes_events.go`
//! (`writeSSEData`) and `routesapp/routes_app_extra.go` (`: keepalive`).
//! Contracts: `contracts/sse-frames/` — frame order (`id`, `event`, `data`),
//! event names, payload field sets and numeric spelling are observable;
//! frames whose capture has `"event": null` carry a data-only frame.
//!
//! Design:
//!
//! * [`SseFrame`] encodes one frame. Data is serialized with `serde_json`,
//!   whose integer/float spelling stays verbatim (`15` vs `15.0`), matching
//!   the canonical frame rules.
//! * [`SseHub`] owns one bounded channel per subscriber. [`SseHub::publish`]
//!   never blocks a producer: a full channel drops that frame and increments
//!   [`SseHub::dropped_frames`] (slow-client isolation). Callers that prefer
//!   producer-side backpressure use [`SseHub::publish_backpressure`].
//! * [`SseSubscription`] implements [`futures::Stream`], emits
//!   `: keepalive\n\n` when idle, and removes itself from the hub on drop
//!   (disconnect cleanup).
//! * [`sse_response`] builds the upstream response headers:
//!   `Content-Type: text/event-stream`, `Cache-Control: no-cache`,
//!   `Connection: keep-alive`, `X-Accel-Buffering: no`.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::HeaderValue;
use axum::response::Response;
use futures::Stream;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::{Instant, Interval, interval_at};

/// Idle heartbeat frame written by `SSEResponse.send_keepalive`.
pub const KEEPALIVE_FRAME: &[u8] = b": keepalive\n\n";
/// Default heartbeat cadence; upstream streams comment every ~15 s.
pub const DEFAULT_HEARTBEAT: Duration = Duration::from_secs(15);
/// Default per-subscriber queue depth.
pub const DEFAULT_CHANNEL_CAPACITY: usize = 256;

/// One SSE frame.
#[derive(Clone, Debug, PartialEq)]
pub struct SseFrame {
    /// Optional `id:` line.
    pub id: Option<String>,
    /// Optional `event:` line (`None` for a data-only frame).
    pub event: Option<String>,
    /// JSON payload for the `data:` line.
    pub data: Value,
}

impl SseFrame {
    /// A data-only frame (the common agent-event shape).
    pub fn data(data: Value) -> Self {
        Self {
            id: None,
            event: None,
            data,
        }
    }

    /// A named event frame.
    pub fn event(event: impl Into<String>, data: Value) -> Self {
        Self {
            id: None,
            event: Some(event.into()),
            data,
        }
    }

    /// Set the `id:` line.
    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// Encode exactly like `SSEResponse.send_event`: `id` first, then `event`,
    /// then `data: <json>`, terminated by a blank line.
    pub fn encode(&self) -> String {
        let mut out = String::new();
        if let Some(id) = &self.id {
            out.push_str("id: ");
            out.push_str(id);
            out.push('\n');
        }
        if let Some(event) = &self.event {
            out.push_str("event: ");
            out.push_str(event);
            out.push('\n');
        }
        out.push_str("data: ");
        out.push_str(&encode_data(&self.data));
        out.push_str("\n\n");
        out
    }

    /// Encoded bytes ready for a channel.
    pub fn to_bytes(&self) -> Bytes {
        Bytes::from(self.encode())
    }
}

fn encode_data(data: &Value) -> String {
    // `Value` serialization is infallible; the fallback keeps the signature
    // panic-free for exotic map keys without inventing a success.
    serde_json::to_string(data).unwrap_or_else(|_| "null".to_string())
}

/// Heartbeat payload.
pub fn keepalive_frame() -> Bytes {
    Bytes::from_static(KEEPALIVE_FRAME)
}

/// Result of a non-blocking publish.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PublishReport {
    /// Frames accepted by subscriber queues.
    pub delivered: usize,
    /// Frames skipped because a slow subscriber's queue was full.
    pub dropped: usize,
    /// Subscribers removed because their receiver was gone.
    pub disconnected: usize,
}

struct HubInner {
    next_id: u64,
    subscribers: BTreeMap<u64, mpsc::Sender<Bytes>>,
}

/// Per-subscriber fan-out hub with bounded queues.
#[derive(Clone)]
pub struct SseHub {
    inner: Arc<Mutex<HubInner>>,
    dropped: Arc<AtomicU64>,
}

impl Default for SseHub {
    fn default() -> Self {
        Self::new()
    }
}

impl SseHub {
    /// An empty hub.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(HubInner {
                next_id: 0,
                subscribers: BTreeMap::new(),
            })),
            dropped: Arc::new(AtomicU64::new(0)),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HubInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Register a subscriber with a bounded queue.
    pub fn subscribe(&self, capacity: usize) -> SseSubscription {
        self.subscribe_with_heartbeat(capacity, DEFAULT_HEARTBEAT)
    }

    /// Register a subscriber with an explicit heartbeat cadence.
    pub fn subscribe_with_heartbeat(
        &self,
        capacity: usize,
        heartbeat: Duration,
    ) -> SseSubscription {
        let capacity = capacity.max(1);
        let (sender, receiver) = mpsc::channel(capacity);
        let id = {
            let mut inner = self.lock();
            inner.next_id += 1;
            let id = inner.next_id;
            inner.subscribers.insert(id, sender);
            id
        };
        SseSubscription::new(id, receiver, heartbeat, self.clone())
    }

    /// Number of live subscribers.
    pub fn subscriber_count(&self) -> usize {
        self.lock().subscribers.len()
    }

    /// Total frames dropped by slow subscribers since construction.
    pub fn dropped_frames(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Non-blocking publish. Full queues drop that frame (counted), closed
    /// receivers are removed.
    pub fn publish(&self, frame: &SseFrame) -> PublishReport {
        self.publish_bytes(frame.to_bytes())
    }

    fn publish_bytes(&self, bytes: Bytes) -> PublishReport {
        let mut report = PublishReport::default();
        let mut closed = Vec::new();
        {
            let mut inner = self.lock();
            for (id, sender) in inner.subscribers.iter() {
                match sender.try_send(bytes.clone()) {
                    Ok(()) => report.delivered += 1,
                    Err(mpsc::error::TrySendError::Full(_)) => report.dropped += 1,
                    Err(mpsc::error::TrySendError::Closed(_)) => closed.push(*id),
                }
            }
            for id in &closed {
                inner.subscribers.remove(id);
            }
        }
        report.disconnected = closed.len();
        if report.dropped > 0 {
            self.dropped
                .fetch_add(report.dropped as u64, Ordering::Relaxed);
        }
        report
    }

    /// Producer-side backpressure: await queue capacity for every subscriber.
    ///
    /// Lock is never held across an await; closed receivers are pruned after
    /// the sends complete.
    pub async fn publish_backpressure(&self, frame: &SseFrame) -> PublishReport {
        let bytes = frame.to_bytes();
        let senders: Vec<(u64, mpsc::Sender<Bytes>)> = {
            let inner = self.lock();
            inner
                .subscribers
                .iter()
                .map(|(id, sender)| (*id, sender.clone()))
                .collect()
        };
        let mut report = PublishReport::default();
        let mut closed = Vec::new();
        for (id, sender) in senders {
            match sender.send(bytes.clone()).await {
                Ok(()) => report.delivered += 1,
                Err(_) => closed.push(id),
            }
        }
        if !closed.is_empty() {
            let mut inner = self.lock();
            for id in &closed {
                inner.subscribers.remove(id);
            }
        }
        report.disconnected = closed.len();
        report
    }

    fn unsubscribe(&self, id: u64) {
        self.lock().subscribers.remove(&id);
    }
}

/// One subscriber's stream. Dropping it unregisters from the hub.
pub struct SseSubscription {
    id: u64,
    receiver: mpsc::Receiver<Bytes>,
    heartbeat: Interval,
    hub: SseHub,
}

impl SseSubscription {
    fn new(id: u64, receiver: mpsc::Receiver<Bytes>, heartbeat: Duration, hub: SseHub) -> Self {
        let period = if heartbeat.is_zero() {
            DEFAULT_HEARTBEAT
        } else {
            heartbeat
        };
        Self {
            id,
            receiver,
            heartbeat: interval_at(Instant::now() + period, period),
            hub,
        }
    }

    /// The hub-assigned subscriber id.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Wrap this stream in the upstream SSE response headers.
    pub fn into_response(self) -> Response {
        sse_response(self)
    }
}

impl Stream for SseSubscription {
    type Item = Result<Bytes, Infallible>;

    fn poll_next(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        match this.receiver.poll_recv(context) {
            Poll::Ready(Some(bytes)) => return Poll::Ready(Some(Ok(bytes))),
            Poll::Ready(None) => return Poll::Ready(None),
            Poll::Pending => {}
        }
        match this.heartbeat.poll_tick(context) {
            Poll::Ready(_) => Poll::Ready(Some(Ok(keepalive_frame()))),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for SseSubscription {
    fn drop(&mut self) {
        self.hub.unsubscribe(self.id);
    }
}

/// Upstream `SSEResponse.prepare` headers around a frame stream.
pub fn sse_response<S>(stream: S) -> Response
where
    S: Stream<Item = Result<Bytes, Infallible>> + Send + 'static,
{
    let body = Body::from_stream(stream);
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache"),
    );
    headers.insert(
        axum::http::header::CONNECTION,
        HeaderValue::from_static("keep-alive"),
    );
    headers.insert(
        axum::http::HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use serde_json::json;

    #[test]
    fn data_only_frame_matches_upstream_shape() {
        let frame = SseFrame::data(json!({"status": "ok"}));
        assert_eq!(frame.encode(), "data: {\"status\":\"ok\"}\n\n");
    }

    #[test]
    fn id_then_event_then_data_order() {
        let frame = SseFrame::event("status", json!({"bridge": false})).with_id("evt-7");
        assert_eq!(
            frame.encode(),
            "id: evt-7\nevent: status\ndata: {\"bridge\":false}\n\n"
        );
    }

    #[test]
    fn numeric_spelling_survives() {
        let integer = SseFrame::data(json!({"iteration": 15}));
        assert!(integer.encode().contains("\"iteration\":15"));
        let float = SseFrame::data(json!({"ratio": 15.0}));
        assert!(float.encode().contains("\"ratio\":15.0"));
    }

    #[test]
    fn heartbeat_is_the_upstream_comment() {
        assert_eq!(keepalive_frame(), Bytes::from_static(b": keepalive\n\n"));
    }

    #[tokio::test]
    async fn hub_fans_out_to_subscribers() {
        let hub = SseHub::new();
        let mut first = hub.subscribe(4);
        let mut second = hub.subscribe(4);
        let report = hub.publish(&SseFrame::event("update", json!({"n": 1})));
        assert_eq!(report.delivered, 2);
        assert_eq!(report.dropped, 0);
        let expected = Bytes::from_static(b"event: update\ndata: {\"n\":1}\n\n");
        let first_frame = tokio::time::timeout(Duration::from_secs(1), first.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(first_frame, expected);
        let second_frame = tokio::time::timeout(Duration::from_secs(1), second.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(second_frame, expected);
    }

    #[tokio::test]
    async fn slow_subscriber_drops_without_blocking_the_publisher() {
        let hub = SseHub::new();
        let _slow = hub.subscribe(1);
        assert_eq!(hub.publish(&SseFrame::data(json!(1))).dropped, 0);
        let report = hub.publish(&SseFrame::data(json!(2)));
        assert_eq!(report.delivered, 0);
        assert_eq!(report.dropped, 1);
        assert_eq!(hub.dropped_frames(), 1);
    }

    #[tokio::test]
    async fn backpressure_publish_waits_for_capacity() {
        let hub = SseHub::new();
        let mut subscription = hub.subscribe(1);
        hub.publish(&SseFrame::data(json!(1)));
        let sender = {
            let hub = hub.clone();
            tokio::spawn(async move { hub.publish_backpressure(&SseFrame::data(json!(2))).await })
        };
        // The second send is parked on the full queue; draining frees it.
        let first = tokio::time::timeout(Duration::from_secs(1), subscription.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(first.starts_with(b"data: "));
        let report = tokio::time::timeout(Duration::from_secs(1), sender)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(report.delivered, 1);
        let second = tokio::time::timeout(Duration::from_secs(1), subscription.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(second.starts_with(b"data: "));
    }

    #[tokio::test]
    async fn dropping_a_subscription_cleans_up_the_hub() {
        let hub = SseHub::new();
        {
            let _subscription = hub.subscribe(2);
            assert_eq!(hub.subscriber_count(), 1);
        }
        assert_eq!(hub.subscriber_count(), 0);
        let report = hub.publish(&SseFrame::data(json!(1)));
        assert_eq!(report.delivered, 0);
        assert_eq!(report.disconnected, 0);
    }

    #[tokio::test]
    async fn idle_stream_emits_heartbeats() {
        let hub = SseHub::new();
        let subscription = hub.subscribe_with_heartbeat(2, Duration::from_millis(5));
        let mut subscription = subscription;
        let frame = tokio::time::timeout(Duration::from_secs(1), subscription.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(frame, Bytes::from_static(KEEPALIVE_FRAME));
    }

    #[tokio::test]
    async fn response_headers_match_sse_helper() {
        let hub = SseHub::new();
        let subscription = hub.subscribe(2);
        let response = sse_response(subscription);
        assert_eq!(
            response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok()),
            Some("text/event-stream")
        );
        assert_eq!(
            response
                .headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-cache")
        );
        assert_eq!(
            response
                .headers()
                .get("x-accel-buffering")
                .and_then(|v| v.to_str().ok()),
            Some("no")
        );
    }
}
