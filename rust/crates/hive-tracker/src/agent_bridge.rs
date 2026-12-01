//! Bridge: expose tracker tools through the runtime's `hive_tools` registry.
//!
//! Trace: GAP-02. Upstream: `framework/tools/tracker_tools.py` +
//! `framework/loader/tool_registry.py`. The tracker crate owns the tools and
//! their colony binding; this module adapts them into `hive_tools::ToolRegistry`
//! entries (explicit registry per ADR-006), returning the same JSON object the
//! tracker tool produces.
//!
//! Callers build a `BindingResolver` (per session/role), create a
//! [`crate::tools::Registry`], wrap it in `Arc`, and call [`register_into`]
//! once per agent session.

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::tools::Registry;
use hive_tools::registry::ToolRegistry;
use hive_tools::tool::{Tool, ToolResult};

/// Register every tracker tool (role filtering already applied by the
/// tracker registry) into `target`.
pub fn register_into(target: &mut ToolRegistry, tracker: Arc<Registry>) {
    for name in tracker.names() {
        let Some(tool) = tracker.get(&name) else {
            continue;
        };
        let definition = Tool::new(
            name.clone(),
            tool.description.clone(),
            tool.parameters.clone(),
        );
        let tracker = Arc::clone(&tracker);
        let tool_name = name.clone();
        target.register_sync(name, definition, move |inputs: Map<String, Value>| {
            let value = tracker
                .execute(&tool_name, &inputs)
                .unwrap_or_else(|| serde_json::json!({"error": "unknown tool"}));
            let content = serde_json::to_string(&value).unwrap_or_else(|_| "{}".to_string());
            Ok(ToolResult::text("", content))
        });
    }
}

/// Names registered through [`register_into`] (for assertions/tests).
pub fn registered_names(tracker: &Registry) -> Vec<String> {
    tracker.names()
}
