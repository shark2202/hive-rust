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

/// State handed to every route in this crate.
///
/// Build one with [`GroupState::new`]. A host that serves the shipped queens
/// injects the catalog with [`GroupState::with_defaults_dir`] (or
/// [`GroupState::with_defaults`]); tests usually build it from explicit
/// profiles so no on-disk bundle is required.
#[derive(Clone)]
pub struct GroupState {
    home: Home,
    defaults: Arc<DefaultQueens>,
    bundled: Arc<OnceLock<Option<BundledDirs>>>,
    user_home: Option<Arc<PathBuf>>,
}

impl GroupState {
    /// State over `home` with an empty shipped catalog.
    pub fn new(home: Home) -> Self {
        Self {
            home,
            defaults: Arc::new(DefaultQueens::empty()),
            bundled: Arc::new(OnceLock::new()),
            user_home: None,
        }
    }

    /// Replace the shipped queen catalog.
    pub fn with_defaults(mut self, defaults: DefaultQueens) -> Self {
        self.defaults = Arc::new(defaults);
        self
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
            .finish_non_exhaustive()
    }
}
