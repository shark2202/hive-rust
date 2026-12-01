//! GAP-04: `metadata.json::worker_profiles[]` entries match the contract.
//!
//! Trace: GAP-04. Contract: `contracts/worker-profile.schema.json`.

use hive_colony::metadata::WorkerProfile;

fn schema() -> serde_json::Value {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../contracts/worker-profile.schema.json"
    );
    let text = std::fs::read_to_string(path).expect("worker-profile schema readable");
    serde_json::from_str(&text).expect("worker-profile schema is JSON")
}

#[test]
fn serialized_profile_fields_match_the_contract() {
    let schema = schema();
    let properties = schema["properties"].as_object().expect("properties object");
    let mut profile = WorkerProfile::new("slack-work");
    profile.task = "task".into();
    profile.skill_name = "skill".into();
    profile
        .integrations
        .insert("slack".into(), serde_json::json!("work"));
    profile.concurrency_hint = Some(2);
    profile.prompt_override = Some("extra".into());
    profile.tool_filter = Some(vec![serde_json::json!("tracker_sql")]);
    profile.browser_profile = "work".into();

    let value = serde_json::to_value(&profile).expect("profile serializes");
    let keys: Vec<&str> = value
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect();
    for key in &keys {
        assert!(
            properties.contains_key(*key),
            "field {key} is not in worker-profile.schema.json"
        );
    }
    for name in properties.keys() {
        assert!(
            keys.contains(&name.as_str()),
            "schema field {name} is not serialized by a full profile"
        );
    }
    assert_eq!(schema["required"], serde_json::json!(["name"]));
}

#[test]
fn optional_fields_are_omitted_when_empty() {
    let profile = WorkerProfile::new("demo");
    let value = serde_json::to_value(&profile).expect("profile serializes");
    let object = value.as_object().expect("object");
    for omitted in [
        "concurrency_hint",
        "prompt_override",
        "tool_filter",
        "browser_profile",
    ] {
        assert!(object.get(omitted).is_none(), "{omitted} should be skipped");
    }
    assert_eq!(object["name"], "demo");
}
