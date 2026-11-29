//! Application state, composition root and the global middleware stack.
//!
//! Trace: SRV-01, SRV-02. Parity: `framework/server/app.py::create_app`;
//! reference `go_hive/go-hive/internal/server/app.go::NewApp`.
//!
//! Runtime dependencies that are not ported yet are injected as optional
//! trait objects. A missing seam keeps the upstream *explicit* behaviour:
//! `/api/health` reports zero sessions, `/api/health/resources` reports the
//! pre-first-sample monitor state, and an SSE route that needs the event bus
//! must answer with [`EventSubscription::Unsupported`] instead of an empty
//! stream (R-021).

use std::path::Path;
use std::sync::Arc;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::middleware::from_fn_with_state;
use futures::stream::BoxStream;
use hive_home::Home;

use crate::health::{
    ColonyRuntimeStats, DefaultExecutorStats, EmptyResourceProvider, RequestExecutorStats,
    ResourceProvider, SessionQuery,
};
use crate::middleware::{
    AccessLogger, StderrAccessLogger, access_log, catch_panic, cors, desktop_auth, no_cache_api,
    request_id,
};
use crate::static_files::{FrontendDist, spa_fallback};

/// Upstream `client_max_size` (20 MiB) for JSON APIs.
pub const MAX_JSON_BODY_BYTES: usize = 20 * 1024 * 1024;
/// Webhook body cap (reference `http_limits.go`).
pub const MAX_WEBHOOK_BODY_BYTES: usize = 10 * 1024 * 1024;
/// Attachment upload cap (reference `http_limits.go`).
pub const MAX_ATTACHMENT_UPLOAD_BYTES: usize = 100 * 1024 * 1024;

/// A source of live session events for SSE routes.
pub trait SessionEventSource: Send + Sync {
    /// Subscribe to one session's event stream.
    fn subscribe(&self, session_id: &str) -> EventSubscription;
}

/// The result of asking a [`SessionEventSource`] for a stream.
pub enum EventSubscription {
    /// The runtime piece is not wired yet; routes must answer with this
    /// reason instead of pretending a stream exists.
    Unsupported {
        /// Human-readable reason (client-visible via a 503 envelope).
        reason: String,
    },
    /// A live event stream.
    Stream(BoxStream<'static, hive_eventbus::AgentEvent>),
}

impl std::fmt::Debug for EventSubscription {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported { reason } => formatter
                .debug_struct("Unsupported")
                .field("reason", reason)
                .finish(),
            Self::Stream(_) => formatter.write_str("Stream(..)"),
        }
    }
}

/// Everything handlers need, cheaply cloneable.
#[derive(Clone)]
pub struct AppState {
    /// Resolved `HIVE_HOME`.
    pub home: Home,
    /// `SessionManager.list_sessions()` seam.
    pub sessions: Option<Arc<dyn SessionQuery>>,
    /// Resource monitor seam.
    pub resources: Arc<dyn ResourceProvider>,
    /// Request-executor snapshot seam.
    pub executor: Arc<dyn RequestExecutorStats>,
    /// Live colony runtime seam.
    pub colony: Option<Arc<dyn ColonyRuntimeStats>>,
    /// Session event bus seam for SSE routes.
    pub events: Option<Arc<dyn SessionEventSource>>,
    /// Process boot-status cell (tests inject a private one).
    pub boot: crate::boot_status::BootStatus,
    /// Resolved external `frontend/dist`, if one exists.
    pub frontend_dist: Option<FrontendDist>,
    /// Desktop shared secret (`HIVE_DESKTOP_TOKEN`), when configured.
    pub desktop_token: Option<String>,
    /// Whether the port-only CORS middleware is active.
    pub cors_enabled: bool,
    /// Global request body cap.
    pub max_body_bytes: usize,
    /// Access-log sink.
    pub access_logger: Arc<dyn AccessLogger>,
}

impl AppState {
    /// State with every optional seam absent and upstream defaults.
    pub fn new(home: Home) -> Self {
        Self {
            home,
            sessions: None,
            resources: Arc::new(EmptyResourceProvider::from_env()),
            executor: Arc::new(DefaultExecutorStats::from_env()),
            colony: None,
            events: None,
            boot: crate::boot_status::global().clone(),
            frontend_dist: FrontendDist::discover(),
            desktop_token: std::env::var("HIVE_DESKTOP_TOKEN")
                .ok()
                .filter(|value| !value.is_empty()),
            cors_enabled: true,
            max_body_bytes: MAX_JSON_BODY_BYTES,
            access_logger: Arc::new(StderrAccessLogger),
        }
    }

    /// Start building a custom state.
    pub fn builder(home: Home) -> AppStateBuilder {
        AppStateBuilder {
            state: Self::new(home),
        }
    }
}

/// Builder for test/embedded hosts.
pub struct AppStateBuilder {
    state: AppState,
}

impl AppStateBuilder {
    /// Fresh builder (same defaults as [`AppState::new`]).
    pub fn new(home: Home) -> Self {
        Self {
            state: AppState::new(home),
        }
    }

    /// Inject a session manager.
    pub fn sessions(mut self, sessions: Arc<dyn SessionQuery>) -> Self {
        self.state.sessions = Some(sessions);
        self
    }

    /// Inject a resource monitor.
    pub fn resources(mut self, resources: Arc<dyn ResourceProvider>) -> Self {
        self.state.resources = resources;
        self
    }

    /// Inject request-executor stats.
    pub fn executor(mut self, executor: Arc<dyn RequestExecutorStats>) -> Self {
        self.state.executor = executor;
        self
    }

    /// Inject colony runtime stats.
    pub fn colony_runtime(mut self, colony: Arc<dyn ColonyRuntimeStats>) -> Self {
        self.state.colony = Some(colony);
        self
    }

    /// Inject a session event source.
    pub fn event_source(mut self, events: Arc<dyn SessionEventSource>) -> Self {
        self.state.events = Some(events);
        self
    }

    /// Use a private boot-status cell.
    pub fn boot_status(mut self, boot: crate::boot_status::BootStatus) -> Self {
        self.state.boot = boot;
        self
    }

    /// Serve `index.html` from this directory (ignored when it has none).
    pub fn frontend_dist(mut self, dir: impl AsRef<Path>) -> Self {
        self.state.frontend_dist = FrontendDist::resolve(dir);
        self
    }

    /// Serve no dashboard at all (unknown paths answer 404).
    pub fn disable_frontend(mut self) -> Self {
        self.state.frontend_dist = None;
        self
    }

    /// Enable/disable the desktop shared secret (`None` disables auth).
    pub fn desktop_token(mut self, token: Option<String>) -> Self {
        self.state.desktop_token = token.filter(|value| !value.is_empty());
        self
    }

    /// Enable/disable CORS.
    pub fn cors(mut self, enabled: bool) -> Self {
        self.state.cors_enabled = enabled;
        self
    }

    /// Override the global body cap.
    pub fn max_body_bytes(mut self, bytes: usize) -> Self {
        self.state.max_body_bytes = bytes;
        self
    }

    /// Inject an access-log sink.
    pub fn access_logger(mut self, logger: Arc<dyn AccessLogger>) -> Self {
        self.state.access_logger = logger;
        self
    }

    /// Finish.
    pub fn build(self) -> AppState {
        self.state
    }
}

/// Build the HTTP application: route groups, SPA fallback, global layers.
pub fn build_router(state: AppState) -> Router {
    apply_global_layers(base_router(state.clone()), state)
}

/// Core routes and SPA fallback with state attached, but **without** the
/// global middleware stack. Composition crates merge route-group routers
/// here, then call [`apply_global_layers`] once so every route shares the
/// upstream middleware order.
pub fn base_router(state: AppState) -> Router {
    let router = crate::routes::register(Router::new());
    let router = router.fallback(spa_fallback);
    router.with_state(state)
}

/// Apply the upstream-ordered global middleware stack to any router.
///
/// Public so tests and embedded hosts can exercise the stack around extra
/// routes without duplicating the order. Layers are added innermost first:
/// body limit → panic boundary → API no-store → desktop auth → access log →
/// CORS → request id.
pub fn apply_global_layers(router: Router, state: AppState) -> Router {
    router
        .layer(DefaultBodyLimit::max(state.max_body_bytes))
        .layer(from_fn_with_state(state.clone(), catch_panic))
        .layer(from_fn_with_state(state.clone(), no_cache_api))
        .layer(from_fn_with_state(state.clone(), desktop_auth))
        .layer(from_fn_with_state(state.clone(), access_log))
        .layer(from_fn_with_state(state.clone(), cors))
        .layer(axum::middleware::from_fn(request_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_new_has_upstream_defaults() {
        let home = Home::new(std::env::temp_dir().join("hive-server-state-test"));
        let state = AppState::new(home);
        assert!(state.sessions.is_none());
        assert!(state.colony.is_none());
        assert!(state.events.is_none());
        assert!(state.cors_enabled);
        assert_eq!(state.max_body_bytes, MAX_JSON_BODY_BYTES);
        assert_eq!(MAX_WEBHOOK_BODY_BYTES, 10 * 1024 * 1024);
        assert_eq!(MAX_ATTACHMENT_UPLOAD_BYTES, 100 * 1024 * 1024);
    }

    #[test]
    fn builder_overrides_optional_seams() {
        let home = Home::new(std::env::temp_dir().join("hive-server-state-test"));
        let boot = crate::boot_status::BootStatus::new();
        let state = AppState::builder(home)
            .disable_frontend()
            .desktop_token(Some("token".to_string()))
            .cors(false)
            .max_body_bytes(64)
            .boot_status(boot)
            .build();
        assert!(state.frontend_dist.is_none());
        assert_eq!(state.desktop_token.as_deref(), Some("token"));
        assert!(!state.cors_enabled);
        assert_eq!(state.max_body_bytes, 64);
    }
}
