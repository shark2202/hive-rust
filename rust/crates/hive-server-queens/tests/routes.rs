//! Router-level parity tests for the queen/colony/worker/agent/task/MCP/
//! skill/memory/prompt groups.
//!
//! Requests are driven in-process with `tower::ServiceExt::oneshot`; no
//! sockets, no public network (R-020). Every assertion is on an observable
//! boundary: status code, JSON shape and the on-disk state upstream writes.

use std::fs;
use std::path::{Path, PathBuf};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header};
use hive_home::Home;
use hive_server_queens::GroupState;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

fn home(dir: &TempDir) -> Home {
    Home::new(dir.path().join("hive"))
}

fn state(dir: &TempDir) -> GroupState {
    GroupState::new(home(dir))
}

fn app(state: GroupState) -> Router {
    hive_server_queens::router().with_state(state)
}

async fn call(app: &Router, method: Method, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    let payload = match body {
        Some(value) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(builder.body(payload).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

async fn get(app: &Router, uri: &str) -> (StatusCode, Value) {
    call(app, Method::GET, uri, None).await
}

async fn post(app: &Router, uri: &str, body: Value) -> (StatusCode, Value) {
    call(app, Method::POST, uri, Some(body)).await
}

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn write_json(path: &Path, value: &Value) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}

// ---------------------------------------------------------------------------
// Prompts
// ---------------------------------------------------------------------------

#[tokio::test]
async fn prompts_crud_matches_upstream_envelope() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(state(&dir));

    let (status, created) = post(
        &app,
        "/api/prompts",
        json!({"title": " Hello ", "content": " Body ", "tags": ["A", "a", "B"]}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["title"], "Hello");
    assert_eq!(created["content"], "Body");
    assert_eq!(created["category"], "custom");
    assert_eq!(created["tags"], json!(["a", "b"]));
    assert_eq!(created["skills"], json!([]));
    assert_eq!(created["custom"], true);
    let prompt_id = created["id"].as_str().unwrap().to_string();
    assert!(prompt_id.starts_with("custom_"));

    let (status, listed) = get(&app, "/api/prompts").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["prompts"].as_array().unwrap().len(), 1);

    let (status, updated) = call(
        &app,
        Method::PATCH,
        &format!("/api/prompts/{prompt_id}"),
        Some(json!({"title": "New", "category": ""})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["title"], "New");
    assert_eq!(updated["category"], "custom");

    let (status, error) = call(
        &app,
        Method::PATCH,
        &format!("/api/prompts/{prompt_id}"),
        Some(json!({"title": "  "})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"], "Title cannot be empty");

    let (status, deleted) = call(
        &app,
        Method::DELETE,
        &format!("/api/prompts/{prompt_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(deleted["deleted"], prompt_id);

    let (status, missing) = call(
        &app,
        Method::DELETE,
        &format!("/api/prompts/{prompt_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"], "Prompt not found");
}

#[tokio::test]
async fn prompts_reject_bad_json_and_missing_fields() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(state(&dir));

    let (status, value) = call(&app, Method::POST, "/api/prompts", Some(json!(null))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"], "Invalid JSON body");

    let (status, value) = post(&app, "/api/prompts", json!({"title": "only"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"], "Title and content are required");

    let (status, value) = post(&app, "/api/prompts", json!({"content": "only"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"], "Title and content are required");
}

#[tokio::test]
async fn prompts_preserve_non_ascii() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(state(&dir));
    let (status, created) = post(
        &app,
        "/api/prompts",
        json!({"title": "你好", "content": "世界 🌍", "tags": ["标签"]}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["title"], "你好");
    assert_eq!(created["content"], "世界 🌍");
    assert_eq!(created["tags"], json!(["标签"]));

    let (_, listed) = get(&app, "/api/prompts").await;
    assert_eq!(listed["prompts"][0]["content"], "世界 🌍");
}

// ---------------------------------------------------------------------------
// Tasks
// ---------------------------------------------------------------------------

#[tokio::test]
async fn tasks_snapshot_clear_and_unarchive() {
    let dir = tempfile::tempdir().unwrap();
    let store = hive_tasks::TaskStore::from_home(&home(&dir));
    let record = store
        .create_task("s1", hive_tasks::NewTask::new("Alpha"))
        .unwrap();
    let id = record.id;

    let app = app(state(&dir));
    let (status, listed) = get(&app, "/api/sessions/s1/tasks").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["session_id"], "s1");
    assert_eq!(listed["role"], "session");
    assert_eq!(listed["meta"]["role"], "session");
    assert_eq!(listed["tasks"][0]["id"], id);
    assert_eq!(listed["tasks"][0]["subject"], "Alpha");
    assert_eq!(listed["tasks"][0]["status"], "pending");

    store
        .update_task(
            "s1",
            id,
            &hive_tasks::UpdateTaskOptions {
                status: Some(hive_tasks::TaskStatus::parse("completed").unwrap()),
                ..hive_tasks::UpdateTaskOptions::default()
            },
        )
        .unwrap();
    let (status, archived) = post(&app, "/api/sessions/s1/tasks/clear-completed", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(archived["archived"], json!([id]));

    let (_, listed) = get(&app, "/api/sessions/s1/tasks").await;
    assert_eq!(listed["tasks"][0]["status"], "archived");

    let (status, restored) = post(
        &app,
        "/api/sessions/s1/tasks/unarchive",
        json!({"task_ids": [id]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(restored["restored"], json!([id]));
    let (_, listed) = get(&app, "/api/sessions/s1/tasks").await;
    assert_eq!(listed["tasks"][0]["status"], "completed");
}

#[tokio::test]
async fn tasks_not_found_shape_and_validation() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(state(&dir));

    let (status, value) = get(&app, "/api/sessions/missing/tasks").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["session_id"], "missing");
    assert_eq!(value["tasks"], json!([]));
    assert_eq!(value["error"], "Task list for session 'missing' not found");

    let (status, value) = post(
        &app,
        "/api/sessions/missing/tasks/unarchive",
        json!({"task_ids": "nope"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"], "task_ids must be a list of integers");

    // Traversal in the session id is refused before any filesystem join.
    let (status, value) = get(&app, "/api/sessions/..%2Fetc/tasks").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"], "Invalid session_id");
}

// ---------------------------------------------------------------------------
// Memories
// ---------------------------------------------------------------------------

#[tokio::test]
async fn memories_list_read_update_delete_history_restore() {
    let dir = tempfile::tempdir().unwrap();
    let home = home(&dir);
    let base = home.memories_dir();
    let document =
        hive_memory::memory::build_memory_document("Alpha", "first memory", "profile", "body text");
    write(&base.join("global").join("alpha.md"), &document);

    let app = app(state(&dir));
    let (status, listed) = get(&app, "/api/memories").await;
    assert_eq!(status, StatusCode::OK);
    let entries = listed["memories"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["path"], "global/alpha.md");
    assert_eq!(entries[0]["filename"], "alpha.md");
    assert_eq!(entries[0]["name"], "Alpha");
    assert_eq!(entries[0]["type"], "profile");
    assert_eq!(entries[0]["scope"], "global");
    assert_eq!(entries[0]["scope_name"], "");

    let (status, fetched) = get(&app, "/api/memories/file?path=global/alpha.md").await;
    assert_eq!(status, StatusCode::OK);
    assert!(fetched["content"].as_str().unwrap().contains("body text"));

    let new_content =
        "---\nname: Alpha\ndescription: first memory\ntype: profile\n---\n\nnew body\n";
    let (status, updated) = call(
        &app,
        Method::PUT,
        "/api/memories/file?path=global/alpha.md",
        Some(json!({"content": new_content})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // The owner write stamps author/learned/confirmed frontmatter on top of
    // the supplied body (upstream `memory_log.write`), so compare content.
    let written = updated["content"].as_str().unwrap();
    assert!(written.contains("new body"));
    assert!(written.contains("author: owner"));

    let (status, history) = get(&app, "/api/memories/history?path=global/alpha.md").await;
    assert_eq!(status, StatusCode::OK);
    let changes = history["changes"].as_array().unwrap();
    assert!(!changes.is_empty());
    assert_eq!(changes[0]["n"], 0);
    assert!(changes[0].get("at").is_some());

    let (status, deleted) = call(
        &app,
        Method::DELETE,
        "/api/memories/file?path=global/alpha.md",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(deleted["deleted"], "global/alpha.md");
    assert!(!base.join("global").join("alpha.md").exists());

    let (status, retired) = get(&app, "/api/memories/retired").await;
    assert_eq!(status, StatusCode::OK);
    let retired_entries = retired["retired"].as_array().unwrap();
    assert_eq!(retired_entries[0]["path"], "global/alpha.md");
    assert_eq!(retired_entries[0]["filename"], "alpha.md");
    assert_eq!(retired_entries[0]["scope"], "global");

    let (_, history) = get(&app, "/api/memories/history?path=global/alpha.md").await;
    let changes = history["changes"].as_array().unwrap();
    let last_n = changes.last().unwrap()["n"].as_u64().unwrap();

    let (status, restored) = post(
        &app,
        "/api/memories/restore?path=global/alpha.md",
        json!({"n": last_n}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // Restoring the retirement brings back what it said before it was retired.
    assert!(restored["content"].as_str().unwrap().contains("new body"));
    assert!(base.join("global").join("alpha.md").is_file());
}

#[tokio::test]
async fn memories_create_is_idempotent_and_validates() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(state(&dir));

    let (status, created) = post(
        &app,
        "/api/memories/file?path=agents/queens/q1/note.md",
        json!({"name": "Note", "body": "seed"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(created["created"], true);
    assert_eq!(created["path"], "agents/queens/q1/note.md");

    let (status, again) = post(
        &app,
        "/api/memories/file?path=agents/queens/q1/note.md",
        json!({"name": "Note", "body": "other"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["created"], false);

    let (status, value) = post(
        &app,
        "/api/memories/file?path=global/bad.md",
        json!({"name": "  ", "body": "x"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"], "name must be a non-empty string");
}

#[tokio::test]
async fn memories_reject_traversal_and_non_markdown() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(state(&dir));
    for path in [
        "..%2Fescape.md",
        "%2Fetc%2Fpasswd.md",
        "global%2F..%2Fescape.md",
        "global%2Fnote.txt",
        ".",
    ] {
        let (status, value) = get(&app, &format!("/api/memories/file?path={path}")).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "path {path}");
        assert_eq!(value["error"], "Invalid path", "path {path}");
    }
}

#[tokio::test]
async fn memories_accept_non_ascii_paths() {
    let dir = tempfile::tempdir().unwrap();
    let home = home(&dir);
    write(
        &home.memories_dir().join("global").join("记忆.md"),
        "---\nname: 记忆\ntype: profile\n---\n\n内容\n",
    );
    let app = app(state(&dir));
    let (status, fetched) = get(
        &app,
        "/api/memories/file?path=global%2F%E8%AE%B0%E5%BF%86.md",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["name"], "记忆");
    assert!(fetched["content"].as_str().unwrap().contains("内容"));
}

// ---------------------------------------------------------------------------
// MCP
// ---------------------------------------------------------------------------

#[tokio::test]
async fn mcp_registry_crud_and_summary_shape() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(state(&dir));

    let (status, listed) = get(&app, "/api/mcp/servers").await;
    assert_eq!(status, StatusCode::OK);
    let servers = listed["servers"].as_array().unwrap();
    assert_eq!(servers.len(), 5, "five harness groups");
    assert_eq!(servers[0]["source"], "built-in");
    assert_eq!(servers[0]["transport"], "harness");
    assert_eq!(servers[0]["removable"], false);
    assert!(
        servers
            .iter()
            .any(|server| server["name"] == "terminal-tools")
    );

    let (status, added) = post(
        &app,
        "/api/mcp/servers",
        json!({"name": "demo", "transport": "stdio", "command": "/bin/echo", "args": ["hi"]}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(added["server"]["name"], "demo");
    assert_eq!(added["server"]["source"], "local");
    assert_eq!(added["server"]["mode"], "tools");
    assert_eq!(
        added["hint"],
        "Start a new queen session to use this server's tools."
    );

    let (status, conflict) = post(
        &app,
        "/api/mcp/servers",
        json!({"name": "demo", "transport": "stdio", "command": "/bin/echo"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(conflict["code"], "MCP_INSTALL_FAILED");

    let (status, enabled) = post(&app, "/api/mcp/servers/demo/enable", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(enabled["enabled"], true);
    let (status, disabled) = post(&app, "/api/mcp/servers/demo/disable", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(disabled["enabled"], false);

    let (status, mode) = post(&app, "/api/mcp/servers/demo/mode", json!({"mode": "cli"})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(mode["mode"], "cli");
    let (status, error) = post(&app, "/api/mcp/servers/demo/mode", json!({"mode": "nope"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"], "'mode' must be one of ['cli', 'tools']");

    let (status, removed) = call(&app, Method::DELETE, "/api/mcp/servers/demo", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(removed["removed"], "demo");
    let (status, missing) = call(&app, Method::DELETE, "/api/mcp/servers/demo", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"], "Server 'demo' not installed");
}

#[tokio::test]
async fn mcp_validation_and_health_errors() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(state(&dir));

    let (status, value) = post(&app, "/api/mcp/servers", json!({"transport": "stdio"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"], "'name' is required");

    let (status, value) = post(
        &app,
        "/api/mcp/servers",
        json!({"name": "x", "transport": "carrier-pigeon"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        value["error"],
        "'transport' must be one of ['http', 'sse', 'stdio', 'unix']"
    );

    // Built-in rows are not in the registry, so removing one is "not installed".
    let (status, value) = call(
        &app,
        Method::DELETE,
        "/api/mcp/servers/terminal-tools",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["error"], "Server 'terminal-tools' not installed");

    let (status, value) = post(&app, "/api/mcp/servers/nope/health", json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["code"], "MCP_HEALTH_FAILED");
    assert_eq!(value["what"], "Cannot health-check server 'nope'");
}

// ---------------------------------------------------------------------------
// Queens
// ---------------------------------------------------------------------------

fn growth_profile() -> hive_queen::QueenProfile {
    hive_queen::QueenProfile {
        name: "Alice".to_string(),
        title: "Head of Growth".to_string(),
        core_traits: "Grows things".to_string(),
        skills: "Growth".to_string(),
        hidden_background: Some(hive_queen::HiddenBackground {
            past_wound: Some("wound".to_string()),
            deep_motive: Some("motive".to_string()),
            behavioral_mapping: Some("mapping".to_string()),
        }),
        psychological_profile: Some(hive_queen::PsychologicalProfile {
            social_masks: Some("mask".to_string()),
            anti_stereotype: Some("anti".to_string()),
        }),
        world_lore: Some(hive_queen::WorldLore {
            habitat: Some("habitat".to_string()),
            lexicon: Some("lexicon".to_string()),
        }),
        portrait: Some(hive_queen::Portrait {
            cut: Some("cut".to_string()),
            ..hive_queen::Portrait::default()
        }),
        ..hive_queen::QueenProfile::default()
    }
}

fn queen_state(dir: &TempDir) -> GroupState {
    GroupState::new(home(dir)).with_defaults(hive_queen::DefaultQueens::from_profiles([(
        "queen_growth".to_string(),
        growth_profile(),
    )]))
}

#[tokio::test]
async fn queen_catalog_and_profile_transform() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(queen_state(&dir));

    let (status, listed) = get(&app, "/api/queen/profiles").await;
    assert_eq!(status, StatusCode::OK);
    let queens = listed["queens"].as_array().unwrap();
    assert_eq!(queens.len(), 1);
    assert_eq!(queens[0]["id"], "queen_growth");
    assert_eq!(queens[0]["name"], "Alice");
    assert_eq!(queens[0]["title"], "Head of Growth");
    assert_eq!(queens[0]["has_avatar"], false);
    assert!(!queens[0].as_object().unwrap().contains_key("custom"));

    let (status, profile) = get(&app, "/api/queen/queen_growth/profile").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(profile["id"], "queen_growth");
    assert_eq!(profile["has_avatar"], false);
    assert_eq!(profile["name"], "Alice");
    assert_eq!(profile["summary"], "Grows things\n\nanti");
    assert_eq!(profile["skills"], "Growth");
    assert_eq!(profile["experience"][0]["role"], "Head of Growth");
    assert_eq!(
        profile["experience"][0]["details"],
        json!(["Background: wound", "Drive: motive", "Approach: mapping"])
    );
    assert_eq!(profile["signature_achievement"], "habitat. lexicon");
    assert_eq!(profile["portrait"]["cut"], "cut");
    // The lazy materialization wrote the profile next to the catalog.
    assert!(home(&dir).queen_profile_path("queen_growth").is_file());

    let (status, patched) = call(
        &app,
        Method::PATCH,
        "/api/queen/queen_growth/profile",
        Some(json!({"summary": "New traits", "signature_achievement": "new habitat"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // Summary is always core_traits + anti_stereotype joined by a blank line.
    assert_eq!(patched["summary"], "New traits\n\nanti");
    assert_eq!(patched["signature_achievement"], "new habitat. lexicon");

    let (status, persona) = get(&app, "/api/queen/queen_growth/persona").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(persona["queen_id"], "queen_growth");
    assert_eq!(persona["persona"]["name"], "Alice");
    assert_eq!(
        persona["persona"]["hidden_background"]["past_wound"],
        "wound"
    );

    let (status, persona) = call(
        &app,
        Method::PUT,
        "/api/queen/queen_growth/persona",
        Some(json!({"persona": {
            "name": "Alicia",
            "title": "Head",
            "core_traits": "Traits",
            "hidden_background": null,
            "behavior_triggers": [{"trigger": "t", "reaction": "r"}],
        }})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(persona["persona"]["name"], "Alicia");
    assert_eq!(persona["persona"]["core_traits"], "Traits");
    assert!(
        !persona["persona"]
            .as_object()
            .unwrap()
            .contains_key("hidden_background")
    );
    assert_eq!(persona["persona"]["behavior_triggers"][0]["trigger"], "t");

    let (status, error) = call(
        &app,
        Method::PUT,
        "/api/queen/queen_growth/persona",
        Some(json!({"persona": {"unknown": "x"}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"], "Unknown persona field 'unknown'");
}

#[tokio::test]
async fn queen_create_remove_restore_and_traversal() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(queen_state(&dir));

    let (status, created) = post(
        &app,
        "/api/queen/create",
        json!({"name": "Carol", "title": "Advisor", "persona": "advises"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["queen"]["id"], "queen_carol");
    assert_eq!(created["queen"]["name"], "Carol");
    assert_eq!(created["queen"]["custom"], true);

    let (status, conflict) = post(&app, "/api/queen/create", json!({"name": "Carol"})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(conflict["error"], "queen id already exists: queen_carol");

    let (status, removed) = post(&app, "/api/queen/queen_carol/remove", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(removed["removed"], true);
    let (_, listed) = get(&app, "/api/queen/profiles").await;
    assert!(
        !listed["queens"]
            .as_array()
            .unwrap()
            .iter()
            .any(|queen| queen["id"] == "queen_carol")
    );
    let (_, removed_list) = get(&app, "/api/queen/removed").await;
    assert_eq!(removed_list["queens"][0]["id"], "queen_carol");

    let (status, restored) = post(&app, "/api/queen/queen_carol/restore", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(restored["removed"], false);

    let (status, error) = get(&app, "/api/queen/..%2Fetc/profile").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"], "Invalid queen_id");

    let (status, error) = get(&app, "/api/queen/unknown00/profile").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["error"], "Queen 'unknown00' not found");
}

#[tokio::test]
async fn queen_create_non_ascii_name_gets_stable_slug() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(state(&dir));
    let (status, created) = post(&app, "/api/queen/create", json!({"name": "增长女王"})).await;
    assert_eq!(status, StatusCode::CREATED);
    let id = created["queen"]["id"].as_str().unwrap();
    assert!(id.starts_with("queen_custom_"), "id was {id}");
    assert_eq!(created["queen"]["name"], "增长女王");
}

#[tokio::test]
async fn queen_overview_llm_avatar_and_runtime_stubs() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(queen_state(&dir));

    let (status, overview) = get(&app, "/api/queen/queen_growth/overview").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(overview["memory"]["count"], 0);
    assert_eq!(overview["memory"]["limit"], 200);
    assert_eq!(overview["sessions"]["count"], 0);
    assert_eq!(overview["sessions"]["first"], Value::Null);
    assert_eq!(overview["sessions"]["last_active"], Value::Null);

    let (status, llm) = get(&app, "/api/queen/queen_growth/llm").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(llm["section"], Value::Null);
    assert!(llm["default_model"].is_string());

    let (status, deleted) =
        call(&app, Method::DELETE, "/api/queen/queen_growth/avatar", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(deleted["has_avatar"], false);
    let (status, missing) = get(&app, "/api/queen/queen_growth/avatar").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"], "No avatar found");

    for (method, uri) in [
        (Method::POST, "/api/queen/queen_growth/session"),
        (Method::POST, "/api/queen/queen_growth/session/select"),
        (Method::POST, "/api/queen/queen_growth/session/new"),
        (Method::GET, "/api/queen/queen_growth/soul"),
        (Method::GET, "/api/queen/queen_growth/tools"),
    ] {
        let (status, value) = call(&app, method, uri, Some(json!({}))).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
        assert!(value["error"].is_string(), "{uri}");
    }
}

#[tokio::test]
async fn queen_avatar_upload_get_and_type_check() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(queen_state(&dir));
    // Materialize the profile first.
    let _ = get(&app, "/api/queen/queen_growth/profile").await;

    let boundary = "TESTBOUNDARY";
    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"avatar\"; filename=\"a.png\"\r\nContent-Type: image/png\r\n\r\nPNGDATA\r\n--{boundary}--\r\n"
    );
    let request = Request::builder()
        .method(Method::POST)
        .uri("/api/queen/queen_growth/avatar")
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(value["has_avatar"], true);
    assert_eq!(value["avatar_url"], "/api/queen/queen_growth/avatar");
    assert!(
        home(&dir)
            .queen_dir("queen_growth")
            .join("avatar.png")
            .is_file()
    );

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(Method::GET)
                .uri("/api/queen/queen_growth/avatar")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok()),
        Some("image/png")
    );

    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"avatar\"; filename=\"a.gif\"\r\nContent-Type: image/gif\r\n\r\nGIF\r\n--{boundary}--\r\n"
    );
    let response = app
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri("/api/queen/queen_growth/avatar")
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

// ---------------------------------------------------------------------------
// Colonies
// ---------------------------------------------------------------------------

fn colony(state: &GroupState, name: &str, metadata: Value) -> PathBuf {
    let dir = state.home().colony_dir(name);
    fs::create_dir_all(&dir).unwrap();
    write_json(&dir.join("metadata.json"), &metadata);
    dir
}

#[tokio::test]
async fn colony_tools_index_and_worker_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let shared = state(&dir);
    colony(
        &shared,
        "demo",
        json!({"name": "demo", "queen_name": "queen_growth", "created_at": 12.5}),
    );
    let app = app(shared.clone());

    let (status, index) = get(&app, "/api/colonies/tools-index").await;
    assert_eq!(status, StatusCode::OK);
    let colonies = index["colonies"].as_array().unwrap();
    assert_eq!(colonies.len(), 1);
    assert_eq!(colonies[0]["name"], "demo");
    assert_eq!(colonies[0]["queen_name"], "queen_growth");
    assert_eq!(colonies[0]["created_at"], 12.5);
    assert_eq!(colonies[0]["has_allowlist"], false);
    assert_eq!(colonies[0]["enabled_count"], Value::Null);

    // The legacy metadata allowlist migrates into tools.json on first read.
    colony(
        &shared,
        "legacy",
        json!({"name": "legacy", "enabled_mcp_tools": ["pdf_read"]}),
    );
    let (_, index) = get(&app, "/api/colonies/tools-index").await;
    let legacy = index["colonies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "legacy")
        .unwrap();
    assert_eq!(legacy["has_allowlist"], true);
    assert_eq!(legacy["enabled_count"], 1);
    assert!(
        shared
            .home()
            .colony_dir("legacy")
            .join("tools.json")
            .is_file()
    );

    let (status, profiles) = get(&app, "/api/colonies/demo/worker_profiles").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(profiles["worker_profiles"][0]["name"], "default");

    let (status, upserted) = post(
        &app,
        "/api/colonies/demo/worker_profiles",
        json!({"name": "slack-work", "task": "t", "integrations": {"slack": "work"}}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let names: Vec<&str> = upserted["worker_profiles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|profile| profile["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["default", "slack-work"]);

    let (status, error) = post(
        &app,
        "/api/colonies/demo/worker_profiles",
        json!({"name": "Bad Name"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("profile name must be")
    );

    let (status, deleted) = call(
        &app,
        Method::DELETE,
        "/api/colonies/demo/worker_profiles/slack-work",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(deleted["deleted"], true);
    let (status, error) = call(
        &app,
        Method::DELETE,
        "/api/colonies/demo/worker_profiles/default",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"], "cannot delete the default worker profile");

    let (status, missing) = get(&app, "/api/colonies/nope/worker_profiles").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"], "colony 'nope' not found");
    let (status, error) = get(&app, "/api/colonies/Bad/worker_profiles").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"], "colony name must match [a-z0-9_]+");
}

#[tokio::test]
async fn colony_rename_delete_and_scaffold() {
    let dir = tempfile::tempdir().unwrap();
    let shared = state(&dir);
    colony(&shared, "demo", json!({"name": "demo"}));
    fs::create_dir_all(shared.home().root.join("agents").join("demo")).unwrap();
    let app = app(shared.clone());

    let (status, renamed) = post(
        &app,
        "/api/colonies/demo/rename",
        json!({"new_name": "renamed"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(renamed["renamed"], true);
    assert!(shared.home().colony_dir("renamed").is_dir());
    assert!(shared.home().root.join("agents").join("renamed").is_dir());

    let (status, scaffolded) = post(
        &app,
        "/api/colonies/fresh/scaffold",
        json!({"queen_name": "queen_growth"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(scaffolded["scaffolded"], true);
    let fresh = shared.home().colony_dir("fresh");
    let metadata: Value =
        serde_json::from_slice(&fs::read(fresh.join("metadata.json")).unwrap()).unwrap();
    assert_eq!(metadata["scaffolded"], true);
    assert_eq!(metadata["queen_name"], "queen_growth");
    let worker: Value =
        serde_json::from_slice(&fs::read(fresh.join("worker.json")).unwrap()).unwrap();
    assert_eq!(worker["name"], "Fresh");

    let (status, soft) = call(&app, Method::DELETE, "/api/colonies/renamed", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(soft["purged"], false);
    let metadata: Value = serde_json::from_slice(
        &fs::read(shared.home().colony_dir("renamed").join("metadata.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(metadata["deleted"], true);

    let (status, purged) = call(&app, Method::DELETE, "/api/colonies/fresh?purge=true", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(purged["purged"], true);
    assert!(!shared.home().colony_dir("fresh").exists());

    let (status, missing) = call(&app, Method::DELETE, "/api/colonies/absent", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(missing["deleted"], "absent");
}

#[tokio::test]
async fn colony_sessions_and_runtime_stubs() {
    let dir = tempfile::tempdir().unwrap();
    let shared = state(&dir);
    colony(&shared, "demo", json!({"name": "demo"}));
    let session_dir = shared
        .home()
        .colony_queens_dir("demo")
        .join("queen_growth")
        .join("sessions")
        .join("session_20260101_000000_aaaaaaaa");
    write(
        &session_dir.join("meta.json"),
        &json!({"agent_name": "demo"}).to_string(),
    );
    write_json(
        &session_dir
            .join("conversations")
            .join("parts")
            .join("0000000000.json"),
        &json!({"role": "user", "content": "hello", "seq": 0, "created_at": 1.0}),
    );
    let app = app(shared.clone());

    let (status, active) = get(&app, "/api/colonies/demo/active-session").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        active["session"]["session_id"],
        "session_20260101_000000_aaaaaaaa"
    );
    assert_eq!(active["session"]["has_messages"], true);

    let (status, sessions) = get(&app, "/api/colonies/demo/sessions").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(sessions["sessions"].as_array().unwrap().len(), 1);

    let (status, empty) = get(&app, "/api/colonies/empty/active-session").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(empty["session"], Value::Null);

    let (status, tables) = call(&app, Method::GET, "/api/colonies/demo/data/tables", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(tables["tables"], json!([]));

    for uri in ["/api/colonies/import/status/u1", "/api/colony/demo/tools"] {
        let (status, value) = call(&app, Method::GET, uri, None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
        assert!(value["error"].is_string(), "{uri}");
    }
    let (status, value) = post(&app, "/api/colonies/demo/reveal", json!({})).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(value["error"].is_string());

    let (status, _) = post(
        &app,
        "/api/colonies/demo/rename",
        json!({"new_name": "BAD"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// ---------------------------------------------------------------------------
// Workers
// ---------------------------------------------------------------------------

fn worker_fixture(state: &GroupState) -> PathBuf {
    let worker_dir = state.home().colony_workers_dir("demo").join("worker_1");
    write_json(
        &worker_dir.join("meta.json"),
        &json!({
            "task": "Do the thing",
            "spawned_at": 10.0,
            "queen_session_id": "session_1",
            "profile_name": "default",
            "batch_id": "batch-1",
            "batch_index": 2,
            "batch_size": 3,
            "worker_seq": 4,
            "goal": "Ship it",
        }),
    );
    write_json(
        &worker_dir.join("result.json"),
        &json!({"status": "completed", "summary": "done"}),
    );
    write_json(
        &worker_dir
            .join("conversations")
            .join("parts")
            .join("0000000000.json"),
        &json!({"role": "user", "content": "hello"}),
    );
    write_json(
        &worker_dir
            .join("conversations")
            .join("parts")
            .join("0000000001.json"),
        &json!({"role": "user", "content": "real task"}),
    );
    worker_dir
}

fn worker_session(state: &GroupState) {
    fs::create_dir_all(
        state
            .home()
            .colony_queens_dir("demo")
            .join("queen_growth")
            .join("sessions")
            .join("session_1"),
    )
    .unwrap();
}

#[tokio::test]
async fn worker_read_and_conversation_from_disk() {
    let dir = tempfile::tempdir().unwrap();
    let shared = state(&dir);
    colony(&shared, "demo", json!({"name": "demo"}));
    worker_session(&shared);
    worker_fixture(&shared);
    let app = app(shared.clone());

    let (status, worker) = get(&app, "/api/sessions/session_1/workers/worker_1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(worker["worker"]["worker_id"], "worker_1");
    assert_eq!(worker["worker"]["status"], "historical");
    assert_eq!(worker["worker"]["task"], "Do the thing");
    assert_eq!(worker["worker"]["goal"], "Ship it");
    assert_eq!(worker["worker"]["batch"]["batch_id"], "batch-1");
    assert_eq!(worker["worker"]["batch"]["batch_index"], 2);
    assert_eq!(worker["worker"]["result"]["status"], "completed");
    assert_eq!(worker["worker"]["tasks"], json!([]));

    let (status, conversation) = get(
        &app,
        "/api/sessions/session_1/workers/worker_1/conversation",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(conversation["worker_id"], "worker_1");
    assert_eq!(conversation["total"], 2);
    assert_eq!(conversation["truncated"], false);
    assert_eq!(conversation["messages"][1]["content"], "real task");

    let (status, missing) = get(&app, "/api/sessions/session_1/workers/nope").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"], "unknown worker: nope");

    let (status, missing) = get(&app, "/api/sessions/nope/workers/worker_1").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"], "Session 'nope' not found");

    let (status, list) = get(&app, "/api/sessions/session_1/workers").await;
    assert_eq!(status, StatusCode::OK);
    let workers = list["workers"].as_array().expect("workers array");
    assert!(
        workers
            .iter()
            .any(|worker| worker["worker_id"] == "worker_1")
    );
}

#[tokio::test]
async fn worker_task_falls_back_to_conversation_and_rejects_traversal() {
    let dir = tempfile::tempdir().unwrap();
    let shared = state(&dir);
    colony(&shared, "demo", json!({"name": "demo"}));
    worker_session(&shared);
    let worker_dir = shared.home().colony_workers_dir("demo").join("worker_2");
    write_json(
        &worker_dir
            .join("conversations")
            .join("parts")
            .join("0000000000.json"),
        &json!({"role": "user", "content": "hello"}),
    );
    write_json(
        &worker_dir
            .join("conversations")
            .join("parts")
            .join("0000000001.json"),
        &json!({"role": "user", "content": "real task"}),
    );
    let app = app(shared.clone());

    let (status, worker) = get(&app, "/api/sessions/session_1/workers/worker_2").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(worker["worker"]["task"], "real task");

    let (status, missing) = get(&app, "/api/sessions/session_1/workers/..%2Fetc").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"], "unknown worker: ../etc");
}

// ---------------------------------------------------------------------------
// Agents
// ---------------------------------------------------------------------------

#[tokio::test]
async fn agents_delete_soft_purge_and_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let shared = state(&dir);
    let agent_dir = shared.home().colonies_dir().join("foo");
    write_json(&agent_dir.join("metadata.json"), &json!({"name": "foo"}));
    let app = app(shared.clone());
    let agent_path = agent_dir.to_string_lossy().to_string();

    let (status, patched) = call(
        &app,
        Method::PATCH,
        "/api/agents/metadata",
        Some(json!({"agent_path": agent_path, "icon": "rocket"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(patched["ok"], true);
    let metadata: Value =
        serde_json::from_slice(&fs::read(agent_dir.join("metadata.json")).unwrap()).unwrap();
    assert_eq!(metadata["icon"], "rocket");

    let (status, deleted) = call(
        &app,
        Method::DELETE,
        "/api/agents",
        Some(json!({"agent_path": agent_path})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(deleted["purged"], false);
    let metadata: Value =
        serde_json::from_slice(&fs::read(agent_dir.join("metadata.json")).unwrap()).unwrap();
    assert_eq!(metadata["deleted"], true);

    let (status, purged) = call(
        &app,
        Method::DELETE,
        "/api/agents",
        Some(json!({"agent_path": agent_path, "purge": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(purged["purged"], true);
    assert!(!agent_dir.exists());
}

#[tokio::test]
async fn agents_reject_outside_and_framework_paths() {
    let dir = tempfile::tempdir().unwrap();
    let shared = state(&dir);
    let app = app(shared.clone());

    let (status, value) = call(
        &app,
        Method::DELETE,
        "/api/agents",
        Some(json!({"agent_path": "/definitely/not/allowed"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        value["error"]
            .as_str()
            .unwrap()
            .contains("allowed directory")
    );

    let framework = shared.home().root.join("agents").join("internal");
    fs::create_dir_all(&framework).unwrap();
    let (status, value) = call(
        &app,
        Method::DELETE,
        "/api/agents",
        Some(json!({"agent_path": framework.to_string_lossy()})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(value["error"], "Cannot delete framework agents");

    let (status, value) = call(&app, Method::DELETE, "/api/agents", Some(json!({}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"], "agent_path is required");
}

// ---------------------------------------------------------------------------
// Skills
// ---------------------------------------------------------------------------

fn bundled(dir: &TempDir) -> hive_skills::BundledDirs {
    let root = dir.path().join("bundled");
    let default_skills = root.join("_default_skills");
    let preset_skills = root.join("_preset_skills");
    fs::create_dir_all(&default_skills).unwrap();
    fs::create_dir_all(&preset_skills).unwrap();
    hive_skills::BundledDirs {
        root,
        default_skills,
        preset_skills,
    }
}

fn skill_fixture(state: &GroupState) -> PathBuf {
    let queen_dir = state.home().queen_dir("queen_growth");
    write(
        &queen_dir.join("profile.yaml"),
        "name: Alice\ntitle: Head of Growth\n",
    );
    write(
        &queen_dir.join("skills").join("my-skill").join("SKILL.md"),
        "---\nname: my-skill\ndescription: Does a thing\n---\n\nBody here\n",
    );
    colony(
        state,
        "c1",
        json!({"name": "c1", "queen_name": "queen_growth"}),
    );
    queen_dir
}

fn skills_state(dir: &TempDir) -> GroupState {
    GroupState::new(home(dir))
        .with_bundled_dirs(bundled(dir))
        .with_user_home(dir.path().join("userhome"))
}

#[tokio::test]
async fn queen_skills_list_and_body() {
    let dir = tempfile::tempdir().unwrap();
    let shared = skills_state(&dir);
    skill_fixture(&shared);
    let app = app(shared);

    let (status, listed) = get(&app, "/api/queen/queen_growth/skills").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed["queen_id"], "queen_growth");
    assert_eq!(listed["all_defaults_disabled"], false);
    let skills = listed["skills"].as_array().unwrap();
    let mine = skills
        .iter()
        .find(|skill| skill["name"] == "my-skill")
        .unwrap();
    assert_eq!(mine["source_scope"], "queen_ui");
    assert_eq!(mine["provenance"], "user_ui_created");
    assert_eq!(mine["enabled"], true);
    assert_eq!(mine["editable"], true);
    assert_eq!(mine["param_overrides"], json!({}));

    let (status, body) = get(&app, "/api/queen/queen_growth/skills/my-skill/body").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["name"], "my-skill");
    assert!(body["body"].as_str().unwrap().contains("Body here"));
    assert_eq!(body["editable"], true);

    let (status, missing) = get(&app, "/api/queen/queen_growth/skills/nope/body").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"], "skill 'nope' not found");

    let (status, missing) = get(&app, "/api/queen/other/skills").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"], "queen 'other' not found");

    let (status, _) = post(&app, "/api/queen/queen_growth/skills", json!({})).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, _) = post(&app, "/api/queen/queen_growth/skills/reload", json!({})).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn skills_library_scopes_and_detail() {
    let dir = tempfile::tempdir().unwrap();
    let shared = skills_state(&dir);
    skill_fixture(&shared);
    let app = app(shared);

    let (status, library) = get(&app, "/api/skills").await;
    assert_eq!(status, StatusCode::OK);
    let mine = library["skills"]
        .as_array()
        .unwrap()
        .iter()
        .find(|skill| skill["name"] == "my-skill")
        .unwrap();
    assert_eq!(mine["owner"]["type"], "queen");
    assert_eq!(mine["owner"]["id"], "queen_growth");
    assert_eq!(mine["visible_to"]["queens"], json!(["queen_growth"]));
    assert_eq!(mine["visible_to"]["colonies"], json!(["c1"]));
    assert_eq!(mine["enabled_by_default"], true);
    assert_eq!(
        library["queens"],
        json!([{"id": "queen_growth", "name": "queen_growth"}])
    );
    assert_eq!(
        library["colonies"],
        json!([{"name": "c1", "queen_id": "queen_growth"}])
    );

    let (status, scopes) = get(&app, "/api/skills/scopes").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(scopes["queens"][0]["id"], "queen_growth");
    assert_eq!(scopes["colonies"][0]["name"], "c1");

    let (status, detail) = get(&app, "/api/skills/my-skill").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["source_scope"], "queen_ui");
    assert!(detail["body"].as_str().unwrap().contains("Body here"));

    let (status, missing) = get(&app, "/api/skills/nope").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"], "skill 'nope' not found");

    let (status, invalid) = get(&app, "/api/skills/Not_A_Skill").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(invalid["error"].as_str().unwrap().contains("must match"));
}

// ---------------------------------------------------------------------------
// Channels and Claude Code queens
// ---------------------------------------------------------------------------

#[tokio::test]
async fn channels_are_explicitly_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(state(&dir));
    let (status, value) = get(&app, "/api/channels").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(value["error"].as_str().unwrap().contains("channel host"));
}

#[tokio::test]
async fn claude_code_queens_disabled_and_enabled_shapes() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(state(&dir));

    let (status, listed) = get(&app, "/api/claude-code-queens").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed, json!({"queens": []}));

    let (status, missing) = get(&app, "/api/claude-code-queens/cc/conversations/s1").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"], "No conversation 's1' of 'cc'");

    // Mail enabled but no configured Claude Code queen: still empty.
    write_json(
        &home(&dir).configuration_file(),
        &json!({"queen_mail": {"enabled": true}}),
    );
    let (status, listed) = get(&app, "/api/claude-code-queens").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed, json!({"queens": []}));

    // A configured queen needs the mail runtime.
    write_json(
        &home(&dir).configuration_file(),
        &json!({"queen_mail": {"enabled": true, "claude_code": {"cc": {"name": "Claude"}}}}),
    );
    let (status, value) = get(&app, "/api/claude-code-queens").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(value["error"].as_str().unwrap().contains("queen mail"));
    let (status, _) = get(&app, "/api/claude-code-queens/cc/conversations/s1").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    // An unconfigured queen stays 404 even when mail is on.
    let (status, _) = get(&app, "/api/claude-code-queens/other/conversations/s1").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------------------
// Queen preferences and model overrides
// ---------------------------------------------------------------------------

#[tokio::test]
async fn queen_initialize_preferences_heals_defaults_only() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(queen_state(&dir));

    let (status, result) = post(
        &app,
        "/api/queen/initialize-preferences",
        json!({"queens": {
            "queen_growth": {"n": "Alicia", "bio": "bio text", "p": {"cut": "c"}},
            "unknown": {"n": "X"},
            "bad": {},
        }}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["initialized"], json!(["queen_growth"]));
    assert_eq!(result["skipped"], json!(["unknown"]));

    let (_, profile) = get(&app, "/api/queen/queen_growth/profile").await;
    assert_eq!(profile["name"], "Alicia");
    assert_eq!(profile["summary"], "bio text\n\nanti");
    assert_eq!(profile["portrait"]["cut"], "c");

    // A real user edit is preserved: the same call now skips her.
    let (status, _) = call(
        &app,
        Method::PATCH,
        "/api/queen/queen_growth/profile",
        Some(json!({"summary": "custom"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, result) = post(
        &app,
        "/api/queen/initialize-preferences",
        json!({"queens": {"queen_growth": {"n": "Zed"}}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["initialized"], json!([]));
    assert_eq!(result["skipped"], json!(["queen_growth"]));
}

#[tokio::test]
async fn queen_llm_round_trip_and_network_validation_gate() {
    let dir = tempfile::tempdir().unwrap();
    let app = app(queen_state(&dir));

    let (status, cleared) = call(
        &app,
        Method::PUT,
        "/api/queen/queen_growth/llm",
        Some(json!({"section": null})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cleared["section"], Value::Null);
    assert_eq!(cleared["sessions_switched"], 0);

    let (status, set) = call(
        &app,
        Method::PUT,
        "/api/queen/queen_growth/llm",
        Some(json!({"section": {"provider": "openai", "model": "gpt-4"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(set["section"]["provider"], "openai");

    let (status, fetched) = get(&app, "/api/queen/queen_growth/llm").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["section"]["model"], "gpt-4");
    assert!(fetched["default_model"].is_string());

    let (status, error) = call(
        &app,
        Method::PUT,
        "/api/queen/queen_growth/llm",
        Some(json!({"section": {
            "provider": "openai",
            "model": "gpt-4",
            "api_key": "fake-key",
            "api_base": "https://example.invalid/v1"
        }})),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(error["error"].as_str().unwrap().contains("provider key"));

    let (status, error) = call(
        &app,
        Method::PUT,
        "/api/queen/queen_growth/llm",
        Some(json!({"section": {"provider": "openai"}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"], "'provider' and 'model' are required");
}

#[tokio::test]
async fn multi_method_routes_are_reachable() {
    // These methods are registered through merged MethodRouters (one method
    // per `.route` so the coverage scan sees them). They must still route.
    let dir = tempfile::tempdir().unwrap();
    let shared = state(&dir);
    colony(&shared, "demo", json!({"name": "demo"}));
    let app = app(shared);

    for (method, uri) in [
        (Method::PATCH, "/api/colony/demo/tools"),
        (Method::PATCH, "/api/queen/q/tools"),
        (Method::DELETE, "/api/queen/q/tools"),
        (Method::PATCH, "/api/queen/q/skills/s"),
        (Method::DELETE, "/api/queen/q/skills/s"),
        (Method::PUT, "/api/queen/q/skills/s/body"),
        (Method::POST, "/api/queen/q/skills/reload"),
    ] {
        let (status, value) = call(&app, method.clone(), uri, Some(json!({}))).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{method} {uri}");
        assert!(value["error"].is_string(), "{method} {uri}");
    }
}

// ---------------------------------------------------------------------------
// Inventory
// ---------------------------------------------------------------------------

#[tokio::test]
async fn unimplemented_inventory_is_explicit() {
    let inventory = hive_server_queens::routes::UNIMPLEMENTED;
    assert!(!inventory.is_empty());
    for route in inventory {
        assert!(!route.reason.is_empty(), "{} {}", route.method, route.path);
    }
    assert!(hive_server_queens::routes::unimplemented_reason("GET", "/api/channels").is_some());
    assert!(hive_server_queens::routes::unimplemented_reason("GET", "/api/nothing").is_none());
}

#[tokio::test]
async fn colony_tracker_data_routes_read_and_update() {
    let dir = tempfile::tempdir().unwrap();
    let shared = state(&dir);
    let colony = shared.home().colony_dir("demo");
    std::fs::create_dir_all(colony.join("tracker")).unwrap();
    {
        let con = rusqlite::Connection::open(colony.join("tracker/tracker.db")).unwrap();
        con.execute_batch(
            "CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT NOT NULL);
             INSERT INTO notes (id, body) VALUES (1, 'first');",
        )
        .unwrap();
    }
    let app = app(shared);

    let (status, body) = call(&app, Method::GET, "/api/colonies/demo/data/tables", None).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let tables = body["tables"].as_array().expect("tables");
    let notes = tables
        .iter()
        .find(|table| table["name"] == "notes")
        .expect("notes");
    assert_eq!(notes["row_count"], 1);
    assert_eq!(notes["primary_key"], json!(["id"]));

    let (status, body) = call(
        &app,
        Method::GET,
        "/api/colonies/demo/data/tables/notes/rows?limit=10&offset=0",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["total"], 1);
    assert_eq!(body["rows"][0]["body"], "first");

    let (status, body) = call(
        &app,
        Method::PATCH,
        "/api/colonies/demo/data/tables/notes/rows",
        Some(json!({"pk": {"id": 1}, "updates": {"body": "second"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["updated"], 1);

    let (status, body) = call(
        &app,
        Method::GET,
        "/api/colonies/demo/data/changes?since=-1",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["cursor"].is_number());
}
