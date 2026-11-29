//! `AgentEvent` — the bus's event value and its two serialization shapes.
//!
//! Parity: `framework/host/event_bus.py::AgentEvent`, `to_dict`, and
//! `_event_to_disk_dict`. Python's `datetime.now()` is local and naive, so
//! timestamps are stored as `NaiveDateTime` and rendered with `isoformat()`
//! semantics (six fractional digits only when non-zero).

use chrono::NaiveDateTime;
use serde_json::{Map, Value};

use crate::clock::{Clock, SystemClock};
use crate::event_type::EventType;

/// A published event.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentEvent {
    /// Event kind.
    pub event_type: EventType,
    /// Stream that emitted the event.
    pub stream_id: String,
    /// Node that emitted the event.
    pub node_id: Option<String>,
    /// Execution this event belongs to.
    pub execution_id: Option<String>,
    /// Free-form payload.
    pub data: Map<String, Value>,
    /// Local naive timestamp (Python `datetime.now()` shape).
    pub timestamp: NaiveDateTime,
    /// Correlates related events.
    pub correlation_id: Option<String>,
    /// Colony that emitted the event.
    pub colony_id: Option<String>,
    /// Unique id per `trigger()` invocation.
    pub run_id: Option<String>,
    /// Monotonic publish counter assigned by [`crate::EventBus::publish`].
    pub seq: i64,
}

impl AgentEvent {
    /// Build an event stamped by the system clock.
    pub fn new(event_type: EventType, stream_id: impl Into<String>) -> Self {
        Self::with_clock(event_type, stream_id, &SystemClock)
    }

    /// Build an event stamped by an injected clock.
    pub fn with_clock(
        event_type: EventType,
        stream_id: impl Into<String>,
        clock: &dyn Clock,
    ) -> Self {
        Self::with_timestamp(event_type, stream_id, clock.now())
    }

    /// Build an event with an explicit timestamp (tests, replay).
    pub fn with_timestamp(
        event_type: EventType,
        stream_id: impl Into<String>,
        timestamp: NaiveDateTime,
    ) -> Self {
        Self {
            event_type,
            stream_id: stream_id.into(),
            node_id: None,
            execution_id: None,
            data: Map::new(),
            timestamp,
            correlation_id: None,
            colony_id: None,
            run_id: None,
            seq: 0,
        }
    }

    /// Python `to_dict()`: `run_id` is the only optional omitted key; every
    /// other key is present, with `null` for absent values.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut dict = Map::new();
        dict.insert(
            "type".to_string(),
            Value::String(self.event_type.as_str().to_string()),
        );
        dict.insert(
            "stream_id".to_string(),
            Value::String(self.stream_id.clone()),
        );
        dict.insert("node_id".to_string(), optional_string(&self.node_id));
        dict.insert(
            "execution_id".to_string(),
            optional_string(&self.execution_id),
        );
        dict.insert("data".to_string(), Value::Object(self.data.clone()));
        dict.insert(
            "timestamp".to_string(),
            Value::String(format_iso(self.timestamp)),
        );
        dict.insert(
            "correlation_id".to_string(),
            optional_string(&self.correlation_id),
        );
        dict.insert("colony_id".to_string(), optional_string(&self.colony_id));
        dict.insert("seq".to_string(), Value::from(self.seq));
        if let Some(run_id) = &self.run_id {
            dict.insert("run_id".to_string(), Value::String(run_id.clone()));
        }
        dict
    }

    /// `_event_to_disk_dict`: `to_dict` minus diagnostic-only heavy fields
    /// (`full_request`). The live event is not mutated.
    pub fn to_disk_dict(&self) -> Map<String, Value> {
        let mut dict = self.to_dict();
        if let Some(Value::Object(data)) = dict.get_mut("data")
            && data.contains_key("full_request")
        {
            data.remove("full_request");
        }
        dict
    }

    /// Copy with a different timestamp (streaming coalescing keeps the first
    /// delta's timestamp).
    pub fn clone_with_timestamp(&self, timestamp: NaiveDateTime) -> Self {
        let mut clone = self.clone();
        clone.timestamp = timestamp;
        clone
    }
}

/// Python `datetime.isoformat()` for a naive local timestamp.
pub fn format_iso(timestamp: NaiveDateTime) -> String {
    if timestamp.and_utc().timestamp_subsec_micros() == 0 {
        timestamp.format("%Y-%m-%dT%H:%M:%S").to_string()
    } else {
        timestamp.format("%Y-%m-%dT%H:%M:%S%.6f").to_string()
    }
}

pub(crate) fn optional_string(value: &Option<String>) -> Value {
    match value {
        Some(text) => Value::String(text.clone()),
        None => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use chrono::Timelike;

    use super::*;

    fn ts() -> NaiveDateTime {
        chrono::NaiveDate::from_ymd_opt(2026, 11, 29)
            .and_then(|d| d.and_hms_micro_opt(12, 34, 56, 789_012))
            .expect("valid timestamp")
    }

    #[test]
    fn iso_matches_python_shape() {
        assert_eq!(format_iso(ts()), "2026-11-29T12:34:56.789012");
        let whole = ts().with_nanosecond(0).expect("truncate");
        assert_eq!(format_iso(whole), "2026-11-29T12:34:56");
    }

    #[test]
    fn to_dict_preserves_key_presence() {
        // Parity: tests/test_event_bus.py::TestAgentEvent
        let mut event = AgentEvent::with_timestamp(EventType::ExecutionStarted, "s1", ts());
        event.node_id = Some("n1".to_string());
        event.run_id = Some("run-abc".to_string());
        let dict = event.to_dict();
        assert_eq!(dict["type"], Value::String("execution_started".to_string()));
        assert_eq!(dict["node_id"], Value::String("n1".to_string()));
        assert_eq!(dict["node_id"], Value::String("n1".to_string()));
        assert_eq!(dict["run_id"], Value::String("run-abc".to_string()));
        assert_eq!(dict["execution_id"], Value::Null);
        assert_eq!(
            dict["timestamp"],
            Value::String("2026-11-29T12:34:56.789012".to_string())
        );
    }

    #[test]
    fn run_id_is_omitted_when_absent() {
        let event = AgentEvent::with_timestamp(EventType::ExecutionStarted, "s1", ts());
        assert!(!event.to_dict().contains_key("run_id"));
    }

    #[test]
    fn disk_dict_strips_full_request_without_mutating_live_data() {
        // Parity: tests/test_event_bus.py::TestEventToDiskDict
        let mut event = AgentEvent::with_timestamp(EventType::ContextUsageUpdated, "queen", ts());
        event.data.insert("usage_pct".to_string(), Value::from(73));
        event.data.insert(
            "full_request".to_string(),
            serde_json::json!({"messages": ["a", "b"]}),
        );
        let disk = event.to_disk_dict();
        let data = disk["data"].as_object().expect("data object");
        assert!(!data.contains_key("full_request"));
        assert_eq!(data["usage_pct"], Value::from(73));
        assert_eq!(
            event.data["full_request"],
            serde_json::json!({"messages": ["a", "b"]})
        );
    }
}
