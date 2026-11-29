//! Task-list id resolution.
//!
//! Trace: DATA-06. Parity: `framework/tasks/scoping.py`. Go reference:
//! `go_hive/go-hive/internal/tasks/scoping.go`.
//!
//! Every agent session owns exactly one task list, addressed as
//! `session:{agent_id}:{session_id}`. Colony template lists are addressed as
//! `colony:{colony_id}` but are never written by the session task tools.

/// Canonical id for an agent's own session task list.
pub fn session_task_list_id(agent_id: &str, session_id: &str) -> String {
    format!("session:{agent_id}:{session_id}")
}

/// Canonical id for a colony template task list.
pub fn colony_task_list_id(colony_id: &str) -> String {
    format!("colony:{colony_id}")
}

/// Decoded form of a [`TaskContext`]'s task list id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedTaskListId {
    Session {
        agent_id: String,
        session_id: String,
    },
    Colony {
        colony_id: String,
    },
    Unscoped {
        agent_id: String,
    },
    Raw {
        value: String,
    },
}

impl ParsedTaskListId {
    /// The upstream dict's `kind` field.
    pub fn kind(&self) -> &'static str {
        match self {
            ParsedTaskListId::Session { .. } => "session",
            ParsedTaskListId::Colony { .. } => "colony",
            ParsedTaskListId::Unscoped { .. } => "unscoped",
            ParsedTaskListId::Raw { .. } => "raw",
        }
    }

    /// The agent id for `session`/`unscoped`.
    pub fn agent_id(&self) -> Option<&str> {
        match self {
            ParsedTaskListId::Session { agent_id, .. }
            | ParsedTaskListId::Unscoped { agent_id } => Some(agent_id),
            _ => None,
        }
    }

    /// The session id for `session`.
    pub fn session_id(&self) -> Option<&str> {
        match self {
            ParsedTaskListId::Session { session_id, .. } => Some(session_id),
            _ => None,
        }
    }

    /// The colony id for `colony`.
    pub fn colony_id(&self) -> Option<&str> {
        match self {
            ParsedTaskListId::Colony { colony_id } => Some(colony_id),
            _ => None,
        }
    }

    /// The raw value for `raw`.
    pub fn value(&self) -> Option<&str> {
        match self {
            ParsedTaskListId::Raw { value } => Some(value),
            _ => None,
        }
    }
}

/// Decode a task list id into its components.
///
/// `session:{agent}:{session}` splits on the *first* colon — the remainder is
/// the session id, matching Python's `str.partition(":")`.
pub fn parse_task_list_id(task_list_id: &str) -> ParsedTaskListId {
    if let Some(rest) = task_list_id.strip_prefix("session:") {
        let (agent_id, session_id) = match rest.split_once(':') {
            Some((agent_id, session_id)) => (agent_id, session_id),
            None => (rest, ""),
        };
        return ParsedTaskListId::Session {
            agent_id: agent_id.to_string(),
            session_id: session_id.to_string(),
        };
    }
    if let Some(colony_id) = task_list_id.strip_prefix("colony:") {
        return ParsedTaskListId::Colony {
            colony_id: colony_id.to_string(),
        };
    }
    if let Some(agent_id) = task_list_id.strip_prefix("unscoped:") {
        return ParsedTaskListId::Unscoped {
            agent_id: agent_id.to_string(),
        };
    }
    ParsedTaskListId::Raw {
        value: task_list_id.to_string(),
    }
}

/// Execution context fields consulted when resolving a task list id.
///
/// Mirrors the duck-typed attributes upstream reads via `getattr`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskContext {
    /// Populated by the runner when known.
    pub task_list_id: Option<String>,
    pub agent_id: String,
    pub run_id: String,
    pub execution_id: String,
    pub stream_id: String,
}

/// Resolve with an explicit `HIVE_TASK_LIST_ID` override.
///
/// Priority: override → existing `ctx.task_list_id` → synthesized
/// `session:{agent_id}:{session_id}` → `unscoped:{agent_id}` sentinel.
pub fn resolve_task_list_id_with_override(ctx: &TaskContext, env_override: Option<&str>) -> String {
    if let Some(overridden) = env_override
        && !overridden.is_empty()
    {
        return overridden.to_string();
    }
    if let Some(existing) = ctx.task_list_id.as_deref()
        && !existing.is_empty()
    {
        return existing.to_string();
    }
    let session_id = if !ctx.run_id.is_empty() {
        ctx.run_id.as_str()
    } else if !ctx.execution_id.is_empty() {
        ctx.execution_id.as_str()
    } else {
        ctx.stream_id.as_str()
    };
    if !ctx.agent_id.is_empty() && !session_id.is_empty() {
        return session_task_list_id(&ctx.agent_id, session_id);
    }
    let agent_id = if ctx.agent_id.is_empty() {
        "unknown"
    } else {
        ctx.agent_id.as_str()
    };
    format!("unscoped:{agent_id}")
}

/// Resolve using the process `HIVE_TASK_LIST_ID` environment variable.
///
/// The env read lives only here; callers holding a concrete override should use
/// [`resolve_task_list_id_with_override`] so behaviour is injectable in tests
/// (Rust 2024 makes `set_var` unsafe, which this crate forbids).
pub fn resolve_task_list_id(ctx: &TaskContext) -> String {
    let env_override = std::env::var("HIVE_TASK_LIST_ID").ok();
    resolve_task_list_id_with_override(ctx, env_override.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Parity: framework/tasks/tests/test_scoping.py::test_session_helper
    #[test]
    fn session_helper() {
        assert_eq!(session_task_list_id("a", "b"), "session:a:b");
    }

    // Parity: framework/tasks/tests/test_scoping.py::test_colony_helper
    #[test]
    fn colony_helper() {
        assert_eq!(colony_task_list_id("c"), "colony:c");
    }

    // Parity: framework/tasks/tests/test_scoping.py::test_parse_session
    #[test]
    fn parse_session() {
        let parsed = parse_task_list_id("session:agent:sess");
        assert_eq!(parsed.kind(), "session");
        assert_eq!(parsed.agent_id(), Some("agent"));
        assert_eq!(parsed.session_id(), Some("sess"));
    }

    // Parity: framework/tasks/tests/test_scoping.py::test_parse_colony
    #[test]
    fn parse_colony() {
        let parsed = parse_task_list_id("colony:abc");
        assert_eq!(parsed.kind(), "colony");
        assert_eq!(parsed.colony_id(), Some("abc"));
    }

    // Parity-exempt: upstream partition() semantics for missing/unscoped/raw
    // ids; documents the first-colon split.
    #[test]
    fn parse_unscoped_raw_and_first_colon_split() {
        let unscoped = parse_task_list_id("unscoped:alice");
        assert_eq!(unscoped.kind(), "unscoped");
        assert_eq!(unscoped.agent_id(), Some("alice"));

        let raw = parse_task_list_id("whatever:else");
        assert_eq!(raw.kind(), "raw");
        assert_eq!(raw.value(), Some("whatever:else"));

        // The session id keeps any further colons (partition, not split-all).
        let split = parse_task_list_id("session:a:b:c");
        assert_eq!(split.agent_id(), Some("a"));
        assert_eq!(split.session_id(), Some("b:c"));

        // No colon after the agent: empty session id, not a parse failure.
        let no_colon = parse_task_list_id("session:solo");
        assert_eq!(no_colon.agent_id(), Some("solo"));
        assert_eq!(no_colon.session_id(), Some(""));
    }

    // Parity: framework/tasks/tests/test_scoping.py::test_resolve_uses_existing
    #[test]
    fn resolve_uses_existing() {
        let ctx = TaskContext {
            task_list_id: Some("session:x:r1".into()),
            agent_id: "x".into(),
            run_id: "r1".into(),
            ..Default::default()
        };
        assert_eq!(
            resolve_task_list_id_with_override(&ctx, None),
            "session:x:r1"
        );
    }

    // Parity: framework/tasks/tests/test_scoping.py::test_resolve_env_override
    #[test]
    fn resolve_env_override() {
        let ctx = TaskContext {
            agent_id: "x".into(),
            run_id: "r1".into(),
            ..Default::default()
        };
        assert_eq!(
            resolve_task_list_id_with_override(&ctx, Some("forced")),
            "forced"
        );
        // An empty Hive override is falsy upstream → ignored.
        assert_eq!(
            resolve_task_list_id_with_override(&ctx, Some("")),
            "session:x:r1"
        );
    }

    // Parity: framework/tasks/tests/test_scoping.py::test_resolve_synthesizes_session
    #[test]
    fn resolve_synthesizes_session() {
        let ctx = TaskContext {
            agent_id: "alice".into(),
            run_id: "r123".into(),
            ..Default::default()
        };
        assert_eq!(
            resolve_task_list_id_with_override(&ctx, None),
            "session:alice:r123"
        );
    }

    // Parity: framework/tasks/tests/test_scoping.py::test_resolve_falls_back_to_unscoped
    #[test]
    fn resolve_falls_back_to_unscoped() {
        let ctx = TaskContext {
            agent_id: "alice".into(),
            ..Default::default()
        };
        assert_eq!(
            resolve_task_list_id_with_override(&ctx, None),
            "unscoped:alice"
        );

        let anonymous = TaskContext::default();
        assert_eq!(
            resolve_task_list_id_with_override(&anonymous, None),
            "unscoped:unknown"
        );
    }

    // Parity-exempt: the upstream session-id priority run_id > execution_id >
    // stream_id.
    #[test]
    fn resolve_session_priority() {
        let ctx = TaskContext {
            agent_id: "a".into(),
            run_id: "run".into(),
            execution_id: "exec".into(),
            stream_id: "stream".into(),
            ..Default::default()
        };
        assert_eq!(
            resolve_task_list_id_with_override(&ctx, None),
            "session:a:run"
        );

        let ctx = TaskContext {
            run_id: String::new(),
            ..ctx
        };
        assert_eq!(
            resolve_task_list_id_with_override(&ctx, None),
            "session:a:exec"
        );

        let ctx = TaskContext {
            execution_id: String::new(),
            ..ctx
        };
        assert_eq!(
            resolve_task_list_id_with_override(&ctx, None),
            "session:a:stream"
        );
    }
}
