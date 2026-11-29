//! SSE plumbing for the session feed and the global channel.
//!
//! Trace: SRV-08. Parity: `framework/server/routes_events.py::handle_events`
//! (fresh subscriber first receives a synthesized `session_snapshot`, then
//! buffered/live events as data-only frames, `: keepalive` while idle) and
//! `handle_global_events`; reference `chat_routes.go`,
//! `routes_events.go::handleGlobalEvents`, and the `hive-server` SSE transport.

use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::Bytes;
use futures::stream::{BoxStream, Stream, StreamExt};
use hive_eventbus::{AgentEvent, EventBus, EventType, SessionSnapshot};
use hive_server::sse::{SseFrame, keepalive_frame};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::time::{Instant, Interval, interval_at};

/// Session event types replayed by a fresh subscriber upstream. */
pub const GLOBAL_EVENT_TYPES: [EventType; 5] = [
    EventType::CredentialProviderConnected,
    EventType::CredentialProviderDisconnected,
    EventType::ToolCatalogRefreshed,
    EventType::ToolsConfigChanged,
    EventType::CrmChanged,
];

/// A frame stream plus an idle heartbeat.
pub struct KeepaliveStream {
    inner: Pin<Box<dyn Stream<Item = Result<Bytes, Infallible>> + Send>>,
    interval: Interval,
}

impl KeepaliveStream {
    /// Wrap `stream`, emitting `: keepalive` every `heartbeat`.
    pub fn new<S>(stream: S, heartbeat: Duration) -> Self
    where
        S: Stream<Item = Result<Bytes, Infallible>> + Send + 'static,
    {
        let heartbeat = if heartbeat.is_zero() {
            Duration::from_secs(15)
        } else {
            heartbeat
        };
        Self {
            inner: Box::pin(stream),
            interval: interval_at(Instant::now() + heartbeat, heartbeat),
        }
    }
}

impl Stream for KeepaliveStream {
    type Item = Result<Bytes, Infallible>;

    fn poll_next(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        match this.inner.as_mut().poll_next(context) {
            Poll::Ready(item) => return Poll::Ready(item),
            Poll::Pending => {}
        }
        match this.interval.poll_tick(context) {
            Poll::Ready(_) => Poll::Ready(Some(Ok(keepalive_frame()))),
            Poll::Pending => Poll::Pending,
        }
    }
}

fn frame_for(event: &AgentEvent) -> Result<Bytes, Infallible> {
    Ok(SseFrame::data(Value::Object(event.to_dict())).to_bytes())
}

/// Build the per-session SSE stream: an optional synthesized
/// `session_snapshot` frame first, then every source event as a data-only
/// frame, with an idle heartbeat.
pub fn session_event_stream(
    events: BoxStream<'static, AgentEvent>,
    snapshot: Option<SessionSnapshot>,
    heartbeat: Duration,
) -> KeepaliveStream {
    let snapshot_event = snapshot.and_then(|snapshot| {
        let Value::Object(data) = serde_json::to_value(&snapshot).ok()? else {
            return None;
        };
        let mut event = AgentEvent::new(EventType::SessionSnapshot, "queen");
        event.node_id = Some("queen".to_string());
        event.execution_id = snapshot.current_execution_id.clone();
        event.data = data;
        Some(event)
    });
    let stream = match snapshot_event {
        Some(event) => futures::stream::once(futures::future::ready(event))
            .chain(events)
            .boxed(),
        None => events,
    };
    KeepaliveStream::new(stream.map(|event| frame_for(&event)), heartbeat)
}

/// `GET /api/events/global`: data-only frames from the process-global bus.
pub struct GlobalEventStream {
    bus: Arc<EventBus>,
    subscription_id: String,
    receiver: mpsc::Receiver<Bytes>,
    interval: Interval,
}

impl GlobalEventStream {
    /// Subscribe to the global event types and stream them as data-only
    /// frames, with an idle keepalive.
    pub fn new(bus: Arc<EventBus>, keepalive: Duration) -> Self {
        let (sender, receiver) = mpsc::channel(200);
        let handler = hive_eventbus::handler(move |event| {
            let sender = sender.clone();
            async move {
                let frame = SseFrame::data(Value::Object(event.to_dict()));
                // A wedged client is dropped by the bounded queue, matching
                // upstream's "drop and let it reconnect".
                let _ = sender.try_send(frame.to_bytes());
            }
        });
        let subscription_id = bus.subscribe(
            GLOBAL_EVENT_TYPES,
            handler,
            hive_eventbus::SubscriptionFilters::default(),
        );
        let keepalive = if keepalive.is_zero() {
            Duration::from_secs(15)
        } else {
            keepalive
        };
        Self {
            bus,
            subscription_id,
            receiver,
            interval: interval_at(Instant::now() + keepalive, keepalive),
        }
    }
}

impl Stream for GlobalEventStream {
    type Item = Result<Bytes, Infallible>;

    fn poll_next(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        match this.receiver.poll_recv(context) {
            Poll::Ready(Some(bytes)) => return Poll::Ready(Some(Ok(bytes))),
            Poll::Ready(None) => return Poll::Ready(None),
            Poll::Pending => {}
        }
        match this.interval.poll_tick(context) {
            Poll::Ready(_) => Poll::Ready(Some(Ok(keepalive_frame()))),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for GlobalEventStream {
    fn drop(&mut self) {
        self.bus.unsubscribe(&self.subscription_id);
    }
}

/// The `GET /api/sessions/live` snapshot feed.
///
/// Upstream coalesces snapshots by signature and re-emits at least every 30s.
/// The row payload is the runtime's; this stream emits every `poll` tick.
pub fn live_session_stream<F>(rows: F, poll: Duration, heartbeat: Duration) -> KeepaliveStream
where
    F: Fn() -> (Vec<Value>, Value) + Send + Sync + 'static,
{
    let poll = if poll.is_zero() {
        Duration::from_millis(2500)
    } else {
        poll
    };
    let rows = Arc::new(rows);
    // Emit the first snapshot immediately (upstream's signature starts as
    // `None`), then sleep between polls.
    let stream = futures::stream::unfold(true, move |first| {
        let rows = Arc::clone(&rows);
        async move {
            if !first {
                tokio::time::sleep(poll).await;
            }
            let (sessions, network) = rows();
            let payload = serde_json::json!({"sessions": sessions, "network": network});
            let frame = SseFrame::event("snapshot", payload);
            Some((Ok(frame.to_bytes()), false))
        }
    });
    KeepaliveStream::new(stream, heartbeat)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use serde_json::json;

    #[tokio::test]
    async fn heartbeat_then_no_end() {
        let pending = futures::stream::pending::<Result<Bytes, Infallible>>();
        let mut stream = KeepaliveStream::new(pending, Duration::from_millis(5));
        let frame = tokio::time::timeout(Duration::from_secs(1), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(frame, Bytes::from_static(b": keepalive\n\n"));
    }

    #[tokio::test]
    async fn session_stream_prepends_snapshot_then_events() {
        let snapshot = SessionSnapshot {
            snapshot_seq: 3,
            activity: Some("executing".into()),
            is_executing: true,
            awaiting_input: false,
            interrupted: false,
            interrupt_cause: None,
            current_execution_id: Some("exec-1".into()),
            current_tool_calls: Vec::new(),
            queen_busy_reason: Some("tool".into()),
            park_reason: None,
            pending_questions: None,
            last_event_seq: Some(2),
            last_event_at: Some("2026-01-01T00:00:00".into()),
            last_queen_event_at: Some("2026-01-01T00:00:00".into()),
        };
        let mut event = AgentEvent::new(EventType::ClientOutputDelta, "queen");
        event.data.insert("content".into(), json!("hi"));
        let source = futures::stream::iter(vec![event]).boxed();
        let mut stream = session_event_stream(source, Some(snapshot), Duration::from_secs(60));
        let first = stream.next().await.unwrap().unwrap();
        let first = String::from_utf8_lossy(&first);
        assert!(first.starts_with("data: "));
        let first_json: Value =
            serde_json::from_str(first.trim_start_matches("data: ").trim()).unwrap();
        assert_eq!(first_json["type"], "session_snapshot");
        assert_eq!(first_json["data"]["snapshot_seq"], 3);
        let second = stream.next().await.unwrap().unwrap();
        let second = String::from_utf8_lossy(&second);
        assert!(second.contains("\"type\":\"client_output_delta\""));
    }
}
