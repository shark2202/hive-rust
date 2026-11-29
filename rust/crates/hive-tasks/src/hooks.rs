//! Task lifecycle hooks.
//!
//! Trace: DATA-06. Parity: `framework/tasks/hooks.py`. Go reference:
//! `go_hive/go-hive/internal/tasks/hooks.go`.
//!
//! Two events:
//! * `task_created` — fires after the task file is written but before the tool
//!   returns. A hook may raise [`BlockingHookError`] to abort creation; the
//!   caller deletes the just-created task and returns an error result.
//! * `task_completed` — fires when `task_update` transitions a task to
//!   `completed`. A blocking error rolls the status back.
//!
//! Hooks live in a process-global registry so fixtures/integrations can
//! install them without threading through the agent loop. They run in
//! registration order; any hook may abort by returning
//! `Err(HookError::Blocking(..))`.
//!
//! Parity-exempt: upstream also awaits awaitable hook results
//! (`inspect.isawaitable`). Synchronous hooks are sufficient here; the async
//! wiring belongs to the runtime (RT-09).

use std::sync::{Arc, LazyLock, Mutex};

use serde_json::{Map, Value};

use crate::TaskError;
use crate::models::TaskRecord;

/// Hook event: a task was created.
pub const HOOK_TASK_CREATED: &str = "task_created";
/// Hook event: a task was completed.
pub const HOOK_TASK_COMPLETED: &str = "task_completed";

/// Raised by a hook to veto the surrounding tool operation.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub struct BlockingHookError {
    pub message: String,
}

impl BlockingHookError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// Outcome of a hook body: either a blocking veto or a non-blocking failure.
#[derive(Debug, thiserror::Error)]
pub enum HookError {
    /// Aborts the operation and surfaces to the caller.
    #[error(transparent)]
    Blocking(#[from] BlockingHookError),
    /// Logged and ignored (upstream logs non-blocking exceptions).
    #[error("{0}")]
    NonBlocking(String),
}

/// Context passed to every hook.
#[derive(Debug, Clone)]
pub struct TaskHookContext {
    pub event: String,
    pub session_id: String,
    pub task: TaskRecord,
    pub agent_id: Option<String>,
    pub metadata: Option<Map<String, Value>>,
}

/// A registered hook. Returning `Err` aborts/rolls back per [`HookError`].
pub type HookFn = Arc<dyn Fn(&TaskHookContext) -> Result<(), HookError> + Send + Sync>;

#[derive(Default)]
struct HookRegistry {
    created: Vec<HookFn>,
    completed: Vec<HookFn>,
}

static HOOK_REGISTRY: LazyLock<Mutex<HookRegistry>> =
    LazyLock::new(|| Mutex::new(HookRegistry::default()));

fn registry() -> std::sync::MutexGuard<'static, HookRegistry> {
    HOOK_REGISTRY
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

/// Register a hook for `event`.
///
/// Errors with [`TaskError::UnknownHookEvent`] for anything other than the two
/// known events (upstream `ValueError`).
pub fn register_hook(event: &str, hook: HookFn) -> Result<(), TaskError> {
    let mut registry = registry();
    match event {
        HOOK_TASK_CREATED => registry.created.push(hook),
        HOOK_TASK_COMPLETED => registry.completed.push(hook),
        other => return Err(TaskError::UnknownHookEvent(other.to_string())),
    }
    Ok(())
}

/// Test helper: clear all hooks, or only `event`'s.
pub fn clear_hooks(event: Option<&str>) {
    let mut registry = registry();
    match event {
        None => {
            registry.created.clear();
            registry.completed.clear();
        }
        Some(HOOK_TASK_CREATED) => registry.created.clear(),
        Some(HOOK_TASK_COMPLETED) => registry.completed.clear(),
        // Upstream `_HOOK_REGISTRY.get(event, []).clear()` silently ignores an
        // unknown event.
        Some(_) => {}
    }
}

/// Run all hooks registered for `event`.
///
/// A blocking error propagates to the caller (which rolls back); non-blocking
/// errors are logged and do not abort the operation.
pub fn run_task_hooks(ctx: TaskHookContext) -> Result<(), HookError> {
    let hooks: Vec<HookFn> = {
        let registry = registry();
        let source = match ctx.event.as_str() {
            HOOK_TASK_CREATED => &registry.created,
            HOOK_TASK_COMPLETED => &registry.completed,
            _ => return Ok(()),
        };
        source.clone()
    };
    if hooks.is_empty() {
        return Ok(());
    }
    for hook in hooks {
        match hook(&ctx) {
            Ok(()) => {}
            Err(HookError::Blocking(error)) => return Err(HookError::Blocking(error)),
            Err(HookError::NonBlocking(message)) => {
                eprintln!("Non-blocking hook failed for {}: {message}", ctx.event);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serialises the global-registry tests.
    static HOOK_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn context(event: &str, subject: &str) -> TaskHookContext {
        TaskHookContext {
            event: event.to_string(),
            session_id: "s1".to_string(),
            task: TaskRecord::new(1, subject),
            agent_id: Some("agent".to_string()),
            metadata: None,
        }
    }

    // Parity: framework/tasks/hooks.py::register_hook — unknown events are
    // rejected with the upstream ValueError text.
    #[test]
    fn register_unknown_event_errors() {
        let _serial = HOOK_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        clear_hooks(None);
        let error = register_hook("bogus", Arc::new(|_| Ok(()))).unwrap_err();
        assert_eq!(error.to_string(), "Unknown hook event: 'bogus'");
    }

    // Parity: framework/tasks/tests/test_tools.py::test_hook_blocks_task_created
    #[test]
    fn blocking_hook_aborts_created() {
        let _serial = HOOK_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        clear_hooks(None);
        register_hook(
            HOOK_TASK_CREATED,
            Arc::new(|_| Err(BlockingHookError::new("policy").into())),
        )
        .unwrap();
        let error = run_task_hooks(context(HOOK_TASK_CREATED, "x")).unwrap_err();
        assert!(matches!(error, HookError::Blocking(_)));
        assert_eq!(error.to_string(), "policy");
        clear_hooks(None);
    }

    // Parity: framework/tasks/tests/test_tools.py::test_hook_blocks_task_completed
    #[test]
    fn blocking_hook_aborts_completed() {
        let _serial = HOOK_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        clear_hooks(None);
        register_hook(
            HOOK_TASK_COMPLETED,
            Arc::new(|_| Err(BlockingHookError::new("nope").into())),
        )
        .unwrap();
        assert!(run_task_hooks(context(HOOK_TASK_COMPLETED, "x")).is_err());
        clear_hooks(None);
    }

    // Parity: framework/tasks/hooks.py::run_task_hooks — non-blocking
    // exceptions are logged, not propagated.
    #[test]
    fn non_blocking_hook_is_ignored() {
        let _serial = HOOK_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        clear_hooks(None);
        register_hook(
            HOOK_TASK_CREATED,
            Arc::new(|_| Err(HookError::NonBlocking("boom".to_string()))),
        )
        .unwrap();
        assert!(run_task_hooks(context(HOOK_TASK_CREATED, "x")).is_ok());
        clear_hooks(None);
    }

    // Parity: framework/tasks/hooks.py::run_task_hooks — hooks run in
    // registration order and stop at the first blocking veto.
    #[test]
    fn hooks_run_in_order_until_blocking() {
        let _serial = HOOK_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        clear_hooks(None);
        let seen = Arc::new(Mutex::new(Vec::new()));

        let first = Arc::clone(&seen);
        register_hook(
            HOOK_TASK_CREATED,
            Arc::new(move |ctx| {
                first.lock().unwrap().push(ctx.task.subject.clone());
                Ok(())
            }),
        )
        .unwrap();
        let second = Arc::clone(&seen);
        register_hook(
            HOOK_TASK_CREATED,
            Arc::new(move |ctx| {
                second.lock().unwrap().push("blocking".to_string());
                if ctx.task.subject == "stop" {
                    Err(BlockingHookError::new("stop").into())
                } else {
                    Ok(())
                }
            }),
        )
        .unwrap();
        let third = Arc::clone(&seen);
        register_hook(
            HOOK_TASK_CREATED,
            Arc::new(move |_| {
                third.lock().unwrap().push("never".to_string());
                Ok(())
            }),
        )
        .unwrap();

        assert!(run_task_hooks(context(HOOK_TASK_CREATED, "stop")).is_err());
        assert_eq!(
            *seen.lock().unwrap(),
            vec!["stop".to_string(), "blocking".to_string()]
        );

        // A non-blocking pass runs all three.
        seen.lock().unwrap().clear();
        run_task_hooks(context(HOOK_TASK_CREATED, "go")).unwrap();
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                "go".to_string(),
                "blocking".to_string(),
                "never".to_string()
            ]
        );
        clear_hooks(None);
    }

    // Parity: framework/tasks/hooks.py::clear_hooks — clears one event or all.
    #[test]
    fn clear_hooks_scopes() {
        let _serial = HOOK_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        clear_hooks(None);
        register_hook(HOOK_TASK_CREATED, Arc::new(|_| Ok(()))).unwrap();
        register_hook(HOOK_TASK_COMPLETED, Arc::new(|_| Ok(()))).unwrap();
        clear_hooks(Some(HOOK_TASK_CREATED));
        assert!(run_task_hooks(context(HOOK_TASK_CREATED, "x")).is_ok());
        assert!(run_task_hooks(context(HOOK_TASK_COMPLETED, "x")).is_ok());
        clear_hooks(None);
    }

    // Parity-exempt: an unknown event has no hooks and never errors.
    #[test]
    fn run_unknown_event_is_noop() {
        let _serial = HOOK_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        assert!(run_task_hooks(context("unknown", "x")).is_ok());
    }
}
