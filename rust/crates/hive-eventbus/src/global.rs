//! Process-wide global event bus.
//!
//! Parity: `framework/host/event_bus.py::get_global_event_bus` /
//! `publish_global`, `go_hive/go-hive/internal/eventbus/global.go`.
//! Lazily built so merely linking the crate never constructs async
//! primitives; `max_history` is 200, matching upstream.

use std::sync::{Arc, OnceLock};

use crate::bus::EventBus;
use crate::event::AgentEvent;

static GLOBAL_BUS: OnceLock<Arc<EventBus>> = OnceLock::new();

/// The process-wide bus, built on first use with `max_history = 200`.
pub fn get_global_event_bus() -> Arc<EventBus> {
    Arc::clone(GLOBAL_BUS.get_or_init(|| Arc::new(EventBus::with_max_history(200))))
}

/// Publish on the global bus. Best-effort: handlers are isolated by the bus,
/// so there is no error to propagate.
pub async fn publish_global(event: AgentEvent) {
    get_global_event_bus().publish(event).await;
}
