//! Credential lookup for integration tools.
//!
//! Trace: TOOL-02. Upstream: `aden_tools/credentials/__init__.py`
//! (`CredentialStoreAdapter`) and `tools/src/aden_tools/credentials/<name>.py`
//! (`CredentialSpec.env_var`).
//!
//! This module provides the seam every credential-aware tool uses. The
//! current implementation resolves by credential name (environment variable
//! name, or an explicit override for tests). The `CredentialStoreAdapter`
//! features that need the encrypted store — composite storage, template
//! resolution, Aden OAuth — arrive with the credential-aware tools (TOOL-04)
//! and reuse `hive-credentials` (DATA-09/DATA-10).

use std::collections::BTreeMap;
use std::sync::Mutex;

/// Read-only credential view handed to tool handlers.
pub trait CredentialAdapter: Send + Sync {
    /// Look up a secret by credential name (e.g. `SLACK_BOT_TOKEN`).
    fn get(&self, name: &str) -> Option<String>;
}

/// Environment-backed adapter with optional in-memory overrides (tests).
///
/// Parity note: Python's `CredentialStoreAdapter.default()` composes the
/// encrypted store over the process environment; this port keeps the process
/// environment as the resolution source until the encrypted-store wiring
/// lands (TOOL-04).
#[derive(Default)]
pub struct EnvCredentials {
    overrides: Mutex<BTreeMap<String, String>>,
}

impl EnvCredentials {
    /// Adapter that only reads the process environment.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adapter with explicit values (used by tests and by `for_testing`).
    pub fn for_testing(values: &[(&str, &str)]) -> Self {
        let adapter = Self::default();
        for (name, value) in values {
            adapter.set(name, *value);
        }
        adapter
    }

    /// Insert an override.
    pub fn set(&self, name: &str, value: impl Into<String>) {
        if let Ok(mut guard) = self.overrides.lock() {
            guard.insert(name.to_string(), value.into());
        }
    }
}

impl CredentialAdapter for EnvCredentials {
    fn get(&self, name: &str) -> Option<String> {
        if let Ok(guard) = self.overrides.lock()
            && let Some(value) = guard.get(name)
        {
            return Some(value.clone());
        }
        std::env::var(name).ok()
    }
}

/// Adapter with no credentials at all (tools that need none).
pub struct NoCredentials;

impl CredentialAdapter for NoCredentials {
    fn get(&self, _name: &str) -> Option<String> {
        None
    }
}
