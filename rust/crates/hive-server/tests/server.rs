//! Router-level integration tests: status codes, headers, JSON envelopes,
//! static fallback, middleware and the contract-coverage inventory.
//!
//! Requests are driven in-process with `tower::ServiceExt::oneshot`; no
//! network sockets and no public network access (R-020).

use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use axum::routing::{get as get_route, post as post_route};
use hive_home::Home;
use hive_server::health::{
    EmptyResourceProvider, LiveSessionSummary, ResourceDefaults, ResourceProvider, SessionQuery,
};
use hive_server::{
    AccessLogLevel, AccessLogger, AppState, BootStatus, ExecutorState, RequestExecutorStats,
    ResourceThresholds, SseHub,
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn home(dir: &TempDir) -> Home {
    Home::new(dir.path())
}

fn base_state(dir: &TempDir) -> AppState {
    AppState::builder(home(dir))
        .disable_frontend()
        .cors(false)
        .boot_status(BootStatus::new())
        .build()
}

fn deterministic_state(dir: &TempDir) -> AppState {
    AppState::builder(home(dir))
        .disable_frontend()
        .cors(false)
        .boot_status(BootStatus::new())
        .resources(Arc::new(EmptyResourceProvider::with_defaults(
            ResourceDefaults::from_lookup(|_| None),
        )))
        .executor(Arc::new(FakeExecutor(ExecutorState {
            max_workers: 32,
            active: 0,
            queued: 0,
        })))
        .build()
}

struct FakeSessions(Vec<LiveSessionSummary>);

impl SessionQuery for FakeSessions {
    fn list_sessions(&self) -> Vec<LiveSessionSummary> {
        self.0.clone()
    }
}

struct FakeExecutor(ExecutorState);

impl RequestExecutorStats for FakeExecutor {
    fn state(&self) -> ExecutorState {
        self.0.clone()
    }
}

#[derive(Clone)]
struct RecordingResources {
    calls: Arc<Mutex<Vec<Option<i64>>>>,
    snapshot: Value,
    rollup: Value,
}

impl RecordingResources {
    fn new(snapshot: Value, rollup: Value) -> Self {
        Self {
            calls: Arc::new(Mutex::new(Vec::new())),
            snapshot,
            rollup,
        }
    }

    fn calls(&self) -> Vec<Option<i64>> {
        self.calls.lock().unwrap().clone()
    }
}

impl ResourceProvider for RecordingResources {
    fn rollup(&self) -> Value {
        self.rollup.clone()
    }

    fn snapshot(&self, history_n: Option<i64>) -> Value {
        self.calls.lock().unwrap().push(history_n);
        self.snapshot.clone()
    }
}

#[derive(Clone, Default)]
struct CaptureLogger {
    lines: Arc<Mutex<Vec<(AccessLogLevel, String)>>>,
}

impl CaptureLogger {
    fn lines(&self) -> Vec<(AccessLogLevel, String)> {
        self.lines.lock().unwrap().clone()
    }
}

impl AccessLogger for CaptureLogger {
    fn log(&self, level: AccessLogLevel, line: &str) {
        self.lines.lock().unwrap().push((level, line.to_string()));
    }
}

async fn send(router: Router, request: Request<Body>) -> (StatusCode, HeaderMap, Bytes) {
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, headers, bytes)
}

fn get(uri: &str) -> Request<Body> {
    Request::builder()
        .method(Method::GET)
        .uri(uri)
        .body(Body::empty())
        .unwrap()
}

fn post(uri: &str, body: &'static str) -> Request<Body> {
    Request::builder()
        .method(Method::POST)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap()
}

fn json_body(bytes: &Bytes) -> Value {
    serde_json::from_slice(bytes).expect("JSON body")
}

fn header(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string)
}

fn write_dist(dir: &TempDir) -> std::path::PathBuf {
    let dist = dir.path().join("dist");
    std::fs::create_dir_all(dist.join("assets")).unwrap();
    std::fs::write(
        dist.join("index.html"),
        "<!doctype html><title>Hive</title>",
    )
    .unwrap();
    std::fs::write(dist.join("app.js"), "console.log('hive')").unwrap();
    dist
}

// ---------------------------------------------------------------------------
// Health
// ---------------------------------------------------------------------------

#[tokio::test]
async fn health_empty_runtime_matches_upstream_shape() {
    let dir = tempfile::tempdir().unwrap();
    let router = hive_server::build_router(deterministic_state(&dir));
    let (status, headers, bytes) = send(router, get("/api/health")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        header(&headers, "content-type")
            .unwrap_or_default()
            .starts_with("application/json")
    );
    assert_eq!(
        header(&headers, "cache-control").as_deref(),
        Some("no-store")
    );
    let body = json_body(&bytes);
    assert_eq!(body["status"], "ok");
    assert_eq!(body["sessions"], 0);
    assert_eq!(body["agents_loaded"], 0);
    assert_eq!(body["resources"], json!({"verdict": "unknown"}));
    assert_eq!(
        body["request_executor"],
        json!({"max_workers": 32, "active": 0, "queued": 0})
    );
    // Field order is contractual for consumers that read raw text.
    let text = std::str::from_utf8(&bytes).unwrap();
    let positions: Vec<usize> = [
        "status",
        "sessions",
        "agents_loaded",
        "resources",
        "request_executor",
    ]
    .iter()
    .map(|key| text.find(&format!("\"{key}\"")).expect(key))
    .collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
}

#[tokio::test]
async fn health_counts_sessions_and_agents_loaded() {
    let dir = tempfile::tempdir().unwrap();
    let resources = Arc::new(RecordingResources::new(
        json!({"snapshot": true}),
        json!({"verdict": "ok", "avail_mb": 512, "renderers": 1}),
    ));
    let state = AppState::builder(home(&dir))
        .disable_frontend()
        .cors(false)
        .boot_status(BootStatus::new())
        .sessions(Arc::new(FakeSessions(vec![
            LiveSessionSummary {
                id: "a".to_string(),
                colony_id: Some("colony_a".to_string()),
            },
            LiveSessionSummary {
                id: "b".to_string(),
                colony_id: None,
            },
            // Python counts any non-None colony_id, including the empty string.
            LiveSessionSummary {
                id: "c".to_string(),
                colony_id: Some(String::new()),
            },
        ])))
        .resources(resources)
        .executor(Arc::new(FakeExecutor(ExecutorState {
            max_workers: 8,
            active: 2,
            queued: 3,
        })))
        .build();
    let router = hive_server::build_router(state);
    let (status, _, bytes) = send(router, get("/api/health")).await;
    assert_eq!(status, StatusCode::OK);
    let body = json_body(&bytes);
    assert_eq!(body["sessions"], 3);
    assert_eq!(body["agents_loaded"], 2);
    assert_eq!(body["resources"]["verdict"], "ok");
    assert_eq!(
        body["request_executor"],
        json!({"max_workers": 8, "active": 2, "queued": 3})
    );
}

#[tokio::test]
async fn health_resources_default_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let router = hive_server::build_router(deterministic_state(&dir));
    let (status, headers, bytes) = send(router, get("/api/health/resources")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        header(&headers, "cache-control").as_deref(),
        Some("no-store")
    );
    let body = json_body(&bytes);
    assert_eq!(body["available"], false);
    assert_eq!(body["interval_s"], json!(15.0));
    assert_eq!(body["history"], json!([]));
    assert_eq!(body["verdict"], "unknown");
    assert_eq!(body["thresholds"]["warn_avail_mb"], json!(0.25));
    assert_eq!(body["thresholds"]["crit_avail_mb"], json!(0.15));
    let text = std::str::from_utf8(&bytes).unwrap();
    let positions: Vec<usize> = [
        "available",
        "interval_s",
        "thresholds",
        "history",
        "verdict",
    ]
    .iter()
    .map(|key| text.find(&format!("\"{key}\"")).expect(key))
    .collect();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
}

#[tokio::test]
async fn health_resources_query_semantics_reach_the_provider() {
    let dir = tempfile::tempdir().unwrap();
    let resources = Arc::new(RecordingResources::new(json!({"ok": true}), json!({})));
    let state = AppState::builder(home(&dir))
        .disable_frontend()
        .cors(false)
        .boot_status(BootStatus::new())
        .resources(resources.clone())
        .build();
    let router = hive_server::build_router(state);

    for (uri, expected) in [
        ("/api/health/resources", Some(120)),
        ("/api/health/resources?history=5", Some(5)),
        ("/api/health/resources?history=bogus", Some(120)),
        ("/api/health/resources?history=0", Some(0)),
        ("/api/health/resources?full=0&history=7", Some(7)),
        ("/api/health/resources?full=1", None),
        ("/api/health/resources?full=TRUE", None),
    ] {
        let (status, _, _) = send(router.clone(), get(uri)).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert_eq!(resources.calls().last().cloned(), Some(expected), "{uri}");
    }
}

// ---------------------------------------------------------------------------
// Startup / version / features
// ---------------------------------------------------------------------------

#[tokio::test]
async fn startup_status_reports_stages() {
    let dir = tempfile::tempdir().unwrap();
    let boot = BootStatus::new();
    let state = AppState::builder(home(&dir))
        .disable_frontend()
        .cors(false)
        .boot_status(boot.clone())
        .build();
    let router = hive_server::build_router(state);

    boot.report("Preparing queen session", "queen_a");
    let (status, _, bytes) = send(router.clone(), get("/api/startup-status")).await;
    assert_eq!(status, StatusCode::OK);
    let body = json_body(&bytes);
    assert_eq!(body["ready"], false);
    assert_eq!(body["stage"], "Preparing queen session");
    assert_eq!(body["detail"], "queen_a");
    assert!(body["updated_at"].is_number());
    assert_eq!(body["history"].as_array().unwrap().len(), 1);
    assert_eq!(body["history"][0]["stage"], "Preparing queen session");

    boot.mark_ready_default();
    let (_, _, bytes) = send(router, get("/api/startup-status")).await;
    let body = json_body(&bytes);
    assert_eq!(body["ready"], true);
    assert_eq!(body["stage"], "Ready");
    assert_eq!(body["detail"], "");
    assert_eq!(body["history"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn version_reports_port_and_upstream_pin() {
    let dir = tempfile::tempdir().unwrap();
    let router = hive_server::build_router(base_state(&dir));
    let (status, _, bytes) = send(router, get("/api/version")).await;
    assert_eq!(status, StatusCode::OK);
    let body = json_body(&bytes);
    assert_eq!(body["version"], "1.0.15-rs.1");
    assert_eq!(body["upstream"], "aden-hive 1.0.15");
    assert_eq!(body["upstream_commit"].as_str().unwrap().len(), 40);
}

#[tokio::test]
async fn features_endpoints_share_the_config_getters() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("configuration.json"),
        r#"{"adaptive_tool_budget": false, "memory_timeline": true}"#,
    )
    .unwrap();
    let expected = Value::Object(hive_server::features::feature_flags(&home(&dir)));
    let router = hive_server::build_router(base_state(&dir));

    for uri in ["/api/features", "/api/config/features"] {
        let (status, _, bytes) = send(router.clone(), get(uri)).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        let body = json_body(&bytes);
        assert!(body["features"].is_object());
        assert_eq!(body["features"], expected, "{uri}");
        assert_eq!(
            body["features"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>(),
            vec![
                "adaptive_tool_budget",
                "email_senders",
                "memory_timeline",
                "stall_check"
            ]
        );
    }
}

// ---------------------------------------------------------------------------
// Static dashboard
// ---------------------------------------------------------------------------

#[tokio::test]
async fn static_assets_and_spa_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let dist = write_dist(&dir);
    let state = AppState::builder(home(&dir))
        .frontend_dist(&dist)
        .cors(false)
        .boot_status(BootStatus::new())
        .build();
    let router = hive_server::build_router(state);

    let (status, headers, bytes) = send(router.clone(), get("/app.js")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, Bytes::from_static(b"console.log('hive')"));
    assert!(
        header(&headers, "content-type")
            .unwrap()
            .contains("javascript")
    );
    assert_eq!(header(&headers, "cache-control"), None);
    assert!(header(&headers, "last-modified").is_some());

    for uri in [
        "/",
        "/colonies/colony_a",
        "/assets/missing.js",
        "/api/nonexistent",
    ] {
        let (status, headers, bytes) = send(router.clone(), get(uri)).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert_eq!(
            bytes,
            Bytes::from_static(b"<!doctype html><title>Hive</title>"),
            "{uri}"
        );
        assert!(
            header(&headers, "content-type")
                .unwrap()
                .contains("text/html"),
            "{uri}"
        );
        let expected_cache = if uri.starts_with("/api/") {
            Some("no-store")
        } else {
            None
        };
        assert_eq!(
            header(&headers, "cache-control").as_deref(),
            expected_cache,
            "{uri}"
        );
    }
}

#[tokio::test]
async fn static_traversal_falls_back_to_index() {
    let dir = tempfile::tempdir().unwrap();
    let dist = write_dist(&dir);
    std::fs::write(dir.path().join("secret.txt"), "top-secret").unwrap();
    let state = AppState::builder(home(&dir))
        .frontend_dist(&dist)
        .cors(false)
        .boot_status(BootStatus::new())
        .build();
    let router = hive_server::build_router(state);

    for uri in [
        "/%2e%2e/secret.txt",
        "/..%2fsecret.txt",
        "/%2e%2e%2fsecret.txt",
    ] {
        let (status, _, bytes) = send(router.clone(), get(uri)).await;
        assert_eq!(status, StatusCode::OK, "{uri}");
        assert_ne!(bytes, Bytes::from_static(b"top-secret"), "{uri}");
    }
}

#[tokio::test]
async fn head_static_returns_headers_without_body() {
    let dir = tempfile::tempdir().unwrap();
    let dist = write_dist(&dir);
    let state = AppState::builder(home(&dir))
        .frontend_dist(&dist)
        .cors(false)
        .boot_status(BootStatus::new())
        .build();
    let router = hive_server::build_router(state);
    let request = Request::builder()
        .method(Method::HEAD)
        .uri("/app.js")
        .body(Body::empty())
        .unwrap();
    let (status, headers, bytes) = send(router, request).await;
    assert_eq!(status, StatusCode::OK);
    assert!(bytes.is_empty());
    assert_eq!(header(&headers, "content-length").as_deref(), Some("19"));
}

#[tokio::test]
async fn unknown_paths_without_dist_are_404_and_wrong_methods_are_405() {
    let dir = tempfile::tempdir().unwrap();
    let router = hive_server::build_router(base_state(&dir));

    let (status, _, bytes) = send(router.clone(), get("/nope")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(bytes, Bytes::from_static(b"404: Not Found"));

    let (status, headers, _) = send(router, post("/api/health", "{}")).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert!(
        header(&headers, "allow")
            .unwrap_or_default()
            .contains("GET")
    );
}

#[tokio::test]
async fn post_to_unknown_path_with_dist_is_405_like_the_catch_all() {
    let dir = tempfile::tempdir().unwrap();
    let dist = write_dist(&dir);
    let state = AppState::builder(home(&dir))
        .frontend_dist(&dist)
        .cors(false)
        .boot_status(BootStatus::new())
        .build();
    let router = hive_server::build_router(state);
    let (status, headers, _) = send(router, post("/not-a-route", "{}")).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(header(&headers, "allow").as_deref(), Some("GET, HEAD"));
}

// ---------------------------------------------------------------------------
// Middleware
// ---------------------------------------------------------------------------

#[tokio::test]
async fn request_id_is_preserved_or_generated() {
    let dir = tempfile::tempdir().unwrap();
    let router = hive_server::build_router(base_state(&dir));

    let request = Request::builder()
        .uri("/api/health")
        .header("x-request-id", "client-request-1")
        .body(Body::empty())
        .unwrap();
    let (_, headers, _) = send(router.clone(), request).await;
    assert_eq!(
        header(&headers, "x-request-id").as_deref(),
        Some("client-request-1")
    );

    let (_, headers, _) = send(router.clone(), get("/api/health")).await;
    let generated = header(&headers, "x-request-id").expect("generated id");
    assert_eq!(generated.len(), 36);

    let request = Request::builder()
        .uri("/api/health")
        .header("x-request-id", "bad id")
        .body(Body::empty())
        .unwrap();
    let (_, headers, _) = send(router, request).await;
    assert_ne!(header(&headers, "x-request-id").as_deref(), Some("bad id"));
}

#[tokio::test]
async fn cors_allows_localhost_origins_only() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::builder(home(&dir))
        .disable_frontend()
        .cors(true)
        .boot_status(BootStatus::new())
        .build();
    let router = hive_server::build_router(state);

    let preflight = Request::builder()
        .method(Method::OPTIONS)
        .uri("/api/health")
        .header(header::ORIGIN, "http://localhost:3000")
        .body(Body::empty())
        .unwrap();
    let (status, headers, _) = send(router.clone(), preflight).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(
        header(&headers, "access-control-allow-origin").as_deref(),
        Some("http://localhost:3000")
    );
    assert_eq!(
        header(&headers, "access-control-allow-methods").as_deref(),
        Some("GET, POST, PUT, PATCH, DELETE, OPTIONS")
    );
    assert_eq!(
        header(&headers, "access-control-max-age").as_deref(),
        Some("3600")
    );

    let request = Request::builder()
        .uri("/api/health")
        .header(header::ORIGIN, "http://127.0.0.1:8080")
        .body(Body::empty())
        .unwrap();
    let (_, headers, _) = send(router.clone(), request).await;
    assert_eq!(
        header(&headers, "access-control-allow-origin").as_deref(),
        Some("http://127.0.0.1:8080")
    );

    let request = Request::builder()
        .uri("/api/health")
        .header(header::ORIGIN, "https://example.com")
        .body(Body::empty())
        .unwrap();
    let (_, headers, _) = send(router.clone(), request).await;
    assert_eq!(header(&headers, "access-control-allow-origin"), None);

    let (status, headers, _) = send(router, get("/api/health")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header(&headers, "access-control-allow-origin"), None);
}

#[tokio::test]
async fn cors_can_be_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let router = hive_server::build_router(deterministic_state(&dir));
    let preflight = Request::builder()
        .method(Method::OPTIONS)
        .uri("/api/health")
        .header(header::ORIGIN, "http://localhost:3000")
        .body(Body::empty())
        .unwrap();
    let (status, headers, _) = send(router, preflight).await;
    // Without the CORS middleware, OPTIONS reaches the route's method router.
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(header(&headers, "access-control-allow-origin"), None);
}

#[tokio::test]
async fn desktop_token_is_enforced_with_queen_mail_bypass() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::builder(home(&dir))
        .disable_frontend()
        .cors(false)
        .boot_status(BootStatus::new())
        .desktop_token(Some("desktop-secret".to_string()))
        .build();
    let router = hive_server::build_router(state);

    let (status, _, bytes) = send(router.clone(), get("/api/health")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(json_body(&bytes), json!({"error": "unauthorized"}));

    let request = Request::builder()
        .uri("/api/health")
        .header("x-hive-token", "wrong")
        .body(Body::empty())
        .unwrap();
    let (status, _, _) = send(router.clone(), request).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let request = Request::builder()
        .uri("/api/health")
        .header("x-hive-token", "desktop-secret")
        .body(Body::empty())
        .unwrap();
    let (status, _, _) = send(router.clone(), request).await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, _) = send(router, get("/api/queen-mail/anything")).await;
    assert_ne!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn panic_boundary_returns_generic_500_without_leaking_text() {
    let dir = tempfile::tempdir().unwrap();
    let logger = CaptureLogger::default();
    let state = AppState::builder(home(&dir))
        .disable_frontend()
        .cors(false)
        .boot_status(BootStatus::new())
        .access_logger(Arc::new(logger.clone()))
        .build();
    async fn boom() -> &'static str {
        panic!("secret internal detail")
    }
    let router = Router::new().route("/api/boom", get_route(boom));
    let router = hive_server::apply_global_layers(router, state);
    let (status, _, bytes) = send(router.clone(), get("/api/boom")).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(json_body(&bytes), json!({"error": "Internal server error"}));
    assert!(!String::from_utf8_lossy(&bytes).contains("secret internal detail"));
    let lines = logger.lines();
    assert!(
        lines
            .iter()
            .any(|(_, line)| line.contains("[error_middleware] GET /api/boom")),
        "{lines:?}"
    );
    assert_eq!(
        lines.last().map(|entry| entry.0),
        Some(AccessLogLevel::Warn)
    );
}

#[tokio::test]
async fn request_body_limit_answers_413() {
    let dir = tempfile::tempdir().unwrap();
    let state = AppState::builder(home(&dir))
        .disable_frontend()
        .cors(false)
        .boot_status(BootStatus::new())
        .max_body_bytes(8)
        .build();
    let router = Router::new().route("/echo", post_route(|body: Bytes| async move { body }));
    let router = hive_server::apply_global_layers(router, state);

    let (status, _, bytes) = send(router.clone(), post("/echo", "12345678")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, Bytes::from_static(b"12345678"));

    let (status, _, _) = send(router, post("/echo", "123456789")).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn access_log_records_status_and_redacts_query_values() {
    let dir = tempfile::tempdir().unwrap();
    let logger = CaptureLogger::default();
    let state = AppState::builder(home(&dir))
        .disable_frontend()
        .cors(false)
        .boot_status(BootStatus::new())
        .access_logger(Arc::new(logger.clone()))
        .build();
    let router = hive_server::build_router(state);

    let (status, _, _) = send(router.clone(), get("/api/health")).await;
    assert_eq!(status, StatusCode::OK);
    let lines = logger.lines();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].0, AccessLogLevel::Info);
    assert!(
        lines[0].1.contains("[access] GET /api/health -> 200 ("),
        "{:?}",
        lines[0].1
    );
    assert!(lines[0].1.ends_with("ms)"));

    let (status, _, _) = send(
        router,
        get("/api/config/callback?code=one-time&state=visible&access_token=secret-value"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let lines = logger.lines();
    let line = &lines.last().unwrap().1;
    assert_eq!(lines.last().unwrap().0, AccessLogLevel::Warn);
    assert!(!line.contains("one-time"), "{line}");
    assert!(!line.contains("secret-value"), "{line}");
    assert!(line.contains("state=visible"), "{line}");
    assert!(line.contains("code=REDACTED"), "{line}");
    assert!(line.contains("access_token=REDACTED"), "{line}");
}

#[tokio::test]
async fn runtime_logs_poll_is_quiet_on_success() {
    let dir = tempfile::tempdir().unwrap();
    let logger = CaptureLogger::default();
    let state = AppState::builder(home(&dir))
        .disable_frontend()
        .cors(false)
        .boot_status(BootStatus::new())
        .access_logger(Arc::new(logger.clone()))
        .build();
    let router = Router::new().route("/api/runtime-logs", get_route(|| async { "ok" }));
    let router = hive_server::apply_global_layers(router, state);

    let (status, _, _) = send(router.clone(), get("/api/runtime-logs")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(logger.lines().is_empty());

    let (status, _, _) = send(router, get("/api/other?missing=1")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(logger.lines().len(), 1);
}

// ---------------------------------------------------------------------------
// Route inventory / OpenAPI contract
// ---------------------------------------------------------------------------

fn openapi_path() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../contracts/openapi.json")
}

fn method_key(method: &str) -> Option<&'static str> {
    match method {
        "GET" => Some("get"),
        "POST" => Some("post"),
        "PUT" => Some("put"),
        "PATCH" => Some("patch"),
        "DELETE" => Some("delete"),
        "HEAD" => Some("head"),
        "OPTIONS" => Some("options"),
        "TRACE" => Some("trace"),
        _ => None,
    }
}

#[test]
fn registered_routes_match_the_frozen_openapi_contract() {
    let document: Value =
        serde_json::from_str(&std::fs::read_to_string(openapi_path()).unwrap()).unwrap();
    let paths = document["paths"].as_object().expect("paths object");

    let mut operations = 0;
    for item in paths.values() {
        operations += item
            .as_object()
            .map(|methods| {
                methods
                    .keys()
                    .filter(|key| method_key_upper(key).is_some())
                    .count()
            })
            .unwrap_or(0);
    }
    assert_eq!(operations, hive_server::OPENAPI_OPERATION_TOTAL);
    assert_eq!(hive_server::OPENAPI_OPERATION_TOTAL, 226);

    let mut seen = std::collections::BTreeSet::new();
    for route in hive_server::REGISTERED_ROUTES {
        assert!(
            seen.insert((route.method, route.path)),
            "duplicate inventory entry {} {}",
            route.method,
            route.path
        );
        let method = method_key(route.method).expect("known method");
        let documented = paths
            .get(route.path)
            .and_then(Value::as_object)
            .map(|methods| methods.contains_key(method))
            .unwrap_or(false);
        if route.upstream {
            assert!(
                documented,
                "{} {} missing from OpenAPI",
                route.method, route.path
            );
        } else {
            assert!(
                !documented,
                "{} {} is marked port-only but exists upstream",
                route.method, route.path
            );
        }
    }

    assert_eq!(hive_server::routes::upstream_route_count(), 4);
    assert_eq!(hive_server::REGISTERED_ROUTES.len(), 6);
}

fn method_key_upper(key: &str) -> Option<&'static str> {
    match key {
        "get" => Some("GET"),
        "post" => Some("POST"),
        "put" => Some("PUT"),
        "patch" => Some("PATCH"),
        "delete" => Some("DELETE"),
        "head" => Some("HEAD"),
        "options" => Some("OPTIONS"),
        "trace" => Some("TRACE"),
        _ => None,
    }
}

#[tokio::test]
async fn every_registered_route_is_served() {
    let dir = tempfile::tempdir().unwrap();
    let router = hive_server::build_router(deterministic_state(&dir));
    for route in hive_server::REGISTERED_ROUTES {
        assert_eq!(route.method, "GET");
        let (status, _, _) = send(router.clone(), get(route.path)).await;
        assert_eq!(status, StatusCode::OK, "{} {}", route.method, route.path);
    }
}

// ---------------------------------------------------------------------------
// SSE wiring smoke: the hub is available to route groups through AppState.
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sse_hub_is_independent_of_the_http_state() {
    let hub = SseHub::new();
    let subscription = hub.subscribe(1);
    assert_eq!(hub.subscriber_count(), 1);
    drop(subscription);
    assert_eq!(hub.subscriber_count(), 0);
    assert_eq!(ResourceThresholds::default().warn_renderers, 45);
}
