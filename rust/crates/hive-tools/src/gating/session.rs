//! Session-scoped tool allowlist.
//!
//! Trace: RT-07. Parity: the membership half of `ToolRegistry`'s gating:
//! a session (queen phase, colony, worker) may hold an explicit allowlist of
//! tool names, and tools outside it are not callable for that session. Unlike
//! the tier engine this gate has no eager/lazy split; it is applied before the
//! tools are handed to the model.

use std::collections::BTreeSet;

use crate::tool::Tool;

/// An optional per-session tool allowlist.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionToolGate {
    /// `None` allows every tool; `Some(set)` restricts to the set.
    pub allowed: Option<BTreeSet<String>>,
}

impl SessionToolGate {
    /// A gate with no restriction.
    pub fn unrestricted() -> Self {
        Self { allowed: None }
    }

    /// A gate restricted to `names`.
    pub fn allow_only(names: impl IntoIterator<Item = String>) -> Self {
        Self {
            allowed: Some(names.into_iter().collect()),
        }
    }

    /// Whether `name` may be used in this session.
    pub fn allows(&self, name: &str) -> bool {
        match &self.allowed {
            None => true,
            Some(names) => names.contains(name),
        }
    }

    /// Filter a tool list to the session's allowlist, preserving order.
    pub fn filter<'a>(&self, tools: impl IntoIterator<Item = &'a Tool>) -> Vec<Tool> {
        tools
            .into_iter()
            .filter(|tool| self.allows(&tool.name))
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    // Parity: the session allowlist gate in tool_registry.py.
    use super::*;
    use serde_json::json;

    fn tool(name: &str) -> Tool {
        Tool::new(name, name, json!({"type": "object"}))
    }

    #[test]
    fn unrestricted_allows_everything() {
        let gate = SessionToolGate::unrestricted();
        assert!(gate.allows("anything"));
    }

    #[test]
    fn allowlist_filters_and_preserves_order() {
        let gate = SessionToolGate::allow_only(["b".to_string(), "a".to_string()]);
        assert!(gate.allows("a"));
        assert!(!gate.allows("c"));
        let tools = vec![tool("a"), tool("c"), tool("b")];
        let names: Vec<String> = gate
            .filter(&tools)
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        assert_eq!(names, vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn empty_allowlist_disables_everything() {
        let gate = SessionToolGate::allow_only(Vec::new());
        assert!(!gate.allows("a"));
    }
}
