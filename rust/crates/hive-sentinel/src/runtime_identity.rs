//! Stable identity for this runtime instance — the Hive Inbox routing key.
//!
//! A reply is routed back to the runtime that ORIGINATED the escalation, so
//! each runtime needs a `runtime_id` that is globally unique and stable across
//! the life of the process:
//!
//! * **cloud** — the sandbox id (`HIVE_RUNTIME_ID` / `E2B_SANDBOX_ID`), so it
//!   reconciles with the backend account VM.
//! * **local** — a uuid persisted under `$HIVE_HOME/runtime_id` so it survives
//!   restarts of a desktop-spawned subprocess.
//!
//! Both are overridable via `HIVE_RUNTIME_ID` / `HIVE_RUNTIME_KIND`.
//!
//! Parity: `framework/sentinel/runtime_identity.py`.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use hive_home::Home;

use crate::pycompat::uuid4_hex;

const RUNTIME_ID_FILENAME: &str = "runtime_id";

/// Whether this runtime is a cloud sandbox or a local process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuntimeKind {
    /// A local desktop-spawned process.
    Local,
    /// A cloud sandbox.
    Cloud,
}

impl RuntimeKind {
    /// The wire value (`"local"` / `"cloud"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Cloud => "cloud",
        }
    }
}

impl fmt::Display for RuntimeKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

type Getenv = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// Resolves and caches this runtime's id and kind.
pub struct RuntimeIdentity {
    id_path: PathBuf,
    getenv: Getenv,
    cached: Mutex<Option<String>>,
}

impl fmt::Debug for RuntimeIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RuntimeIdentity")
            .field("id_path", &self.id_path)
            .finish_non_exhaustive()
    }
}

impl RuntimeIdentity {
    /// An identity persisted under `home`.
    pub fn new(home: &Home) -> Self {
        Self::with_id_path(home.root.join(RUNTIME_ID_FILENAME))
    }

    /// An identity with an explicit id path and the process environment.
    pub fn with_id_path(path: impl Into<PathBuf>) -> Self {
        Self::with_env(
            path,
            Arc::new(|name| std::env::var(name).unwrap_or_default()),
        )
    }

    /// An identity with an explicit id path and injectable environment lookup.
    pub fn with_env(path: impl Into<PathBuf>, getenv: Getenv) -> Self {
        Self {
            id_path: path.into(),
            getenv,
            cached: Mutex::new(None),
        }
    }

    /// The process-wide identity under the resolved `HIVE_HOME`.
    pub fn global() -> &'static RuntimeIdentity {
        static GLOBAL: OnceLock<RuntimeIdentity> = OnceLock::new();
        GLOBAL.get_or_init(|| RuntimeIdentity::new(&crate::store::global_home()))
    }

    /// The id file path.
    pub fn id_path(&self) -> &Path {
        &self.id_path
    }

    fn getenv(&self, name: &str) -> String {
        (self.getenv)(name)
    }

    /// `"cloud"` or `"local"`. An explicit `HIVE_RUNTIME_KIND` wins; otherwise
    /// a runtime/sandbox id env implies cloud, else local.
    pub fn kind(&self) -> RuntimeKind {
        let explicit = self.getenv("HIVE_RUNTIME_KIND").trim().to_ascii_lowercase();
        if explicit == "local" {
            return RuntimeKind::Local;
        }
        if explicit == "cloud" {
            return RuntimeKind::Cloud;
        }
        if !self.getenv("HIVE_RUNTIME_ID").trim().is_empty()
            || !self.getenv("E2B_SANDBOX_ID").trim().is_empty()
        {
            return RuntimeKind::Cloud;
        }
        RuntimeKind::Local
    }

    /// Stable id: env override > sandbox id > persisted local uuid, created
    /// lazily.
    pub fn id(&self) -> String {
        let mut cached = self
            .cached
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(id) = cached.as_ref() {
            return id.clone();
        }

        if let Some(id) = env_id(&self.getenv("HIVE_RUNTIME_ID")) {
            *cached = Some(id.clone());
            return id;
        }
        if let Some(id) = env_id(&self.getenv("E2B_SANDBOX_ID")) {
            *cached = Some(id.clone());
            return id;
        }

        if let Ok(data) = fs::read_to_string(&self.id_path) {
            let value = data.trim();
            if !value.is_empty() {
                *cached = Some(value.to_string());
                return value.to_string();
            }
        } else if let Err(error) = fs::metadata(&self.id_path)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::store::warn(&format!(
                "sentinel: could not read runtime_id, regenerating: {error}"
            ));
        }

        let id = format!("local-{}", uuid4_hex());
        if let Some(parent) = self.id_path.parent() {
            if let Err(error) = fs::create_dir_all(parent) {
                crate::store::warn(&format!(
                    "sentinel: could not persist runtime_id; using ephemeral: {error}"
                ));
            } else if let Err(error) = fs::write(&self.id_path, &id) {
                crate::store::warn(&format!(
                    "sentinel: could not persist runtime_id; using ephemeral: {error}"
                ));
            }
        }
        *cached = Some(id.clone());
        id
    }

    /// Drop the cached id (tests re-point the home directory).
    pub fn reset(&self) {
        let mut cached = self
            .cached
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *cached = None;
    }
}

fn env_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn identity(env: &[(&str, &str)]) -> RuntimeIdentity {
        let values: HashMap<String, String> = env
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect();
        let dir = tempfile::tempdir().expect("tempdir");
        RuntimeIdentity::with_env(
            dir.path().join(RUNTIME_ID_FILENAME),
            Arc::new(move |name| values.get(name).cloned().unwrap_or_default()),
        )
    }

    // Parity-exempt: runtime_identity.py has no Python test.
    #[test]
    fn kind_explicit_and_inferred() {
        assert_eq!(
            identity(&[("HIVE_RUNTIME_KIND", "Cloud")]).kind(),
            RuntimeKind::Cloud
        );
        assert_eq!(
            identity(&[("HIVE_RUNTIME_KIND", "local")]).kind(),
            RuntimeKind::Local
        );
        assert_eq!(
            identity(&[("HIVE_RUNTIME_ID", "sandbox-1")]).kind(),
            RuntimeKind::Cloud
        );
        // An explicit kind beats the inferred one.
        assert_eq!(
            identity(&[("HIVE_RUNTIME_KIND", "local"), ("HIVE_RUNTIME_ID", "x")]).kind(),
            RuntimeKind::Local
        );
        assert_eq!(identity(&[]).kind(), RuntimeKind::Local);
    }

    // Parity-exempt: runtime_identity.py has no Python test.
    #[test]
    fn sandbox_env_is_cloud() {
        assert_eq!(
            identity(&[("E2B_SANDBOX_ID", "e2b-1")]).kind(),
            RuntimeKind::Cloud
        );
    }

    // Parity-exempt: runtime_identity.py has no Python test.
    #[test]
    fn env_override_wins_and_skips_disk() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(RUNTIME_ID_FILENAME);
        let identity = RuntimeIdentity::with_env(
            &path,
            Arc::new(|name| {
                if name == "HIVE_RUNTIME_ID" {
                    "explicit-runtime".to_string()
                } else {
                    String::new()
                }
            }),
        );
        assert_eq!(identity.id(), "explicit-runtime");
        assert!(!path.exists());
    }

    // Parity-exempt: runtime_identity.py has no Python test.
    #[test]
    fn persists_local_uuid_and_reloads() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(RUNTIME_ID_FILENAME);
        let first = RuntimeIdentity::with_env(&path, Arc::new(|_| String::new()));
        let id = first.id();
        assert!(id.starts_with("local-"));
        assert_eq!(id.len(), "local-".len() + 32);
        assert_eq!(fs::read_to_string(&path).expect("persisted id").trim(), id);
        let second = RuntimeIdentity::with_env(&path, Arc::new(|_| String::new()));
        assert_eq!(second.id(), id);
    }

    #[test]
    fn sandbox_env_fallback() {
        let dir = tempfile::tempdir().expect("tempdir");
        let identity = RuntimeIdentity::with_env(
            dir.path().join(RUNTIME_ID_FILENAME),
            Arc::new(|name| {
                if name == "E2B_SANDBOX_ID" {
                    "e2b-42".to_string()
                } else {
                    String::new()
                }
            }),
        );
        assert_eq!(identity.id(), "e2b-42");
    }

    #[test]
    fn concurrent_id_reads_are_stable() {
        use std::sync::Arc;
        use std::thread;

        let dir = tempfile::tempdir().expect("tempdir");
        let identity = Arc::new(RuntimeIdentity::with_env(
            dir.path().join(RUNTIME_ID_FILENAME),
            Arc::new(|_| String::new()),
        ));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let identity = Arc::clone(&identity);
            handles.push(thread::spawn(move || identity.id()));
        }
        let ids: Vec<String> = handles
            .into_iter()
            .map(|handle| handle.join().expect("thread"))
            .collect();
        assert!(ids.windows(2).all(|pair| pair[0] == pair[1]));
    }
}
