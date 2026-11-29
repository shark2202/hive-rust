//! Router-level contract tests, driven in-process with `tower::ServiceExt`.
//!
//! Parity: `contracts/openapi.json` (`/api/sessions*`, `/api/messages*`,
//! `/api/events*`) and `contracts/sse-frames/`; reference Go
//! `routes_sessions_test.go`, `routes_session_history_test.go`,
//! `routes_session_detail_test.go`, `routes_session_fork_test.go`,
//! `routes_events_history_test.go`, `routes_session_attachment_test.go`,
//! `routes_session_report_test.go`.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use axum::response::Response;
use futures::stream::{BoxStream, StreamExt};
use hive_eventbus::{AgentEvent, EventBus, EventType, SessionSnapshot};
use hive_home::Home;
use hive_server::EventSubscription;
use hive_server::SessionEventSource;
use hive_server::error::ApiError;
use hive_server_sessions::state::{CreateSessionRequest, QueenSelection, RevealFolder};
use hive_server_sessions::{GroupState, LiveSession, MessageClassifier, SessionRuntime, router};
use serde_json::{Value, json};
use tower::ServiceExt;

// ---------------------------------------------------------------------------
// Fakes
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct FakeRuntime {
    sessions: Vec<LiveSession>,
    snapshot: Option<SessionSnapshot>,
    created: Option<LiveSession>,
}

#[async_trait]
impl SessionRuntime for FakeRuntime {
    fn list(&self) -> Vec<LiveSession> {
        self.sessions.clone()
    }

    fn get(&self, session_id: &str) -> Option<LiveSession> {
        self.sessions
            .iter()
            .find(|session| session.id == session_id)
            .cloned()
    }

    fn stop(&self, session_id: &str) -> bool {
        self.sessions.iter().any(|session| session.id == session_id)
    }

    fn snapshot(&self, session_id: &str) -> Option<SessionSnapshot> {
        self.sessions
            .iter()
            .any(|session| session.id == session_id)
            .then(|| self.snapshot.clone())
            .flatten()
    }

    async fn create(&self, request: CreateSessionRequest) -> Result<LiveSession, ApiError> {
        let mut session = self.created.clone().unwrap_or_else(|| {
            LiveSession::new(
                request
                    .session_id
                    .clone()
                    .unwrap_or_else(|| "session_20260102_000000_bbbbbbbb".to_string()),
                100.0,
            )
        });
        if session.colony_id.is_none() {
            session.colony_id = request.colony_id.clone();
        }
        Ok(session)
    }
}

struct FakeEvents {
    source: Mutex<Option<BoxStream<'static, AgentEvent>>>,
}

impl SessionEventSource for FakeEvents {
    fn subscribe(&self, _session_id: &str) -> EventSubscription {
        match self.source.lock().unwrap().take() {
            Some(stream) => EventSubscription::Stream(stream),
            None => EventSubscription::Unsupported {
                reason: "no more events".to_string(),
            },
        }
    }
}

struct FakeClassifier;

#[async_trait]
impl MessageClassifier for FakeClassifier {
    async fn classify(&self, message: &str) -> Result<String, String> {
        Ok(format!("queen_{}", message.len()))
    }

    async fn classify_colony(
        &self,
        _message: &str,
        active_queen_ids: Option<Vec<String>>,
    ) -> Result<QueenSelection, String> {
        Ok(QueenSelection {
            queen_id: active_queen_ids
                .and_then(|ids| ids.into_iter().next())
                .unwrap_or_else(|| "queen_growth".to_string()),
            colony_name: Some("new_colony".to_string()),
            reason: Some("reason".to_string()),
        })
    }
}

#[derive(Default)]
struct RecordingReveal {
    paths: Mutex<Vec<PathBuf>>,
}

impl RevealFolder for RecordingReveal {
    fn reveal(&self, path: &Path) -> io::Result<()> {
        self.paths.lock().unwrap().push(path.to_path_buf());
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn temp_home() -> (tempfile::TempDir, Home) {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(dir.path().join("home"));
    (dir, home)
}

fn app(state: GroupState) -> Router {
    router().with_state(state)
}

async fn collect(response: Response) -> (StatusCode, HeaderMap, Vec<u8>) {
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, headers, bytes.to_vec())
}

async fn send(
    app: &Router,
    method: Method,
    path: &str,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(content_type) = content_type {
        builder = builder.header(header::CONTENT_TYPE, content_type);
    }
    let request = builder.body(Body::from(body)).unwrap();
    collect(app.clone().oneshot(request).await.unwrap()).await
}

async fn get(app: &Router, path: &str) -> (StatusCode, Value) {
    let (status, _headers, bytes) = send(app, Method::GET, path, None, Vec::new()).await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn send_json(app: &Router, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
    let (status, _headers, bytes) = send(
        app,
        method,
        path,
        Some("application/json"),
        serde_json::to_vec(&body).unwrap(),
    )
    .await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn write_session(home: &Home, queen: &str, id: &str, meta: Value, parts: &[Value]) -> PathBuf {
    let dir = home.queen_session_dir(queen, id);
    std::fs::create_dir_all(dir.join("conversations/parts")).unwrap();
    std::fs::write(dir.join("meta.json"), serde_json::to_vec(&meta).unwrap()).unwrap();
    for (index, part) in parts.iter().enumerate() {
        std::fs::write(
            dir.join(format!("conversations/parts/{index:010}.json")),
            serde_json::to_vec(part).unwrap(),
        )
        .unwrap();
    }
    dir
}

fn snapshot() -> SessionSnapshot {
    SessionSnapshot {
        snapshot_seq: 7,
        activity: Some("awaiting_user".into()),
        is_executing: false,
        awaiting_input: true,
        interrupted: false,
        interrupt_cause: None,
        current_execution_id: None,
        current_tool_calls: Vec::new(),
        queen_busy_reason: Some("awaiting_input".into()),
        park_reason: Some("turn_done".into()),
        pending_questions: None,
        last_event_seq: Some(6),
        last_event_at: Some("2026-01-01T00:00:00".into()),
        last_queen_event_at: Some("2026-01-01T00:00:00".into()),
    }
}

fn multipart(boundary: &str, filename: &str, content_type: &str, content: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(content);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

fn decode_stored_gzip(data: &[u8]) -> Vec<u8> {
    assert_eq!(&data[..4], &[0x1f, 0x8b, 0x08, 0x00]);
    let mut out = Vec::new();
    let mut index = 10;
    loop {
        let final_block = data[index] & 1 == 1;
        let len = u16::from_le_bytes([data[index + 1], data[index + 2]]) as usize;
        out.extend_from_slice(&data[index + 5..index + 5 + len]);
        index += 5 + len;
        if final_block {
            break;
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Listing, detail, snapshot
// ---------------------------------------------------------------------------

#[tokio::test]
async fn live_sessions_list_is_empty_without_a_runtime() {
    let (_dir, home) = temp_home();
    let (status, body) = get(&app(GroupState::new(home)), "/api/sessions").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"sessions": []}));
}

#[tokio::test]
async fn live_sessions_list_matches_upstream_shape() {
    let (_dir, home) = temp_home();
    let mut session = LiveSession::new("session_20260101_000000_aaaaaaaa", 1000.0);
    session.queen_id = Some("queen_growth".to_string());
    session.queen_name = Some("Steve Jobs".to_string());
    let state = GroupState::new(home).with_live(Arc::new(FakeRuntime {
        sessions: vec![session],
        ..FakeRuntime::default()
    }));
    let (status, body) = get(&app(state), "/api/sessions").await;
    assert_eq!(status, StatusCode::OK);
    let row = &body["sessions"][0];
    assert_eq!(row["session_id"], "session_20260101_000000_aaaaaaaa");
    assert_eq!(row["colony_id"], Value::Null);
    assert_eq!(row["has_worker"], false);
    assert_eq!(row["agent_path"], "");
    assert_eq!(row["description"], "");
    assert_eq!(row["goal"], "");
    assert_eq!(row["node_count"], 0);
    assert_eq!(row["loaded_at"], 1000.0);
    assert!(row["uptime_seconds"].as_f64().unwrap() > 0.0);
    assert_eq!(row["queen_phase"], "planning");
    assert_eq!(row["queen_supports_images"], true);
    assert_eq!(row["queen_id"], "queen_growth");
    assert_eq!(row["queen_name"], "Steve Jobs");
    assert_eq!(row["colony_spawned"], false);
    assert_eq!(row["spawned_colony_id"], Value::Null);
}

#[tokio::test]
async fn history_merges_cold_rows_and_live_overlay() {
    let (_dir, home) = temp_home();
    let id = "session_20260102_000000_bbbbbbbb";
    write_session(
        &home,
        "queen",
        id,
        json!({}),
        &[json!({"role": "user", "content": "hello", "seq": 0, "created_at": 1.0})],
    );
    // A colony_fork row stays out of queen DM history.
    write_session(
        &home,
        "queen",
        "session_20260101_000000_aaaaaaaa",
        json!({"colony_fork": true}),
        &[json!({"role": "user", "content": "fork", "seq": 0, "created_at": 1.0})],
    );
    let mut live = LiveSession::new(id, 10.0);
    live.colony_id = Some("live-colony".to_string());
    let state = GroupState::new(home).with_live(Arc::new(FakeRuntime {
        sessions: vec![live],
        ..FakeRuntime::default()
    }));
    let (status, body) = get(&app(state), "/api/sessions/history").await;
    assert_eq!(status, StatusCode::OK);
    let sessions = body["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["session_id"], id);
    assert_eq!(sessions[0]["cold"], false);
    assert_eq!(sessions[0]["live"], true);
    assert_eq!(sessions[0]["agent_name"], "live-colony");
    assert_eq!(sessions[0]["has_messages"], true);
    assert_eq!(sessions[0]["message_count"], 1);
}

#[tokio::test]
async fn detail_prefers_live_then_cold_then_404() {
    let (_dir, home) = temp_home();
    let id = "session_20260101_000000_aaaaaaaa";
    let cold_id = "session_20260102_000000_bbbbbbbb";
    write_session(
        &home,
        "q",
        cold_id,
        json!({"agent_name": "Cold Agent"}),
        &[json!({"role": "user", "content": "hi"})],
    );
    let state = GroupState::new(home).with_live(Arc::new(FakeRuntime {
        sessions: vec![LiveSession::new(id, 1.0)],
        ..FakeRuntime::default()
    }));
    let router = app(state);

    let (status, body) = get(&router, &format!("/api/sessions/{id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["session_id"], id);
    assert_eq!(body["entry_points"], json!([]));

    let (status, body) = get(&router, &format!("/api/sessions/{cold_id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["cold"], true);
    assert_eq!(body["live"], false);
    assert_eq!(body["agent_name"], "Cold Agent");

    let (status, body) = get(&router, "/api/sessions/session_20260103_000000_cccccccc").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        body["error"],
        "Session 'session_20260103_000000_cccccccc' not found"
    );
}

#[tokio::test]
async fn snapshot_and_stats_use_the_runtime() {
    let (_dir, home) = temp_home();
    let id = "session_20260101_000000_aaaaaaaa";
    let mut session = LiveSession::new(id, 1.0);
    session.colony_stats = Some(json!({"workers": 2}));
    let state = GroupState::new(home).with_live(Arc::new(FakeRuntime {
        sessions: vec![session],
        snapshot: Some(snapshot()),
        ..FakeRuntime::default()
    }));
    let router = app(state);

    let (status, body) = get(&router, &format!("/api/sessions/{id}/snapshot")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["snapshot_seq"], 7);
    assert_eq!(body["activity"], "awaiting_user");
    assert_eq!(body["awaiting_input"], true);
    assert!(body["snapshot_seq"].as_i64().is_some());

    let (status, body) = get(&router, &format!("/api/sessions/{id}/stats")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"workers": 2}));

    let (status, body) = get(&router, "/api/sessions/missing/snapshot").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "session not found");
}

// ---------------------------------------------------------------------------
// Create
// ---------------------------------------------------------------------------

#[tokio::test]
async fn create_validates_body_before_the_runtime() {
    let (_dir, home) = temp_home();
    let router = app(GroupState::new(home));

    let (status, _headers, bytes) = send(
        &router,
        Method::POST,
        "/api/sessions",
        Some("application/json"),
        b"{not json".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["error"],
        "Invalid JSON body"
    );

    let (status, body) = send_json(&router, Method::POST, "/api/sessions", json!([1])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Request body must be a JSON object");

    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/sessions",
        json!({"initial_phase": "bogus"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Invalid initial_phase 'bogus'");
    assert_eq!(body["valid"], json!(["colony", "independent"]));

    // Legacy aliases normalize instead of failing.
    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/sessions",
        json!({"initial_phase": "working"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(body["error"], "session creation is not available");
}

#[tokio::test]
async fn create_delegates_to_the_runtime() {
    let (_dir, home) = temp_home();
    let state = GroupState::new(home).with_live(Arc::new(FakeRuntime::default()));
    let (status, body) = send_json(
        &app(state),
        Method::POST,
        "/api/sessions",
        json!({"session_id": "session_20260105_000000_dddddddd", "colony_id": "c1"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["session_id"], "session_20260105_000000_dddddddd");
    assert_eq!(body["colony_id"], "c1");
    assert_eq!(body["has_worker"], true);
    assert_eq!(body["queen_phase"], "staging");
}

// ---------------------------------------------------------------------------
// Title and fork
// ---------------------------------------------------------------------------

#[tokio::test]
async fn title_round_trips_and_clears() {
    let (_dir, home) = temp_home();
    let id = "session_20260101_000000_aaaaaaaa";
    let dir = write_session(&home, "q", id, json!({"a": 1}), &[]);
    let router = app(GroupState::new(home));

    let (status, body) = send_json(
        &router,
        Method::PATCH,
        &format!("/api/sessions/{id}/title"),
        json!({"title": "  「你好世界」  "}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["session_id"], id);
    assert_eq!(body["title"], "你好世界");
    let meta: Value =
        serde_json::from_slice(&std::fs::read(dir.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["title"], "你好世界");
    assert_eq!(meta["title_source"], "user");
    assert_eq!(meta["a"], 1);

    let (status, body) = send_json(
        &router,
        Method::PATCH,
        &format!("/api/sessions/{id}/title"),
        json!({"title": "   "}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["title"], Value::Null);
    let meta: Value =
        serde_json::from_slice(&std::fs::read(dir.join("meta.json")).unwrap()).unwrap();
    assert!(meta.get("title").is_none());

    let (status, body) = send_json(
        &router,
        Method::PATCH,
        "/api/sessions/session_20260102_000000_bbbbbbbb/title",
        json!({"title": "x"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "No such queen conversation");

    let (status, _headers, bytes) = send(
        &router,
        Method::PATCH,
        &format!("/api/sessions/{id}/title"),
        Some("application/json"),
        b"{bad".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["error"],
        "Invalid JSON body"
    );

    let (status, body) = send_json(
        &router,
        Method::PATCH,
        &format!("/api/sessions/{id}/title"),
        json!({"title": 5}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "title must be a string");
}

#[tokio::test]
async fn fork_copies_history_and_cuts_on_a_message() {
    let (_dir, home) = temp_home();
    let id = "session_20260101_000000_aaaaaaaa";
    let dir = write_session(
        &home,
        "q",
        id,
        json!({"title": "Keep"}),
        &[
            json!({"seq": 0, "role": "user", "content": "one"}),
            json!({"seq": 1, "role": "assistant", "content": "two"}),
        ],
    );
    std::fs::write(
        dir.join("events.jsonl"),
        format!(
            "{}\n{}\n{}\n",
            json!({"type": "client_input_received", "timestamp": "t1", "correlation_id": "c1", "data": {"content": "one"}}),
            json!({"type": "client_input_committed", "correlation_id": "c1", "data": {"seq": 1}}),
            json!({"type": "other", "timestamp": "t2"}),
        ),
    )
    .unwrap();
    std::fs::create_dir_all(dir.join("attachments")).unwrap();
    std::fs::write(dir.join("attachments/a.txt"), b"payload").unwrap();

    let router = app(GroupState::new(home.clone()));
    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/fork"),
        json!({"before_input_at": "t1"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["queen_id"], "q");
    let new_id = body["session_id"].as_str().unwrap();
    assert!(new_id.starts_with("session_"));
    let new_dir = dir.parent().unwrap().join(new_id);
    assert!(new_dir.join("attachments/a.txt").is_file());
    let parts: Vec<_> = std::fs::read_dir(new_dir.join("conversations/parts"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(parts, vec!["0000000000.json"]);
    let meta: Value =
        serde_json::from_slice(&std::fs::read(new_dir.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["title"], "Keep");
    assert_eq!(meta["forked_from"]["session_id"], id);
    assert_eq!(meta["forked_from"]["before_input_at"], "t1");
    let cursor: Value =
        serde_json::from_slice(&std::fs::read(new_dir.join("conversations/cursor.json")).unwrap())
            .unwrap();
    assert_eq!(cursor["next_seq"], 1);
    assert_eq!(cursor["pending_input"]["reason"], "turn_done");

    // Unknown cut point and wrong type.
    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/fork"),
        json!({"before_input_at": "nope"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "No message sent at nope in this session.");

    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/fork"),
        json!({"before_input_at": 5}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "before_input_at must be a timestamp string");

    // Colony sessions are not DM forks.
    let colony_id = "session_20260102_000000_bbbbbbbb";
    let colony_dir = home.colony_queen_session_dir("c", "q", colony_id);
    std::fs::create_dir_all(&colony_dir).unwrap();
    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{colony_id}/fork"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "No such queen conversation");
}

// ---------------------------------------------------------------------------
// Events history and SSE
// ---------------------------------------------------------------------------

#[tokio::test]
async fn events_history_pages_backward_with_absolute_seq() {
    let (_dir, home) = temp_home();
    let id = "session_20260101_000000_aaaaaaaa";
    let dir = write_session(&home, "q", id, json!({}), &[]);
    std::fs::write(
        dir.join("events.jsonl"),
        format!(
            "{}\n{}\n{}\n",
            json!({"type": "one", "data": {"n": 1}}),
            json!({"type": "two", "data": {"n": 2}}),
            json!({"type": "three", "data": {"n": 3}}),
        ),
    )
    .unwrap();
    let router = app(GroupState::new(home));

    let (status, body) = get(&router, &format!("/api/sessions/{id}/events/history")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 3);
    assert_eq!(body["returned"], 3);
    assert_eq!(body["limit"], 500);
    assert_eq!(body["start_index"], 1);
    assert_eq!(body["has_more_older"], false);
    assert_eq!(
        body["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["seq"].clone())
            .collect::<Vec<_>>(),
        vec![json!(1), json!(2), json!(3)]
    );

    let (status, body) = get(
        &router,
        &format!("/api/sessions/{id}/events/history?limit=2"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], 3);
    assert_eq!(body["returned"], 2);
    assert_eq!(body["start_index"], 2);
    assert_eq!(body["has_more_older"], true);
    let second_offset = body["start_offset"].as_u64().unwrap();
    assert!(second_offset > 0);
    assert_eq!(
        body["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["seq"].clone())
            .collect::<Vec<_>>(),
        vec![json!(2), json!(3)]
    );

    let (status, body) = get(
        &router,
        &format!(
            "/api/sessions/{id}/events/history?limit=2&before_offset={second_offset}&before_index=2"
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["total"], -1);
    assert_eq!(body["returned"], 1);
    assert_eq!(body["start_index"], 1);
    assert_eq!(body["events"][0]["seq"], 1);
    assert_eq!(body["has_more_older"], false);

    // `limit=0` falls back to the default, `limit=abc` too.
    let (status, body) = get(
        &router,
        &format!("/api/sessions/{id}/events/history?limit=0"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["limit"], 500);
    let (status, body) = get(
        &router,
        &format!("/api/sessions/{id}/events/history?limit=abc"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["limit"], 500);

    // Missing log → the empty projection.
    let (status, body) = get(
        &router,
        "/api/sessions/session_20260103_000000_cccccccc/events/history",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["events"], json!([]));
    assert_eq!(body["total"], 0);
}

#[tokio::test]
async fn session_sse_sends_snapshot_then_events() {
    let (_dir, home) = temp_home();
    let id = "session_20260101_000000_aaaaaaaa";
    let mut event = AgentEvent::new(EventType::ClientOutputDelta, "queen");
    event.data.insert("content".to_string(), json!("hi"));
    let source = FakeEvents {
        source: Mutex::new(Some(futures::stream::iter(vec![event]).boxed())),
    };
    let state = GroupState::new(home)
        .with_live(Arc::new(FakeRuntime {
            sessions: vec![LiveSession::new(id, 1.0)],
            snapshot: Some(snapshot()),
            ..FakeRuntime::default()
        }))
        .with_events(Arc::new(source))
        .with_heartbeat(Duration::from_secs(60));
    let router = app(state);

    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/sessions/{id}/events"))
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
            .unwrap()
            .to_str()
            .unwrap(),
        "text/event-stream"
    );
    assert_eq!(
        response
            .headers()
            .get(header::CACHE_CONTROL)
            .unwrap()
            .to_str()
            .unwrap(),
        "no-cache"
    );
    assert_eq!(
        response
            .headers()
            .get("x-accel-buffering")
            .unwrap()
            .to_str()
            .unwrap(),
        "no"
    );

    let mut stream = response.into_body().into_data_stream();
    let first = tokio::time::timeout(Duration::from_secs(1), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let first = String::from_utf8_lossy(&first);
    assert!(first.starts_with("data: "));
    let first_json: Value =
        serde_json::from_str(first.trim_start_matches("data: ").trim()).unwrap();
    assert_eq!(first_json["type"], "session_snapshot");
    assert_eq!(first_json["data"]["snapshot_seq"], 7);

    let second = tokio::time::timeout(Duration::from_secs(1), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let second = String::from_utf8_lossy(&second);
    assert!(second.contains("\"type\":\"client_output_delta\""));

    let (status, body) = get(&router, "/api/sessions/missing/events").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "Session 'missing' not found");
}

#[tokio::test]
async fn session_sse_emits_heartbeats_and_requires_the_bus() {
    let (_dir, home) = temp_home();
    let id = "session_20260101_000000_aaaaaaaa";
    let source = FakeEvents {
        source: Mutex::new(Some(futures::stream::pending::<AgentEvent>().boxed())),
    };
    let state = GroupState::new(home.clone())
        .with_live(Arc::new(FakeRuntime {
            sessions: vec![LiveSession::new(id, 1.0)],
            ..FakeRuntime::default()
        }))
        .with_events(Arc::new(source))
        .with_heartbeat(Duration::from_millis(5));
    let response = app(state)
        .oneshot(
            Request::builder()
                .uri(format!("/api/sessions/{id}/events"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let mut stream = response.into_body().into_data_stream();
    let frame = tokio::time::timeout(Duration::from_secs(1), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(&frame[..], b": keepalive\n\n".as_slice());

    let (status, body) = get(
        &app(GroupState::new(home).with_live(Arc::new(FakeRuntime {
            sessions: vec![LiveSession::new(id, 1.0)],
            ..FakeRuntime::default()
        }))),
        &format!("/api/sessions/{id}/events"),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "session event bus is not available");
}

#[tokio::test]
async fn global_sse_forwards_matching_events() {
    let (_dir, home) = temp_home();
    let bus = Arc::new(EventBus::with_max_history(200));
    let state = GroupState::new(home)
        .with_global_bus(bus.clone())
        .with_global_keepalive(Duration::from_secs(60));
    let response = app(state)
        .oneshot(
            Request::builder()
                .uri("/api/events/global")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut stream = response.into_body().into_data_stream();

    let mut event = AgentEvent::new(EventType::CrmChanged, "global");
    event.data.insert("entities".to_string(), json!(["people"]));
    bus.publish(event).await;
    let frame = tokio::time::timeout(Duration::from_secs(1), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let frame = String::from_utf8_lossy(&frame);
    assert!(frame.starts_with("data: "));
    assert!(frame.contains("\"type\":\"crm_changed\""));
    assert!(!frame.contains("event:"));
}

#[tokio::test]
async fn live_session_feed_requires_the_runtime() {
    let (_dir, home) = temp_home();
    let (status, body) = get(&app(GroupState::new(home)), "/api/sessions/live").await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(body["error"], "live session stream is not available");
}

#[tokio::test]
async fn live_session_feed_emits_snapshot_rows() {
    let (_dir, home) = temp_home();
    let id = "session_20260101_000000_aaaaaaaa";
    let mut session = LiveSession::new(id, 1.0);
    session.queen_id = Some("queen_growth".to_string());
    let state = GroupState::new(home)
        .with_live(Arc::new(FakeRuntime {
            sessions: vec![session],
            snapshot: Some(snapshot()),
            ..FakeRuntime::default()
        }))
        .with_poll_interval(Duration::from_secs(60))
        .with_heartbeat(Duration::from_secs(60));
    let response = app(state)
        .oneshot(
            Request::builder()
                .uri("/api/sessions/live")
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
            .unwrap()
            .to_str()
            .unwrap(),
        "text/event-stream"
    );
    let mut stream = response.into_body().into_data_stream();
    let frame = tokio::time::timeout(Duration::from_secs(1), stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let frame = String::from_utf8_lossy(&frame);
    assert!(frame.starts_with("event: snapshot\ndata: "));
    let payload: Value =
        serde_json::from_str(frame.trim_start_matches("event: snapshot\ndata: ").trim()).unwrap();
    assert_eq!(payload["sessions"][0]["session_id"], id);
    assert_eq!(payload["sessions"][0]["queen_id"], "queen_growth");
    assert_eq!(payload["sessions"][0]["is_executing"], false);
    assert_eq!(payload["sessions"][0]["awaiting_input"], true);
    assert_eq!(payload["sessions"][0]["snapshot_seq"], 7);
    assert_eq!(payload["sessions"][0]["active_worker_count"], 0);
    assert_eq!(payload["network"]["degraded"], false);
}

// ---------------------------------------------------------------------------
// Attachments
// ---------------------------------------------------------------------------

#[tokio::test]
async fn upload_then_download_round_trips_non_ascii() {
    let (_dir, home) = temp_home();
    let id = "session_20260101_000000_aaaaaaaa";
    let session_dir = home.queen_session_dir("default", id);
    std::fs::create_dir_all(&session_dir).unwrap();
    let mut live = LiveSession::new(id, 1.0);
    live.queen_dir = Some(session_dir.clone());
    let state = GroupState::new(home).with_live(Arc::new(FakeRuntime {
        sessions: vec![live],
        ..FakeRuntime::default()
    }));
    let router = app(state);

    let body = multipart(
        "BOUNDARY",
        "../../etc/note.txt",
        "text/plain",
        "hello 你好".as_bytes(),
    );
    let (status, _headers, bytes) = send(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/upload-attachment"),
        Some("multipart/form-data; boundary=BOUNDARY"),
        body,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let uploaded: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(uploaded["filename"], "note.txt");
    assert_eq!(uploaded["path"], "data/attachments/note.txt");
    assert_eq!(uploaded["session_id"], id);
    assert_eq!(uploaded["content_type"], "text/plain");
    assert_eq!(uploaded["original_name"], "../../etc/note.txt");
    assert_eq!(uploaded["extracted_text"], "hello 你好");
    assert_eq!(uploaded["page_images"], json!([]));

    let stored = session_dir.join("data/attachments/note.txt");
    assert!(stored.is_file());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&stored).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    let (status, headers, bytes) = send(
        &router,
        Method::GET,
        &format!("/api/sessions/{id}/attachment/note.txt"),
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get(header::CONTENT_TYPE).unwrap().to_str().unwrap(),
        "text/plain"
    );
    assert_eq!(bytes, "hello 你好".as_bytes());

    // A repeat upload disambiguates instead of overwriting.
    let (status, _headers, bytes) = send(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/upload-attachment"),
        Some("multipart/form-data; boundary=BOUNDARY"),
        multipart("BOUNDARY", "note.txt", "text/plain", b"second"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["filename"],
        "note (2).txt"
    );
}

#[tokio::test]
async fn attachment_paths_are_validated() {
    let (_dir, home) = temp_home();
    let id = "session_20260101_000000_aaaaaaaa";
    let router = app(GroupState::new(home));

    for filename in ["..%2Fsecret", "..", "a%5Cb", "x..y"] {
        let (status, _headers, bytes) = send(
            &router,
            Method::GET,
            &format!("/api/sessions/{id}/attachment/{filename}"),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{filename}");
        assert_eq!(bytes, b"Invalid filename".as_slice());
    }

    // Unknown session is a plain 404, not a JSON envelope.
    let (status, _headers, bytes) = send(
        &router,
        Method::GET,
        "/api/sessions/session_20260102_000000_bbbbbbbb/attachment/missing.txt",
        None,
        Vec::new(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(bytes, b"Attachment not found".as_slice());

    // Upload demands a live session and a multipart file field.
    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/sessions/missing/upload-attachment",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "body={body}");
    assert_eq!(body["error"], "session not found");
}

#[tokio::test]
async fn upload_without_a_file_field_is_400() {
    let (_dir, home) = temp_home();
    let id = "session_20260101_000000_aaaaaaaa";
    let session_dir = home.queen_session_dir("default", id);
    std::fs::create_dir_all(&session_dir).unwrap();
    let mut live = LiveSession::new(id, 1.0);
    live.queen_dir = Some(session_dir);
    let state = GroupState::new(home).with_live(Arc::new(FakeRuntime {
        sessions: vec![live],
        ..FakeRuntime::default()
    }));
    let router = app(state);
    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/upload-attachment"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body={body}");
    assert_eq!(body["error"], "expected a 'file' field");
}

// ---------------------------------------------------------------------------
// Report bundle
// ---------------------------------------------------------------------------

#[tokio::test]
async fn report_bundle_writes_a_scrubbed_archive_and_marker() {
    let (_dir, home) = temp_home();
    let id = "session_20260101_000000_aaaaaaaa";
    let dir = write_session(
        &home,
        "q",
        id,
        json!({"api_key": "abcdefghijklmnopq"}),
        &[json!({"role": "user", "content": "hello"})],
    );
    std::fs::write(dir.join("notes.txt"), "token ghp_abcdefghijklmnopq").unwrap();
    let router = app(GroupState::new(home));

    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/report-bundle"),
        json!({"description": "broken", "severity": "high"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);
    assert_eq!(body["content_type"], "application/gzip");
    assert!(body["size"].as_u64().unwrap() > 0);
    assert_eq!(body["sha256"].as_str().unwrap().len(), 64);
    assert_eq!(body["marker"]["severity"], "high");
    assert_eq!(body["marker"]["label"], "bad");
    assert!(body["filename"].as_str().unwrap().ends_with(".tar.gz"));

    let bundle_path = PathBuf::from(body["bundle_path"].as_str().unwrap());
    let bundle = std::fs::read(&bundle_path).unwrap();
    assert_eq!(&bundle[..2], [0x1f, 0x8b].as_slice());
    let archive = String::from_utf8_lossy(&decode_stored_gzip(&bundle)).into_owned();
    assert!(archive.contains(&format!("session_{id}/report_manifest.json")));
    assert!(archive.contains("[REDACTED_SECRET]"));
    assert!(archive.contains("[REDACTED_KEY]"));
    assert!(!archive.contains("abcdefghijklmnopq"));
    assert!(dir.join("user_report.json").is_file());
    let _ = std::fs::remove_file(bundle_path);

    // Invalid severity falls back to medium.
    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/report-bundle"),
        json!({"severity": "catastrophic"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["marker"]["severity"], "medium");
    if let Some(path) = body["bundle_path"].as_str() {
        let _ = std::fs::remove_file(path);
    }

    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/sessions/session_20260102_000000_bbbbbbbb/report-bundle",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "session folder not found");
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

#[tokio::test]
async fn message_classification_validates_then_uses_the_seam() {
    let (_dir, home) = temp_home();
    let router = app(GroupState::new(home.clone()));
    let (status, body) =
        send_json(&router, Method::POST, "/api/messages/classify", json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "message is required");

    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/messages/classify",
        json!({"message": "  "}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "message is required");

    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/messages/classify",
        json!({"message": "hello"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(body["error"], "message classification is not available");

    let router = app(GroupState::new(home).with_classifier(Arc::new(FakeClassifier)));
    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/messages/classify",
        json!({"message": "hello"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"queen_id": "queen_5"}));

    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/messages/classify-colony",
        json!({"message": "hello", "active_queen_ids": ["queen_x", 7]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["queen_id"], "queen_x");
    assert_eq!(body["colony_name"], "new_colony");
    assert_eq!(body["reason"], "reason");
}

// ---------------------------------------------------------------------------
// Execution stubs: honest explicit failures
// ---------------------------------------------------------------------------

#[tokio::test]
async fn execution_routes_validate_and_fail_explicitly() {
    let (_dir, home) = temp_home();
    let id = "session_20260101_000000_aaaaaaaa";
    let mut normal = LiveSession::new(id, 1.0);
    normal.queen_dir = Some(home.queen_session_dir("default", id));
    std::fs::create_dir_all(normal.queen_dir.as_ref().unwrap()).unwrap();
    let mut spawned = LiveSession::new("session_20260102_000000_bbbbbbbb", 1.0);
    spawned.colony_spawned = true;
    spawned.spawned_colony_id = Some("c".to_string());
    let mut superseded = LiveSession::new("session_20260103_000000_cccccccc", 1.0);
    superseded.superseded_by = Some("next".to_string());
    let state = GroupState::new(home).with_live(Arc::new(FakeRuntime {
        sessions: vec![normal, spawned, superseded],
        ..FakeRuntime::default()
    }));
    let router = app(state);

    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/chat"),
        json!({"message": "hello"}),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "No LLM configured for this session");

    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/chat"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "message is required");

    // Python treats whitespace as a real message (`if not message`); only ""
    // is rejected.
    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/chat"),
        json!({"message": "   "}),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "body: {body}");

    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/sessions/session_20260102_000000_bbbbbbbb/chat",
        json!({"message": "hi"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], "session_locked");
    assert_eq!(body["reason"], "colony_spawned");
    assert_eq!(body["spawned_colony_id"], "c");

    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/sessions/session_20260103_000000_cccccccc/chat",
        json!({"message": "hi"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["reason"], "superseded");
    assert_eq!(body["superseded_by"], "next");

    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/presence"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"ok": true, "resumed": false}));

    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/colony"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(body["error"], "colony load is not available");

    let (status, body) = send_json(
        &router,
        Method::DELETE,
        &format!("/api/sessions/{id}/colony"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], "No colony loaded in this session");

    let (status, body) = get(&router, &format!("/api/sessions/{id}/triggers")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"triggers": []}));

    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/triggers"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(body["error"], "trigger creation is not available");

    let (status, body) = get(&router, &format!("/api/sessions/{id}/live_tools")).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(body["error"], "live tool listing is not available");
}

#[tokio::test]
async fn record_message_writes_transcript_without_a_runtime() {
    let (_dir, home) = temp_home();
    let id = "session_20260101_000000_aaaaaaaa";
    let dir = write_session(&home, "q", id, json!({}), &[]);
    let router = app(GroupState::new(home));

    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/record-message"),
        json!({"message": "你好"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"status": "recorded", "seq": 0}));

    let part: Value = serde_json::from_slice(
        &std::fs::read(dir.join("conversations/parts/0000000000.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(part["role"], "user");
    assert_eq!(part["content"], "你好");
    assert_eq!(part["is_client_input"], true);
    let cursor: Value =
        serde_json::from_slice(&std::fs::read(dir.join("conversations/cursor.json")).unwrap())
            .unwrap();
    assert_eq!(cursor["next_seq"], 1);
    assert_eq!(cursor["pending_input"], Value::Null);
    let events = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
    let event: Value = serde_json::from_str(events.lines().next().unwrap()).unwrap();
    assert_eq!(event["type"], "client_input_received");
    assert_eq!(event["data"]["content"], "你好");
    assert_eq!(event["seq"], 0);

    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/record-message"),
        json!({"message": "again"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["seq"], 1);
    let events = std::fs::read_to_string(dir.join("events.jsonl")).unwrap();
    let second: Value = serde_json::from_str(events.lines().nth(1).unwrap()).unwrap();
    assert_eq!(second["seq"], 1);

    let (status, body) = send_json(
        &router,
        Method::POST,
        "/api/sessions/session_20260102_000000_bbbbbbbb/record-message",
        json!({"message": "x"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "session not found");
}

#[tokio::test]
async fn mark_colony_spawned_persists_the_lock() {
    let (_dir, home) = temp_home();
    let id = "session_20260101_000000_aaaaaaaa";
    let dir = home.queen_session_dir("default", id);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("meta.json"), b"{\"title\":\"keep\"}").unwrap();
    let mut live = LiveSession::new(id, 1.0);
    live.queen_dir = Some(dir.clone());
    let state = GroupState::new(home).with_live(Arc::new(FakeRuntime {
        sessions: vec![live],
        ..FakeRuntime::default()
    }));
    let router = app(state);

    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/mark-colony-spawned"),
        json!({"colony_id": "c1"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["session_id"], id);
    assert_eq!(body["colony_spawned"], true);
    assert_eq!(body["spawned_colony_id"], "c1");
    let meta: Value =
        serde_json::from_slice(&std::fs::read(dir.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["colony_spawned"], true);
    assert_eq!(meta["spawned_colony_id"], "c1");
    assert_eq!(meta["title"], "keep");
    assert!(
        meta["spawned_colony_at"]
            .as_str()
            .unwrap()
            .ends_with("+00:00")
    );

    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/mark-colony-spawned"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "colony_id is required");
}

#[tokio::test]
async fn reveal_creates_the_folder_and_calls_the_hook() {
    let (_dir, home) = temp_home();
    let id = "session_20260101_000000_aaaaaaaa";
    let reveal = Arc::new(RecordingReveal::default());
    let state = GroupState::new(home.clone()).with_reveal(reveal.clone());
    let router = app(state);

    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/reveal"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let expected = home.queen_session_dir("default", id);
    assert_eq!(body["path"], expected.to_string_lossy().as_ref());
    assert!(expected.is_dir());
    {
        let recorded = reveal.paths.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0], expected);
    }

    let (status, _headers, bytes) = send(
        &router,
        Method::POST,
        "/api/sessions/..%5Cevil/reveal",
        Some("application/json"),
        b"{}".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(bytes, b"{\"error\":\"Invalid session id\"}".as_slice());
}

#[tokio::test]
async fn delete_history_removes_the_directory() {
    let (_dir, home) = temp_home();
    let id = "session_20260101_000000_aaaaaaaa";
    let dir = write_session(&home, "q", id, json!({}), &[]);
    let router = app(GroupState::new(home));
    let (status, body) = send_json(
        &router,
        Method::DELETE,
        &format!("/api/sessions/history/{id}"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"deleted": id}));
    assert!(!dir.exists());

    let (status, body) = send_json(
        &router,
        Method::DELETE,
        "/api/sessions/history/..%5Cevil",
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Invalid session id");
}

#[tokio::test]
async fn generic_delete_alias_rejects_unknown_pairs() {
    let (_dir, home) = temp_home();
    let router = app(GroupState::new(home));
    let (status, body) =
        send_json(&router, Method::DELETE, "/api/sessions/foo/bar", json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "Not Found");
}

#[tokio::test]
async fn reminders_return_the_empty_go_projection() {
    let (_dir, home) = temp_home();
    let id = "session_20260101_000000_aaaaaaaa";
    let router = app(GroupState::new(home));

    let (status, body) = get(&router, &format!("/api/sessions/{id}/reminders")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "session_id": id,
            "reminders": [],
            "pending": 0,
            "active": false,
        })
    );

    let (status, body) = send_json(
        &router,
        Method::DELETE,
        &format!("/api/sessions/{id}/reminders"),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"session_id": id, "cleared": 0}));
}

#[tokio::test]
async fn colony_skill_and_tool_views_are_sorted_or_empty() {
    let (_dir, home) = temp_home();
    let id = "session_20260101_000000_aaaaaaaa";
    let mut live = LiveSession::new(id, 1.0);
    live.colony_skills = Some(vec![
        json!({"name": "zeta", "description": "Z"}),
        json!({"name": "alpha", "description": "A"}),
    ]);
    live.colony_tools = Some(vec![
        json!({"name": "write", "provider": null}),
        json!({"name": "read", "provider": "system"}),
    ]);
    let state = GroupState::new(home.clone()).with_live(Arc::new(FakeRuntime {
        sessions: vec![live],
        ..FakeRuntime::default()
    }));
    let router = app(state);

    let (status, body) = get(&router, &format!("/api/sessions/{id}/colony/skills")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["skills"][0]["name"], "alpha");
    assert_eq!(body["skills"][1]["name"], "zeta");

    let (status, body) = get(&router, &format!("/api/sessions/{id}/colony/tools")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["tools"][0]["name"], "read");
    assert_eq!(body["tools"][0]["provider"], "system");
    assert_eq!(body["tools"][1]["name"], "write");

    // A live session with no bound colony answers empty lists.
    let bare_id = "session_20260102_000000_bbbbbbbb";
    let bare = GroupState::new(home).with_live(Arc::new(FakeRuntime {
        sessions: vec![LiveSession::new(bare_id, 1.0)],
        ..FakeRuntime::default()
    }));
    let bare_router = app(bare);
    let (status, body) = get(
        &bare_router,
        &format!("/api/sessions/{bare_id}/colony/skills"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"skills": []}));
    let (status, body) = get(
        &bare_router,
        &format!("/api/sessions/{bare_id}/colony/tools"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"tools": []}));

    let (status, body) = get(&bare_router, "/api/sessions/missing/colony/tools").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "Session 'missing' not found");
}

fn write_skill_installs(session_dir: &Path, requests: &Value) {
    std::fs::write(
        session_dir.join("skill_installs.json"),
        serde_json::to_vec_pretty(requests).unwrap(),
    )
    .unwrap();
}

#[tokio::test]
async fn skill_install_requests_list_and_decision() {
    let (_dir, home) = temp_home();
    let id = "session_20260101_000000_aaaaaaaa";
    let session_dir = home.queen_session_dir("q", id);
    std::fs::create_dir_all(&session_dir).unwrap();
    std::fs::create_dir_all(home.root.join("skills/alpha")).unwrap();
    write_skill_installs(
        &session_dir,
        &json!([
            {
                "id": "r1",
                "name": "alpha",
                "description": "一个技能",
                "body": "body",
                "files": [{"path": "a.md", "content": "x"}],
                "requested_at": "2026-01-01T00:00:00+00:00",
                "status": "pending"
            },
            {
                "id": "r2",
                "name": "beta",
                "description": "B",
                "body": "b",
                "files": [],
                "requested_at": "2026-01-01T00:00:00+00:00",
                "status": "approved"
            }
        ]),
    );
    let router = app(GroupState::new(home));

    let (status, body) = get(&router, &format!("/api/sessions/{id}/skill-installs")).await;
    assert_eq!(status, StatusCode::OK);
    let requests = body["requests"].as_array().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["id"], "r1");
    assert_eq!(requests[0]["description"], "一个技能");
    assert_eq!(requests[0]["files"][0]["path"], "a.md");
    assert_eq!(requests[0]["replaces"], true);

    // Invalid body / decision.
    let (status, _headers, bytes) = send(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/skill-installs/r1"),
        Some("application/json"),
        b"{bad".to_vec(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["error"],
        "invalid JSON body"
    );
    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/skill-installs/r1"),
        json!({"decision": "maybe"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "decision must be 'approve' or 'deny'");

    // Unknown / already decided.
    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/skill-installs/nope"),
        json!({"decision": "deny"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "no skill install request nope");
    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/skill-installs/r2"),
        json!({"decision": "deny"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        body["error"],
        "skill install request r2 was already approved"
    );

    // Approving needs the skill writer: explicit 501, request stays pending.
    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/skill-installs/r1"),
        json!({"decision": "approve"}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED);
    assert_eq!(body["error"], "skill installation is not available");

    // Denying is disk-only and succeeds.
    let (status, body) = send_json(
        &router,
        Method::POST,
        &format!("/api/sessions/{id}/skill-installs/r1"),
        json!({"decision": "deny"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["name"], "alpha");
    assert_eq!(body["decision"], "deny");
    assert_eq!(body["queen_told"], false);

    let stored: Value =
        serde_json::from_slice(&std::fs::read(session_dir.join("skill_installs.json")).unwrap())
            .unwrap();
    let stored = stored.as_array().unwrap();
    let r1 = stored.iter().find(|r| r["id"] == "r1").unwrap();
    assert_eq!(r1["status"], "denied");
    assert!(r1["decided_at"].as_str().unwrap().ends_with("+00:00"));
    let r2 = stored.iter().find(|r| r["id"] == "r2").unwrap();
    assert_eq!(r2["status"], "approved");

    let (status, body) = get(&router, &format!("/api/sessions/{id}/skill-installs")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, json!({"requests": []}));

    // The session-id shape is the upstream `[A-Za-z0-9_-]+` full match.
    let (status, body) = get(&router, "/api/sessions/bad.id/skill-installs").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["error"], "session not found");
}
