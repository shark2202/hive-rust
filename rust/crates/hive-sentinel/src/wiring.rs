//! EventBus / Tracker / task-store seams.
//!
//! Sentinel itself is transport- and storage-neutral. This module is the one
//! place that names the concrete runtime crates so the host can wire them:
//!
//! * [`TaskStoreParkContext`] reads the goal and open tasks the classifier is
//!   grounded in — the same data `agent_loop._build_sentinel_park_context`
//!   supplies (RT-01 owns the conversation tail; this crate owns the sentinel
//!   half).
//! * [`RecentToolErrors`] subscribes to `hive-eventbus` and accumulates the
//!   recent failure lines a park context carries.
//! * [`AlertSink`] lets the manager mirror delivered escalations into the
//!   event bus ([`EventBusAlertSink`], `escalation_requested`) or the tracker
//!   decision ledger ([`TrackerAlertSink`]) without either crate depending on
//!   the other.
//!
//! Everything is trait/callback based so tests use fakes and no host wiring is
//! needed to exercise the decision engine.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value};

use hive_eventbus::{AgentEvent, EventBus, EventType, SubscriptionFilters, handler};
use hive_tasks::{TaskStatus, TaskStore};
use hive_tracker::decision::{DecisionTracker, ProblemReport};

use crate::classifier::{BoxFuture, ParkContext};
use crate::escalation_source::ParkContextProvider;
use crate::pycompat::py_truthy;

/// One delivered escalation, as observed by an alert sink.
#[derive(Clone, Debug, PartialEq)]
pub struct AlertNotification {
    /// Escalation id (`esc_…`).
    pub escalation_id: String,
    /// Owning colony.
    pub colony_id: String,
    /// Parked session.
    pub session_id: String,
    /// Correlation token.
    pub correlation_token: String,
    /// `blocker` / `heartbeat` / `done` / `progress`.
    pub kind: String,
    /// The report body.
    pub question_text: String,
    /// Delivering channel.
    pub channel: String,
    /// Record status (`open`).
    pub status: String,
    /// Creation stamp.
    pub created_at: String,
}

/// Observability sink for delivered escalations.
pub trait AlertSink: Send + Sync {
    /// Record one alert. An error is logged by the manager, never fatal.
    fn record(&self, alert: AlertNotification) -> BoxFuture<'_, Result<(), String>>;
}

/// Publishes each alert on the event bus as `escalation_requested`.
pub struct EventBusAlertSink {
    bus: Arc<EventBus>,
}

impl EventBusAlertSink {
    /// A sink over `bus`.
    pub fn new(bus: Arc<EventBus>) -> Self {
        Self { bus }
    }

    /// The underlying bus.
    pub fn bus(&self) -> &Arc<EventBus> {
        &self.bus
    }
}

impl AlertSink for EventBusAlertSink {
    fn record(&self, alert: AlertNotification) -> BoxFuture<'_, Result<(), String>> {
        let bus = Arc::clone(&self.bus);
        Box::pin(async move {
            let mut event = AgentEvent::new(EventType::EscalationRequested, "sentinel");
            event.node_id = Some("sentinel".to_string());
            event.execution_id = Some(alert.session_id.clone());
            event.colony_id = Some(alert.colony_id.clone());
            let mut data = Map::new();
            data.insert(
                "escalation_id".to_string(),
                Value::String(alert.escalation_id),
            );
            data.insert("kind".to_string(), Value::String(alert.kind));
            data.insert(
                "question_text".to_string(),
                Value::String(alert.question_text),
            );
            data.insert("channel".to_string(), Value::String(alert.channel));
            data.insert(
                "correlation_token".to_string(),
                Value::String(alert.correlation_token),
            );
            data.insert("status".to_string(), Value::String(alert.status));
            data.insert("created_at".to_string(), Value::String(alert.created_at));
            event.data = data;
            bus.publish(event).await;
            Ok(())
        })
    }
}

/// Mirrors alerts into the tracker decision ledger as problems on the active
/// run. With no run open the tracker returns an empty id, which is reported as
/// an error rather than a silent success.
pub struct TrackerAlertSink {
    tracker: Arc<DecisionTracker>,
}

impl TrackerAlertSink {
    /// A sink over `tracker`.
    pub fn new(tracker: Arc<DecisionTracker>) -> Self {
        Self { tracker }
    }

    fn severity(kind: &str) -> &'static str {
        match kind {
            "blocker" => "critical",
            "heartbeat" | "done" => "warning",
            _ => "minor",
        }
    }
}

impl AlertSink for TrackerAlertSink {
    fn record(&self, alert: AlertNotification) -> BoxFuture<'_, Result<(), String>> {
        let tracker = Arc::clone(&self.tracker);
        Box::pin(async move {
            let report = ProblemReport {
                severity: Self::severity(&alert.kind).to_string(),
                description: format!(
                    "Sentinel {} for colony {}: {}",
                    alert.kind, alert.colony_id, alert.question_text
                ),
                decision_id: None,
                root_cause: Some(format!(
                    "session {} (escalation {})",
                    alert.session_id, alert.escalation_id
                )),
                suggested_fix: Some("Answer the escalation to resume the colony".to_string()),
            };
            let id = tracker.report_problem(report);
            if id.is_empty() {
                Err("tracker: no active run for the alert".to_string())
            } else {
                Ok(())
            }
        })
    }
}

/// Builds a park context from the task store: the goal plus open (not
/// completed/archived) task subjects, exactly the task half of
/// `agent_loop._build_sentinel_park_context`.
pub struct TaskStoreParkContext {
    store: Arc<TaskStore>,
    session_id: String,
    base: ParkContext,
}

impl TaskStoreParkContext {
    /// A provider rooted at `store` for `session_id`.
    pub fn new(store: Arc<TaskStore>, session_id: impl Into<String>) -> Self {
        Self {
            store,
            session_id: session_id.into(),
            base: ParkContext {
                park_reason: "unknown".to_string(),
                ..ParkContext::default()
            },
        }
    }

    /// Seed the context with the reason/conversation fields the host owns.
    pub fn with_base(mut self, base: ParkContext) -> Self {
        self.base = base;
        self
    }

    /// Read the current goal/open tasks synchronously.
    pub fn build(&self) -> ParkContext {
        let mut park = self.base.clone();
        if let Some(meta) = self.store.get_meta(&self.session_id) {
            park.goal = meta.goal;
        }
        park.open_tasks = self
            .store
            .list_tasks(&self.session_id, false)
            .into_iter()
            .filter(|record| !matches!(record.status, TaskStatus::Completed | TaskStatus::Archived))
            .map(|record| record.subject.trim().to_string())
            .filter(|subject| !subject.is_empty())
            .collect();
        park
    }

    /// A closure usable as [`crate::escalation_source::EscalationSourceOptions`]
    /// `park_context_provider`.
    pub fn park_context_provider(self: &Arc<Self>) -> ParkContextProvider {
        let this = Arc::clone(self);
        Arc::new(move || {
            let park = this.build();
            Box::pin(async move { Ok(park) })
        })
    }
}

/// Accumulates recent tool errors from the event bus.
pub struct RecentToolErrors {
    limit: usize,
    errors: Mutex<VecDeque<String>>,
}

impl RecentToolErrors {
    /// A collector keeping the most recent `limit` errors.
    pub fn new(limit: usize) -> Self {
        Self {
            limit: limit.max(1),
            errors: Mutex::new(VecDeque::new()),
        }
    }

    /// The current snapshot, oldest first.
    pub fn snapshot(&self) -> Vec<String> {
        self.errors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    fn push(&self, error: String) {
        let mut errors = self
            .errors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        errors.push_back(error);
        while errors.len() > self.limit {
            errors.pop_front();
        }
    }

    /// Subscribe to `tool_call_completed` (failures only), `node_stalled`,
    /// `node_tool_doom_loop` and `execution_failed`. Returns the subscription
    /// id.
    pub fn subscribe(self: &Arc<Self>, bus: &EventBus) -> String {
        let this = Arc::clone(self);
        bus.subscribe(
            [
                EventType::ToolCallCompleted,
                EventType::NodeStalled,
                EventType::NodeToolDoomLoop,
                EventType::ExecutionFailed,
            ],
            handler(move |event| {
                let this = Arc::clone(&this);
                async move {
                    this.record_event(&event);
                }
            }),
            SubscriptionFilters::default(),
        )
    }

    fn record_event(&self, event: &AgentEvent) {
        match event.event_type {
            EventType::ToolCallCompleted => {
                if !event.data.get("is_error").is_some_and(py_truthy) {
                    return;
                }
                let tool = event
                    .data
                    .get("tool_name")
                    .and_then(Value::as_str)
                    .unwrap_or("tool");
                let result = event
                    .data
                    .get("result")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let detail = crate::pycompat::truncate_chars(result.trim(), 500);
                if detail.is_empty() {
                    self.push(format!("{tool} failed"));
                } else {
                    self.push(format!("{tool}: {detail}"));
                }
            }
            EventType::NodeStalled | EventType::NodeToolDoomLoop | EventType::ExecutionFailed => {
                let detail = ["reason", "error", "message"]
                    .iter()
                    .find_map(|key| event.data.get(*key).and_then(Value::as_str))
                    .unwrap_or(event.event_type.as_str());
                self.push(crate::pycompat::truncate_chars(detail, 500).to_string());
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hive_eventbus::EventBusConfig;
    use hive_tasks::{NewTask, UpdateTaskOptions};
    use serde_json::json;

    fn bus() -> Arc<EventBus> {
        Arc::new(EventBus::new(EventBusConfig::default()))
    }

    // Task-store wiring mirrors the upstream goal/open-task read.
    #[test]
    fn task_store_park_context_reads_goal_and_skips_closed_tasks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Arc::new(TaskStore::new(dir.path()));
        store.set_goal("s1", "enrich 1000 leads").expect("goal");
        let open = store
            .create_task("s1", NewTask::new("enrich batch 3"))
            .expect("open");
        let closed = store
            .create_task("s1", NewTask::new("enrich batch 2"))
            .expect("closed");
        let archived = store
            .create_task("s1", NewTask::new("enrich batch 1"))
            .expect("archived");
        store
            .update_task(
                "s1",
                closed.id,
                &UpdateTaskOptions {
                    status: Some(TaskStatus::Completed),
                    ..UpdateTaskOptions::default()
                },
            )
            .expect("complete");
        store
            .update_task(
                "s1",
                archived.id,
                &UpdateTaskOptions {
                    status: Some(TaskStatus::Archived),
                    ..UpdateTaskOptions::default()
                },
            )
            .expect("archive");
        let provider = Arc::new(TaskStoreParkContext::new(Arc::clone(&store), "s1"));
        let park = provider.build();
        assert_eq!(park.goal.as_deref(), Some("enrich 1000 leads"));
        assert_eq!(park.open_tasks, vec!["enrich batch 3".to_string()]);
        assert_eq!(park.park_reason, "unknown");

        // The closure form is what the EscalationSource consumes.
        let closure = provider.park_context_provider();
        let built = futures_block_on(closure());
        assert_eq!(built.goal.as_deref(), Some("enrich 1000 leads"));
        let _ = open;
    }

    fn futures_block_on(future: BoxFuture<'static, Result<ParkContext, String>>) -> ParkContext {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(future)
            .expect("park context")
    }

    #[tokio::test]
    async fn event_bus_alert_sink_publishes_escalation_requested() {
        let bus = bus();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let tx_handler = tx.clone();
        bus.subscribe(
            [EventType::EscalationRequested],
            handler(move |event| {
                let tx = tx_handler.clone();
                async move {
                    let _ = tx.send(event);
                }
            }),
            SubscriptionFilters::default(),
        );
        let sink = EventBusAlertSink::new(Arc::clone(&bus));
        sink.record(AlertNotification {
            escalation_id: "esc_1".to_string(),
            colony_id: "c1".to_string(),
            session_id: "s1".to_string(),
            correlation_token: "tok".to_string(),
            kind: "blocker".to_string(),
            question_text: "need a decision".to_string(),
            channel: "telegram".to_string(),
            status: "open".to_string(),
            created_at: "2026-01-02T03:04:05+00:00".to_string(),
        })
        .await
        .expect("record");
        let event = rx.try_recv().expect("published event");
        assert_eq!(event.event_type, EventType::EscalationRequested);
        assert_eq!(event.colony_id.as_deref(), Some("c1"));
        assert_eq!(event.data.get("escalation_id"), Some(&json!("esc_1")));
        assert_eq!(event.data.get("kind"), Some(&json!("blocker")));
    }

    #[tokio::test]
    async fn tracker_alert_sink_records_a_problem_on_the_active_run() {
        let dir = tempfile::tempdir().expect("tempdir");
        let tracker = Arc::new(DecisionTracker::new(dir.path()).expect("tracker"));
        let sink = TrackerAlertSink::new(Arc::clone(&tracker));
        let alert = AlertNotification {
            escalation_id: "esc_1".to_string(),
            colony_id: "c1".to_string(),
            session_id: "s1".to_string(),
            correlation_token: "tok".to_string(),
            kind: "blocker".to_string(),
            question_text: "login expired".to_string(),
            channel: "telegram".to_string(),
            status: "open".to_string(),
            created_at: "2026-01-02T03:04:05+00:00".to_string(),
        };
        assert!(sink.record(alert.clone()).await.is_err(), "no active run");
        tracker.start_run("goal", "enrich", None);
        sink.record(alert).await.expect("recorded");
        let run = tracker.current_run().expect("run");
        assert_eq!(run.problems.len(), 1);
        assert_eq!(run.problems[0].severity, "critical");
        assert!(run.problems[0].description.contains("login expired"));
    }

    #[tokio::test]
    async fn recent_tool_errors_subscribes_and_records_failures_only() {
        let bus = bus();
        let errors = Arc::new(RecentToolErrors::new(3));
        errors.subscribe(&bus);

        let mut failed = AgentEvent::new(EventType::ToolCallCompleted, "worker");
        failed.data = json!({
            "tool_name": "browser",
            "result": "navigation crashed",
            "is_error": true,
        })
        .as_object()
        .cloned()
        .expect("object");
        bus.publish(failed).await;

        let mut ok = AgentEvent::new(EventType::ToolCallCompleted, "worker");
        ok.data = json!({
            "tool_name": "browser",
            "result": "ok",
            "is_error": false,
        })
        .as_object()
        .cloned()
        .expect("object");
        bus.publish(ok).await;

        let mut stalled = AgentEvent::new(EventType::NodeStalled, "worker");
        stalled
            .data
            .insert("reason".to_string(), json!("no events for 120s"));
        bus.publish(stalled).await;

        let snapshot = errors.snapshot();
        assert_eq!(snapshot.len(), 2);
        assert_eq!(snapshot[0], "browser: navigation crashed");
        assert_eq!(snapshot[1], "no events for 120s");
    }

    #[test]
    fn recent_tool_errors_keeps_only_the_limit() {
        let errors = RecentToolErrors::new(2);
        errors.push("one".to_string());
        errors.push("two".to_string());
        errors.push("three".to_string());
        assert_eq!(
            errors.snapshot(),
            vec!["two".to_string(), "three".to_string()]
        );
    }

    #[test]
    fn truncation_is_not_byte_based() {
        let errors = RecentToolErrors::new(1);
        errors.record_event(&{
            let mut event = AgentEvent::new(EventType::ToolCallCompleted, "worker");
            event.data = json!({
                "tool_name": "工具",
                "result": "错误🙂".repeat(300),
                "is_error": true,
            })
            .as_object()
            .cloned()
            .expect("object");
            event
        });
        let snapshot = errors.snapshot();
        assert_eq!(snapshot.len(), 1);
        assert!(snapshot[0].starts_with("工具: 错误🙂"));
    }
}
