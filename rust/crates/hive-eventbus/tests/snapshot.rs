//! Session snapshot projection and resolved-request bookkeeping.
//!
//! Parity: `tests/test_event_bus.py::TestSessionSnapshotParkReason`,
//! `TestSessionSnapshotActivity`, `TestLatestLoopStateCell`,
//! `TestCollectResolvedRequestSeqs`.

use std::sync::Arc;

use chrono::{Duration, NaiveDate, NaiveDateTime};
use hive_eventbus::snapshot::SessionSnapshot;
use hive_eventbus::{AgentEvent, EventBus, EventBusConfig, EventType, FixedClock};
use serde_json::{Map, Value};

fn base() -> NaiveDateTime {
    NaiveDate::from_ymd_opt(2026, 11, 29)
        .and_then(|date| date.and_hms_micro_opt(12, 0, 0, 0))
        .expect("valid timestamp")
}

fn bus_at(now: NaiveDateTime) -> EventBus {
    EventBus::new(EventBusConfig {
        clock: Arc::new(FixedClock::new(now)),
        ..EventBusConfig::default()
    })
}

fn make_bus() -> EventBus {
    bus_at(base())
}

fn event_at(kind: EventType, timestamp: NaiveDateTime) -> AgentEvent {
    AgentEvent::with_timestamp(kind, "queen", timestamp)
}

fn state_event(
    activity: &str,
    park_reason: Option<Value>,
    interrupt_cause: Option<Value>,
) -> AgentEvent {
    let mut event = event_at(EventType::LoopStateChanged, base());
    let mut data = Map::new();
    data.insert("activity".to_string(), Value::String(activity.to_string()));
    data.insert(
        "park_reason".to_string(),
        park_reason.unwrap_or(Value::Null),
    );
    data.insert(
        "interrupt_cause".to_string(),
        interrupt_cause.unwrap_or(Value::Null),
    );
    event.data = data;
    event
}

fn exactly_one(snapshot: &SessionSnapshot) {
    let flags = [
        snapshot.is_executing,
        snapshot.awaiting_input,
        snapshot.interrupted,
    ];
    assert_eq!(flags.iter().filter(|flag| **flag).count(), 1, "{flags:?}");
}

#[tokio::test]
async fn activity_flags_are_mutually_exclusive_and_read_from_the_cell() {
    // Parity: tests/test_event_bus.py::TestSessionSnapshotActivity
    let bus = make_bus();
    bus.publish(state_event("executing", None, None)).await;
    let snapshot = bus.compute_session_snapshot();
    assert_eq!(snapshot.activity.as_deref(), Some("executing"));
    assert!(snapshot.is_executing);
    exactly_one(&snapshot);

    let bus = make_bus();
    bus.publish(state_event(
        "awaiting_user",
        Some(Value::from("turn_done")),
        None,
    ))
    .await;
    let snapshot = bus.compute_session_snapshot();
    assert!(snapshot.awaiting_input);
    assert_eq!(snapshot.park_reason.as_deref(), Some("turn_done"));
    exactly_one(&snapshot);

    let bus = make_bus();
    bus.publish(state_event(
        "interrupted",
        None,
        Some(Value::from("stream_stall")),
    ))
    .await;
    let snapshot = bus.compute_session_snapshot();
    assert!(snapshot.interrupted);
    assert_eq!(snapshot.interrupt_cause.as_deref(), Some("stream_stall"));
    assert_eq!(snapshot.queen_busy_reason.as_deref(), Some("interrupted"));
    exactly_one(&snapshot);

    let bus = make_bus();
    bus.publish(state_event(
        "interrupted",
        Some(Value::from("llm_error")),
        None,
    ))
    .await;
    let snapshot = bus.compute_session_snapshot();
    assert!(!snapshot.awaiting_input);
    assert!(snapshot.interrupted);
    assert_eq!(snapshot.park_reason.as_deref(), Some("llm_error"));
}

#[tokio::test]
async fn latest_announcement_wins_and_worker_announcements_are_ignored() {
    // Parity: tests/test_event_bus.py::test_latest_state_event_wins /
    // test_worker_state_event_ignored / TestLatestLoopStateCell
    let bus = make_bus();
    bus.publish(state_event(
        "interrupted",
        None,
        Some(Value::from("llm_error")),
    ))
    .await;
    bus.publish(state_event("executing", None, None)).await;
    let snapshot = bus.compute_session_snapshot();
    assert_eq!(snapshot.activity.as_deref(), Some("executing"));
    assert!(!snapshot.interrupted);

    let mut worker_state = state_event("interrupted", None, Some(Value::from("crashed")));
    worker_state.stream_id = "worker-1".to_string();
    bus.publish(worker_state).await;
    let snapshot = bus.compute_session_snapshot();
    assert_eq!(snapshot.activity.as_deref(), Some("executing"));
    assert!(!snapshot.interrupted);
}

#[tokio::test]
async fn park_reason_only_comes_from_the_loop_cell() {
    // Parity: tests/test_event_bus.py::TestSessionSnapshotParkReason
    let bus = make_bus();
    let mut request = event_at(EventType::ClientInputRequested, base());
    request
        .data
        .insert("park_reason".to_string(), Value::from("llm_error"));
    bus.publish(request).await;
    let snapshot = bus.compute_session_snapshot();
    assert!(snapshot.activity.is_none());
    assert!(!snapshot.awaiting_input);
    assert!(!snapshot.interrupted);
    assert!(snapshot.park_reason.is_none());

    let bus = make_bus();
    bus.publish(state_event(
        "awaiting_user",
        Some(Value::from("ask_user")),
        None,
    ))
    .await;
    bus.publish(state_event("executing", None, None)).await;
    let snapshot = bus.compute_session_snapshot();
    assert!(snapshot.is_executing);
    assert!(!snapshot.awaiting_input);
    assert!(snapshot.park_reason.is_none());
}

#[tokio::test]
async fn stale_executing_becomes_interrupted_but_stale_awaiting_is_left_alone() {
    // Parity: tests/test_event_bus.py::test_stale_executing_becomes_interrupted /
    // test_stale_awaiting_user_left_alone
    let now = base() + Duration::seconds(400);
    let bus = bus_at(now);
    let mut stale = state_event("executing", None, None);
    stale.timestamp = base();
    bus.publish(stale).await;
    let snapshot = bus.compute_session_snapshot();
    assert!(snapshot.interrupted);
    assert_eq!(snapshot.interrupt_cause.as_deref(), Some("stale"));
    assert!(!snapshot.is_executing);

    let bus = bus_at(now);
    let mut awaiting = state_event("awaiting_user", Some(Value::from("turn_done")), None);
    awaiting.timestamp = base();
    bus.publish(awaiting).await;
    let snapshot = bus.compute_session_snapshot();
    assert!(snapshot.awaiting_input);
    assert!(!snapshot.interrupted);
}

#[tokio::test]
async fn no_announcement_reports_no_activity_and_clears_tools() {
    // Parity: tests/test_event_bus.py::test_no_state_announced_reports_no_activity
    let bus = make_bus();
    bus.publish(event_at(EventType::ExecutionStarted, base()))
        .await;
    let mut tool = event_at(EventType::ToolCallStarted, base());
    tool.data
        .insert("tool_use_id".to_string(), Value::from("t1"));
    tool.data.insert("tool_name".to_string(), Value::from("ls"));
    bus.publish(tool).await;
    let snapshot = bus.compute_session_snapshot();
    assert!(snapshot.activity.is_none());
    assert!(!snapshot.is_executing);
    assert!(!snapshot.awaiting_input);
    assert!(!snapshot.interrupted);
    assert!(snapshot.current_tool_calls.is_empty());
}

#[tokio::test]
async fn cell_survives_ring_buffer_eviction() {
    // Parity: tests/test_event_bus.py::test_cell_survives_ring_buffer_eviction
    let bus = EventBus::new(EventBusConfig {
        max_history: 4,
        clock: Arc::new(FixedClock::new(base())),
        ..EventBusConfig::default()
    });
    bus.publish(state_event(
        "awaiting_user",
        Some(Value::from("turn_done")),
        None,
    ))
    .await;
    for index in 0..10 {
        let mut tool = event_at(EventType::ToolCallStarted, base());
        tool.data
            .insert("tool_use_id".to_string(), Value::from(format!("t{index}")));
        tool.data
            .insert("tool_name".to_string(), Value::from("noop"));
        bus.publish(tool).await;
    }
    let snapshot = bus.compute_session_snapshot();
    assert_eq!(snapshot.activity.as_deref(), Some("awaiting_user"));
    assert!(snapshot.awaiting_input);
    assert_eq!(snapshot.park_reason.as_deref(), Some("turn_done"));
}

#[tokio::test]
async fn side_effect_events_do_not_re_derive_activity() {
    // Parity: tests/test_event_bus.py::test_snapshot_does_not_re_derive_from_events
    let bus = make_bus();
    bus.publish(event_at(EventType::ExecutionStarted, base()))
        .await;
    let mut tool = event_at(EventType::ToolCallStarted, base());
    tool.data
        .insert("tool_use_id".to_string(), Value::from("t1"));
    tool.data.insert("tool_name".to_string(), Value::from("ls"));
    bus.publish(tool).await;
    bus.publish(state_event(
        "interrupted",
        Some(Value::from("user_stopped")),
        None,
    ))
    .await;
    let mut completed = event_at(EventType::ToolCallCompleted, base());
    completed
        .data
        .insert("tool_use_id".to_string(), Value::from("t1"));
    bus.publish(completed).await;
    bus.publish(event_at(EventType::NodeLoopIteration, base()))
        .await;

    let snapshot = bus.compute_session_snapshot();
    assert_eq!(snapshot.activity.as_deref(), Some("interrupted"));
    assert!(!snapshot.is_executing);
    assert!(snapshot.interrupted);
    assert_eq!(snapshot.park_reason.as_deref(), Some("user_stopped"));
}

#[tokio::test]
async fn open_tools_and_current_execution_are_projected() {
    // Parity: framework/host/event_bus.py::compute_session_snapshot side-effect walk
    let bus = make_bus();
    let mut started = event_at(EventType::ExecutionStarted, base());
    started.execution_id = Some("exec_1".to_string());
    bus.publish(started).await;

    let mut tool = event_at(EventType::ToolCallStarted, base());
    tool.execution_id = Some("exec_1".to_string());
    tool.data
        .insert("tool_use_id".to_string(), Value::from("t1"));
    tool.data.insert("tool_name".to_string(), Value::from("ls"));
    bus.publish(tool).await;
    bus.publish(state_event("executing", None, None)).await;

    let snapshot = bus.compute_session_snapshot();
    assert_eq!(snapshot.current_execution_id.as_deref(), Some("exec_1"));
    assert_eq!(snapshot.current_tool_calls.len(), 1);
    assert_eq!(snapshot.current_tool_calls[0]["id"], Value::from("t1"));
    assert_eq!(snapshot.current_tool_calls[0]["name"], Value::from("ls"));
    assert_eq!(snapshot.queen_busy_reason.as_deref(), Some("tool"));

    let mut completed = event_at(EventType::ToolCallCompleted, base());
    completed
        .data
        .insert("tool_use_id".to_string(), Value::from("t1"));
    bus.publish(completed).await;
    let snapshot = bus.compute_session_snapshot();
    assert!(snapshot.current_tool_calls.is_empty());
    assert_eq!(snapshot.queen_busy_reason.as_deref(), Some("llm"));

    let mut done = event_at(EventType::ExecutionCompleted, base());
    done.execution_id = Some("exec_1".to_string());
    bus.publish(done).await;
    let snapshot = bus.compute_session_snapshot();
    assert!(snapshot.current_execution_id.is_none());
}

#[tokio::test]
async fn pending_questions_and_last_event_seq_follow_request_lifecycle() {
    // Parity: framework/host/event_bus.py::compute_session_snapshot
    let bus = make_bus();
    bus.publish(state_event("awaiting_user", None, None)).await;
    let mut request = event_at(EventType::ClientInputRequested, base());
    request.data.insert(
        "questions".to_string(),
        serde_json::json!([{"id": "q1", "prompt": "Proceed?"}]),
    );
    bus.publish(request).await;

    let snapshot = bus.compute_session_snapshot();
    assert_eq!(snapshot.last_event_seq, Some(2));
    assert_eq!(
        snapshot.pending_questions,
        Some(serde_json::json!([{"id": "q1", "prompt": "Proceed?"}]))
    );
    assert!(snapshot.last_event_at.is_some());
    assert!(snapshot.last_queen_event_at.is_some());

    bus.publish(event_at(EventType::ClientInputReceived, base()))
        .await;
    let snapshot = bus.compute_session_snapshot();
    assert!(snapshot.last_event_seq.is_none());
    assert!(snapshot.pending_questions.is_none());
}

#[tokio::test]
async fn snapshot_serializes_every_key_in_order() {
    // Parity: framework/host/event_bus.py::compute_session_snapshot return shape
    let bus = make_bus();
    let value = serde_json::to_value(bus.compute_session_snapshot()).expect("serialize");
    let object = value.as_object().expect("object");
    let keys: Vec<&str> = object.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec![
            "snapshot_seq",
            "activity",
            "is_executing",
            "awaiting_input",
            "interrupted",
            "interrupt_cause",
            "current_execution_id",
            "current_tool_calls",
            "queen_busy_reason",
            "park_reason",
            "pending_questions",
            "last_event_seq",
            "last_event_at",
            "last_queen_event_at",
        ]
    );
    assert_eq!(object["activity"], Value::Null);
    assert_eq!(object["current_tool_calls"], Value::Array(Vec::new()));
}

#[tokio::test]
async fn answered_requests_are_resolved_but_open_ones_stay() {
    // Parity: tests/test_event_bus.py::TestCollectResolvedRequestSeqs
    let bus = make_bus();
    bus.publish(event_at(EventType::ClientInputRequested, base()))
        .await;
    bus.publish(event_at(EventType::ClientInputReceived, base()))
        .await;
    assert_eq!(
        bus.collect_resolved_request_seqs()
            .into_iter()
            .collect::<Vec<_>>(),
        vec![1]
    );

    let bus = make_bus();
    bus.publish(event_at(EventType::ClientInputRequested, base()))
        .await;
    assert!(bus.collect_resolved_request_seqs().is_empty());

    let bus = make_bus();
    bus.publish(event_at(EventType::ClientInputRequested, base()))
        .await;
    bus.publish(event_at(EventType::ClientInputRequested, base()))
        .await;
    bus.publish(event_at(EventType::ClientInputRequested, base()))
        .await;
    bus.publish(event_at(EventType::ClientInputReceived, base()))
        .await;
    assert_eq!(
        bus.collect_resolved_request_seqs()
            .into_iter()
            .collect::<Vec<_>>(),
        vec![1, 2, 3]
    );

    let bus = make_bus();
    bus.publish(event_at(EventType::ClientInputRequested, base()))
        .await;
    bus.publish(event_at(EventType::ClientInputReceived, base()))
        .await;
    bus.publish(event_at(EventType::ClientInputRequested, base()))
        .await;
    assert_eq!(
        bus.collect_resolved_request_seqs()
            .into_iter()
            .collect::<Vec<_>>(),
        vec![1]
    );
}
