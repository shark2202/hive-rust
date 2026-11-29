//! `/api/discover` directory-scan tests against a real temporary HIVE_HOME.

mod support;

use std::fs;
use std::path::Path;

use hive_home::Home;
use serde_json::json;
use tower::ServiceExt;

use support::{app, get, json as body_json};

fn write(path: impl AsRef<Path>, body: &str) {
    let path = path.as_ref();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("parent dir");
    }
    fs::write(path, body).expect("write file");
}

fn make_home() -> tempfile::TempDir {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = Home::new(temp.path());
    let colony = home.colonies_dir().join("My_Agent");
    write(
        colony.join("worker1.json"),
        r#"{"name":"w1","description":"desc","tools":["a","b"],"goal":{"description":"do it"},"spawned_at":"t1"}"#,
    );
    write(
        colony.join("metadata.json"),
        r#"{"queen_name":"queen","created_at":"2026-01-01T00:00:00+00:00","icon":"crown"}"#,
    );
    write(
        colony.join("workers").join("session_1").join("state.json"),
        r#"{"timestamps":{"updated_at":"2999-01-01T00:00:00"}}"#,
    );
    write(
        colony
            .join("workers")
            .join("session_1")
            .join("workspace")
            .join("runs.jsonl"),
        "{\"run_id\":\"r1\"}\n{\"run_id\":\"r1\"}\n{\"run_id\":\"r2\"}\n",
    );
    fs::create_dir_all(colony.join("queens").join("q1").join("sessions").join("s1"))
        .expect("queen session");

    // Soft-deleted colony stays on disk but is hidden from discovery.
    let deleted = home.colonies_dir().join("Deleted");
    write(deleted.join("worker.json"), r#"{"name":"gone","tools":[]}"#);
    write(deleted.join("metadata.json"), r#"{"deleted":true}"#);

    // A directory with no worker config is not a colony.
    fs::create_dir_all(home.colonies_dir().join("not_a_colony")).expect("plain dir");
    temp
}

#[tokio::test]
async fn discover_scans_colonies_and_reports_worker_shape() {
    let temp = make_home();
    let home = Home::new(temp.path());
    let state = support::GroupState::new(home.clone()).without_frontend();
    let value = body_json(
        app(state)
            .oneshot(get("/api/discover"))
            .await
            .expect("response"),
    )
    .await;

    let agents = value["Your Agents"].as_array().expect("group array");
    assert_eq!(agents.len(), 1, "deleted/non-colony dirs are hidden");
    let entry = &agents[0];
    assert_eq!(entry["name"], json!("My Agent"));
    assert_eq!(entry["description"], json!("desc"));
    assert_eq!(entry["category"], json!("Your Agents"));
    assert_eq!(entry["session_count"], json!(2));
    assert_eq!(entry["run_count"], json!(2));
    assert_eq!(entry["node_count"], json!(1));
    assert_eq!(entry["tool_count"], json!(2));
    assert_eq!(entry["tags"], json!([]));
    assert_eq!(entry["last_active"], json!("2999-01-01T00:00:00"));
    assert_eq!(entry["created_at"], json!("2026-01-01T00:00:00+00:00"));
    assert_eq!(entry["icon"], json!("crown"));
    assert_eq!(entry["is_loaded"], json!(false));

    let expected_path = fs::canonicalize(home.colonies_dir().join("My_Agent"))
        .expect("canonical colony")
        .to_string_lossy()
        .into_owned();
    assert_eq!(entry["path"], json!(expected_path));

    let worker = &entry["workers"][0];
    assert_eq!(worker["name"], json!("w1"));
    assert_eq!(worker["description"], json!("desc"));
    assert_eq!(worker["tool_count"], json!(2));
    assert_eq!(worker["task"], json!("do it"));
    assert_eq!(worker["spawned_at"], json!("t1"));
    assert_eq!(worker["queen_name"], json!("queen"));
    assert_eq!(worker["colony_id"], json!("My_Agent"));
    assert!(
        worker["config_path"]
            .as_str()
            .is_some_and(|path| path.ends_with("worker1.json"))
    );
}

#[tokio::test]
async fn discover_marks_loaded_colonies() {
    let temp = make_home();
    let home = Home::new(temp.path());
    let colony = fs::canonicalize(home.colonies_dir().join("My_Agent")).expect("canonical");
    let state = support::GroupState::new(home)
        .without_frontend()
        .with_loaded_paths(vec![colony]);
    let value = body_json(
        app(state)
            .oneshot(get("/api/discover"))
            .await
            .expect("response"),
    )
    .await;
    assert_eq!(value["Your Agents"][0]["is_loaded"], json!(true));
}

#[tokio::test]
async fn discover_without_colonies_dir_is_empty_object() {
    let temp = tempfile::tempdir().expect("tempdir");
    let state = support::GroupState::new(Home::new(temp.path())).without_frontend();
    let value = body_json(
        app(state)
            .oneshot(get("/api/discover"))
            .await
            .expect("response"),
    )
    .await;
    assert_eq!(value, json!({}));
}

#[tokio::test]
async fn malformed_worker_config_does_not_break_discovery() {
    let temp = tempfile::tempdir().expect("tempdir");
    let home = Home::new(temp.path());
    let colony = home.colonies_dir().join("Broken_One");
    write(colony.join("good.json"), r#"{"name":"ok","tools":["x"]}"#);
    write(colony.join("bad.json"), "{ this is not json");
    write(
        colony.join("odd_goal.json"),
        r#"{"name":"odd","goal":"not-an-object"}"#,
    );
    let state = support::GroupState::new(home).without_frontend();
    let value = body_json(
        app(state)
            .oneshot(get("/api/discover"))
            .await
            .expect("response"),
    )
    .await;
    let agents = value["Your Agents"].as_array().expect("group array");
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0]["name"], json!("Broken One"));
    // `bad.json` is skipped; `odd_goal.json` has a non-object goal and is
    // skipped too (upstream's AttributeError path).
    assert_eq!(agents[0]["workers"].as_array().expect("workers").len(), 1);
    assert_eq!(agents[0]["workers"][0]["name"], json!("ok"));
}
