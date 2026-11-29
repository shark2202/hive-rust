//! Contract parity for the builtin tool definitions.
//!
//! Parity: `contracts/tool-definitions.json` records the Python runtime's
//! verbatim `name` / `description` / `input_schema` for each tool. The model
//! schema this crate emits must match on name, description, required list and
//! every non-context property (context params are injected by the host and
//! stripped before the model sees them — ADR-003).

use std::collections::BTreeSet;
use std::path::PathBuf;

use hive_tools::builtin;
use hive_tools::tool::CONTEXT_PARAMS;
use serde_json::Value;

fn contract() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../contracts/tool-definitions.json");
    let data =
        std::fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_slice(&data).expect("tool-definitions.json is valid JSON")
}

fn entry<'a>(contract: &'a Value, name: &str) -> &'a Value {
    contract["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .find(|tool| tool["name"] == name)
        .unwrap_or_else(|| panic!("{name} missing from the contract"))
}

fn non_context(names: impl IntoIterator<Item = Value>) -> BTreeSet<String> {
    names
        .into_iter()
        .filter_map(|value| value.as_str().map(str::to_string))
        .filter(|name| !CONTEXT_PARAMS.contains(&name.as_str()))
        .collect()
}

// Parity: framework/tools/harness_tools.py + contracts/tool-definitions.json
#[test]
fn builtin_definitions_match_the_contract() {
    let contract = contract();
    let models = builtin::model_definitions();
    assert_eq!(models.len(), 3);

    for model in models {
        let expected = entry(&contract, &model.name);
        assert_eq!(
            model.description, expected["description"],
            "{} description drifted from the Python contract",
            model.name
        );

        let expected_required = non_context(
            expected["input_schema"]["required"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
        );
        let actual_required = non_context(
            model.input_schema()["required"]
                .as_array()
                .cloned()
                .unwrap_or_default(),
        );
        assert_eq!(
            actual_required, expected_required,
            "{} required list drifted",
            model.name
        );

        let expected_properties: BTreeSet<String> = expected["input_schema"]["properties"]
            .as_object()
            .expect("properties")
            .keys()
            .filter(|name| !CONTEXT_PARAMS.contains(&name.as_str()))
            .cloned()
            .collect();
        let actual_properties: BTreeSet<String> = model.input_schema()["properties"]
            .as_object()
            .expect("properties")
            .keys()
            .cloned()
            .collect();
        assert_eq!(
            actual_properties, expected_properties,
            "{} property set drifted from the Python contract",
            model.name
        );
    }
}

// Parity: ToolRegistry._convert_mcp_tool_to_framework_tool
#[test]
fn model_schemas_never_expose_context_params() {
    for model in builtin::model_definitions() {
        let properties = model.input_schema()["properties"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        for context in CONTEXT_PARAMS {
            assert!(
                !properties.contains_key(*context),
                "{} leaked context param {context}",
                model.name
            );
        }
    }
    // The raw declarations still advertise session_cwd so the host injects it.
    for tool in builtin::definitions() {
        if tool.name == "read_file" || tool.name == "terminal_exec" {
            assert!(
                tool.input_schema()["properties"]
                    .get("session_cwd")
                    .is_some()
            );
        }
    }
}

// Parity: core/tests/test_tool_registry.py::test_convert_mcp_tool_strips_context_params
#[test]
fn terminal_exec_schema_keeps_the_documented_defaults() {
    let contract = contract();
    let expected = entry(&contract, "terminal_exec");
    let model = builtin::model_definitions()
        .into_iter()
        .find(|tool| tool.name == "terminal_exec")
        .expect("terminal_exec");
    for key in ["timeout_sec", "auto_background_after_sec", "max_output_kb"] {
        assert_eq!(
            model.input_schema()["properties"][key]["default"],
            expected["input_schema"]["properties"][key]["default"],
            "{key} default drifted"
        );
    }
}
