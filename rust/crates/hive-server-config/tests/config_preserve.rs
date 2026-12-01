//! MIG-02: `mutate_config` is a read-modify-write of the whole map, so keys the
//! server does not know about survive a save.

use hive_home::Home;
use hive_server_config::GroupState;

#[test]
fn unknown_configuration_keys_survive_a_save() {
    let temp = tempfile::tempdir().expect("temp dir");
    let home = Home::new(temp.path().join(".hive"));
    std::fs::create_dir_all(&home.root).expect("home");
    let path = home.configuration_file();
    std::fs::write(
        &path,
        "{\n  \"model\": \"before\",\n  \"future_key\": {\"nested\": [1, 2, 3]}\n}\n",
    )
    .expect("seed config");

    let state = GroupState::new(home.clone());
    state
        .mutate_config(|config| {
            config.insert("model".into(), serde_json::json!("after"));
            Ok(())
        })
        .expect("mutate");

    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
    assert_eq!(saved["model"], "after");
    assert_eq!(saved["future_key"]["nested"], serde_json::json!([1, 2, 3]));
}
