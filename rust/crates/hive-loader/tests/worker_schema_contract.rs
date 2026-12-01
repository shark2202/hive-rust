//! GAP-04: the worker.json contract loads through the Rust loader.
//!
//! Trace: GAP-04. Contract: `contracts/worker.schema.json`; writer
//! `framework/agents/queen/worker_definition.py::build_meta`.

use std::collections::BTreeSet;

use hive_loader::load_worker_definition;

fn schema() -> serde_json::Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../contracts/worker.schema.json"
    );
    let text = std::fs::read_to_string(path).expect("worker schema readable");
    serde_json::from_str(&text).expect("worker schema is JSON")
}

#[test]
fn build_meta_shape_loads_into_a_worker_definition() {
    let schema = schema();
    let properties: BTreeSet<&String> = schema["properties"]
        .as_object()
        .expect("properties")
        .keys()
        .collect();
    // The fields actually read by the loader must be part of the contract.
    for field in ["name", "description", "system_prompt", "tools", "goal"] {
        assert!(
            properties.contains(&field.to_string()),
            "schema missing {field}"
        );
    }

    let temp = tempfile::tempdir().expect("temp dir");
    let worker = temp.path().join("worker");
    std::fs::create_dir_all(&worker).expect("worker dir");
    let config = serde_json::json!({
        "name": "clone",
        "version": "1.0.0",
        "description": "Worker clone from queen session s1",
        "profile_name": "slack-work",
        "queen_id": "queen_growth",
        "queen_phase": "independent",
        "system_prompt": "WORKER PROMPT\nTask: do it",
        "identity_prompt": "",
        "memory_prompt": "",
        "tools": ["tracker_sql", "report_to_parent"],
        "searchable_tools": [],
        "goal": {
            "description": "Continue the work",
            "success_criteria": [],
            "constraints": []
        },
        "loop_config": {"max_iterations": 3}
    });
    std::fs::write(
        worker.join("worker.json"),
        serde_json::to_string_pretty(&config).expect("json"),
    )
    .expect("write worker.json");

    let definition = load_worker_definition(&worker).expect("worker definition loads");
    assert_eq!(definition.worker_name, "clone");
    assert_eq!(definition.tools, vec!["tracker_sql", "report_to_parent"]);
    assert!(
        definition
            .system_prompt
            .as_deref()
            .is_some_and(|prompt| prompt.contains("Task: do it"))
    );
    assert_eq!(definition.goal.description, "Continue the work");
}
