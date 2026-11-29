//! Per-execution context overrides.
//!
//! Trace: RT-07. Parity: `tool_registry._execution_context`, a
//! `contextvars.ContextVar` so each concurrent execution gets its own copy.
//! Tokio's `task_local!` gives the same isolation for spawned tasks; values
//! set here take precedence over the registry's session context.

use std::collections::BTreeMap;
use std::future::Future;

use serde_json::Value;

tokio::task_local! {
    static EXECUTION_CONTEXT: BTreeMap<String, Value>;
}

/// Run `future` with the given execution context in scope.
///
/// Nested calls replace the whole map, matching a fresh `ContextVar` set in a
/// child asyncio task.
pub async fn with_execution_context<F>(context: BTreeMap<String, Value>, future: F) -> F::Output
where
    F: Future,
{
    EXECUTION_CONTEXT.scope(context, future).await
}

/// Snapshot the current task's execution context, if one is set.
pub fn current_execution_context() -> Option<BTreeMap<String, Value>> {
    EXECUTION_CONTEXT.try_with(Clone::clone).ok()
}

#[cfg(test)]
mod tests {
    // Parity: tool_registry._execution_context (contextvars isolation).
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn context_is_invisible_outside_its_scope() {
        assert!(current_execution_context().is_none());
        let mut context = BTreeMap::new();
        context.insert("principal".to_string(), json!("colony:acme:queen"));
        let seen = with_execution_context(context, async {
            current_execution_context().expect("inside scope")
        })
        .await;
        assert_eq!(seen["principal"], "colony:acme:queen");
        assert!(current_execution_context().is_none());
    }

    #[tokio::test]
    async fn concurrent_tasks_do_not_share_overrides() {
        let first =
            with_execution_context(BTreeMap::from([("agent".to_string(), json!("a"))]), async {
                tokio::task::yield_now().await;
                current_execution_context().expect("a")["agent"].clone()
            });
        let second =
            with_execution_context(BTreeMap::from([("agent".to_string(), json!("b"))]), async {
                tokio::task::yield_now().await;
                current_execution_context().expect("b")["agent"].clone()
            });
        let (a, b) = tokio::join!(first, second);
        assert_eq!(a, json!("a"));
        assert_eq!(b, json!("b"));
    }
}
