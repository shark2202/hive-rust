//! Per-session / per-worker JSONL persistence, streaming coalescing, the
//! debug sink, and log-open failure behavior.
//!
//! Parity: `tests/test_events_policy.py::test_router_splits_chatter_from_queen_but_keeps_meta`,
//! `test_worker_log_handle_closed_on_report`,
//! `test_routing_disabled_by_default_is_legacy_behaviour`,
//! `go_hive/go-hive/internal/eventbus/session_log_flush_test.go`, and
//! `framework/host/event_log.py`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::NaiveDate;
use hive_eventbus::{
    AgentEvent, DebugEventsSetting, EventBus, EventBusConfig, EventHandler, EventLogFile,
    EventType, LlmTurnComplete, SubscriptionFilters, handler,
};
use serde_json::{Map, Value};
use tempfile::TempDir;

fn ts(micros: u32) -> chrono::NaiveDateTime {
    NaiveDate::from_ymd_opt(2026, 11, 29)
        .and_then(|date| date.and_hms_micro_opt(12, 0, 0, micros))
        .expect("valid timestamp")
}

fn event(kind: EventType, stream: &str) -> AgentEvent {
    AgentEvent::with_timestamp(kind, stream, ts(0))
}

fn read_jsonl(path: &Path) -> Vec<Map<String, Value>> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str::<Value>(line)
                .expect("valid JSONL line")
                .as_object()
                .expect("event object")
                .clone()
        })
        .collect()
}

fn types(events: &[Map<String, Value>]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| event.get("type").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

fn recorder() -> Arc<Mutex<Vec<AgentEvent>>> {
    Arc::new(Mutex::new(Vec::new()))
}

fn record_into(store: Arc<Mutex<Vec<AgentEvent>>>) -> EventHandler {
    handler(move |event| {
        let store = Arc::clone(&store);
        Box::pin(async move {
            store.lock().expect("record lock").push(event);
        })
    })
}

#[tokio::test]
async fn session_log_round_trip_shape() {
    // Parity: framework/host/event_bus.py::set_session_log /
    // _event_to_disk_dict; tests/test_event_bus.py::TestEventToDiskDict.
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("queen").join("events.jsonl");
    let bus = EventBus::default();
    bus.set_session_log(&path, 0).expect("open session log");
    let live = recorder();
    bus.subscribe(
        [EventType::ExecutionStarted],
        record_into(Arc::clone(&live)),
        SubscriptionFilters::default(),
    );

    let mut started = event(EventType::ExecutionStarted, "queen");
    started.node_id = Some("queen".to_string());
    started.execution_id = Some("exec_1".to_string());
    started.run_id = Some("run-abc".to_string());
    started.data.insert(
        "full_request".to_string(),
        serde_json::json!({"messages": ["big"]}),
    );
    started.data.insert("iteration".to_string(), Value::from(1));
    bus.publish(started).await;

    let mut output = Map::new();
    output.insert("result".to_string(), Value::from("success"));
    bus.emit_execution_completed("queen", "exec_1", Some(output), None, None)
        .await;
    bus.close_session_log();

    let lines = read_jsonl(&path);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["type"], Value::from("execution_started"));
    assert_eq!(lines[0]["stream_id"], Value::from("queen"));
    assert_eq!(lines[0]["node_id"], Value::from("queen"));
    assert_eq!(lines[0]["execution_id"], Value::from("exec_1"));
    assert_eq!(lines[0]["run_id"], Value::from("run-abc"));
    assert_eq!(lines[0]["seq"], Value::from(1));
    assert!(
        !lines[0]["data"]
            .as_object()
            .expect("data")
            .contains_key("full_request")
    );
    assert_eq!(lines[0]["data"]["iteration"], Value::from(1));
    assert!(
        lines[0]["timestamp"]
            .as_str()
            .expect("timestamp")
            .starts_with("2026-11-29T")
    );
    assert!(!lines[1].contains_key("run_id"));
    assert_eq!(lines[1]["data"]["output"]["result"], Value::from("success"));

    // The live broadcast keeps the diagnostic field.
    let live_events = live.lock().expect("live lock").clone();
    assert_eq!(
        live_events[0].data["full_request"],
        serde_json::json!({"messages": ["big"]})
    );
}

#[tokio::test]
async fn streaming_deltas_are_coalesced_on_turn_complete_and_keep_first_timestamp() {
    // Parity: framework/host/event_bus.py::_write_session_log_event
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("events.jsonl");
    let bus = EventBus::default();
    bus.set_session_log(&path, 0).expect("open session log");

    let make_delta = |timestamp, snapshot: &str| {
        let mut delta = AgentEvent::with_timestamp(EventType::LlmTextDelta, "queen", timestamp);
        delta.node_id = Some("node".to_string());
        delta.execution_id = Some("exec_1".to_string());
        delta.data.insert("iteration".to_string(), Value::from(1));
        delta.data.insert("inner_turn".to_string(), Value::from(0));
        delta
            .data
            .insert("snapshot".to_string(), Value::from(snapshot));
        delta
    };
    bus.publish(make_delta(ts(111_111), "hello")).await;
    bus.publish(make_delta(ts(222_222), "hello world")).await;
    assert!(
        read_jsonl(&path).is_empty(),
        "deltas must buffer until the turn boundary"
    );

    bus.emit_llm_turn_complete(
        "queen",
        "node",
        LlmTurnComplete {
            stop_reason: "end_turn".to_string(),
            model: "m".to_string(),
            input_tokens: 1,
            output_tokens: 2,
            execution_id: Some("exec_1".to_string()),
            iteration: Some(1),
            ..LlmTurnComplete::default()
        },
    )
    .await;

    let lines = read_jsonl(&path);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["type"], Value::from("llm_text_delta"));
    assert_eq!(lines[0]["data"]["snapshot"], Value::from("hello world"));
    assert_eq!(
        lines[0]["timestamp"],
        Value::from("2026-11-29T12:00:00.111111")
    );
    assert_eq!(lines[1]["type"], Value::from("llm_turn_complete"));
}

#[tokio::test]
async fn reasoning_and_text_deltas_coalesce_in_separate_slots() {
    // Parity: framework/host/event_bus.py::_write_session_log_event (event
    // type is part of the snapshot key).
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("events.jsonl");
    let bus = EventBus::default();
    bus.set_session_log(&path, 0).expect("open session log");

    let mut reasoning = AgentEvent::with_timestamp(EventType::LlmReasoningDelta, "queen", ts(1));
    reasoning.node_id = Some("node".to_string());
    reasoning.execution_id = Some("exec_1".to_string());
    reasoning
        .data
        .insert("iteration".to_string(), Value::from(1));
    reasoning
        .data
        .insert("content".to_string(), Value::from("thinking"));
    bus.publish(reasoning).await;

    let mut text = AgentEvent::with_timestamp(EventType::LlmTextDelta, "queen", ts(2));
    text.node_id = Some("node".to_string());
    text.execution_id = Some("exec_1".to_string());
    text.data.insert("iteration".to_string(), Value::from(1));
    text.data
        .insert("snapshot".to_string(), Value::from("answer"));
    bus.publish(text).await;

    bus.emit_llm_turn_complete(
        "queen",
        "node",
        LlmTurnComplete {
            stop_reason: "end_turn".to_string(),
            model: "m".to_string(),
            execution_id: Some("exec_1".to_string()),
            iteration: Some(1),
            ..LlmTurnComplete::default()
        },
    )
    .await;

    let lines = read_jsonl(&path);
    assert_eq!(lines.len(), 3);
    assert_eq!(
        types(&lines),
        vec!["llm_reasoning_delta", "llm_text_delta", "llm_turn_complete"]
    );
    assert_eq!(
        lines[0]["timestamp"],
        Value::from("2026-11-29T12:00:00.000001")
    );
    assert_eq!(
        lines[1]["timestamp"],
        Value::from("2026-11-29T12:00:00.000002")
    );
}

#[tokio::test]
async fn client_reasoning_supersedes_the_rolling_reasoning_snapshot() {
    // Parity: framework/host/event_bus.py::_write_session_log_event
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("events.jsonl");
    let bus = EventBus::default();
    bus.set_session_log(&path, 0).expect("open session log");

    bus.emit_llm_reasoning_delta(
        "queen",
        "node",
        "partial",
        Some("exec_1".to_string()),
        Some(1),
        0,
        Some("partial".to_string()),
    )
    .await;
    bus.emit_client_reasoning(
        "queen",
        "node",
        "full reasoning",
        Some("exec_1".to_string()),
        Some(1),
        0,
    )
    .await;
    bus.emit_llm_turn_complete(
        "queen",
        "node",
        LlmTurnComplete {
            stop_reason: "end_turn".to_string(),
            model: "m".to_string(),
            execution_id: Some("exec_1".to_string()),
            iteration: Some(1),
            ..LlmTurnComplete::default()
        },
    )
    .await;

    let lines = read_jsonl(&path);
    assert_eq!(types(&lines), vec!["client_reasoning", "llm_turn_complete"]);
}

#[tokio::test]
async fn close_flushes_pending_snapshots() {
    // Parity: framework/host/event_bus.py::close_session_log
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("events.jsonl");
    let bus = EventBus::default();
    bus.set_session_log(&path, 0).expect("open session log");
    bus.emit_llm_text_delta("queen", "node", "hi", "hi", None, 0)
        .await;
    assert!(read_jsonl(&path).is_empty());
    bus.close_session_log();
    let lines = read_jsonl(&path);
    assert_eq!(types(&lines), vec!["llm_text_delta"]);
    assert_eq!(lines[0]["data"]["snapshot"], Value::from("hi"));
}

async fn publish_data(bus: &EventBus, kind: EventType, stream: &str, data: Value) {
    let mut event = event(kind, stream);
    event.node_id = Some("n".to_string());
    event.execution_id = Some("e".to_string());
    event.data = data.as_object().expect("data object").clone();
    bus.publish(event).await;
}

#[tokio::test]
async fn worker_routing_splits_chatter_from_queen_but_keeps_meta() {
    // Parity: tests/test_events_policy.py::test_router_splits_chatter_from_queen_but_keeps_meta
    let dir = TempDir::new().expect("tempdir");
    let queen_path = dir.path().join("queen").join("events.jsonl");
    let worker_path = dir.path().join("workers").join("w1").join("events.jsonl");
    let bus = EventBus::default();
    bus.set_session_log(&queen_path, 0).expect("queen log");
    let worker_path_clone = worker_path.clone();
    bus.set_worker_log_resolver(Some(Arc::new(move |stream_id: &str| {
        (stream_id == "worker:w1").then(|| worker_path_clone.clone())
    })));

    publish_data(
        &bus,
        EventType::LlmTextDelta,
        "queen",
        serde_json::json!({"iteration": 1, "text": "hi"}),
    )
    .await;
    publish_data(
        &bus,
        EventType::LlmTurnComplete,
        "queen",
        serde_json::json!({"iteration": 1}),
    )
    .await;
    publish_data(
        &bus,
        EventType::ExecutionStarted,
        "worker:w1",
        serde_json::json!({"iteration": 1}),
    )
    .await;
    publish_data(
        &bus,
        EventType::LlmTextDelta,
        "worker:w1",
        serde_json::json!({"iteration": 1, "text": "working"}),
    )
    .await;
    publish_data(
        &bus,
        EventType::ToolCallStarted,
        "worker:w1",
        serde_json::json!({"iteration": 1}),
    )
    .await;
    publish_data(
        &bus,
        EventType::LlmTurnComplete,
        "worker:w1",
        serde_json::json!({"iteration": 1}),
    )
    .await;
    publish_data(
        &bus,
        EventType::SubagentReport,
        "worker:w1",
        serde_json::json!({"iteration": 1, "status": "ok"}),
    )
    .await;
    bus.close_session_log();

    let queen_events = read_jsonl(&queen_path);
    let worker_events = read_jsonl(&worker_path);
    let queen_types = types(&queen_events);
    let worker_types = types(&worker_events);

    assert!(queen_types.contains(&"execution_started".to_string()));
    assert!(queen_types.contains(&"subagent_report".to_string()));
    assert!(!queen_events.iter().any(|event| {
        event["stream_id"]
            .as_str()
            .is_some_and(|stream: &str| stream.starts_with("worker"))
            && matches!(
                event["type"].as_str(),
                Some("llm_text_delta" | "tool_call_started")
            )
    }));
    assert!(
        queen_events
            .iter()
            .any(|event| { event["type"] == "llm_text_delta" && event["stream_id"] == "queen" })
    );
    for wanted in [
        "llm_text_delta",
        "tool_call_started",
        "execution_started",
        "subagent_report",
    ] {
        assert!(
            worker_types.iter().any(|kind| kind == wanted),
            "worker log missing {wanted}"
        );
    }
}

#[tokio::test]
async fn worker_log_handle_closes_on_subagent_report() {
    // Parity: tests/test_events_policy.py::test_worker_log_handle_closed_on_report
    let dir = TempDir::new().expect("tempdir");
    let bus = EventBus::default();
    bus.set_session_log(dir.path().join("queen").join("events.jsonl"), 0)
        .expect("queen log");
    let root = dir.path().to_path_buf();
    bus.set_worker_log_resolver(Some(Arc::new(move |stream_id: &str| {
        Some(root.join(stream_id.replace(':', "_")).join("e.jsonl"))
    })));

    let mut started = event(EventType::ToolCallStarted, "worker:w1");
    started.node_id = Some("n".to_string());
    started.execution_id = Some("e".to_string());
    bus.publish(started).await;
    assert!(bus.worker_log_is_open("worker:w1"));

    let mut report = event(EventType::SubagentReport, "worker:w1");
    report.node_id = Some("n".to_string());
    report.execution_id = Some("e".to_string());
    bus.publish(report).await;
    assert!(!bus.worker_log_is_open("worker:w1"));
    bus.close_session_log();
}

#[tokio::test]
async fn routing_disabled_by_default_is_legacy_behaviour() {
    // Parity: tests/test_events_policy.py::test_routing_disabled_by_default_is_legacy_behaviour
    let dir = TempDir::new().expect("tempdir");
    let queen_path = dir.path().join("events.jsonl");
    let bus = EventBus::default();
    bus.set_session_log(&queen_path, 0).expect("queen log");

    let mut event = event(EventType::ToolCallStarted, "worker:w1");
    event.node_id = Some("n".to_string());
    event.execution_id = Some("e".to_string());
    bus.publish(event).await;
    bus.close_session_log();

    assert_eq!(types(&read_jsonl(&queen_path)), vec!["tool_call_started"]);
}

#[tokio::test]
async fn worker_log_writes_without_a_queen_log() {
    // Parity-exempt: Go-side extension (go_hive bus.go; Python's
    // `_write_session_log_event` requires a queen log). A colony bus has no
    // queen session log but still persists worker chatter.
    let dir = TempDir::new().expect("tempdir");
    let worker_path = dir.path().join("worker").join("events.jsonl");
    let bus = EventBus::default();
    let worker_path_clone = worker_path.clone();
    bus.set_worker_log_resolver(Some(Arc::new(move |stream_id: &str| {
        (stream_id == "worker:w1").then(|| worker_path_clone.clone())
    })));

    let mut started = event(EventType::ToolCallStarted, "worker:w1");
    started.node_id = Some("n".to_string());
    started.execution_id = Some("e".to_string());
    bus.publish(started).await;
    let mut report = event(EventType::SubagentReport, "worker:w1");
    report.node_id = Some("n".to_string());
    report.execution_id = Some("e".to_string());
    bus.publish(report).await;

    assert_eq!(
        types(&read_jsonl(&worker_path)),
        vec!["tool_call_started", "subagent_report"]
    );
}

#[tokio::test]
async fn panicking_worker_log_resolver_falls_back_to_the_queen_log() {
    // Parity: go_hive eventbus.callResolver recovers a panicking resolver;
    // events_policy catches resolver exceptions. Never drop the event.
    let dir = TempDir::new().expect("tempdir");
    let queen_path = dir.path().join("events.jsonl");
    let bus = EventBus::default();
    bus.set_session_log(&queen_path, 0).expect("queen log");
    bus.set_worker_log_resolver(Some(Arc::new(|_stream_id: &str| {
        panic!("resolver exploded")
    })));

    let mut started = event(EventType::ToolCallStarted, "worker:w1");
    started.node_id = Some("n".to_string());
    started.execution_id = Some("e".to_string());
    bus.publish(started).await;
    bus.close_session_log();

    assert_eq!(types(&read_jsonl(&queen_path)), vec!["tool_call_started"]);
}

#[tokio::test]
async fn iteration_offset_is_applied_at_the_source() {
    // Parity: framework/host/event_bus.py::publish (iteration offset applied
    // before history, SSE and disk all observe the event).
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("events.jsonl");
    let bus = EventBus::default();
    bus.set_session_log(&path, 10).expect("session log");
    let live = recorder();
    bus.subscribe(
        [EventType::NodeLoopIteration],
        record_into(Arc::clone(&live)),
        SubscriptionFilters::default(),
    );

    let mut iteration = event(EventType::NodeLoopIteration, "queen");
    iteration
        .data
        .insert("iteration".to_string(), Value::from(3));
    bus.publish(iteration).await;
    bus.close_session_log();

    assert_eq!(
        live.lock().expect("live").first().expect("event").data["iteration"],
        Value::from(13)
    );
    assert_eq!(read_jsonl(&path)[0]["data"]["iteration"], Value::from(13));
}

#[test]
fn event_log_file_creates_parents_and_appends() {
    // Parity: framework/host/event_log.py::EventLogFile
    let dir = TempDir::new().expect("tempdir");
    let path = dir
        .path()
        .join("nested")
        .join("deeper")
        .join("events.jsonl");
    let log = EventLogFile::new(&path).expect("open");
    assert!(!log.broken());
    log.write(r#"{"a":1}"#);
    log.flush();
    let second = EventLogFile::new(&path).expect("reopen append");
    second.write(r#"{"b":2}"#);
    second.close();
    let lines = read_jsonl(&path);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["a"], Value::from(1));
    assert_eq!(lines[1]["b"], Value::from(2));
    // Writes after close are dropped, not panics.
    second.write(r#"{"c":3}"#);
    assert_eq!(read_jsonl(&path).len(), 2);
}

#[tokio::test]
async fn session_log_open_failure_is_returned_and_publishing_still_works() {
    // Parity: framework/host/event_bus.py::set_session_log (an open() failure
    // is observable to the caller and leaves the bus functional).
    let dir = TempDir::new().expect("tempdir");
    let blocker = dir.path().join("blocker");
    fs::write(&blocker, b"not a directory").expect("blocker");
    let bus = EventBus::default();
    assert!(
        bus.set_session_log(blocker.join("events.jsonl"), 0)
            .is_err()
    );
    // No session log is installed; publishing must still deliver to handlers.
    let hits = recorder();
    bus.subscribe(
        [EventType::Custom],
        record_into(Arc::clone(&hits)),
        SubscriptionFilters::default(),
    );
    bus.publish(event(EventType::Custom, "queen")).await;
    assert_eq!(hits.lock().expect("hits").len(), 1);
}

#[tokio::test]
async fn debug_events_sink_writes_full_events() {
    // Parity: framework/host/event_bus.py::_open_event_log / publish
    let dir = TempDir::new().expect("tempdir");
    let bus = EventBus::new(EventBusConfig {
        debug_events: DebugEventsSetting::Raw(dir.path().to_string_lossy().into_owned()),
        ..EventBusConfig::default()
    });
    let mut event = event(EventType::ContextUsageUpdated, "queen");
    event.data.insert(
        "full_request".to_string(),
        serde_json::json!({"big": "payload"}),
    );
    bus.publish(event).await;

    let files: Vec<PathBuf> = fs::read_dir(dir.path())
        .expect("read dir")
        .map(|entry| entry.expect("entry").path())
        .collect();
    assert_eq!(files.len(), 1);
    let text = fs::read_to_string(&files[0]).expect("debug log");
    assert!(text.contains("\"context_usage_updated\""));
    assert!(
        text.contains("\"full_request\""),
        "debug sink keeps the live payload"
    );
}

#[tokio::test]
async fn debug_events_disabled_writes_nothing() {
    // Parity: framework/host/event_bus.py::_DEBUG_EVENTS_ENABLED truthiness
    let dir = TempDir::new().expect("tempdir");
    let bus = EventBus::new(EventBusConfig {
        debug_events: DebugEventsSetting::Raw("false".to_string()),
        ..EventBusConfig::default()
    });
    bus.publish(event(EventType::ExecutionStarted, "queen"))
        .await;
    assert_eq!(fs::read_dir(dir.path()).expect("read dir").count(), 0);
}
