//! Contract parity: the Rust catalog must match
//! `contracts/integration-tools.json` (generated from the Python sources).
//!
//! Trace: TOOL-01. Criteria C1: every ported action matches name, module,
//! description, parameter names, JSON types, required flags and defaults; and
//! every upstream action of a ported module is present (no silent gaps).

use std::collections::BTreeMap;

use serde_json::{Value, json};

fn contract() -> Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../contracts/integration-tools.json"
    );
    let text = std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("read integration-tools contract: {error}"));
    serde_json::from_str(&text).expect("integration-tools contract is valid JSON")
}

fn contract_actions(contract: &Value) -> BTreeMap<String, Value> {
    contract["tools"]
        .as_array()
        .expect("contract.tools is an array")
        .iter()
        .map(|action| {
            (
                action["name"].as_str().expect("action.name").to_string(),
                action.clone(),
            )
        })
        .collect()
}

#[test]
fn every_ported_action_matches_the_contract() {
    let contract = contract();
    let actions = contract_actions(&contract);
    let catalog = hive_integrations::tools::registry();
    assert!(!catalog.is_empty(), "the catalog is empty");

    for registered in &catalog {
        let definition = &registered.definition;
        let action = actions.get(definition.name).unwrap_or_else(|| {
            panic!(
                "{}::{} is not in contracts/integration-tools.json",
                definition.module, definition.name
            )
        });

        assert_eq!(
            action["module"], definition.module,
            "module mismatch for {}",
            definition.name
        );
        assert_eq!(
            action["description"], definition.description,
            "description mismatch for {}",
            definition.name
        );

        let expected_params = action["params"]
            .as_array()
            .expect("action.params is an array");
        assert_eq!(
            expected_params.len(),
            definition.params.len(),
            "parameter count mismatch for {}",
            definition.name
        );
        for (expected, actual) in expected_params.iter().zip(&definition.params) {
            assert_eq!(
                expected["name"], actual.name,
                "param name for {}",
                definition.name
            );
            assert_eq!(
                expected["type"], actual.json_type,
                "param type for {}",
                definition.name
            );
            assert_eq!(
                expected["required"], actual.required,
                "required flag for {}",
                definition.name
            );
            let expected_default = &expected["default"];
            let actual_default = actual
                .default
                .as_ref()
                .map_or(Value::Null, |value| value.clone());
            assert_eq!(
                *expected_default, actual_default,
                "default value for {}",
                definition.name
            );
        }
    }
}

#[test]
fn every_action_of_a_ported_module_is_implemented() {
    let contract = contract();
    let catalog = hive_integrations::tools::registry();
    let ported: Vec<&str> = hive_integrations::tools::PORTED_MODULES.to_vec();

    for action in contract["tools"].as_array().expect("contract.tools") {
        let module = action["module"].as_str().expect("action.module");
        if !ported.contains(&module) {
            continue;
        }
        let name = action["name"].as_str().expect("action.name");
        assert!(
            catalog
                .iter()
                .any(|registered| registered.definition.name == name),
            "ported module {module} is missing action {name}"
        );
    }
}

#[test]
fn catalog_definitions_expose_fastmcp_schema_shape() {
    let catalog = hive_integrations::tools::registry();
    let time = catalog
        .iter()
        .find(|registered| registered.definition.name == "get_current_time")
        .expect("get_current_time is registered");
    let schema = time.definition.input_schema();
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["properties"]["timezone"]["type"], "string");
    assert_eq!(schema["properties"]["timezone"]["default"], json!("UTC"));
    // Optional parameters are not listed as required.
    assert!(schema.get("required").is_none());
}

#[test]
fn registry_names_are_unique() {
    let catalog = hive_integrations::tools::registry();
    let mut seen = std::collections::BTreeSet::new();
    for registered in &catalog {
        assert!(
            seen.insert(registered.definition.name),
            "duplicate tool name: {}",
            registered.definition.name
        );
    }
}
