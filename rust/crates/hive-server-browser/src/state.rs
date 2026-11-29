//! Group state and its injectable seams.
//!
//! Parity: `framework/server/app.py` (`HIVE_HOME`, `frontend_dist_dir`) and
//! `framework/server/routes_sessions.py::handle_discover` (the live-session
//! `is_loaded` projection).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use hive_home::Home;
use hive_server::FrontendDist;

use crate::browser::BrowserBackend;

/// Upstream browser-status poll cadence (`asyncio.sleep(3.0)`).
pub const DEFAULT_STATUS_POLL: Duration = Duration::from_secs(3);

/// Source of the worker paths that currently have a live session.
///
/// `GET /api/discover` marks an agent `is_loaded` when its resolved directory
/// is one of these paths. The session manager owns the real list; hosts that
/// do not wire one use [`NoLoadedPaths`] (every agent reports `false`, exactly
/// like upstream with no live sessions).
pub trait LoadedPathSource: Send + Sync {
    /// Worker paths of live sessions (upstream `{str(s.worker_path)}`).
    fn loaded_paths(&self) -> Vec<PathBuf>;
}

/// No live sessions.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoLoadedPaths;

impl LoadedPathSource for NoLoadedPaths {
    fn loaded_paths(&self) -> Vec<PathBuf> {
        Vec::new()
    }
}

/// A fixed list, used by tests and embedded hosts.
#[derive(Clone, Debug, Default)]
pub struct StaticLoadedPaths {
    paths: Vec<PathBuf>,
}

impl StaticLoadedPaths {
    /// Wrap an explicit list.
    pub fn new(paths: Vec<PathBuf>) -> Self {
        Self { paths }
    }
}

impl LoadedPathSource for StaticLoadedPaths {
    fn loaded_paths(&self) -> Vec<PathBuf> {
        self.paths.clone()
    }
}

/// Everything the route group needs, cheaply cloneable.
#[derive(Clone)]
pub struct GroupState {
    /// Resolved `HIVE_HOME`.
    pub home: Home,
    /// Browser bridge seam. `None` reproduces upstream's "tools not loaded"
    /// answer for every browser route.
    pub browser: Option<Arc<dyn BrowserBackend>>,
    /// Resolved external `frontend/dist`, if one exists.
    pub frontend: Option<FrontendDist>,
    /// Live-session worker paths for `/api/discover`.
    pub loaded_paths: Arc<dyn LoadedPathSource>,
    /// `/api/browser/status/stream` poll cadence (upstream 3s).
    pub poll_interval: Duration,
}

impl GroupState {
    /// State with every optional seam absent and upstream defaults.
    pub fn new(home: Home) -> Self {
        Self {
            home,
            browser: None,
            frontend: FrontendDist::discover(),
            loaded_paths: Arc::new(NoLoadedPaths),
            poll_interval: DEFAULT_STATUS_POLL,
        }
    }

    /// Inject a browser backend.
    pub fn with_browser(mut self, backend: Arc<dyn BrowserBackend>) -> Self {
        self.browser = Some(backend);
        self
    }

    /// Drop the browser backend ("gcu browser tools not loaded").
    pub fn without_browser(mut self) -> Self {
        self.browser = None;
        self
    }

    /// Resolve and use a specific dashboard directory.
    pub fn with_frontend(mut self, dir: impl AsRef<Path>) -> Self {
        self.frontend = FrontendDist::resolve(dir);
        self
    }

    /// Disable dashboard hosting (upstream without `frontend/dist`).
    pub fn without_frontend(mut self) -> Self {
        self.frontend = None;
        self
    }

    /// Mark these worker paths as loaded for discovery.
    pub fn with_loaded_paths(mut self, paths: Vec<PathBuf>) -> Self {
        self.loaded_paths = Arc::new(StaticLoadedPaths::new(paths));
        self
    }

    /// Override the status-stream poll cadence (tests use a long interval).
    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }
}
