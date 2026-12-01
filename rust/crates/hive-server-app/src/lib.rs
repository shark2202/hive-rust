//! Composition and process entry for `hive serve`.
//!
//! Trace: SRV-01, SRV-24. Upstream: `framework/server/app.py::create_app` and
//! the `hive serve` / `hive open` CLI paths. This crate wires the server core
//! now; route-group routers are merged here as they land.

#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use hive_home::Home;
use hive_queen::profile_store::DefaultQueens;
use hive_server::{AppState, FrontendDist, apply_global_layers, base_router};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Server startup failure.
#[derive(Debug, Error)]
pub enum ServeError {
    #[error("home: {0}")]
    Home(String),
    #[error("bind {addr}: {source}")]
    Bind {
        addr: String,
        source: std::io::Error,
    },
    #[error("serve: {0}")]
    Serve(String),
}

/// Options for one server process.
#[derive(Clone, Debug)]
pub struct ServeOptions {
    /// Bind address (`127.0.0.1` by default, matching upstream).
    pub host: String,
    /// Port.
    pub port: u16,
    /// Open the dashboard after the listener is ready.
    pub open: bool,
    /// Optional external dashboard build.
    pub frontend_dist: Option<PathBuf>,
}

impl Default for ServeOptions {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 8787,
            open: false,
            frontend_dist: None,
        }
    }
}

/// Build the complete router (core routes; group routers merge here later).
pub fn build_app(home: Home, frontend_dist: Option<PathBuf>) -> Router {
    let mut state = AppState::new(home);
    if let Some(dir) = frontend_dist
        && let Some(dist) = FrontendDist::resolve(dir)
    {
        state.frontend_dist = Some(dist);
    }
    build_app_with_state(state)
}

/// Build the router from a prepared state (tests inject seams here).
///
/// Route-group routers are merged before the global middleware stack so every
/// route shares the upstream layer order.
pub fn build_app_with_state(state: AppState) -> Router {
    let home = state.home.clone();
    let runtime = std::sync::Arc::new(hive_server_runtime::LocalSessionRuntime::new(home.clone()));
    let mut state = state;
    state.sessions = Some(runtime.clone());
    state.events = Some(runtime.clone());
    let base = base_router(state.clone());
    let sessions = hive_server_sessions::router().with_state(
        hive_server_sessions::GroupState::new(home.clone())
            .with_live(runtime.clone())
            .with_events(runtime.clone()),
    );
    // INFALLIBLE: the bundled YAMLs are compiled in and covered by a test.
    let defaults = DefaultQueens::bundled().expect("bundled queen profiles are valid");
    let queens = hive_server_queens::router().with_state(
        hive_server_queens::GroupState::new(home.clone())
            .with_defaults(defaults)
            .with_sessions(runtime.clone())
            // GAP-03: disk-backed worker control (pid/pgid workers); in-process
            // workers still answer Unsupported until the runtime injects its own.
            .with_worker_control(Arc::new(
                hive_server_queens::worker_control::DiskWorkerControl::new(home.clone()),
            )),
    );
    // ADR-026: the generated upstream credential catalog is available, so the
    // specs endpoint serves 114 rows instead of upstream's missing-import 500.
    let config = hive_server_config::router().with_state(
        hive_server_config::GroupState::new(home.clone())
            .with_credential_specs(hive_credentials::specs_generated::upstream_specs()),
    );
    let global = hive_server_global::router().with_state(hive_server_global::GroupState::new());
    // Dashboard hosting stays with `hive-server`'s static fallback in this
    // composition; the browser group only owns browser/discover routes.
    let browser_state = hive_server_browser::GroupState::new(home);
    let browser = hive_server_browser::router().with_state(browser_state);
    apply_global_layers(
        base.merge(sessions)
            .merge(queens)
            .merge(config)
            .merge(global)
            .merge(browser),
        state,
    )
}

/// Run the server until SIGINT/SIGTERM (or the listener fails).
pub async fn serve(home: Home, options: ServeOptions) -> Result<(), ServeError> {
    let addr: SocketAddr = format!("{}:{}", options.host, options.port)
        .parse()
        .map_err(|error| ServeError::Home(format!("invalid bind address: {error}")))?;
    let app = build_app(home.clone(), options.frontend_dist.clone());
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|source| ServeError::Bind {
            addr: addr.to_string(),
            source,
        })?;
    let local = listener.local_addr().unwrap_or(addr);
    if options.open {
        let url = format!("http://{local}/");
        std::thread::spawn(move || {
            let _ = hive_foundation::platform::open_path(std::path::Path::new(&url));
        });
    }
    write_server_marker(&home, local.port());
    eprintln!("hive server listening on http://{local}");
    let result = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|error| ServeError::Serve(error.to_string()));
    clear_server_marker(&home);
    result
}

fn server_marker_path(home: &Home) -> PathBuf {
    home.root.join("maintenance").join("server.lock")
}

#[derive(Debug, Serialize, Deserialize)]
struct ServerMarker {
    pid: u32,
    port: u16,
    started_at: f64,
}

fn write_server_marker(home: &Home, port: u16) {
    let marker = ServerMarker {
        pid: std::process::id(),
        port,
        started_at: hive_foundation::clock::epoch_seconds(),
    };
    if let Err(error) =
        hive_foundation::atomicfs::write_json(&server_marker_path(home), &marker, Some(0o600))
    {
        eprintln!("janitor: failed to write server marker: {error}");
    }
}

fn clear_server_marker(home: &Home) {
    let path = server_marker_path(home);
    let Ok(marker) = hive_foundation::atomicfs::read_json::<ServerMarker>(&path) else {
        return;
    };
    if marker.pid == std::process::id() {
        let _ = std::fs::remove_file(path);
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

/// Build a router with the process `HIVE_HOME` resolved.
pub fn build_app_from_env() -> Result<Router, ServeError> {
    let home = hive_home::resolve().map_err(|error| ServeError::Home(error.to_string()))?;
    Ok(build_app(home, None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    fn home() -> Home {
        Home::new(std::env::temp_dir().join("hive-server-app-test-home"))
    }

    #[tokio::test]
    async fn health_is_served() {
        let app = build_app(home(), None);
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["status"], "ok");
    }

    #[tokio::test]
    async fn unknown_api_route_is_404() {
        let app = build_app(home(), None);
        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/definitely-not-a-route")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn serve_binds_and_answers() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = build_app(home(), None);
        let handle = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let url = format!("http://{addr}/api/health");
        let response = reqwest_get(&url).await;
        assert_eq!(response, 200);
        handle.abort();
    }

    // Small dependency-free GET so the composition test does not pull reqwest.
    async fn reqwest_get(url: &str) -> u16 {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let without_scheme = url.trim_start_matches("http://");
        let (authority, path) = without_scheme.split_once('/').unwrap();
        let mut stream = tokio::net::TcpStream::connect(authority).await.unwrap();
        let request =
            format!("GET /{path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        response
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok())
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod composition_tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use tower::ServiceExt;

    fn home() -> Home {
        let dir = std::env::temp_dir().join(format!("hive-app-compose-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        Home::new(dir)
    }

    async fn get(app: Router, uri: &str) -> (StatusCode, axum::http::HeaderMap, String) {
        let response = app
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = axum::body::to_bytes(response.into_body(), 8 << 20)
            .await
            .unwrap();
        (status, headers, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn session_history_route_is_merged() {
        let (status, _, body) = get(build_app(home(), None), "/api/sessions/history").await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
        assert!(
            body.starts_with('[') || body.starts_with('{'),
            "body: {body}"
        );
    }

    #[tokio::test]
    async fn queen_profiles_include_bundled_defaults() {
        let (status, _, body) = get(build_app(home(), None), "/api/queen/profiles").await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
        let value: serde_json::Value = serde_json::from_str(&body).unwrap();
        let queens = value["queens"].as_array().expect("queens array");
        assert_eq!(queens.len(), 13, "body: {body}");
        assert!(queens.iter().any(|queen| queen["id"] == "queen_growth"));
    }

    #[tokio::test]
    async fn config_routes_are_merged_and_shared_layers_apply() {
        let (status, headers, body) = get(build_app(home(), None), "/api/config/llm").await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        assert!(headers.contains_key("x-request-id"));

        let response = build_app(home(), None)
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/config/features")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"stall_check":true}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_ne!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn colony_notifications_are_owned_once() {
        let (status, _, body) =
            get(build_app(home(), None), "/api/colony/demo/notifications").await;
        // Owned by the config group (not the queens stub): a missing colony
        // is a domain 404, not an unrouted path or a 405.
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.contains("Colony 'demo' not found"), "body: {body}");
    }

    #[tokio::test]
    async fn explicit_frontend_dist_is_served() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("index.html"), "<html>dashboard</html>").unwrap();
        let app = build_app(home(), Some(dir.path().to_path_buf()));
        let (status, _, body) = get(app, "/").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("dashboard"), "body: {body}");
    }

    #[tokio::test]
    async fn server_marker_is_written_and_cleared() {
        let home = home();
        let path = server_marker_path(&home);
        let _ = std::fs::remove_file(&path);
        write_server_marker(&home, 1234);
        let marker: ServerMarker = hive_foundation::atomicfs::read_json(&path).unwrap();
        assert_eq!(marker.pid, std::process::id());
        assert_eq!(marker.port, 1234);
        clear_server_marker(&home);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn global_browser_and_discover_are_merged() {
        let (status, _, body) = get(build_app(home(), None), "/api/global/data/tables").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "body: {body}");
        let (status, _, _) = get(build_app(home(), None), "/api/browser/status").await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, _) = get(build_app(home(), None), "/api/discover").await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn non_get_unknown_path_is_404_without_dashboard() {
        let response = build_app(home(), None)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/no-such-page")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn sessions_create_list_and_chat_without_llm() {
        let home = home();
        let app = build_app(home.clone(), None);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/sessions")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"queen_name":"default"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let id = value["session_id"]
            .as_str()
            .expect("session id")
            .to_string();

        let (status, _, body) = get(app.clone(), "/api/sessions").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains(&id), "body: {body}");

        let response = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/sessions/{id}/chat"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(r#"{"message":"hello"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn queen_session_is_created_then_reused() {
        let app = build_app(home(), None);
        let post = |uri: &'static str| {
            app.clone().oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{}"))
                    .unwrap(),
            )
        };
        let first = post("/api/queen/queen_growth/session").await.unwrap();
        assert_eq!(first.status(), StatusCode::OK);
        let first_body = axum::body::to_bytes(first.into_body(), 1 << 20)
            .await
            .unwrap();
        let first: serde_json::Value = serde_json::from_slice(&first_body).unwrap();
        assert_eq!(first["status"], "created");
        assert_eq!(first["queen_id"], "queen_growth");

        let second = post("/api/queen/queen_growth/session").await.unwrap();
        assert_eq!(second.status(), StatusCode::OK);
        let second_body = axum::body::to_bytes(second.into_body(), 1 << 20)
            .await
            .unwrap();
        let second: serde_json::Value = serde_json::from_slice(&second_body).unwrap();
        assert_eq!(second["status"], "live");
        assert_eq!(second["session_id"], first["session_id"]);
    }

    #[tokio::test]
    async fn unknown_paths_do_not_become_api_success() {
        let (status, _, _) = get(build_app(home(), None), "/api/no-such-route").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
