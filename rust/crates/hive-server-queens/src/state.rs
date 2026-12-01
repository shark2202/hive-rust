//! Shared state for the group routers.
//!
//! Trace: SRV-04/06/09. The state is deliberately small and cheap to clone:
//! a resolved [`Home`], the shipped queen catalog and (lazily) the extracted
//! bundled skill trees. Everything else is read from disk per request, exactly
//! like the upstream handlers build their small registries on demand.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use hive_home::Home;
use hive_queen::{DefaultQueens, QueenResult};
use hive_skills::BundledDirs;

use crate::worker_control::WorkerControl;

/// State handed to every route in this crate.
///
/// Build one with [`GroupState::new`]. A host that serves the shipped queens
/// injects the catalog with [`GroupState::with_defaults_dir`] (or
/// [`GroupState::with_defaults`]); tests usually build it from explicit
/// profiles so no on-disk bundle is required.
/// One live queen DM session, as the session endpoints see it.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveQueenSession {
    pub id: String,
    pub loaded_at: f64,
}

/// Live session creation for `/api/queen/{id}/session*`.
#[async_trait::async_trait]
pub trait QueenSessionRuntime: Send + Sync {
    /// Live DM sessions bound to this queen (no colony/worker).
    fn live_sessions(&self, queen_id: &str) -> Vec<LiveQueenSession>;

    /// Create (or resume) a DM session bound to `queen_id`.
    async fn create_queen_session(
        &self,
        queen_id: &str,
        initial_prompt: Option<String>,
        initial_phase: Option<String>,
        resume_from: Option<String>,
    ) -> Result<LiveQueenSession, (u16, String)>;
}

#[derive(Clone)]
pub struct GroupState {
    home: Home,
    defaults: Arc<DefaultQueens>,
    bundled: Arc<OnceLock<Option<BundledDirs>>>,
    user_home: Option<Arc<PathBuf>>,
    sessions: Option<Arc<dyn QueenSessionRuntime>>,
    worker_control: Option<Arc<dyn WorkerControl>>,
}

impl GroupState {
    /// State over `home` with an empty shipped catalog.
    pub fn new(home: Home) -> Self {
        Self {
            home,
            defaults: Arc::new(DefaultQueens::empty()),
            bundled: Arc::new(OnceLock::new()),
            user_home: None,
            sessions: None,
            worker_control: None,
        }
    }

    /// Replace the shipped queen catalog.
    pub fn with_defaults(mut self, defaults: DefaultQueens) -> Self {
        self.defaults = Arc::new(defaults);
        self
    }

    /// Inject live session creation (the server runtime).
    pub fn with_sessions(mut self, sessions: Arc<dyn QueenSessionRuntime>) -> Self {
        self.sessions = Some(sessions);
        self
    }

    pub fn sessions(&self) -> Option<&Arc<dyn QueenSessionRuntime>> {
        self.sessions.as_ref()
    }

    /// Inject live worker control (list/stop/stop-all/stream).
    ///
    /// Without it those routes stay on the explicit `503` inventory path; with
    /// it they serve the injected implementation (R-021).
    pub fn with_worker_control(mut self, control: Arc<dyn WorkerControl>) -> Self {
        self.worker_control = Some(control);
        self
    }

    pub fn worker_control(&self) -> Option<&Arc<dyn WorkerControl>> {
        self.worker_control.as_ref()
    }

    /// Load the shipped catalog from `dir` (`queen_defaults/*.yaml`).
    pub fn with_defaults_dir(mut self, dir: &Path) -> QueenResult<Self> {
        self.defaults = Arc::new(DefaultQueens::from_dir(dir)?);
        Ok(self)
    }

    /// Pin the bundled skills tree instead of extracting it under the cache.
    pub fn with_bundled_dirs(mut self, dirs: BundledDirs) -> Self {
        let cell = OnceLock::new();
        let _ = cell.set(Some(dirs));
        self.bundled = Arc::new(cell);
        self
    }

    /// Override the `$HOME` used for user-scope skill discovery (tests).
    pub fn with_user_home(mut self, dir: impl Into<PathBuf>) -> Self {
        self.user_home = Some(Arc::new(dir.into()));
        self
    }

    /// Resolved `HIVE_HOME`.
    pub fn home(&self) -> &Home {
        &self.home
    }

    /// The shipped queen catalog.
    pub fn defaults(&self) -> &DefaultQueens {
        &self.defaults
    }

    /// The bundled framework/preset skill trees, extracted on first use.
    ///
    /// Returns `None` when extraction fails (a read-only home, for example).
    /// Callers then discover only the user/queen/colony scopes, which matches
    /// upstream's "missing package directory" behaviour.
    pub fn bundled_dirs(&self) -> Option<BundledDirs> {
        self.bundled
            .get_or_init(|| {
                let root = self.home.cache_dir().join("skills").join("bundled");
                hive_skills::ensure_bundled(&root).ok()
            })
            .clone()
    }

    /// `$HOME` override for skill discovery, else the process environment.
    pub(crate) fn user_home(&self) -> Option<PathBuf> {
        self.user_home
            .as_deref()
            .cloned()
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
    }
}

impl std::fmt::Debug for GroupState {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GroupState")
            .field("home", &self.home.root)
            .field("defaults", &self.defaults.len())
            .field("worker_control", &self.worker_control.is_some())
            .finish_non_exhaustive()
    }
}
