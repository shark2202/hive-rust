//! Bootstrap credential key storage.
//!
//! Trace: DATA-09. Parity: `framework/credentials/key_storage.py`; reference
//! `go_hive/go-hive/internal/credentials/{keys,shell}.go`.
//!
//! `HIVE_CREDENTIAL_KEY` lives in `<HIVE_HOME>/secrets/credential_key`
//! (0600, parent 0700); `ADEN_API_KEY` lives in the encrypted credential
//! store. Load order matters: the Fernet key must be available before the
//! encrypted store is opened.
//!
//! Rust 2024 makes `std::env::set_var` unsafe (and this workspace forbids
//! `unsafe`), so the loaders mutate an explicit [`EnvVars`] map instead of
//! the process environment. Callers that need the values in the real
//! environment seed the map with [`EnvVars::from_process`] and apply the
//! result at their boundary.

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::errors::Result;
use crate::fernet::Fernet;
use crate::models::{CredentialObject, SecretString};
use crate::shell::{self, ShellType};
use crate::storage::{CredentialStorage, EncryptedFileStorage};
use hive_home::Home;

/// Environment variable holding the Fernet key.
pub const CREDENTIAL_KEY_ENV_VAR: &str = "HIVE_CREDENTIAL_KEY";
/// Environment variable holding the Aden API key.
pub const ADEN_ENV_VAR: &str = "ADEN_API_KEY";
/// Credential id used under the encrypted store for `ADEN_API_KEY`.
pub const ADEN_CREDENTIAL_ID: &str = "aden_api_key";

/// Mutable environment overlay used by the bootstrap loaders.
#[derive(Clone, Debug, Default)]
pub struct EnvVars {
    values: BTreeMap<String, String>,
}

impl EnvVars {
    /// Seed from the process environment (`std::env::vars`).
    pub fn from_process() -> Self {
        Self {
            values: std::env::vars().collect(),
        }
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.values.get(name).map(String::as_str)
    }

    /// Python truthiness: an empty value counts as unset.
    pub fn get_non_empty(&self, name: &str) -> Option<&str> {
        self.get(name).filter(|value| !value.is_empty())
    }

    pub fn set(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.values.insert(name.into(), value.into());
    }

    pub fn remove(&mut self, name: &str) {
        self.values.remove(name);
    }

    pub fn contains(&self, name: &str) -> bool {
        self.values.contains_key(name)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &String)> {
        self.values.iter()
    }
}

/// File/encrypted-store bootstrap for `HIVE_CREDENTIAL_KEY` and `ADEN_API_KEY`.
#[derive(Clone, Debug)]
pub struct KeyStorage {
    home: Home,
    shell_home: Option<PathBuf>,
    shell: Option<ShellType>,
}

impl KeyStorage {
    pub fn new(home: Home) -> Self {
        Self {
            home,
            shell_home: None,
            shell: None,
        }
    }

    /// Override the user home/shell used for rc-file lookups (tests,
    /// embedded runtimes).
    pub fn with_shell_context(
        mut self,
        shell_home: Option<PathBuf>,
        shell: Option<ShellType>,
    ) -> Self {
        self.shell_home = shell_home;
        self.shell = shell;
        self
    }

    /// `<HIVE_HOME>/secrets/credential_key`.
    pub fn credential_key_path(&self) -> PathBuf {
        self.home.secrets_dir().join("credential_key")
    }

    /// `load_credential_key`: env > file > shell config; persists non-file
    /// sources back to the file so a restart without the env can decrypt.
    pub fn load_credential_key(&self, env: &mut EnvVars) -> Option<String> {
        if let Some(key) = env
            .get_non_empty(CREDENTIAL_KEY_ENV_VAR)
            .map(str::to_string)
        {
            self.persist_key_if_missing_or_stale(&key);
            return Some(key);
        }
        if let Some(key) = self.read_credential_key_file() {
            env.set(CREDENTIAL_KEY_ENV_VAR, key.clone());
            return Some(key);
        }
        if let Some(key) = self.read_from_shell_config(env, CREDENTIAL_KEY_ENV_VAR) {
            env.set(CREDENTIAL_KEY_ENV_VAR, key.clone());
            self.persist_key_if_missing_or_stale(&key);
            return Some(key);
        }
        None
    }

    /// `save_credential_key`: create `<secrets>` 0700, write the key 0600.
    pub fn save_credential_key(&self, key: &str, env: &mut EnvVars) -> Result<PathBuf> {
        let path = self.credential_key_path();
        let parent = self.home.secrets_dir();
        std::fs::create_dir_all(&parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o700))?;
        }
        crate::atomic::write_file(&path, key.as_bytes(), 0o600)?;
        env.set(CREDENTIAL_KEY_ENV_VAR, key.to_string());
        Ok(path)
    }

    /// `generate_and_save_credential_key`.
    pub fn generate_and_save_credential_key(&self, env: &mut EnvVars) -> Result<(String, PathBuf)> {
        let key = Fernet::generate_key();
        let path = self.save_credential_key(&key, env)?;
        Ok((key, path))
    }

    /// `load_aden_api_key`: env > encrypted store > shell config.
    pub fn load_aden_api_key(&self, env: &mut EnvVars) -> Option<String> {
        if let Some(key) = env.get_non_empty(ADEN_ENV_VAR).map(str::to_string) {
            return Some(key);
        }
        if let Some(key) = self.read_aden_from_encrypted_store(env) {
            env.set(ADEN_ENV_VAR, key.clone());
            return Some(key);
        }
        if let Some(key) = self.read_from_shell_config(env, ADEN_ENV_VAR) {
            env.set(ADEN_ENV_VAR, key.clone());
            return Some(key);
        }
        None
    }

    /// Persist `ADEN_API_KEY` into the encrypted credential store.
    pub fn save_aden_api_key(&self, key: &str, env: &mut EnvVars) -> Result<()> {
        let storage = self.encrypted_storage(env)?;
        let mut credential = CredentialObject::new(ADEN_CREDENTIAL_ID);
        credential.set_key("api_key", SecretString::new(key), None, None);
        storage.save(&credential)?;
        env.set(ADEN_ENV_VAR, key.to_string());
        Ok(())
    }

    /// Remove `ADEN_API_KEY` from the store and the environment overlay.
    pub fn delete_aden_api_key(&self, env: &mut EnvVars) -> bool {
        let deleted = match self.encrypted_storage(env) {
            Ok(storage) => storage.delete(ADEN_CREDENTIAL_ID).unwrap_or(false),
            Err(_) => false,
        };
        env.remove(ADEN_ENV_VAR);
        deleted
    }

    fn encrypted_storage(&self, env: &EnvVars) -> Result<EncryptedFileStorage> {
        EncryptedFileStorage::new(
            Some(self.home.credentials_dir()),
            env.get_non_empty(CREDENTIAL_KEY_ENV_VAR),
        )
    }

    fn read_credential_key_file(&self) -> Option<String> {
        let path = self.credential_key_path();
        if !path.is_file() {
            return None;
        }
        let value = std::fs::read_to_string(path).ok()?;
        let value = value.trim();
        if value.is_empty() {
            None
        } else {
            Some(value.to_string())
        }
    }

    fn persist_key_if_missing_or_stale(&self, key: &str) {
        let existing = self.read_credential_key_file();
        if existing.as_deref() == Some(key) {
            return;
        }
        // Best effort: a read-only filesystem must not turn a callable load
        // into a fatal one (upstream logs and continues).
        let _ = self.save_credential_key(key, &mut EnvVars::default());
    }

    fn read_aden_from_encrypted_store(&self, env: &EnvVars) -> Option<String> {
        let key = env.get_non_empty(CREDENTIAL_KEY_ENV_VAR)?;
        let storage =
            EncryptedFileStorage::new(Some(self.home.credentials_dir()), Some(key)).ok()?;
        let credential = storage.load(ADEN_CREDENTIAL_ID).ok()??;
        credential
            .get_key("api_key")
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    }

    fn read_from_shell_config(&self, env: &EnvVars, name: &str) -> Option<String> {
        if env.get("HIVE_DESKTOP_MODE") == Some("1") {
            return None;
        }
        let home = self.shell_home.clone().or_else(shell::user_home)?;
        let shell = self.shell.unwrap_or_else(|| {
            shell::detect_shell_with(std::env::var("SHELL").ok().as_deref(), Some(home.as_path()))
        });
        let (found, value) = shell::check_env_var_in_shell_config(&home, name, shell);
        if found && !value.is_empty() {
            Some(value)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn home(dir: &Path) -> Home {
        Home::new(dir.join("hive-home"))
    }

    fn key_storage(dir: &Path) -> KeyStorage {
        KeyStorage::new(home(dir))
    }

    fn file_mode(path: &Path) -> u32 {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            0
        }
    }

    // Parity: core/tests/test_credential_bootstrap.py::test_load_credential_key_persists_env_value_to_disk
    #[test]
    fn load_from_env_persists_key_with_private_modes() {
        let dir = tempfile::tempdir().unwrap();
        let storage = key_storage(dir.path());
        let mut env = EnvVars::default();
        env.set(CREDENTIAL_KEY_ENV_VAR, "env-key-abc");

        let loaded = storage.load_credential_key(&mut env).unwrap();
        assert_eq!(loaded, "env-key-abc");
        let path = storage.credential_key_path();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "env-key-abc");
        #[cfg(unix)]
        {
            assert_eq!(file_mode(&path), 0o600);
            assert_eq!(file_mode(path.parent().unwrap()), 0o700);
        }
    }

    // Parity: test_load_credential_key_overwrites_stale_disk_value_with_env
    #[test]
    fn env_overwrites_stale_disk_key() {
        let dir = tempfile::tempdir().unwrap();
        let storage = key_storage(dir.path());
        std::fs::create_dir_all(storage.home.secrets_dir()).unwrap();
        std::fs::write(storage.credential_key_path(), "disk-old-key").unwrap();

        let mut env = EnvVars::default();
        env.set(CREDENTIAL_KEY_ENV_VAR, "env-new-key");
        assert_eq!(
            storage.load_credential_key(&mut env).unwrap(),
            "env-new-key"
        );
        assert_eq!(
            std::fs::read_to_string(storage.credential_key_path()).unwrap(),
            "env-new-key"
        );
    }

    // Parity: test_load_credential_key_skips_write_when_env_and_file_match
    #[test]
    fn identical_key_is_not_rewritten() {
        let dir = tempfile::tempdir().unwrap();
        let storage = key_storage(dir.path());
        std::fs::create_dir_all(storage.home.secrets_dir()).unwrap();
        let path = storage.credential_key_path();
        std::fs::write(&path, "same-key").unwrap();
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));

        let mut env = EnvVars::default();
        env.set(CREDENTIAL_KEY_ENV_VAR, "same-key");
        assert_eq!(storage.load_credential_key(&mut env).unwrap(), "same-key");
        let after = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(before, after, "identical key was rewritten");
    }

    // Parity: test_load_credential_key_from_disk_does_not_rewrite_itself
    #[test]
    fn disk_key_populates_env_without_rewriting() {
        let dir = tempfile::tempdir().unwrap();
        let storage = key_storage(dir.path());
        std::fs::create_dir_all(storage.home.secrets_dir()).unwrap();
        let path = storage.credential_key_path();
        std::fs::write(&path, "from-disk").unwrap();
        let before = std::fs::metadata(&path).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));

        let mut env = EnvVars::default();
        assert_eq!(storage.load_credential_key(&mut env).unwrap(), "from-disk");
        assert_eq!(env.get(CREDENTIAL_KEY_ENV_VAR), Some("from-disk"));
        let after = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(before, after, "disk load rewrote the file");
    }

    // Parity: test_load_credential_key_swallows_persistence_failure
    #[test]
    fn persistence_failure_still_returns_env_key() {
        let dir = tempfile::tempdir().unwrap();
        let blocked = dir.path().join("blocked");
        std::fs::write(&blocked, b"not a directory").unwrap();
        let storage = KeyStorage::new(Home::new(blocked));

        let mut env = EnvVars::default();
        env.set(CREDENTIAL_KEY_ENV_VAR, "env-key");
        assert_eq!(storage.load_credential_key(&mut env).unwrap(), "env-key");
    }

    // Parity: key_storage.py::_read_from_shell_config fallback and
    // HIVE_DESKTOP_MODE gating (Go TestShellDesktopModeStillReadableAtShellLayer).
    #[test]
    fn shell_config_fallback_and_desktop_mode_gate() {
        let dir = tempfile::tempdir().unwrap();
        let shell_home = tempfile::tempdir().unwrap();
        std::fs::write(
            shell_home.path().join(".zshrc"),
            "export HIVE_CREDENTIAL_KEY=\"shell-key\"\nexport ADEN_API_KEY='aden-shell'\n",
        )
        .unwrap();
        let storage = KeyStorage::new(home(dir.path()))
            .with_shell_context(Some(shell_home.path().to_path_buf()), Some(ShellType::Zsh));

        let mut env = EnvVars::default();
        assert_eq!(storage.load_credential_key(&mut env).unwrap(), "shell-key");
        assert_eq!(
            std::fs::read_to_string(storage.credential_key_path()).unwrap(),
            "shell-key"
        );
        assert_eq!(storage.load_aden_api_key(&mut env).unwrap(), "aden-shell");
        assert_eq!(env.get(ADEN_ENV_VAR), Some("aden-shell"));

        let mut desktop = EnvVars::default();
        desktop.set("HIVE_DESKTOP_MODE", "1");
        let desktop_home = tempfile::tempdir().unwrap();
        let storage = KeyStorage::new(home(desktop_home.path()))
            .with_shell_context(Some(shell_home.path().to_path_buf()), Some(ShellType::Zsh));
        assert!(storage.load_credential_key(&mut desktop).is_none());
    }

    // Parity-exempt: no Python test exercises the real save/load/delete Aden
    // round trip (Go TestAdenAPIKeyRoundTrip).
    #[test]
    fn aden_api_key_roundtrip_through_encrypted_store() {
        let dir = tempfile::tempdir().unwrap();
        let storage = key_storage(dir.path());
        let mut env = EnvVars::default();
        let key = Fernet::generate_key();
        env.set(CREDENTIAL_KEY_ENV_VAR, key.clone());

        storage.save_aden_api_key("aden-secret", &mut env).unwrap();
        assert_eq!(env.get(ADEN_ENV_VAR), Some("aden-secret"));
        env.remove(ADEN_ENV_VAR);

        assert_eq!(storage.load_aden_api_key(&mut env).unwrap(), "aden-secret");

        // The encrypted file exists and never contains the plaintext.
        let raw = std::fs::read(
            storage
                .home
                .credentials_dir()
                .join("credentials")
                .join("aden_api_key.enc"),
        )
        .unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("aden-secret"));

        assert!(storage.delete_aden_api_key(&mut env));
        assert!(!env.contains(ADEN_ENV_VAR));
        assert!(storage.load_aden_api_key(&mut env).is_none());
    }

    // Parity: key_storage.py::generate_and_save_credential_key
    #[test]
    fn generated_key_is_a_valid_fernet_key() {
        let dir = tempfile::tempdir().unwrap();
        let storage = key_storage(dir.path());
        let mut env = EnvVars::default();
        let (key, path) = storage.generate_and_save_credential_key(&mut env).unwrap();
        assert!(Fernet::new(&key).is_ok());
        assert_eq!(std::fs::read_to_string(path).unwrap(), key);
        assert_eq!(env.get(CREDENTIAL_KEY_ENV_VAR), Some(key.as_str()));

        let loaded = storage
            .load_credential_key(&mut EnvVars::default())
            .unwrap();
        assert_eq!(loaded, key);
    }

    // Parity-exempt: overlay semantics are the Rust substitute for os.environ.
    #[test]
    fn env_vars_overlay_semantics() {
        let mut env = EnvVars::default();
        assert!(env.get_non_empty("X").is_none());
        env.set("X", "");
        assert!(env.get_non_empty("X").is_none());
        env.set("X", "value");
        assert_eq!(env.get_non_empty("X"), Some("value"));
        env.remove("X");
        assert!(!env.contains("X"));
    }
}
