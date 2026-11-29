//! `HIVE_HOME` resolution and the on-disk layout.
//!
//! Trace: FND-04. Parity: `framework/config.py`; reference
//! `go_hive/go-hive/internal/hivehome`.

#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Environment variable naming the state root.
pub const ENV_HOME: &str = "HIVE_HOME";

/// Errors resolving or creating the home tree.
#[derive(Debug, Error)]
pub enum HomeError {
    #[error("empty hive home")]
    Empty,
    #[error("no home directory")]
    NoHome,
    #[error("no such user {0:?}")]
    NoSuchUser(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// The resolved state root.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Home {
    pub root: PathBuf,
}

/// A colony directory and its tracker database.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Colony {
    pub name: String,
    pub dir: PathBuf,
    pub tracker_db: PathBuf,
}

fn home_directory() -> Result<PathBuf, HomeError> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .ok_or(HomeError::NoHome)
}

/// Python `Path.expanduser()`.
pub fn expand_user(path: &str) -> Result<PathBuf, HomeError> {
    expand_with_home(path, home_directory()?)
}

fn expand_with_home(path: &str, home: PathBuf) -> Result<PathBuf, HomeError> {
    let Some(rest) = path.strip_prefix('~') else {
        return Ok(PathBuf::from(path));
    };
    if rest.is_empty() || rest.starts_with('/') || rest.starts_with('\\') {
        return Ok(if rest.is_empty() {
            home
        } else {
            home.join(&rest[1..])
        });
    }
    let separator = rest.find(['/', '\\']).unwrap_or(rest.len());
    let name = &rest[..separator];
    let tail = &rest[separator..];
    let other = lookup_user_home(name).ok_or_else(|| HomeError::NoSuchUser(name.to_string()))?;
    Ok(PathBuf::from(format!("{other}{tail}")))
}

#[cfg(unix)]
fn lookup_user_home(name: &str) -> Option<String> {
    // Safe: read the passwd file as data; never link against libc.
    let text = fs::read_to_string("/etc/passwd").ok()?;
    text.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() >= 6 && fields[0] == name {
            Some(fields[5].to_string())
        } else {
            None
        }
    })
}

#[cfg(not(unix))]
fn lookup_user_home(_name: &str) -> Option<String> {
    None
}

/// Resolve `HIVE_HOME`, expanding `~` and making the path absolute.
pub fn resolve() -> Result<Home, HomeError> {
    if let Some(raw) = std::env::var_os(ENV_HOME).filter(|v| !v.is_empty()) {
        let expanded = expand_user(&raw.to_string_lossy())?;
        return resolve_at(&*expanded.to_string_lossy());
    }
    Ok(Home {
        root: default_root()?,
    })
}

/// Resolve an explicit root.
pub fn resolve_at(root: impl AsRef<Path>) -> Result<Home, HomeError> {
    let root = root.as_ref();
    if root.as_os_str().is_empty() {
        return Err(HomeError::Empty);
    }
    let absolute = if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir()?.join(root)
    };
    Ok(Home { root: absolute })
}

/// Default root: `~/.hive` (upstream behaviour).
pub fn default_root() -> Result<PathBuf, HomeError> {
    Ok(home_directory()?.join(".hive"))
}

impl Home {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn platform() -> String {
        format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH)
    }

    /// Create the standard tree; credentials/secrets stay private (0700).
    pub fn ensure_dirs(&self) -> Result<(), HomeError> {
        let dirs = [
            self.root.clone(),
            self.queens_dir(),
            self.colonies_dir(),
            self.memories_dir(),
            self.credentials_dir(),
            self.mcp_registry_dir(),
            self.secrets_dir(),
            self.cache_dir(),
            self.event_logs_dir(),
            self.tool_artifacts_dir(),
        ];
        for dir in &dirs {
            fs::create_dir_all(dir)?;
        }
        #[cfg(unix)]
        for dir in [self.credentials_dir(), self.secrets_dir()] {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    pub fn configuration_file(&self) -> PathBuf {
        self.root.join("configuration.json")
    }
    pub fn queens_dir(&self) -> PathBuf {
        self.root.join("queens")
    }
    pub fn colonies_dir(&self) -> PathBuf {
        self.root.join("colonies")
    }
    pub fn memories_dir(&self) -> PathBuf {
        self.root.join("memories")
    }
    pub fn credentials_dir(&self) -> PathBuf {
        self.root.join("credentials")
    }
    pub fn mcp_registry_dir(&self) -> PathBuf {
        self.root.join("mcp_registry")
    }
    pub fn secrets_dir(&self) -> PathBuf {
        self.root.join("secrets")
    }
    pub fn cache_dir(&self) -> PathBuf {
        self.root.join("cache")
    }
    pub fn event_logs_dir(&self) -> PathBuf {
        self.root.join("event_logs")
    }
    pub fn tool_artifacts_dir(&self) -> PathBuf {
        self.root.join("tool-artifacts")
    }
    pub fn compaction_log_dir(&self) -> PathBuf {
        self.root.join("compaction_log")
    }
    pub fn llm_logs_dir(&self) -> PathBuf {
        self.root.join("llm_logs")
    }
    pub fn trusted_repos_file(&self) -> PathBuf {
        self.root.join("trusted_repos.json")
    }
    pub fn failed_requests_dir(&self) -> PathBuf {
        self.root.join("failed_requests")
    }
    pub fn queen_dir(&self, id: &str) -> PathBuf {
        self.queens_dir().join(id)
    }
    /// Parity: `framework/config.py::queen_profile_path`.
    pub fn queen_profile_path(&self, queen_name: &str) -> PathBuf {
        self.queen_dir(queen_name).join("profile.yaml")
    }
    /// Parity: `framework/config.py::queen_skills_dir`.
    pub fn queen_skills_dir(&self, queen_name: &str) -> PathBuf {
        self.queen_dir(queen_name).join("skills")
    }
    /// Parity: `framework/config.py::queen_sessions_dir`.
    pub fn queen_sessions_dir(&self, queen_name: &str) -> PathBuf {
        self.queen_dir(queen_name).join("sessions")
    }
    /// Parity: `framework/config.py::queen_session_dir`.
    pub fn queen_session_dir(&self, queen_name: &str, session_id: &str) -> PathBuf {
        self.queen_sessions_dir(queen_name).join(session_id)
    }
    /// Parity: `framework/config.py::colony_tracker_dir`.
    pub fn colony_tracker_dir(&self, name: &str) -> PathBuf {
        self.colony(name).dir.join("tracker")
    }
    /// Parity: `framework/config.py::colony_tracker_db_path`.
    pub fn colony_tracker_db_path(&self, name: &str) -> PathBuf {
        self.colony_tracker_dir(name).join("tracker.db")
    }
    /// Parity: `framework/config.py::colony_skills_dir`.
    pub fn colony_skills_dir(&self, name: &str) -> PathBuf {
        self.colony(name).dir.join("skills")
    }
    /// Parity: `framework/config.py::colony_queens_dir`.
    pub fn colony_queens_dir(&self, name: &str) -> PathBuf {
        self.colony(name).dir.join("queens")
    }
    /// Parity: `framework/config.py::colony_queen_dir`.
    pub fn colony_queen_dir(&self, colony_id: &str, queen_name: &str) -> PathBuf {
        self.colony_queens_dir(colony_id).join(queen_name)
    }
    /// Parity: `framework/config.py::colony_workers_dir`.
    pub fn colony_workers_dir(&self, name: &str) -> PathBuf {
        self.colony(name).dir.join("workers")
    }
    /// Parity: `framework/config.py::colony_worker_session_dir`.
    pub fn colony_worker_session_dir(&self, colony_id: &str, session_id: &str) -> PathBuf {
        self.colony_workers_dir(colony_id).join(session_id)
    }
    /// Parity: `framework/config.py::memory_dir`.
    pub fn memory_dir(&self, scope: &str, name: Option<&str>) -> PathBuf {
        let base = self.memories_dir().join(scope);
        match name {
            Some(name) => base.join(name),
            None => base,
        }
    }
    /// Parity: `framework/config.py::colony_queen_session_dir`.
    pub fn colony_queen_session_dir(
        &self,
        colony_id: &str,
        queen_name: &str,
        session_id: &str,
    ) -> PathBuf {
        self.colony_queens_dir(colony_id)
            .join(queen_name)
            .join("sessions")
            .join(session_id)
    }
    /// Parity: `framework/config.py::colony_seed_conversation_dir`.
    pub fn colony_seed_conversation_dir(&self, name: &str) -> PathBuf {
        self.colony(name).dir.join("seed_conversation")
    }
    pub fn colony(&self, name: &str) -> Colony {
        let dir = self.colonies_dir().join(name);
        Colony {
            name: name.to_string(),
            tracker_db: dir.join("tracker").join("tracker.db"),
            dir,
        }
    }
    pub fn colony_dir(&self, name: &str) -> PathBuf {
        self.colony(name).dir
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_at_makes_absolute() {
        let home = resolve_at("relative-root").unwrap();
        assert!(home.root.is_absolute());
        assert!(home.root.ends_with("relative-root"));
    }

    #[test]
    fn empty_root_is_rejected() {
        assert!(matches!(resolve_at(""), Err(HomeError::Empty)));
    }

    #[test]
    fn expand_common_forms() {
        let home = PathBuf::from("/Users/tester");
        assert_eq!(expand_with_home("~", home.clone()).unwrap(), home);
        assert_eq!(
            expand_with_home("~/.hive", home.clone()).unwrap(),
            PathBuf::from("/Users/tester/.hive")
        );
        assert_eq!(
            expand_with_home("/abs/path", home.clone()).unwrap(),
            PathBuf::from("/abs/path")
        );
        assert_eq!(
            expand_with_home("relative", home).unwrap(),
            PathBuf::from("relative")
        );
    }

    #[test]
    fn layout_paths_match_upstream() {
        let home = Home::new("/tmp/hive");
        assert_eq!(
            home.configuration_file(),
            Path::new("/tmp/hive/configuration.json")
        );
        assert_eq!(home.queens_dir(), Path::new("/tmp/hive/queens"));
        assert_eq!(
            home.queen_session_dir("queen-a", "s1"),
            Path::new("/tmp/hive/queens/queen-a/sessions/s1")
        );
        assert_eq!(
            home.colony("c1").tracker_db,
            Path::new("/tmp/hive/colonies/c1/tracker/tracker.db")
        );
        assert_eq!(
            home.colony_queen_session_dir("c1", "q", "s"),
            Path::new("/tmp/hive/colonies/c1/queens/q/sessions/s")
        );
        assert_eq!(
            home.colony_seed_conversation_dir("c1"),
            Path::new("/tmp/hive/colonies/c1/seed_conversation")
        );
        assert_eq!(
            home.queen_profile_path("queen-a"),
            Path::new("/tmp/hive/queens/queen-a/profile.yaml")
        );
        assert_eq!(
            home.queen_skills_dir("queen-a"),
            Path::new("/tmp/hive/queens/queen-a/skills")
        );
        assert_eq!(
            home.colony_tracker_db_path("c1"),
            Path::new("/tmp/hive/colonies/c1/tracker/tracker.db")
        );
        assert_eq!(
            home.colony_skills_dir("c1"),
            Path::new("/tmp/hive/colonies/c1/skills")
        );
        assert_eq!(
            home.colony_queen_dir("c1", "q1"),
            Path::new("/tmp/hive/colonies/c1/queens/q1")
        );
        assert_eq!(
            home.colony_worker_session_dir("c1", "s1"),
            Path::new("/tmp/hive/colonies/c1/workers/s1")
        );
        assert_eq!(
            home.memory_dir("global", None),
            Path::new("/tmp/hive/memories/global")
        );
        assert_eq!(
            home.memory_dir("colonies", Some("c1")),
            Path::new("/tmp/hive/memories/colonies/c1")
        );
        assert_eq!(
            home.failed_requests_dir(),
            Path::new("/tmp/hive/failed_requests")
        );
    }

    #[test]
    fn ensure_dirs_creates_private_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("hive-home"));
        home.ensure_dirs().unwrap();
        assert!(home.queens_dir().is_dir());
        assert!(home.credentials_dir().is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(home.credentials_dir())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o700);
        }
    }
}
