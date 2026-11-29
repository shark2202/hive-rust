//! Worker-vs-queen routing policy and the SSE `?watch=` suppression rule.
//!
//! Parity: `framework/host/events_policy.py` and
//! `framework/server/routes_events.py::_parse_watch` /
//! `is_suppressed_for_client`, mirrored by
//! `go_hive/go-hive/internal/eventbus/events_policy.go`.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::event_type::EventType;

/// Worker events the queen still owns (bubble + billing escape hatch).
pub const WORKER_META_TYPES: &[EventType] = &[
    EventType::ExecutionStarted,
    EventType::NodeLoopStarted,
    EventType::TaskCreated,
    EventType::TaskUpdated,
    EventType::TaskDeleted,
    EventType::SubagentReport,
    EventType::ExecutionCompleted,
    EventType::ExecutionFailed,
    EventType::WorkerCompleted,
    EventType::WorkerFailed,
    EventType::PaymentRequired,
];

/// Back-compat alias for the SSE allowlist name.
pub const WORKER_FANIN_TYPES: &[EventType] = WORKER_META_TYPES;

/// True for the bare `"worker"` tag and the `"worker:{uuid}"` fan-out tag.
pub fn is_worker_stream(stream_id: Option<&str>) -> bool {
    stream_id.is_some_and(|value| value.starts_with("worker"))
}

/// True only for a parallel worker (`"worker:{uuid}"`).
pub fn is_fanout_worker_stream(stream_id: Option<&str>) -> bool {
    stream_id.is_some_and(|value| value.starts_with("worker:"))
}

/// True when the event is the worker's own chatter: dropped from the queen's
/// feed unless watched, and written only to the worker's log.
pub fn is_worker_local(stream_id: Option<&str>, event_type: &str) -> bool {
    if !is_fanout_worker_stream(stream_id) {
        return false;
    }
    EventType::from_value(event_type).is_none_or(|kind| !WORKER_META_TYPES.contains(&kind))
}

/// Parse the `?watch=` query value.
///
/// Returns `(watch_all, watched)` where `"*"` means everything flows and a
/// comma-separated list opts specific workers in.
// Parity: framework/server/routes_events.py::_parse_watch
pub fn parse_watch(raw: Option<&str>) -> (bool, BTreeSet<String>) {
    let raw = raw.unwrap_or("").trim();
    let mut watched = BTreeSet::new();
    if raw == "*" {
        return (true, watched);
    }
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() || part == "*" {
            continue;
        }
        watched.insert(part.to_string());
    }
    (false, watched)
}

/// Apply the SSE suppression rule to a wire event object.
// Parity: framework/server/routes_events.py::is_suppressed_for_client
pub fn is_suppressed_for_client(
    event: &serde_json::Map<String, Value>,
    watch_all: bool,
    watched: &BTreeSet<String>,
) -> bool {
    if watch_all {
        return false;
    }
    let stream_id = event.get("stream_id").and_then(Value::as_str);
    let event_type = event.get("type").and_then(Value::as_str).unwrap_or("");
    if !is_worker_local(stream_id, event_type) {
        return false;
    }
    !stream_id.is_some_and(|stream| watched.contains(stream))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meta_types_are_all_real_event_types() {
        // Parity: tests/test_events_policy.py::test_meta_types_are_all_real_event_types
        for kind in WORKER_META_TYPES {
            assert_eq!(EventType::from_value(kind.as_str()), Some(*kind));
            assert!(kind.is_valid());
        }
    }

    #[test]
    fn payment_required_and_bubble_survive() {
        // Parity: tests/test_events_policy.py::test_payment_required_is_never_worker_local
        assert!(!is_worker_local(Some("worker:abc"), "payment_required"));
        for kind in [
            EventType::ExecutionStarted,
            EventType::TaskUpdated,
            EventType::SubagentReport,
            EventType::ExecutionCompleted,
            EventType::ExecutionFailed,
        ] {
            assert!(!is_worker_local(Some("worker:abc"), kind.as_str()));
        }
    }

    #[test]
    fn chatter_of_fanout_worker_is_local_but_single_spawn_is_not() {
        // Parity: tests/test_events_policy.py::test_chatter_of_a_fanout_worker_is_worker_local
        for kind in [
            EventType::LlmTextDelta,
            EventType::ToolCallStarted,
            EventType::ToolCallCompleted,
            EventType::NodeLoopIteration,
        ] {
            assert!(is_worker_local(Some("worker:abc"), kind.as_str()));
            assert!(!is_worker_local(Some("worker"), kind.as_str()));
        }
        assert!(!is_worker_local(Some("queen"), "llm_text_delta"));
        assert!(!is_worker_local(None, "llm_text_delta"));
    }

    #[test]
    fn watch_opt_in_gates_only_unwatched_chatter() {
        // Parity: tests/test_events_policy.py::test_watch_opt_in...
        let (watch_all, watched) = parse_watch(Some("worker:w1"));
        assert!(!watch_all);
        assert_eq!(watched.len(), 1);
        let event = |stream: &str, kind: &str| {
            let mut map = serde_json::Map::new();
            map.insert("stream_id".to_string(), Value::String(stream.to_string()));
            map.insert("type".to_string(), Value::String(kind.to_string()));
            map
        };
        assert!(!is_suppressed_for_client(
            &event("worker:w1", "llm_text_delta"),
            watch_all,
            &watched
        ));
        assert!(is_suppressed_for_client(
            &event("worker:w2", "llm_text_delta"),
            watch_all,
            &watched
        ));
        assert!(!is_suppressed_for_client(
            &event("worker:w2", "subagent_report"),
            watch_all,
            &watched
        ));
        assert!(!is_suppressed_for_client(
            &event("queen", "llm_text_delta"),
            watch_all,
            &watched
        ));
    }

    #[test]
    fn watch_star_and_default() {
        // Parity: tests/test_events_policy.py::test_watch_star...
        let (watch_all, watched) = parse_watch(Some("*"));
        assert!(watch_all);
        let mut map = serde_json::Map::new();
        map.insert(
            "stream_id".to_string(),
            Value::String("worker:w9".to_string()),
        );
        map.insert(
            "type".to_string(),
            Value::String("llm_text_delta".to_string()),
        );
        assert!(!is_suppressed_for_client(&map, watch_all, &watched));

        let (watch_all, watched) = parse_watch(None);
        assert!(is_suppressed_for_client(&map, watch_all, &watched));
    }
}
