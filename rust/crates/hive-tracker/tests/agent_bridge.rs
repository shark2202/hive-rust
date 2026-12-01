//! GAP-02: tracker tools adapt into the runtime `hive_tools` registry.
//!
//! Trace: GAP-02. The tracker registry owns the behavior; the bridge only
//! re-exposes definitions and wraps the JSON object in a `ToolResult`.

use std::sync::Arc;

use hive_tools::registry::ToolRegistry;
use hive_tools::tool::ToolUse;
use hive_tracker::agent_bridge::register_into;
use hive_tracker::tools::{Registry, register_tracker_tools, static_resolver};

#[tokio::test]
async fn registers_tracker_tools_and_executes_through_the_runtime() {
    let mut registry = Registry::new(static_resolver(None));
    register_tracker_tools(&mut registry, "queen").expect("tracker tools");
    let tracker = Arc::new(registry);
    let mut runtime = ToolRegistry::new();
    register_into(&mut runtime, Arc::clone(&tracker));

    let names: Vec<String> = runtime
        .get_tools()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert!(names.iter().any(|name| name == "tracker_sql"), "{names:?}");
    let expected = tracker.names();
    assert_eq!(names, expected);

    // Schema parity: the runtime definition carries the tracker schema.
    let definition = runtime.get_tool("tracker_sql").expect("registered");
    let tracker_tool = tracker.get("tracker_sql").expect("tracker tool");
    assert_eq!(definition.parameters, tracker_tool.parameters);

    // Without a colony binding the tracker returns its upstream error object.
    let result = runtime
        .execute(&ToolUse::new(
            "call-1",
            "tracker_sql",
            serde_json::json!({"sql": "SELECT 1"})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        ))
        .await;
    let value: serde_json::Value = serde_json::from_str(&result.content).expect("json content");
    assert!(value.get("error").is_some(), "{value}");
}
