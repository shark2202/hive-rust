//! GAP-03 router tests: the `WorkerControl` injection seam.
//!
//! Requests are driven in-process with `tower::ServiceExt::oneshot`; no
//! sockets and no public network (R-020). A fake control covers the routes and
//! frame sequence; the default disk layer's process-group escalation is tested
//! with a local `sh`/`sleep` child in `worker_control`'s unit tests.

use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use hive_home::Home;
use hive_server_queens::{
    GroupState, StopAllOutcome, StopOutcome, WorkerControl, WorkerControlError, WorkerEvent,
    WorkerEventStream, WorkerSummary,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::mpsc;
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

fn worker_session(state: &GroupState) {
    fs::create_dir_all(
        state
            .home()
            .colonies_dir()
            .join("demo")
            .join("queens")
            .join("queen_growth")
            .join("sessions")
            .join("session_1"),
    )
    .unwrap();
}

async fn call(app: &Router, method: Method, uri: &str) -> (StatusCode, HeaderMap, Value, String) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, headers, value, text)
}

#[derive(Default)]
struct FakeControl {
    workers: Vec<WorkerSummary>,
    stops: Mutex<Vec<String>>,
    events: Mutex<Option<Vec<WorkerEvent>>>,
    missing: AtomicBool,
    unsupported: AtomicBool,
    terminated: AtomicBool,
}

impl FakeControl {
    fn with_workers(workers: Vec<WorkerSummary>) -> Self {
        Self {
            workers,
            ..Self::default()
        }
    }

    fn with_events(events: Vec<WorkerEvent>) -> Self {
        Self {
            events: Mutex::new(Some(events)),
            ..Self::default()
        }
    }

    fn stops(&self) -> Vec<String> {
        self.stops
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }
}

fn summary(worker_id: &str) -> WorkerSummary {
    WorkerSummary {
        worker_id: worker_id.to_string(),
        task: "do the thing".to_string(),
        status: "running".to_string(),
        is_active: true,
        duration_seconds: 1.5,
        started_at: 10.0,
        profile_name: "default".to_string(),
        ..WorkerSummary::default()
    }
}

#[async_trait]
impl WorkerControl for FakeControl {
    async fn list_live(&self, _session_id: &str) -> Vec<WorkerSummary> {
        self.workers.clone()
    }

    async fn stop(
        &self,
        _session_id: &str,
        worker_id: &str,
    ) -> Result<StopOutcome, WorkerControlError> {
        if self.missing.load(Ordering::SeqCst) {
            return Err(WorkerControlError::NotFound(format!(
                "Worker '{worker_id}' not found"
            )));
        }
        if self.unsupported.load(Ordering::SeqCst) {
            return Err(WorkerControlError::Unsupported(
                "worker has no recorded process group".to_string(),
            ));
        }
        if self.terminated.load(Ordering::SeqCst) {
            return Ok(StopOutcome::already_terminated(worker_id, "completed"));
        }
        self.stops
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .push(worker_id.to_string());
        Ok(StopOutcome {
            worker_id: worker_id.to_string(),
            stopped: true,
            status: "stopped".to_string(),
            reason: None,
            forced: false,
            mechanism: Some("process_group".to_string()),
        })
    }

    async fn stop_all(&self, session_id: &str) -> StopAllOutcome {
        let mut outcome = StopAllOutcome::default();
        for worker in &self.workers {
            if let Ok(detail) = self.stop(session_id, &worker.worker_id).await
                && detail.stopped
            {
                outcome.stopped.push(detail.worker_id);
            }
        }
        outcome
    }

    fn stream(&self, _session_id: &str) -> WorkerEventStream {
        let (sender, receiver) = mpsc::channel(16);
        if let Some(events) = self
            .events
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take()
        {
            for event in events {
                let _ = sender.try_send(event);
            }
        }
        WorkerEventStream::from_receiver(receiver)
    }

    async fn reap_timeline(
        &self,
        _session_id: &str,
        worker_id: &str,
    ) -> Result<Value, WorkerControlError> {
        Ok(json!({
            "worker_id": worker_id,
            "ordering_ok": true,
            "timestamps": {"report_published_at": 1.0, "done_callback_at": 2.0},
        }))
    }
}

fn with_control(state: GroupState, control: Arc<FakeControl>) -> GroupState {
    state.with_worker_control(control as Arc<dyn WorkerControl>)
}

#[tokio::test]
async fn worker_control_routes_are_503_without_injection() {
    let dir = tempfile::tempdir().unwrap();
    let shared = state(&dir);
    worker_session(&shared);
    let app = app(shared);

    for (method, uri) in [
        (Method::GET, "/api/sessions/session_1/workers/stream"),
        (Method::POST, "/api/sessions/session_1/workers/w1/stop"),
        (Method::POST, "/api/sessions/session_1/workers/stop-all"),
        (
            Method::GET,
            "/api/sessions/session_1/workers/w1/reap-timeline",
        ),
    ] {
        let (status, _, value, _) = call(&app, method.clone(), uri).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{method} {uri}");
        assert!(value["error"].is_string(), "{method} {uri}");
    }
}

#[tokio::test]
async fn injected_control_serves_list_stop_stop_all_and_reap() {
    let dir = tempfile::tempdir().unwrap();
    let shared = state(&dir);
    worker_session(&shared);
    let fake = Arc::new(FakeControl::with_workers(vec![
        summary("w1"),
        summary("w2"),
    ]));
    let app = app(with_control(shared, Arc::clone(&fake)));

    let (status, _, listed, _) = call(&app, Method::GET, "/api/sessions/session_1/workers").await;
    assert_eq!(status, StatusCode::OK);
    let ids: Vec<&str> = listed["workers"]
        .as_array()
        .expect("workers")
        .iter()
        .filter_map(|worker| worker["worker_id"].as_str())
        .collect();
    assert_eq!(ids, vec!["w1", "w2"]);

    let (status, _, stopped, _) = call(
        &app,
        Method::POST,
        "/api/sessions/session_1/workers/w1/stop",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(stopped["stopped"], json!(true));
    assert_eq!(stopped["worker_id"], json!("w1"));
    assert_eq!(stopped["detail"]["mechanism"], json!("process_group"));
    assert_eq!(fake.stops(), vec!["w1"]);

    let (status, _, all, _) = call(
        &app,
        Method::POST,
        "/api/sessions/session_1/workers/stop-all",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(all["stopped"], json!(["w1", "w2"]));
    assert_eq!(all["stopped_count"], json!(2));
    assert_eq!(fake.stops(), vec!["w1", "w1", "w2"]);

    let (status, _, timeline, _) = call(
        &app,
        Method::GET,
        "/api/sessions/session_1/workers/w1/reap-timeline",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(timeline["ordering_ok"], json!(true));
}

#[tokio::test]
async fn stop_error_paths_map_to_http_statuses() {
    let dir = tempfile::tempdir().unwrap();
    let shared = state(&dir);
    worker_session(&shared);

    let missing = Arc::new(FakeControl::with_workers(vec![summary("w1")]));
    missing.missing.store(true, Ordering::SeqCst);
    let router = app(with_control(shared.clone(), missing));
    let (status, _, value, _) = call(
        &router,
        Method::POST,
        "/api/sessions/session_1/workers/w9/stop",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["error"], json!("Worker 'w9' not found"));

    let unsupported = Arc::new(FakeControl::with_workers(vec![summary("w1")]));
    unsupported.unsupported.store(true, Ordering::SeqCst);
    let router = app(with_control(shared.clone(), unsupported));
    let (status, _, value, _) = call(
        &router,
        Method::POST,
        "/api/sessions/session_1/workers/w1/stop",
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(value["error"].as_str().unwrap().contains("process group"));

    let terminated = Arc::new(FakeControl::with_workers(vec![summary("w1")]));
    terminated.terminated.store(true, Ordering::SeqCst);
    let router = app(with_control(shared, terminated));
    let (status, _, value, _) = call(
        &router,
        Method::POST,
        "/api/sessions/session_1/workers/w1/stop",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["stopped"], json!(false));
    assert_eq!(value["reason"], json!("Worker already terminated"));
}

#[tokio::test]
async fn stream_emits_lifecycle_frames_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let shared = state(&dir);
    worker_session(&shared);
    let events = vec![
        WorkerEvent::Started {
            worker_id: "w1".into(),
            task: "do the thing".into(),
            status: "running".into(),
            is_active: true,
            started_at: 1.5,
            profile_name: "default".into(),
        },
        WorkerEvent::Output {
            worker_id: "w1".into(),
            content: "hello".into(),
            seq: 3,
        },
        WorkerEvent::Question {
            worker_id: "w1".into(),
            request_id: Some("r1".into()),
            question: "which?".into(),
        },
        WorkerEvent::Completed {
            worker_id: "w1".into(),
            status: "success".into(),
            summary: Some("done".into()),
            result: None,
        },
        WorkerEvent::Failed {
            worker_id: "w1".into(),
            status: "failed".into(),
            error: "boom".into(),
        },
    ];
    let fake = Arc::new(FakeControl::with_events(events));
    let app = app(with_control(shared, fake));

    let (status, headers, _, body) =
        call(&app, Method::GET, "/api/sessions/session_1/workers/stream").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get(header::CONTENT_TYPE).unwrap(),
        "text/event-stream"
    );
    assert_eq!(
        headers.get(header::CACHE_CONTROL).unwrap(),
        "no-cache, no-transform"
    );
    assert!(!body.contains(": keepalive"));

    let frames: Vec<&str> = body
        .split("\n\n")
        .filter(|frame| !frame.is_empty())
        .collect();
    assert_eq!(frames.len(), 5, "body: {body}");
    let expected = [
        "worker.started",
        "worker.output",
        "worker.question",
        "worker.completed",
        "worker.failed",
    ];
    for (frame, event_name) in frames.iter().zip(expected) {
        let mut lines = frame.lines();
        assert_eq!(lines.next(), Some(&format!("event: {event_name}")[..]));
        let data = lines
            .next()
            .and_then(|line| line.strip_prefix("data: "))
            .unwrap_or_else(|| panic!("data line: {frame}"));
        let payload: Value = serde_json::from_str(data).unwrap();
        assert_eq!(payload["worker_id"], json!("w1"), "{frame}");
    }
    assert_eq!(
        frames[0],
        "event: worker.started\ndata: {\"worker_id\":\"w1\",\"task\":\"do the thing\",\"status\":\"running\",\"is_active\":true,\"started_at\":1.5,\"profile_name\":\"default\"}"
    );
    assert!(frames[1].contains("\"content\":\"hello\""));
    assert!(frames[1].contains("\"seq\":3"));
    assert!(frames[2].contains("\"request_id\":\"r1\""));
    assert!(frames[3].contains("\"summary\":\"done\""));
    assert!(frames[4].contains("\"error\":\"boom\""));
}

#[tokio::test]
async fn stream_and_stop_reject_unknown_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let shared = state(&dir);
    worker_session(&shared);
    let fake = Arc::new(FakeControl::with_workers(vec![summary("w1")]));
    let app = app(with_control(shared, fake));

    let (status, _, value, _) =
        call(&app, Method::GET, "/api/sessions/missing/workers/stream").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["error"], json!("Session 'missing' not found"));

    let (status, _, value, _) =
        call(&app, Method::POST, "/api/sessions/missing/workers/w1/stop").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value["error"], json!("Session 'missing' not found"));
}

#[tokio::test]
async fn list_merges_live_workers_before_disk_history() {
    let dir = tempfile::tempdir().unwrap();
    let shared = state(&dir);
    worker_session(&shared);
    let disk = shared.home().colony_workers_dir("demo").join("w_disk");
    fs::create_dir_all(&disk).unwrap();
    fs::write(
        disk.join("meta.json"),
        serde_json::to_vec(&json!({
            "worker_id": "w_disk",
            "queen_session_id": "session_1",
            "task": "old",
            "spawned_at": 1.0,
        }))
        .unwrap(),
    )
    .unwrap();
    let fake = Arc::new(FakeControl::with_workers(vec![summary("w_live")]));
    let app = app(with_control(shared, fake));

    let (status, _, listed, _) = call(&app, Method::GET, "/api/sessions/session_1/workers").await;
    assert_eq!(status, StatusCode::OK);
    let ids: Vec<&str> = listed["workers"]
        .as_array()
        .expect("workers")
        .iter()
        .filter_map(|worker| worker["worker_id"].as_str())
        .collect();
    assert_eq!(ids, vec!["w_live", "w_disk"]);
    assert_eq!(listed["workers"][0]["is_active"], json!(true));
    assert_eq!(listed["workers"][1]["status"], json!("historical"));
}
