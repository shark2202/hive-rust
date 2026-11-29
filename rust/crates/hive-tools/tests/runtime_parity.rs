//! End-to-end parity across the registry, gating and builtin tools.
//!
//! Parity: `framework/loader/tool_registry.py`, `framework/tools/tool_tiers.py`
//! and the builtin `read_file` / `write_file` / `terminal_exec` surface. These
//! tests register the real builtins and drive them through [`ToolRegistry`],
//! the same path an agent loop uses.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use hive_tools::builtin::{self, BuiltinToolbox};
use hive_tools::gating::{
    LiveToolsView, ToolTierState, build_search_tools_executor, search_tools_definition,
};
use hive_tools::tool::Tool;
use hive_tools::{ToolRegistry, ToolUse};
use serde_json::{Map, Value, json};

fn builtin_registry(root: &std::path::Path) -> (ToolRegistry, Arc<BuiltinToolbox>) {
    let toolbox = Arc::new(BuiltinToolbox::new(root.display().to_string()));
    let mut registry = ToolRegistry::new();
    let count = builtin::register_builtin_tools(&mut registry, Arc::clone(&toolbox), "files-tools");
    assert_eq!(count, 3);
    (registry, toolbox)
}

fn inputs(value: Value) -> Map<String, Value> {
    value.as_object().cloned().expect("object")
}

// Parity: tools/src/aden_tools/file_ops.py::read_file/write_file through the registry
#[tokio::test]
async fn read_and_write_are_reachable_through_the_registry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (registry, toolbox) = builtin_registry(dir.path());

    let write = registry
        .execute(&ToolUse::new(
            "c1",
            "write_file",
            inputs(json!({"path": "notes.txt", "content": "一\ntwo\n"})),
        ))
        .await;
    assert!(!write.is_error, "{}", write.content);
    assert!(
        write.content.starts_with("Created notes.txt"),
        "{}",
        write.content
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("notes.txt")).expect("read"),
        "一\ntwo\n"
    );

    let read = registry
        .execute(&ToolUse::new(
            "c2",
            "read_file",
            inputs(json!({"path": "notes.txt"})),
        ))
        .await;
    assert!(!read.is_error, "{}", read.content);
    assert_eq!(read.content, "     1\t一\n     2\ttwo");

    // The registry performed schema coercion before dispatch.
    let paged = registry
        .execute(&ToolUse::new(
            "c3",
            "read_file",
            inputs(json!({"path": "notes.txt", "offset": "2", "limit": "1"})),
        ))
        .await;
    assert!(
        paged.content.starts_with("     2\ttwo"),
        "{}",
        paged.content
    );

    // And the same toolbox state is visible through a direct call.
    let direct = toolbox
        .execute("read_file", inputs(json!({"path": "notes.txt"})))
        .await
        .expect("read");
    assert_eq!(direct.content, read.content);
}

// Parity: tool_registry.py unknown-tool suggestion (difflib, cutoff 0.6)
#[tokio::test]
async fn unknown_tool_through_registry_suggests_the_nearest_name() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (registry, _toolbox) = builtin_registry(dir.path());
    let result = registry
        .execute(&ToolUse::new("c1", "read_fil", Map::new()))
        .await;
    assert!(result.is_error);
    let parsed: Value = serde_json::from_str(&result.content).expect("json");
    assert_eq!(
        parsed["error"],
        "Unknown tool: read_fil. Did you mean 'read_file'?"
    );
}

// Parity: tool_tiers.py eager/searchable split over the registered builtins
#[test]
fn live_tools_view_reflects_the_session_allowlist() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (registry, _toolbox) = builtin_registry(dir.path());
    let pool: Vec<Tool> = registry
        .get_tools()
        .into_iter()
        .map(|(_, tool)| tool)
        .collect();

    let mut tier = ToolTierState::with_pool(pool);
    tier.set_always_enabled_names(BTreeSet::from(["read_file".to_string()]));
    tier.set_gateable_names(BTreeSet::from([
        "read_file".to_string(),
        "write_file".to_string(),
        "terminal_exec".to_string(),
    ]));
    tier.set_enabled_allowlist(Some(vec![
        "read_file".to_string(),
        "write_file".to_string(),
    ]));

    let LiveToolsView {
        enabled,
        searchable,
        disabled,
        all,
        ..
    } = tier.live_view();
    let names = |tools: &[Tool]| -> BTreeSet<String> {
        tools.iter().map(|tool| tool.name.clone()).collect()
    };
    assert!(names(&enabled).contains("read_file"));
    assert_eq!(
        names(&searchable),
        BTreeSet::from(["write_file".to_string()])
    );
    assert_eq!(
        names(&disabled),
        BTreeSet::from(["terminal_exec".to_string()])
    );
    assert_eq!(names(&all).len(), 3);

    let inventory = tier.tool_inventory();
    assert_eq!(inventory["loaded"], vec!["read_file"]);
    assert_eq!(inventory["searchable"], vec!["write_file"]);
    assert_eq!(inventory["disabled"], vec!["terminal_exec"]);
}

// Parity: tool_tiers.py::build_search_tools over the real builtin pool
#[tokio::test]
async fn search_tools_promotes_a_lazy_builtin_end_to_end() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (mut registry, _toolbox) = builtin_registry(dir.path());
    let pool: Vec<Tool> = registry
        .get_tools()
        .into_iter()
        .map(|(_, tool)| tool)
        .collect();

    let mut tier = ToolTierState::with_pool(pool);
    tier.set_always_enabled_names(BTreeSet::from(["read_file".to_string()]));
    tier.set_gateable_names(BTreeSet::from([
        "write_file".to_string(),
        "terminal_exec".to_string(),
    ]));
    let tier = Arc::new(Mutex::new(tier));

    registry.register(
        "search_tools",
        search_tools_definition(),
        build_search_tools_executor(Arc::clone(&tier)),
    );

    let result = registry
        .execute(&ToolUse::new(
            "c1",
            "search_tools",
            inputs(json!({"query": "select:write_file"})),
        ))
        .await;
    assert!(!result.is_error, "{}", result.content);
    let parsed: Value = serde_json::from_str(&result.content).expect("json");
    assert_eq!(parsed["loaded"], json!(["write_file"]));
    assert_eq!(parsed["tools"][0]["name"], "write_file");
    assert!(
        parsed["tools"][0]["description"]
            .as_str()
            .is_some_and(|text| text.starts_with("Create or overwrite"))
    );

    let state = tier.lock().expect("tier");
    assert!(
        state
            .loaded_tool_names()
            .contains(&"write_file".to_string())
    );
    assert!(!state.searchable_names().contains("write_file"));
    let live = state.get_current_tools();
    assert!(live.iter().any(|tool| tool.name == "write_file"));
}

// Parity: terminal_tools/exec.py foreground envelope through the registry
#[tokio::test]
async fn terminal_exec_through_the_registry_returns_the_envelope() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (registry, _toolbox) = builtin_registry(dir.path());
    let result = registry
        .execute(&ToolUse::new(
            "c1",
            "terminal_exec",
            inputs(json!({"command": "printf 'hello'", "timeout_sec": 5})),
        ))
        .await;
    assert!(!result.is_error);
    let payload: Value = serde_json::from_str(&result.content).expect("json");
    assert_eq!(payload["exit_code"], 0);
    assert_eq!(payload["stdout"], "hello");
    assert_eq!(payload["semantic_status"], "ok");
    assert_eq!(payload["shell_kind"], "bash");
}

// Parity: tool_registry.py::record_builtin_tools (allowlists key off groups)
#[test]
fn builtin_tools_are_recorded_under_their_group() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (registry, _toolbox) = builtin_registry(dir.path());
    assert_eq!(
        registry.get_server_tool_names("files-tools"),
        BTreeSet::from([
            "read_file".to_string(),
            "terminal_exec".to_string(),
            "write_file".to_string(),
        ])
    );
    let catalog = registry.get_full_catalog();
    let names: BTreeSet<String> = catalog["files-tools"]
        .iter()
        .filter_map(|entry| entry["name"].as_str().map(str::to_string))
        .collect();
    assert!(names.contains("read_file"));
    for entry in &catalog["files-tools"] {
        assert_eq!(entry["provider"], Value::Null);
        assert!(entry["input_schema"].is_object());
    }
    // Provider index is empty until a credential spec is supplied.
    assert!(registry.get_by_provider("linear").is_empty());
    let _: BTreeMap<String, Vec<Value>> = catalog;
}
