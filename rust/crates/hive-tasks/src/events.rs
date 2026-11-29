//! Bridge from the task store to an event bus.
//!
//! Trace: DATA-06. Parity: `framework/tasks/events.py`. Go reference:
//! `go_hive/go-hive/internal/tasks/events.go`.
//!
//! The store is intentionally event-free — it is pure storage. Callers (tool
//! executors, `run_worker`) emit lifecycle events after a successful mutation.
//! Events are scoped to a `stream_id` pulled from the execution context when
//! available; otherwise they fan out at the global `primary` stream.
//!
//! The event bus type is injected via [`EventPublisher`] so this crate does not
//! depend on the runtime bus (RT-01). A session's events must land on that
//! session's *own* bus, which is why [`set_bus_resolver`] takes priority over
//! the process-global default.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, LazyLock, Mutex};

use serde_json::{Value, json};

use crate::models::TaskRecord;

/// Event type for a newly created task (`EventType.TASK_CREATED`).
pub const EVENT_TASK_CREATED: &str = "task_created";
/// Event type for a mutated task (`EventType.TASK_UPDATED`).
pub const EVENT_TASK_UPDATED: &str = "task_updated";
/// Event type for a deleted task (`EventType.TASK_DELETED`).
pub const EVENT_TASK_DELETED: &str = "task_deleted";

/// Task lifecycle event type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TaskEventType {
    TaskCreated,
    TaskUpdated,
    TaskDeleted,
}

impl TaskEventType {
    /// Upstream `EventType` string value.
    pub fn as_str(self) -> &'static str {
        match self {
            TaskEventType::TaskCreated => EVENT_TASK_CREATED,
            TaskEventType::TaskUpdated => EVENT_TASK_UPDATED,
            TaskEventType::TaskDeleted => EVENT_TASK_DELETED,
        }
    }
}

/// A published task event, mirroring `AgentEvent(type, stream_id, data)`.
#[derive(Debug, Clone, PartialEq)]
pub struct TaskEvent {
    pub event_type: TaskEventType,
    pub stream_id: String,
    pub data: Value,
}

/// Minimal event-bus seam. The runtime's `EventBus` implements this in RT-01.
pub trait EventPublisher: Send + Sync {
    fn publish(&self, event: TaskEvent);
}

/// Resolves a session id to that session's bus.
pub type BusResolver = Arc<dyn Fn(&str) -> Option<Arc<dyn EventPublisher>> + Send + Sync>;

static DEFAULT_BUS: LazyLock<Mutex<Option<Arc<dyn EventPublisher>>>> =
    LazyLock::new(|| Mutex::new(None));
static BUS_RESOLVER: LazyLock<Mutex<Option<BusResolver>>> = LazyLock::new(|| Mutex::new(None));

/// Install the process-global fallback bus (last writer wins).
pub fn set_default_event_bus(bus: Option<Arc<dyn EventPublisher>>) {
    *DEFAULT_BUS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = bus;
}

/// Install the session-id → bus resolver (backed by the session manager at
/// server bringup).
pub fn set_bus_resolver(resolver: Option<BusResolver>) {
    *BUS_RESOLVER
        .lock()
        .unwrap_or_else(|poison| poison.into_inner()) = resolver;
}

fn get_bus(
    explicit: Option<&Arc<dyn EventPublisher>>,
    session_id: &str,
) -> Option<Arc<dyn EventPublisher>> {
    if let Some(bus) = explicit {
        return Some(Arc::clone(bus));
    }
    if !session_id.is_empty() {
        let resolver = BUS_RESOLVER
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone();
        if let Some(bus) = resolver.and_then(|resolver| resolver(session_id)) {
            return Some(bus);
        }
    }
    DEFAULT_BUS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone()
}

fn stream_id_or_default(stream_id: &str) -> String {
    if stream_id.is_empty() {
        "primary".to_string()
    } else {
        stream_id.to_string()
    }
}

/// Serialize a record exactly as upstream `_serialize_record` does: field
/// order, `status` as its string value, and null option fields.
pub fn serialize_record(record: &TaskRecord) -> Value {
    json!({
        "id": record.id,
        "subject": record.subject,
        "description": record.description,
        "active_form": record.active_form,
        "owner": record.owner,
        "status": record.status.as_str(),
        "blocks": record.blocks,
        "blocked_by": record.blocked_by,
        "metadata": record.metadata,
        "created_at": record.created_at,
        "updated_at": record.updated_at,
    })
}

fn publish(target: &Arc<dyn EventPublisher>, event: TaskEvent) {
    // A misbehaving publisher must not abort the caller (upstream logs and
    // continues); recover the panic and report it.
    if let Err(payload) = catch_unwind(AssertUnwindSafe(|| target.publish(event))) {
        let message = payload
            .downcast_ref::<&str>()
            .map(|text| (*text).to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown panic".to_string());
        eprintln!("task event publish failed: {message}");
    }
}

/// Emit `task_created`.
pub fn emit_task_created(
    session_id: &str,
    record: &TaskRecord,
    stream_id: &str,
    bus: Option<&Arc<dyn EventPublisher>>,
) {
    let Some(target) = get_bus(bus, session_id) else {
        return;
    };
    let event = TaskEvent {
        event_type: TaskEventType::TaskCreated,
        stream_id: stream_id_or_default(stream_id),
        data: json!({
            "session_id": session_id,
            "task": serialize_record(record),
        }),
    };
    publish(&target, event);
}

/// Emit `task_updated`. No-op when `fields` is empty (upstream).
pub fn emit_task_updated(
    session_id: &str,
    record: &TaskRecord,
    fields: &[String],
    stream_id: &str,
    bus: Option<&Arc<dyn EventPublisher>>,
) {
    let Some(target) = get_bus(bus, session_id) else {
        return;
    };
    if fields.is_empty() {
        return;
    }
    let event = TaskEvent {
        event_type: TaskEventType::TaskUpdated,
        stream_id: stream_id_or_default(stream_id),
        data: json!({
            "session_id": session_id,
            "task_id": record.id,
            "after": serialize_record(record),
            "fields": fields,
        }),
    };
    publish(&target, event);
}

/// Emit `task_deleted`.
pub fn emit_task_deleted(
    session_id: &str,
    task_id: i64,
    cascade: &[i64],
    stream_id: &str,
    bus: Option<&Arc<dyn EventPublisher>>,
) {
    let Some(target) = get_bus(bus, session_id) else {
        return;
    };
    let event = TaskEvent {
        event_type: TaskEventType::TaskDeleted,
        stream_id: stream_id_or_default(stream_id),
        data: json!({
            "session_id": session_id,
            "task_id": task_id,
            "cascade": cascade,
        }),
    };
    publish(&target, event);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::TaskStatus;

    /// Test publisher capturing every event.
    #[derive(Default)]
    struct RecordingPublisher {
        events: Mutex<Vec<TaskEvent>>,
    }

    impl RecordingPublisher {
        fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }

        fn events(&self) -> Vec<TaskEvent> {
            self.events
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone()
        }
    }

    impl EventPublisher for RecordingPublisher {
        fn publish(&self, event: TaskEvent) {
            self.events
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .push(event);
        }
    }

    fn sample_record() -> TaskRecord {
        let mut record = TaskRecord::new(5, "hello");
        record.description = "desc".into();
        record.active_form = Some("greeting".into());
        record.status = TaskStatus::InProgress;
        record.blocks = vec![6];
        record.blocked_by = vec![4];
        record
    }

    /// Serialises the global-bus tests (the default bus and resolver are
    /// process-global).
    static EVENT_TEST_LOCK: Mutex<()> = Mutex::new(());

    // Parity: framework/tasks/tests/test_e2e.py::test_task_created_emits_event
    #[test]
    fn task_created_emits_event() {
        let bus = RecordingPublisher::new();
        let record = sample_record();
        let bus_dyn: Arc<dyn EventPublisher> = bus.clone();
        emit_task_created("s1", &record, "", Some(&bus_dyn));

        let events = bus.events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, TaskEventType::TaskCreated);
        assert_eq!(events[0].stream_id, "primary");
        assert_eq!(events[0].data["session_id"], json!("s1"));
        assert_eq!(events[0].data["task"]["subject"], json!("hello"));
        assert_eq!(events[0].data["task"]["status"], json!("in_progress"));
    }

    // Parity: framework/tasks/tests/test_e2e.py::test_task_updated_emits_event
    #[test]
    fn task_updated_emits_event() {
        let bus = RecordingPublisher::new();
        let record = sample_record();
        let bus_dyn: Arc<dyn EventPublisher> = bus.clone();
        emit_task_updated(
            "s1",
            &record,
            &["status".to_string()],
            "stream-x",
            Some(&bus_dyn),
        );

        let events = bus.events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, TaskEventType::TaskUpdated);
        assert_eq!(events[0].stream_id, "stream-x");
        assert_eq!(events[0].data["task_id"], json!(5));
        assert_eq!(events[0].data["fields"], json!(["status"]));
        assert_eq!(events[0].data["after"]["subject"], json!("hello"));
    }

    // Parity-exempt: an empty field list suppresses the update event.
    #[test]
    fn task_updated_without_fields_is_noop() {
        let bus = RecordingPublisher::new();
        let record = sample_record();
        let bus_dyn: Arc<dyn EventPublisher> = bus.clone();
        emit_task_updated("s1", &record, &[], "", Some(&bus_dyn));
        assert!(bus.events().is_empty());
    }

    // Parity-exempt: deleted event carries its cascade.
    #[test]
    fn task_deleted_emits_event_with_cascade() {
        let bus = RecordingPublisher::new();
        let bus_dyn: Arc<dyn EventPublisher> = bus.clone();
        emit_task_deleted("s1", 9, &[1, 2], "", Some(&bus_dyn));
        let events = bus.events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, TaskEventType::TaskDeleted);
        assert_eq!(events[0].data["task_id"], json!(9));
        assert_eq!(events[0].data["cascade"], json!([1, 2]));
    }

    // Parity-exempt: `serialize_record` shape (null option fields, string
    // status, cloned lists/metadata).
    #[test]
    fn serialize_record_shape() {
        let record = TaskRecord::new(1, "x");
        let value = serialize_record(&record);
        assert_eq!(value["id"], json!(1));
        assert_eq!(value["active_form"], Value::Null);
        assert_eq!(value["owner"], Value::Null);
        assert_eq!(value["status"], json!("pending"));
        assert_eq!(value["blocks"], json!([]));
        assert_eq!(value["metadata"], json!({}));
    }

    // Parity: framework/tasks/events.py::_get_bus — explicit bus beats resolver
    // beats default.
    #[test]
    fn get_bus_priority_explicit_then_resolver_then_default() {
        let _serial = EVENT_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        set_default_event_bus(None);
        set_bus_resolver(None);

        let explicit = RecordingPublisher::new();
        let explicit_dyn: Arc<dyn EventPublisher> = explicit.clone();
        assert!(get_bus(Some(&explicit_dyn), "s1").is_some());

        let default = RecordingPublisher::new();
        let default_dyn: Arc<dyn EventPublisher> = default.clone();
        set_default_event_bus(Some(default_dyn));
        // No resolver → default.
        assert!(get_bus(None, "s1").is_some());

        let resolved = RecordingPublisher::new();
        let resolved_dyn: Arc<dyn EventPublisher> = resolved.clone();
        let resolved_for_closure = Arc::clone(&resolved_dyn);
        set_bus_resolver(Some(Arc::new(move |session_id: &str| {
            if session_id == "s1" {
                Some(Arc::clone(&resolved_for_closure))
            } else {
                None
            }
        })));
        // Resolver wins for its session, default for others.
        let bus = get_bus(None, "s1").unwrap();
        bus.publish(TaskEvent {
            event_type: TaskEventType::TaskCreated,
            stream_id: "primary".into(),
            data: Value::Null,
        });
        assert_eq!(resolved.events().len(), 1);
        assert!(get_bus(None, "other").is_some());

        set_default_event_bus(None);
        set_bus_resolver(None);
    }

    // Parity-exempt: with no bus configured the emit functions are silent
    // no-ops (upstream returns when `b is None`).
    #[test]
    fn emit_without_bus_is_noop() {
        let _serial = EVENT_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        set_default_event_bus(None);
        set_bus_resolver(None);
        let record = sample_record();
        emit_task_created("s1", &record, "", None);
        emit_task_updated("s1", &record, &["status".to_string()], "", None);
        emit_task_deleted("s1", 1, &[], "", None);
    }
}
