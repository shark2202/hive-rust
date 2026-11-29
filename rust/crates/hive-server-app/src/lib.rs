//! Composition and process entry for `hive serve`.
//!
//! Trace: SRV-01, SRV-24. Upstream: `framework/server/app.py::create_app` and
//! the `hive serve` / `hive open` CLI paths. This crate wires the server core
//! now; route-group routers are merged here as they land.

#![forbid(unsafe_code)]

use std::net::SocketAddr;
use std::path::PathBuf;

use axum::Router;
use hive_home::Home;
use hive_server::{AppState, apply_global_layers, base_router};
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
pub fn build_app(home: Home, _frontend_dist: Option<PathBuf>) -> Router {
    build_app_with_state(AppState::new(home))
}

/// Build the router from a prepared state (tests inject seams here).
///
/// Route-group routers are merged before the global middleware stack so every
/// route shares the upstream layer order.
pub fn build_app_with_state(state: AppState) -> Router {
    let home = state.home.clone();
    let base = base_router(state.clone());
    let sessions = hive_server_sessions::router()
        .with_state(hive_server_sessions::GroupState::new(home.clone()));
    let queens = hive_server_queens::router().with_state(hive_server_queens::GroupState::new(home));
    apply_global_layers(base.merge(sessions).merge(queens), state)
}

/// Run the server until SIGINT/SIGTERM (or the listener fails).
pub async fn serve(home: Home, options: ServeOptions) -> Result<(), ServeError> {
    let addr: SocketAddr = format!("{}:{}", options.host, options.port)
        .parse()
        .map_err(|error| ServeError::Home(format!("invalid bind address: {error}")))?;
    let app = build_app(home, options.frontend_dist.clone());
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
    eprintln!("hive server listening on http://{local}");
    axum::serve(listener, app)
        .await
        .map_err(|error| ServeError::Serve(error.to_string()))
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
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    fn home() -> Home {
        let dir = std::env::temp_dir().join(format!("hive-app-compose-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        Home::new(dir)
    }

    async fn get(app: Router, uri: &str) -> (StatusCode, String) {
        let response = app
            .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 8 << 20)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&body).into_owned())
    }

    #[tokio::test]
    async fn session_history_route_is_merged() {
        let (status, body) = get(build_app(home(), None), "/api/sessions/history").await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
        assert!(
            body.starts_with('[') || body.starts_with('{'),
            "body: {body}"
        );
    }

    #[tokio::test]
    async fn queen_profiles_route_is_merged() {
        let (status, body) = get(build_app(home(), None), "/api/queen/profiles").await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
    }

    #[tokio::test]
    async fn unknown_paths_do_not_become_api_success() {
        let (status, _) = get(build_app(home(), None), "/api/no-such-route").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }
}
