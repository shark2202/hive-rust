//! Route-group state and the optional live-runtime seams.
//!
//! Trace: SRV-03/08/10. Parity: the pieces of
//! `framework/server/session_manager.py::SessionManager` the routes read:
//! `list_sessions`, `get_session`, `is_loading`, `stop_session`,
//! `build_llm`/`select_queen`, plus `sse.py`'s event-bus subscription.
//!
//! Everything that needs a running queen, LLM, colony or OS file manager is
//! an injectable seam. When a seam is absent the route answers with its
//! explicit upstream failure (404/409/503) or a `501` envelope — never a
//! fabricated success (R-021).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::http::StatusCode;
use hive_eventbus::{EventBus, SessionSnapshot};
use hive_home::Home;
use hive_server::AppState;
use hive_server::error::ApiError;
use hive_server::sse::DEFAULT_HEARTBEAT;
use hive_session::SessionStore;

/// Poll cadence of `GET /api/sessions/live`.
pub const LIVE_POLL_INTERVAL: Duration = Duration::from_millis(2500);
/// Idle keepalive cadence of `GET /api/events/global`.
pub const GLOBAL_KEEPALIVE: Duration = Duration::from_secs(15);

/// Validated `POST /api/sessions` body fields.
///
/// Parity: `routes_sessions.py::handle_create_session` (only the fields the
/// route validates itself; colony forking/resume live in the runtime seam).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CreateSessionRequest {
    pub colony_id: Option<String>,
    pub session_id: Option<String>,
    pub model: Option<String>,
    pub initial_prompt: Option<String>,
    pub queen_resume_from: Option<String>,
    pub queen_name: Option<String>,
    /// Normalized to `independent` / `colony` (or left absent).
    pub initial_phase: Option<String>,
    pub source_session_id: Option<String>,
}

impl CreateSessionRequest {
    /// Approximate upstream `normalize_legacy_phase`.
    pub fn normalize_phase(raw: Option<&str>) -> Option<String> {
        raw.map(|phase| match phase {
            "working" | "reviewing" => "colony".to_string(),
            "incubating" => "independent".to_string(),
            other => other.to_string(),
        })
    }
}

/// A live session as the session routes see it.
///
/// Parity: the fields of `framework/server/session_manager.py::Session` and
/// `routes_sessions.go::sessionToLiveDict` that appear on the wire.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LiveSession {
    pub id: String,
    /// `session.colony_id`; `None` for a queen-only DM.
    pub colony_id: Option<String>,
    /// `session.worker_path`, rendered as the `agent_path` string.
    pub worker_path: Option<String>,
    /// Unix seconds.
    pub loaded_at: f64,
    /// `phase_state.phase`; `None` derives staging/planning from `colony_id`.
    pub queen_phase: Option<String>,
    /// `supports_image_tool_results(queen_model)`; `None` means `true`.
    pub queen_supports_images: Option<bool>,
    pub queen_id: Option<String>,
    pub queen_name: Option<String>,
    pub colony_spawned: bool,
    pub spawned_colony_id: Option<String>,
    /// The resolved queen session directory, when known.
    pub queen_dir: Option<PathBuf>,
    /// A resumed session stores under its source id.
    pub queen_resume_from: Option<String>,
    /// `session.colony.get_stats()`, when a colony is loaded.
    pub colony_stats: Option<serde_json::Value>,
    /// `GET /colony/skills`: the bound colony's skills catalog. `None` means
    /// no colony / catalog not wired (upstream answers `{"skills": []}`).
    pub colony_skills: Option<Vec<serde_json::Value>>,
    /// `GET /colony/tools`: the bound colony's default tools.
    pub colony_tools: Option<Vec<serde_json::Value>>,
    /// Set when the session was forked away (`session.superseded_by`).
    pub superseded_by: Option<String>,
}

impl LiveSession {
    /// A minimal live session.
    pub fn new(id: impl Into<String>, loaded_at: f64) -> Self {
        Self {
            id: id.into(),
            loaded_at,
            ..Self::default()
        }
    }
}

/// The live-session runtime seam.
///
/// Real implementations wrap the agent runtime. Methods that need the runtime
/// default to an explicit "unavailable" answer.
#[async_trait]
pub trait SessionRuntime: Send + Sync {
    /// `SessionManager.list_sessions()`.
    fn list(&self) -> Vec<LiveSession>;

    /// `SessionManager.get_session(id)`.
    fn get(&self, session_id: &str) -> Option<LiveSession>;

    /// `SessionManager.is_loading(id)`.
    fn is_loading(&self, _session_id: &str) -> bool {
        false
    }

    /// `SessionManager.stop_session(id)`; `false` means "not found".
    fn stop(&self, _session_id: &str) -> bool {
        false
    }

    /// `event_bus.compute_session_snapshot()` for a live session.
    fn snapshot(&self, _session_id: &str) -> Option<SessionSnapshot> {
        None
    }

    /// `runtime_health.get_runtime_network()` for the live-session feed.
    fn network_state(&self) -> serde_json::Value {
        serde_json::json!({"degraded": false, "reason": serde_json::Value::Null})
    }

    /// `SessionManager.create_session(...)`. The runtime owns the colony
    /// load, queen bootstrap and resume branches.
    async fn create(&self, _request: CreateSessionRequest) -> Result<LiveSession, ApiError> {
        Err(ApiError::new(
            StatusCode::NOT_IMPLEMENTED,
            "session creation is not available",
        ))
    }

    /// `deliver_to_queen(...)`: queue one user message for the queen.
    ///
    /// Returns the upstream status string (`queued`, `started`, ...). The
    /// default reproduces "no LLM configured" so a host without a runtime
    /// answers honestly.
    async fn chat(
        &self,
        _session_id: &str,
        _message: &str,
        _images: &[serde_json::Value],
    ) -> Result<String, ApiError> {
        Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "No LLM configured for this session",
        ))
    }
}

/// A queen classification result.
///
/// Parity: `queen_profiles.select_queen_and_colony` return shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueenSelection {
    pub queen_id: String,
    pub colony_name: Option<String>,
    pub reason: Option<String>,
}

/// The LLM-backed message-classification seam.
///
/// Parity: `routes_messages.py::handle_classify_message` /
/// `handle_classify_colony`, `routes_messages_extra.go`.
#[async_trait]
pub trait MessageClassifier: Send + Sync {
    /// `select_queen(message, llm) -> queen_id`.
    async fn classify(&self, message: &str) -> Result<String, String>;

    /// `select_queen_and_colony(message, llm, active_queen_ids=...)`.
    async fn classify_colony(
        &self,
        message: &str,
        active_queen_ids: Option<Vec<String>>,
    ) -> Result<QueenSelection, String>;
}

/// The OS "reveal in file manager" seam.
pub trait RevealFolder: Send + Sync {
    fn reveal(&self, path: &Path) -> std::io::Result<()>;
}

/// Default: upstream's `open` / `explorer` / `xdg-open`.
#[derive(Clone, Copy, Debug, Default)]
pub struct PlatformReveal;

impl RevealFolder for PlatformReveal {
    fn reveal(&self, path: &Path) -> std::io::Result<()> {
        hive_foundation::platform::open_path(path)
    }
}

/// Everything the session route group needs, cheaply cloneable.
#[derive(Clone)]
pub struct GroupState {
    /// Resolved `HIVE_HOME`.
    pub home: Home,
    /// Session-id generation and path validation (`hive-session`).
    pub store: SessionStore,
    /// Live agent runtime, when one is wired.
    pub live: Option<Arc<dyn SessionRuntime>>,
    /// Session event bus for `GET /api/sessions/{id}/events`.
    pub events: Option<Arc<dyn hive_server::SessionEventSource>>,
    /// Message classifier for the `/api/messages/*` routes.
    pub classifier: Option<Arc<dyn MessageClassifier>>,
    /// OS file-manager launcher for `POST /api/sessions/{id}/reveal`.
    pub reveal: Arc<dyn RevealFolder>,
    /// Session SSE heartbeat.
    pub heartbeat: Duration,
    /// `GET /api/sessions/live` poll cadence.
    pub poll_interval: Duration,
    /// Bus backing `GET /api/events/global`.
    pub global_bus: Arc<EventBus>,
    /// `GET /api/events/global` idle keepalive.
    pub global_keepalive: Duration,
}

impl GroupState {
    /// State for `home` with every optional seam absent.
    pub fn new(home: Home) -> Self {
        let store = SessionStore::new(home.queen_sessions_dir("default"));
        Self {
            home,
            store,
            live: None,
            events: None,
            classifier: None,
            reveal: Arc::new(PlatformReveal),
            heartbeat: DEFAULT_HEARTBEAT,
            poll_interval: LIVE_POLL_INTERVAL,
            global_bus: hive_eventbus::get_global_event_bus(),
            global_keepalive: GLOBAL_KEEPALIVE,
        }
    }

    /// Adopt the core server's home and event source.
    pub fn from_app_state(app: &AppState) -> Self {
        let mut state = Self::new(app.home.clone());
        state.events = app.events.clone();
        state
    }

    pub fn with_live(mut self, live: Arc<dyn SessionRuntime>) -> Self {
        self.live = Some(live);
        self
    }

    pub fn with_events(mut self, events: Arc<dyn hive_server::SessionEventSource>) -> Self {
        self.events = Some(events);
        self
    }

    pub fn with_classifier(mut self, classifier: Arc<dyn MessageClassifier>) -> Self {
        self.classifier = Some(classifier);
        self
    }

    pub fn with_reveal(mut self, reveal: Arc<dyn RevealFolder>) -> Self {
        self.reveal = reveal;
        self
    }

    pub fn with_heartbeat(mut self, heartbeat: Duration) -> Self {
        self.heartbeat = heartbeat;
        self
    }

    pub fn with_poll_interval(mut self, poll_interval: Duration) -> Self {
        self.poll_interval = poll_interval;
        self
    }

    pub fn with_global_bus(mut self, bus: Arc<EventBus>) -> Self {
        self.global_bus = bus;
        self
    }

    pub fn with_global_keepalive(mut self, keepalive: Duration) -> Self {
        self.global_keepalive = keepalive;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_phases_normalize() {
        assert_eq!(
            CreateSessionRequest::normalize_phase(Some("working")).as_deref(),
            Some("colony")
        );
        assert_eq!(
            CreateSessionRequest::normalize_phase(Some("reviewing")).as_deref(),
            Some("colony")
        );
        assert_eq!(
            CreateSessionRequest::normalize_phase(Some("incubating")).as_deref(),
            Some("independent")
        );
        assert_eq!(
            CreateSessionRequest::normalize_phase(Some("colony")).as_deref(),
            Some("colony")
        );
        assert_eq!(CreateSessionRequest::normalize_phase(None), None);
    }

    #[test]
    fn group_state_defaults_are_offline() {
        let home = Home::new(std::env::temp_dir().join("hive-sessions-state-test"));
        let state = GroupState::new(home);
        assert!(state.live.is_none());
        assert!(state.events.is_none());
        assert!(state.classifier.is_none());
        assert_eq!(state.heartbeat, DEFAULT_HEARTBEAT);
        assert_eq!(state.poll_interval, LIVE_POLL_INTERVAL);
    }
}
