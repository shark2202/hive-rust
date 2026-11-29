//! Trace-context propagation for runtime/decision logs.
//!
//! Trace: DATA-05. Parity: `framework/observability/logging.py`
//! (`set_trace_context` / `get_trace_context` / `clear_trace_context`).
//!
//! Upstream stores the context in a `ContextVar`, so it propagates into async
//! tasks automatically. This crate has no async runtime dependency, so the
//! context is thread-local: the same merge/replace semantics, scoped per
//! thread. A caller that fans work out to other threads must set the context
//! there (documented deviation, ADR-003 boundary: log content, not control
//! flow).

use std::cell::RefCell;
use std::collections::BTreeMap;

thread_local! {
    static TRACE_CONTEXT: RefCell<BTreeMap<String, String>> =
        const { RefCell::new(BTreeMap::new()) };
}

/// Merge `entries` into the current thread's context (`set_trace_context`).
pub fn set_trace_context(entries: &[(&str, &str)]) {
    TRACE_CONTEXT.with(|cell| {
        let mut context = cell.borrow_mut();
        for (key, value) in entries {
            context.insert((*key).to_string(), (*value).to_string());
        }
    });
}

/// Copy of the current thread's context (`get_trace_context`).
pub fn get_trace_context() -> BTreeMap<String, String> {
    TRACE_CONTEXT.with(|cell| cell.borrow().clone())
}

/// A single context value, or `""` when absent.
pub fn trace_value(key: &str) -> String {
    TRACE_CONTEXT.with(|cell| cell.borrow().get(key).cloned().unwrap_or_default())
}

/// Reset the current thread's context (`clear_trace_context`).
pub fn clear_trace_context() {
    TRACE_CONTEXT.with(|cell| cell.borrow_mut().clear());
}

#[cfg(test)]
mod tests {
    use super::*;

    // Parity: framework/observability/logging.py::set_trace_context
    #[test]
    fn merge_and_clear() {
        clear_trace_context();
        set_trace_context(&[("trace_id", "t1"), ("execution_id", "e1")]);
        set_trace_context(&[("goal_id", "g1")]);
        let context = get_trace_context();
        assert_eq!(context.get("trace_id").map(String::as_str), Some("t1"));
        assert_eq!(context.get("goal_id").map(String::as_str), Some("g1"));
        assert_eq!(trace_value("execution_id"), "e1");
        assert_eq!(trace_value("missing"), "");
        clear_trace_context();
        assert!(get_trace_context().is_empty());
    }
}
