//! Event bus behavior parity.
//!
//! Parity: `tests/test_event_bus.py`, `tests/test_event_type_extension.py`,
//! `go_hive/go-hive/internal/eventbus/event_bus_test.go` and
//! `reliability_test.go`.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::NaiveDate;
use hive_eventbus::{
    AgentEvent, EventBus, EventBusConfig, EventHandler, EventType, HistoryQuery, LlmTurnComplete,
    SubscriptionFilters, handler,
};
use serde_json::{Map, Value};

fn ts() -> chrono::NaiveDateTime {
    NaiveDate::from_ymd_opt(2026, 11, 29)
        .and_then(|date| date.and_hms_micro_opt(12, 0, 0, 0))
        .expect("valid timestamp")
}

fn event(kind: EventType, stream: &str) -> AgentEvent {
    AgentEvent::with_timestamp(kind, stream, ts())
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

fn recorded(store: &Arc<Mutex<Vec<AgentEvent>>>) -> Vec<AgentEvent> {
    store.lock().expect("record lock").clone()
}

#[test]
fn agent_event_defaults_and_serialization() {
    // Parity: tests/test_event_bus.py::TestAgentEvent
    let minimal = event(EventType::ExecutionStarted, "test_stream");
    assert_eq!(minimal.event_type, EventType::ExecutionStarted);
    assert_eq!(minimal.stream_id, "test_stream");
    assert!(minimal.node_id.is_none());
    assert!(minimal.execution_id.is_none());
    assert!(minimal.data.is_empty());
    assert!(minimal.correlation_id.is_none());

    let mut full = event(EventType::ToolCallCompleted, "stream_1");
    full.node_id = Some("node_1".to_string());
    full.execution_id = Some("exec_123".to_string());
    full.data
        .insert("result".to_string(), Value::from("success"));
    full.correlation_id = Some("corr_456".to_string());
    let dict = full.to_dict();
    assert_eq!(dict["type"], Value::from("tool_call_completed"));
    assert_eq!(dict["stream_id"], Value::from("stream_1"));
    assert_eq!(dict["node_id"], Value::from("node_1"));
    assert_eq!(dict["execution_id"], Value::from("exec_123"));
    assert_eq!(dict["correlation_id"], Value::from("corr_456"));
}

#[test]
fn subscribe_returns_incrementing_ids_and_unsubscribe_is_boolean() {
    // Parity: tests/test_event_bus.py::TestSubscriptionManagement
    let bus = EventBus::default();
    let noop = handler(|_| Box::pin(async {}));
    let id1 = bus.subscribe(
        [EventType::ExecutionStarted],
        Arc::clone(&noop),
        SubscriptionFilters::default(),
    );
    let id2 = bus.subscribe(
        [EventType::ExecutionCompleted],
        Arc::clone(&noop),
        SubscriptionFilters::default(),
    );
    let id3 = bus.subscribe(
        [EventType::ExecutionFailed],
        noop,
        SubscriptionFilters::default(),
    );
    assert_eq!(id1, "sub_1");
    assert_eq!(id2, "sub_2");
    assert_eq!(id3, "sub_3");
    assert_eq!(bus.subscription_count(), 3);
    assert!(bus.unsubscribe(&id2));
    assert!(!bus.unsubscribe("sub_nonexistent"));
    assert_eq!(bus.subscription_count(), 2);
}

#[tokio::test]
async fn publish_delivers_only_to_matching_type_and_multiple_handlers() {
    // Parity: tests/test_event_bus.py::TestEventPublishing
    let bus = EventBus::default();
    let first = recorder();
    let second = recorder();
    let other = recorder();
    bus.subscribe(
        [EventType::ExecutionStarted],
        record_into(Arc::clone(&first)),
        SubscriptionFilters::default(),
    );
    bus.subscribe(
        [EventType::ExecutionStarted],
        record_into(Arc::clone(&second)),
        SubscriptionFilters::default(),
    );
    bus.subscribe(
        [EventType::ExecutionCompleted],
        record_into(Arc::clone(&other)),
        SubscriptionFilters::default(),
    );

    bus.publish(event(EventType::ExecutionStarted, "test"))
        .await;
    bus.publish(event(EventType::ExecutionCompleted, "test"))
        .await;

    assert_eq!(recorded(&first).len(), 1);
    assert_eq!(recorded(&second).len(), 1);
    assert_eq!(recorded(&other).len(), 1);
    assert_eq!(recorded(&first)[0].seq, 1);
}

#[tokio::test]
async fn stream_node_execution_and_colony_filters_are_anded() {
    // Parity: tests/test_event_bus.py::TestEventFiltering
    let bus = EventBus::default();
    let stream_hits = recorder();
    let node_hits = recorder();
    let execution_hits = recorder();
    let colony_hits = recorder();
    let combined = recorder();

    bus.subscribe(
        [EventType::ExecutionStarted],
        record_into(Arc::clone(&stream_hits)),
        SubscriptionFilters::default().stream("stream_a"),
    );
    bus.subscribe(
        [EventType::NodeLoopStarted],
        record_into(Arc::clone(&node_hits)),
        SubscriptionFilters::default().node("node_x"),
    );
    bus.subscribe(
        [EventType::ExecutionCompleted],
        record_into(Arc::clone(&execution_hits)),
        SubscriptionFilters::default().execution("exec_1"),
    );
    bus.subscribe(
        [EventType::ExecutionStarted],
        record_into(Arc::clone(&colony_hits)),
        SubscriptionFilters::default().colony("colony_a"),
    );
    bus.subscribe(
        [EventType::ToolCallCompleted],
        record_into(Arc::clone(&combined)),
        SubscriptionFilters::default()
            .stream("stream_1")
            .node("node_1"),
    );

    bus.publish(event(EventType::ExecutionStarted, "stream_a"))
        .await;
    bus.publish(event(EventType::ExecutionStarted, "stream_b"))
        .await;

    let mut node_a = event(EventType::NodeLoopStarted, "s");
    node_a.node_id = Some("node_x".to_string());
    bus.publish(node_a).await;
    let mut node_b = event(EventType::NodeLoopStarted, "s");
    node_b.node_id = Some("node_y".to_string());
    bus.publish(node_b).await;

    let mut exec_a = event(EventType::ExecutionCompleted, "s");
    exec_a.execution_id = Some("exec_1".to_string());
    bus.publish(exec_a).await;
    let mut exec_b = event(EventType::ExecutionCompleted, "s");
    exec_b.execution_id = Some("exec_2".to_string());
    bus.publish(exec_b).await;

    let mut colony_a = event(EventType::ExecutionStarted, "s");
    colony_a.colony_id = Some("colony_a".to_string());
    bus.publish(colony_a).await;
    let mut colony_b = event(EventType::ExecutionStarted, "s");
    colony_b.colony_id = Some("colony_b".to_string());
    bus.publish(colony_b).await;

    let mut tool_ok = event(EventType::ToolCallCompleted, "stream_1");
    tool_ok.node_id = Some("node_1".to_string());
    bus.publish(tool_ok).await;
    let mut tool_bad_stream = event(EventType::ToolCallCompleted, "stream_2");
    tool_bad_stream.node_id = Some("node_1".to_string());
    bus.publish(tool_bad_stream).await;
    let mut tool_bad_node = event(EventType::ToolCallCompleted, "stream_1");
    tool_bad_node.node_id = Some("node_2".to_string());
    bus.publish(tool_bad_node).await;

    assert_eq!(recorded(&stream_hits).len(), 1);
    assert_eq!(recorded(&node_hits)[0].node_id.as_deref(), Some("node_x"));
    assert_eq!(recorded(&node_hits).len(), 1);
    assert_eq!(recorded(&execution_hits).len(), 1);
    assert_eq!(recorded(&colony_hits).len(), 1);
    assert_eq!(recorded(&combined).len(), 1);
}

#[tokio::test]
async fn history_is_newest_first_and_honors_filters_and_limit() {
    // Parity: tests/test_event_bus.py::TestHistoryAndQueries
    let bus = EventBus::default();
    bus.publish(event(EventType::ExecutionStarted, "s1")).await;
    bus.publish(event(EventType::ExecutionCompleted, "s2"))
        .await;
    bus.publish(event(EventType::ExecutionFailed, "s3")).await;

    let history = bus.get_history(&HistoryQuery::default());
    assert_eq!(history.len(), 3);
    assert_eq!(history[0].stream_id, "s3");
    assert_eq!(history[2].stream_id, "s1");

    let query = HistoryQuery {
        event_type: Some(EventType::ExecutionStarted),
        ..HistoryQuery::default()
    };
    assert_eq!(bus.get_history(&query).len(), 1);
    let query = HistoryQuery {
        stream_id: Some("s1".to_string()),
        ..HistoryQuery::default()
    };
    assert_eq!(bus.get_history(&query).len(), 1);
    let query = HistoryQuery {
        limit: 2,
        ..HistoryQuery::default()
    };
    assert_eq!(bus.get_history(&query).len(), 2);
}

#[tokio::test]
async fn max_history_trims_and_zero_keeps_everything() {
    // Parity: tests/test_event_bus.py::test_max_history_enforced. The
    // `max_history=0` branch matches Python's `[-0:]` (keep all) quirk.
    let bus = EventBus::with_max_history(5);
    for index in 0..10 {
        bus.publish(event(EventType::ExecutionStarted, &format!("s{index}")))
            .await;
    }
    let history = bus.get_history(&HistoryQuery {
        limit: 100,
        ..HistoryQuery::default()
    });
    assert_eq!(history.len(), 5);
    assert_eq!(history[0].stream_id, "s9");
    assert_eq!(history[4].stream_id, "s5");

    let unbounded = EventBus::with_max_history(0);
    for index in 0..5 {
        unbounded
            .publish(event(EventType::ExecutionStarted, &format!("s{index}")))
            .await;
    }
    assert_eq!(unbounded.get_stats().total_events, 5);
}

#[tokio::test]
async fn stats_count_events_and_subscriptions() {
    // Parity: tests/test_event_bus.py::test_get_stats
    let bus = EventBus::default();
    let noop = handler(|_| Box::pin(async {}));
    bus.subscribe(
        [EventType::ExecutionStarted],
        Arc::clone(&noop),
        SubscriptionFilters::default(),
    );
    bus.subscribe(
        [EventType::ExecutionCompleted],
        noop,
        SubscriptionFilters::default(),
    );
    bus.publish(event(EventType::ExecutionStarted, "s")).await;
    bus.publish(event(EventType::ExecutionStarted, "s")).await;
    bus.publish(event(EventType::ExecutionCompleted, "s")).await;
    let stats = bus.get_stats();
    assert_eq!(stats.total_events, 3);
    assert_eq!(stats.subscriptions, 2);
    assert_eq!(stats.events_by_type["execution_started"], 2);
    assert_eq!(stats.events_by_type["execution_completed"], 1);
}

#[tokio::test]
async fn handler_panic_does_not_block_other_handlers() {
    // Parity: tests/test_event_bus.py::test_handler_error_doesnt_crash_others
    let bus = EventBus::default();
    let results = recorder();
    bus.subscribe(
        [EventType::ExecutionStarted],
        handler(|_| Box::pin(async { panic!("handler error!") })),
        SubscriptionFilters::default(),
    );
    bus.subscribe(
        [EventType::ExecutionStarted],
        record_into(Arc::clone(&results)),
        SubscriptionFilters::default(),
    );
    bus.publish(event(EventType::ExecutionStarted, "test"))
        .await;
    assert_eq!(recorded(&results).len(), 1);
}

#[tokio::test]
async fn max_concurrent_handlers_is_respected() {
    // Parity: tests/test_event_bus.py::test_max_concurrent_handlers_respected
    let bus = EventBus::new(EventBusConfig {
        max_concurrent_handlers: 2,
        ..EventBusConfig::default()
    });
    let current = Arc::new(AtomicUsize::new(0));
    let maximum = Arc::new(AtomicUsize::new(0));
    for _ in 0..5 {
        let current = Arc::clone(&current);
        let maximum = Arc::clone(&maximum);
        bus.subscribe(
            [EventType::ExecutionStarted],
            handler(move |_| {
                let current = Arc::clone(&current);
                let maximum = Arc::clone(&maximum);
                Box::pin(async move {
                    let running = current.fetch_add(1, Ordering::SeqCst) + 1;
                    maximum.fetch_max(running, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(40)).await;
                    current.fetch_sub(1, Ordering::SeqCst);
                })
            }),
            SubscriptionFilters::default(),
        );
    }
    bus.publish(event(EventType::ExecutionStarted, "test"))
        .await;
    assert!(maximum.load(Ordering::SeqCst) <= 2);
}

#[tokio::test]
async fn handler_timeout_drops_the_stuck_handler() {
    // Parity: framework/host/event_bus.py::_execute_handlers (15s default,
    // here shortened through the injectable config).
    let bus = EventBus::new(EventBusConfig {
        handler_timeout: Duration::from_millis(50),
        ..EventBusConfig::default()
    });
    let other = recorder();
    bus.subscribe(
        [EventType::ExecutionStarted],
        handler(|_| Box::pin(std::future::pending::<()>())),
        SubscriptionFilters::default(),
    );
    bus.subscribe(
        [EventType::ExecutionStarted],
        record_into(Arc::clone(&other)),
        SubscriptionFilters::default(),
    );
    let started = Instant::now();
    bus.publish(event(EventType::ExecutionStarted, "test"))
        .await;
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(recorded(&other).len(), 1);
}

#[tokio::test]
async fn handler_may_unsubscribe_during_publish() {
    // Parity-exempt: concurrency probe; the reference bus is single-threaded
    // asyncio, but dispatch must never run under the subscription lock.
    let bus = Arc::new(EventBus::default());
    let slot = Arc::new(Mutex::new(None::<String>));
    let bus_handler = Arc::clone(&bus);
    let slot_handler = Arc::clone(&slot);
    let id = bus.subscribe(
        [EventType::CredentialProviderConnected],
        handler(move |_| {
            let bus = Arc::clone(&bus_handler);
            let slot = Arc::clone(&slot_handler);
            Box::pin(async move {
                let id = slot.lock().expect("slot lock").take();
                if let Some(id) = id {
                    bus.unsubscribe(&id);
                }
            })
        }),
        SubscriptionFilters::default(),
    );
    *slot.lock().expect("slot lock") = Some(id);
    bus.publish(event(EventType::CredentialProviderConnected, "global"))
        .await;
    assert_eq!(bus.subscription_count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_publish_has_no_lost_events_or_duplicate_seqs() {
    // Parity-exempt: concurrency probe (Python's asyncio bus is single-threaded).
    let bus = Arc::new(EventBus::default());
    let seen = recorder();
    bus.subscribe(
        [EventType::CredentialProviderConnected],
        record_into(Arc::clone(&seen)),
        SubscriptionFilters::default(),
    );

    let mut tasks = Vec::new();
    for worker in 0..8 {
        let bus = Arc::clone(&bus);
        tasks.push(tokio::spawn(async move {
            for index in 0..25 {
                let mut event = event(EventType::CredentialProviderConnected, "global");
                event.data.insert("worker".to_string(), Value::from(worker));
                event.data.insert("index".to_string(), Value::from(index));
                bus.publish(event).await;
            }
        }));
    }
    for task in tasks {
        task.await.expect("publisher task");
    }

    let history = bus.get_history(&HistoryQuery {
        limit: 1000,
        ..HistoryQuery::default()
    });
    assert_eq!(history.len(), 200);
    let seqs: BTreeSet<i64> = history.iter().map(|event| event.seq).collect();
    assert_eq!(seqs, (1..=200).collect());
    assert_eq!(recorded(&seen).len(), 200);
}

#[tokio::test]
async fn wait_for_returns_event_with_filters_and_cleans_up() {
    // Parity: tests/test_event_bus.py::TestWaitOperations
    let bus = Arc::new(EventBus::default());
    let publisher = Arc::clone(&bus);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(10)).await;
        let mut wrong = event(EventType::ExecutionCompleted, "wrong_stream");
        wrong.execution_id = Some("exec_1".to_string());
        publisher.publish(wrong).await;
        tokio::time::sleep(Duration::from_millis(10)).await;
        let mut right = event(EventType::ExecutionCompleted, "correct_stream");
        right.execution_id = Some("exec_1".to_string());
        publisher.publish(right).await;
    });

    let received = bus
        .wait_for(
            EventType::ExecutionCompleted,
            SubscriptionFilters::default().stream("correct_stream"),
            Some(Duration::from_secs(2)),
        )
        .await
        .expect("event");
    assert_eq!(received.stream_id, "correct_stream");
    assert_eq!(bus.subscription_count(), 0);

    // A timed-out wait also removes its subscription.
    let missing = bus
        .wait_for(
            EventType::ExecutionFailed,
            SubscriptionFilters::default(),
            Some(Duration::from_millis(20)),
        )
        .await;
    assert!(missing.is_none());
    assert_eq!(bus.subscription_count(), 0);
}

#[tokio::test]
async fn convenience_publishers_match_python_payloads() {
    // Parity: tests/test_event_bus.py::TestConveniencePublishers
    let bus = EventBus::default();
    let recorded_events = recorder();
    bus.subscribe(
        [
            EventType::ExecutionStarted,
            EventType::ToolCallStarted,
            EventType::LlmTurnComplete,
            EventType::SubagentReport,
            EventType::WebhookReceived,
        ],
        record_into(Arc::clone(&recorded_events)),
        SubscriptionFilters::default(),
    );

    let mut input = Map::new();
    input.insert("key".to_string(), Value::from("value"));
    bus.emit_execution_started(
        "test_stream",
        "exec_1",
        Some(input),
        Some("corr_1".into()),
        None,
    )
    .await;

    let mut tool_input = Map::new();
    tool_input.insert("query".to_string(), Value::from("test"));
    bus.emit_tool_call_started("s", "n", "tool_1", "web_search", Some(tool_input), None)
        .await;

    bus.emit_llm_turn_complete(
        "test_stream",
        "node_1",
        LlmTurnComplete {
            stop_reason: "end_turn".to_string(),
            model: "claude-sonnet-4-20250514".to_string(),
            input_tokens: 100,
            output_tokens: 50,
            cached_tokens: 30,
            cache_creation_tokens: 10,
            cost_usd: 0.0042,
            iteration: Some(3),
            execution_id: Some("exec_1".to_string()),
            ..LlmTurnComplete::default()
        },
    )
    .await;

    bus.emit_subagent_report(
        "test_stream",
        "queen",
        "worker-1",
        "Task 50% complete",
        Some(Map::from_iter([("progress".to_string(), Value::from(0.5))])),
        None,
    )
    .await;

    bus.emit_webhook_received(
        "webhook_1",
        "/api/webhook",
        "POST",
        Map::from_iter([("Content-Type".to_string(), Value::from("application/json"))]),
        serde_json::json!({"data": "test"}),
        Map::from_iter([("token".to_string(), Value::from("abc"))]),
    )
    .await;

    let events = recorded(&recorded_events);
    assert_eq!(events.len(), 5);
    assert_eq!(events[0].execution_id.as_deref(), Some("exec_1"));
    assert_eq!(events[0].data["input"], serde_json::json!({"key": "value"}));
    assert_eq!(events[0].correlation_id.as_deref(), Some("corr_1"));
    assert_eq!(events[1].data["tool_name"], Value::from("web_search"));
    assert_eq!(
        events[1].data["tool_input"],
        serde_json::json!({"query": "test"})
    );
    assert_eq!(events[2].data["stop_reason"], Value::from("end_turn"));
    assert_eq!(events[2].data["input_tokens"], Value::from(100));
    assert_eq!(events[2].data["cached_tokens"], Value::from(30));
    assert_eq!(events[2].data["cost_usd"], Value::from(0.0042));
    assert_eq!(events[2].data["iteration"], Value::from(3));
    assert!(!events[2].data.contains_key("credits"));
    assert_eq!(events[3].data["subagent_id"], Value::from("worker-1"));
    assert_eq!(events[3].data["data"]["progress"], Value::from(0.5));
    assert_eq!(events[4].data["path"], Value::from("/api/webhook"));
    assert_eq!(
        events[4].data["payload"],
        serde_json::json!({"data": "test"})
    );
}

#[tokio::test]
async fn tool_index_is_stamped_per_execution_and_shared_by_completion() {
    // Parity: framework/host/event_bus.py::publish (tool_index stamping)
    let bus = EventBus::default();
    let mut started = event(EventType::ToolCallStarted, "queen");
    started.execution_id = Some("exec_1".to_string());
    started
        .data
        .insert("tool_use_id".to_string(), Value::from("tool-a"));
    bus.publish(started).await;

    let mut second = event(EventType::ToolCallStarted, "queen");
    second.execution_id = Some("exec_1".to_string());
    second
        .data
        .insert("tool_use_id".to_string(), Value::from("tool-b"));
    bus.publish(second).await;

    let mut completed = event(EventType::ToolCallCompleted, "queen");
    completed.execution_id = Some("exec_1".to_string());
    completed
        .data
        .insert("tool_use_id".to_string(), Value::from("tool-b"));
    bus.publish(completed).await;

    let mut other_execution = event(EventType::ToolCallStarted, "queen");
    other_execution.execution_id = Some("exec_2".to_string());
    other_execution
        .data
        .insert("tool_use_id".to_string(), Value::from("tool-c"));
    bus.publish(other_execution).await;

    let history = bus.get_history(&HistoryQuery {
        limit: 10,
        ..HistoryQuery::default()
    });
    let index_of = |tool: &str, kind: EventType| {
        history
            .iter()
            .find(|event| event.event_type == kind && event.data["tool_use_id"] == tool)
            .expect("event present")
            .data["tool_index"]
            .as_i64()
            .expect("tool_index")
    };
    assert_eq!(index_of("tool-a", EventType::ToolCallStarted), 1);
    assert_eq!(index_of("tool-b", EventType::ToolCallStarted), 2);
    assert_eq!(index_of("tool-b", EventType::ToolCallCompleted), 2);
    assert_eq!(index_of("tool-c", EventType::ToolCallStarted), 1);
}

#[test]
fn event_type_extension_is_complete_and_lookupable() {
    // Parity: tests/test_event_type_extension.py
    assert_eq!(EventType::ALL.len(), 77);
    let original = [
        (
            EventType::ExecutionStarted,
            "execution_started",
            "EXECUTION_STARTED",
        ),
        (EventType::StateChanged, "state_changed", "STATE_CHANGED"),
        (EventType::GoalProgress, "goal_progress", "GOAL_PROGRESS"),
        (
            EventType::ConstraintViolation,
            "constraint_violation",
            "CONSTRAINT_VIOLATION",
        ),
        (EventType::StreamStarted, "stream_started", "STREAM_STARTED"),
        (EventType::Custom, "custom", "CUSTOM"),
    ];
    let wp2 = [
        (
            EventType::NodeLoopStarted,
            "node_loop_started",
            "NODE_LOOP_STARTED",
        ),
        (EventType::LlmTextDelta, "llm_text_delta", "LLM_TEXT_DELTA"),
        (
            EventType::ToolCallStarted,
            "tool_call_started",
            "TOOL_CALL_STARTED",
        ),
        (
            EventType::ClientOutputDelta,
            "client_output_delta",
            "CLIENT_OUTPUT_DELTA",
        ),
        (EventType::NodeStalled, "node_stalled", "NODE_STALLED"),
    ];
    for (member, value, name) in original.into_iter().chain(wp2) {
        assert_eq!(member.as_str(), value);
        assert_eq!(member.python_name(), name);
        assert_eq!(EventType::from_value(value), Some(member));
        assert_eq!(EventType::from_python_name(name), Some(member));
        assert!(member.is_valid());
    }

    let mut values = BTreeSet::new();
    for member in EventType::ALL {
        assert!(values.insert(member.as_str()));
    }
    assert_eq!(values.len(), 77);
    assert_eq!(
        serde_json::to_string(&EventType::NodeLoopStarted).expect("serialize"),
        "\"node_loop_started\""
    );
    assert_eq!(
        serde_json::from_str::<EventType>("\"tool_call_completed\"").expect("deserialize"),
        EventType::ToolCallCompleted
    );
    assert!(serde_json::from_str::<EventType>("\"not_an_event\"").is_err());
}

#[tokio::test]
async fn node_filter_routes_interleaved_nodes_and_convenience_publishers_set_node() {
    // Parity: tests/test_event_type_extension.py::TestWP2NodeLevelRouting
    let bus = EventBus::default();
    let node_a = recorder();
    let node_b = recorder();
    bus.subscribe(
        [EventType::LlmTextDelta],
        record_into(Arc::clone(&node_a)),
        SubscriptionFilters::default().node("email_sender"),
    );
    bus.subscribe(
        [EventType::LlmTextDelta],
        record_into(Arc::clone(&node_b)),
        SubscriptionFilters::default().node("inbox_scanner"),
    );

    bus.emit_llm_text_delta("webhook", "email_sender", "Dear Jo", "Dear Jo", None, 0)
        .await;
    bus.emit_llm_text_delta(
        "webhook",
        "inbox_scanner",
        "RE: Meeting",
        "RE: Meeting",
        None,
        0,
    )
    .await;
    bus.emit_llm_text_delta(
        "webhook",
        "email_sender",
        "hn, Thank you",
        "Dear John, Thank you",
        None,
        0,
    )
    .await;

    assert_eq!(recorded(&node_a).len(), 2);
    assert_eq!(recorded(&node_b).len(), 1);
    assert_eq!(recorded(&node_a)[0].data["content"], Value::from("Dear Jo"));

    // No filter receives every node.
    let all = recorder();
    bus.subscribe(
        [EventType::NodeStalled],
        record_into(Arc::clone(&all)),
        SubscriptionFilters::default(),
    );
    bus.emit_node_stalled("s1", "n1", "no progress", None).await;
    bus.emit_node_stalled("s1", "n2", "still stuck", None).await;
    assert_eq!(recorded(&all).len(), 2);
}

#[tokio::test]
async fn wait_for_node_id_and_emit_node_loop_started() {
    // Parity: tests/test_event_type_extension.py::TestWP2NodeLevelRouting +
    // TestWP2ConveniencePublishers
    let bus = Arc::new(EventBus::default());
    let publisher = Arc::clone(&bus);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(10)).await;
        let mut wrong = event(EventType::NodeLoopCompleted, "stream-1");
        wrong.node_id = Some("wrong_node".to_string());
        publisher.publish(wrong).await;
        let mut right = event(EventType::NodeLoopCompleted, "stream-1");
        right.node_id = Some("target_node".to_string());
        right.data.insert("iterations".to_string(), Value::from(5));
        publisher.publish(right).await;
    });
    let received = bus
        .wait_for(
            EventType::NodeLoopCompleted,
            SubscriptionFilters::default().node("target_node"),
            Some(Duration::from_secs(2)),
        )
        .await
        .expect("event");
    assert_eq!(received.node_id.as_deref(), Some("target_node"));
    assert_eq!(received.data["iterations"], Value::from(5));

    let loop_started = recorder();
    bus.subscribe(
        [EventType::NodeLoopStarted],
        record_into(Arc::clone(&loop_started)),
        SubscriptionFilters::default(),
    );
    bus.emit_node_loop_started("s1", "n1", None, Some(10)).await;
    let events = recorded(&loop_started);
    assert_eq!(events[0].node_id.as_deref(), Some("n1"));
    assert_eq!(events[0].data["max_iterations"], Value::from(10));
}
