//! Storage backends for the credential store.
//!
//! Trace: DATA-10. Parity: `framework/credentials/storage.py`; reference
//! `go_hive/go-hive/internal/credentials/storage.go`.
//!
//! `EncryptedFileStorage` keeps one Fernet token per credential under
//! `<base>/credentials/<id>.enc` and a secret-free, developer-readable
//! `<base>/metadata/index.json`. The `.enc` files are authoritative; the
//! index is rebuilt from them when missing, malformed or stale.
//!
//! Permissions are deliberately stricter than upstream's umask (0700 dirs,
//! 0600 files), matching the Go port: the store is private to the user.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::errors::{CredentialError, Result};
use crate::fernet::Fernet;
use crate::models::{CredentialObject, CredentialType, format_py_datetime, utc_now};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Storage operations used by `CredentialStore`.
pub trait CredentialStorage: Send + Sync {
    fn save(&self, credential: &CredentialObject) -> Result<()>;
    fn load(&self, credential_id: &str) -> Result<Option<CredentialObject>>;
    fn delete(&self, credential_id: &str) -> Result<bool>;
    fn list_all(&self) -> Result<Vec<String>>;
    fn exists(&self, credential_id: &str) -> Result<bool>;

    /// Provider-scoped accounts. `None` means the backend has no provider
    /// index (upstream `hasattr` check); `Some(empty)` means it does and has
    /// no matching account.
    fn load_all_for_provider(&self, _provider: &str) -> Result<Option<Vec<CredentialObject>>> {
        Ok(None)
    }

    /// Provider/alias lookup. `None` also means "not found or unsupported".
    fn load_by_alias(&self, _provider: &str, _alias: &str) -> Result<Option<CredentialObject>> {
        Ok(None)
    }
}

/// Index schema version (upstream `INDEX_VERSION`).
pub const INDEX_VERSION: &str = "2.0";
const CREDENTIAL_KEY_ENV_VAR: &str = "HIVE_CREDENTIAL_KEY";

// ---------------------------------------------------------------------------
// Encrypted file storage
// ---------------------------------------------------------------------------

/// One secret-free index entry (`storage.py::_index_entry_for`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct IndexEntry {
    #[serde(default)]
    pub credential_type: String,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub alias: Option<String>,
    #[serde(default)]
    pub identity: Map<String, Value>,
    #[serde(default)]
    pub key_names: Vec<String>,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub last_refreshed: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub auto_refresh: bool,
    #[serde(default)]
    pub tags: Vec<String>,
}

/// The metadata index envelope.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct IndexEnvelope {
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub store_path: Option<String>,
    #[serde(default)]
    pub generated_at: Option<String>,
    #[serde(default)]
    pub credentials: BTreeMap<String, IndexEntry>,
}

impl Default for IndexEnvelope {
    fn default() -> Self {
        Self {
            version: INDEX_VERSION.to_string(),
            store_path: None,
            generated_at: None,
            credentials: BTreeMap::new(),
        }
    }
}

/// Fernet-encrypted JSON files under a private directory tree.
pub struct EncryptedFileStorage {
    base_path: PathBuf,
    key_env_var: String,
    fernet: Fernet,
    index_lock: Mutex<()>,
}

/// Python `Path.expanduser()` for a `~` prefix.
fn expand_user(path: &Path) -> Result<PathBuf> {
    let text = path.to_string_lossy();
    if text.starts_with('~') {
        return Ok(hive_home::expand_user(&text)?);
    }
    Ok(path.to_path_buf())
}

fn is_not_found(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound
}

impl EncryptedFileStorage {
    /// Build with the default `HIVE_CREDENTIAL_KEY` env var.
    pub fn new(base_path: Option<PathBuf>, encryption_key: Option<&str>) -> Result<Self> {
        Self::with_key_env(base_path, encryption_key, CREDENTIAL_KEY_ENV_VAR)
    }

    /// Build honoring a custom key env var (upstream `key_env_var`).
    pub fn with_key_env(
        base_path: Option<PathBuf>,
        encryption_key: Option<&str>,
        key_env_var: impl Into<String>,
    ) -> Result<Self> {
        let base_path = match base_path {
            Some(path) => expand_user(&path)?,
            None => hive_home::resolve()?.credentials_dir(),
        };
        let key_env_var = key_env_var.into();
        let key = match encryption_key.filter(|key| !key.is_empty()) {
            Some(key) => key.to_string(),
            None => {
                let from_env = std::env::var(&key_env_var)
                    .ok()
                    .filter(|value| !value.is_empty());
                match from_env {
                    Some(key) => key,
                    None => Fernet::generate_key(),
                }
            }
        };

        let storage = Self {
            base_path,
            key_env_var,
            fernet: Fernet::new(&key)?,
            index_lock: Mutex::new(()),
        };
        storage.ensure_dirs()?;
        storage.tighten_dirs()?;
        storage.maybe_rebuild_index()?;
        storage.tighten_file_modes();
        Ok(storage)
    }

    pub fn base_path(&self) -> &Path {
        &self.base_path
    }

    pub fn key_env_var(&self) -> &str {
        &self.key_env_var
    }

    fn dirs(&self) -> [PathBuf; 3] {
        [
            self.base_path.clone(),
            self.credential_dir(),
            self.metadata_dir(),
        ]
    }

    fn credential_dir(&self) -> PathBuf {
        self.base_path.join("credentials")
    }

    fn metadata_dir(&self) -> PathBuf {
        self.base_path.join("metadata")
    }

    fn index_path(&self) -> PathBuf {
        self.metadata_dir().join("index.json")
    }

    /// Create missing store directories with the private mode. Existing
    /// directories are left untouched so a deliberately read-only tree stays
    /// read-only.
    fn ensure_dirs(&self) -> Result<()> {
        for dir in self.dirs() {
            if dir.is_dir() {
                continue;
            }
            fs::create_dir_all(&dir)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
            }
        }
        Ok(())
    }

    /// Lower an existing store tree (possibly written by Python under the
    /// default umask) to 0700 on open.
    fn tighten_dirs(&self) -> Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for dir in self.dirs() {
                if dir.is_dir() {
                    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
                }
            }
        }
        Ok(())
    }

    /// Bring Python-written 0644 artifacts down to 0600 (symlinks skipped).
    fn tighten_file_modes(&self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(entries) = fs::read_dir(self.credential_dir()) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    let Ok(metadata) = fs::symlink_metadata(&path) else {
                        continue;
                    };
                    if metadata.is_dir() || metadata.file_type().is_symlink() {
                        continue;
                    }
                    if path.extension().is_some_and(|ext| ext == "enc") {
                        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
                    }
                }
            }
            if let Ok(metadata) = fs::symlink_metadata(self.index_path())
                && !metadata.is_dir()
                && !metadata.file_type().is_symlink()
            {
                let _ = fs::set_permissions(self.index_path(), fs::Permissions::from_mode(0o600));
            }
        }
    }

    fn credential_path(&self, credential_id: &str) -> PathBuf {
        // Same sanitization as upstream: "/" and "\" become "_", and every
        // ".." is collapsed so a hostile id cannot escape the directory.
        let safe_id = credential_id.replace(['/', '\\'], "_").replace("..", "_");
        self.credential_dir().join(format!("{safe_id}.enc"))
    }

    fn lock_index(&self) -> MutexGuard<'_, ()> {
        self.index_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn read_index(&self) -> Result<IndexEnvelope> {
        let _guard = self.lock_index();
        self.read_index_locked()
    }

    fn read_index_locked(&self) -> Result<IndexEnvelope> {
        let raw = match fs::read(self.index_path()) {
            Ok(raw) => raw,
            Err(error) if is_not_found(&error) => return Ok(IndexEnvelope::default()),
            Err(error) => return Err(error.into()),
        };
        match serde_json::from_slice::<IndexEnvelope>(&raw) {
            Ok(index) => Ok(index),
            // Derived artifact failure: rebuild from the authoritative .enc
            // files instead of reporting an empty store (Go A15).
            Err(_) => self.rebuild_index_locked(),
        }
    }

    fn write_index_locked(&self, mut index: IndexEnvelope) -> Result<()> {
        self.ensure_dirs()?;
        index.version = INDEX_VERSION.to_string();
        index.store_path = Some(self.base_path.to_string_lossy().into_owned());
        index.generated_at = Some(format_py_datetime(&utc_now()));
        let mut data = serde_json::to_vec_pretty(&index)?;
        data.push(b'\n');
        crate::atomic::write_file(&self.index_path(), &data, 0o600)?;
        Ok(())
    }

    fn index_entry_for(credential: &CredentialObject) -> IndexEntry {
        let mut visible: Vec<String> = credential
            .keys
            .names()
            .filter(|name| {
                name.as_str() != "_alias"
                    && name.as_str() != "_integration_type"
                    && !name.starts_with("_identity_")
            })
            .cloned()
            .collect();
        visible.sort();

        let mut earliest = None;
        for key in credential.keys.values() {
            if let Some(expires_at) = key.expires_at
                && earliest.is_none_or(|current| expires_at < current)
            {
                earliest = Some(expires_at);
            }
        }

        IndexEntry {
            credential_type: credential.credential_type.as_str().to_string(),
            provider: credential.provider_type().map(str::to_string),
            alias: credential.alias().map(str::to_string),
            identity: credential.identity().to_dict(),
            key_names: visible,
            created_at: Some(format_py_datetime(&credential.created_at)),
            updated_at: Some(format_py_datetime(&credential.updated_at)),
            last_refreshed: credential.last_refreshed.as_ref().map(format_py_datetime),
            expires_at: earliest.as_ref().map(format_py_datetime),
            auto_refresh: credential.auto_refresh,
            tags: credential.tags.clone(),
        }
    }

    fn index_upsert_locked(&self, credential: &CredentialObject) -> Result<()> {
        let mut index = self.read_index_locked()?;
        if index.version != INDEX_VERSION {
            self.rebuild_index_locked()?;
            return Ok(());
        }
        index
            .credentials
            .insert(credential.id.clone(), Self::index_entry_for(credential));
        self.write_index_locked(index)
    }

    fn index_remove_locked(&self, credential_id: &str) -> Result<()> {
        let mut index = self.read_index_locked()?;
        if index.version != INDEX_VERSION {
            self.rebuild_index_locked()?;
            return Ok(());
        }
        index.credentials.remove(credential_id);
        self.write_index_locked(index)
    }

    fn maybe_rebuild_index(&self) -> Result<()> {
        let _guard = self.lock_index();
        if let Ok(raw) = fs::read(self.index_path())
            && let Ok(index) = serde_json::from_slice::<IndexEnvelope>(&raw)
            && index.version == INDEX_VERSION
        {
            return Ok(());
        }
        self.rebuild_index_locked()?;
        Ok(())
    }

    fn rebuild_index_locked(&self) -> Result<IndexEnvelope> {
        let mut names: Vec<String> = match fs::read_dir(self.credential_dir()) {
            Ok(entries) => entries
                .flatten()
                .filter(|entry| {
                    !entry.path().is_dir()
                        && entry.path().extension().is_some_and(|ext| ext == "enc")
                })
                .filter_map(|entry| entry.file_name().into_string().ok())
                .collect(),
            Err(error) if is_not_found(&error) => Vec::new(),
            Err(error) => return Err(error.into()),
        };
        names.sort();

        let mut index = IndexEnvelope::default();
        for name in names {
            let Some(id) = name.strip_suffix(".enc") else {
                continue;
            };
            let Ok(Some(credential)) = self.load(id) else {
                // One undecryptable file must not hide the others.
                continue;
            };
            index
                .credentials
                .insert(credential.id.clone(), Self::index_entry_for(&credential));
        }
        self.write_index_locked(index.clone())?;
        Ok(index)
    }
}

impl CredentialStorage for EncryptedFileStorage {
    fn save(&self, credential: &CredentialObject) -> Result<()> {
        self.ensure_dirs()?;
        let data = serde_json::to_vec(credential)?;
        let token = self.fernet.encrypt(&data);
        crate::atomic::write_file(
            &self.credential_path(&credential.id),
            token.as_bytes(),
            0o600,
        )?;

        let _guard = self.lock_index();
        self.index_upsert_locked(credential).map_err(|error| {
            CredentialError::message(format!(
                "update credentials index for '{}': {error}",
                credential.id
            ))
        })
    }

    fn load(&self, credential_id: &str) -> Result<Option<CredentialObject>> {
        let raw = match fs::read(self.credential_path(credential_id)) {
            Ok(raw) => raw,
            Err(error) if is_not_found(&error) => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let plaintext = self
            .fernet
            .decrypt(&String::from_utf8_lossy(&raw))
            .map_err(|error| CredentialError::decryption(credential_id, error))?;
        let plaintext = plaintext
            .strip_prefix(&[0xEF, 0xBB, 0xBF])
            .unwrap_or(&plaintext);
        serde_json::from_slice::<CredentialObject>(plaintext)
            .map(Some)
            .map_err(|error| CredentialError::decryption(credential_id, error))
    }

    fn delete(&self, credential_id: &str) -> Result<bool> {
        let path = self.credential_path(credential_id);
        match fs::metadata(&path) {
            Ok(_) => {}
            Err(error) if is_not_found(&error) => return Ok(false),
            Err(error) => return Err(error.into()),
        }
        fs::remove_file(&path)?;
        let _guard = self.lock_index();
        self.index_remove_locked(credential_id).map_err(|error| {
            CredentialError::message(format!(
                "update credentials index for '{credential_id}': {error}"
            ))
        })?;
        Ok(true)
    }

    fn list_all(&self) -> Result<Vec<String>> {
        let index = self.read_index()?;
        Ok(index.credentials.keys().cloned().collect())
    }

    fn exists(&self, credential_id: &str) -> Result<bool> {
        Ok(self.credential_path(credential_id).exists())
    }

    fn load_all_for_provider(&self, provider: &str) -> Result<Option<Vec<CredentialObject>>> {
        if provider.is_empty() {
            return Ok(Some(Vec::new()));
        }
        let index = self.read_index()?;
        let ids: Vec<String> = index
            .credentials
            .iter()
            .filter(|(_, entry)| entry.provider.as_deref() == Some(provider))
            .map(|(id, _)| id.clone())
            .collect();
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Ok(Some(credential)) = self.load(&id) {
                out.push(credential);
            }
        }
        Ok(Some(out))
    }

    fn load_by_alias(&self, provider: &str, alias: &str) -> Result<Option<CredentialObject>> {
        if provider.is_empty() || alias.is_empty() {
            return Ok(None);
        }
        let index = self.read_index()?;
        let ids: Vec<&String> = index
            .credentials
            .iter()
            .filter(|(_, entry)| {
                entry.provider.as_deref() == Some(provider) && entry.alias.as_deref() == Some(alias)
            })
            .map(|(id, _)| id)
            .collect();
        let Some(id) = ids.first() else {
            return Ok(None);
        };
        self.load(id)
    }
}

// ---------------------------------------------------------------------------
// Environment variable storage
// ---------------------------------------------------------------------------

/// Read-only save error text (upstream `NotImplementedError`).
pub const ENV_STORAGE_READ_ONLY_SAVE: &str =
    "EnvVarStorage is read-only. Set environment variables externally or use EncryptedFileStorage.";
/// Read-only delete error text.
pub const ENV_STORAGE_READ_ONLY_DELETE: &str =
    "EnvVarStorage is read-only. Unset environment variables externally.";

/// Where `EnvVarStorage` reads variables from.
pub trait EnvSource: Send + Sync {
    fn get(&self, name: &str) -> Option<String>;
}

/// Process environment (`std::env::var`).
#[derive(Clone, Copy, Debug, Default)]
pub struct ProcessEnv;

impl EnvSource for ProcessEnv {
    fn get(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
}

impl<F> EnvSource for F
where
    F: Fn(&str) -> Option<String> + Send + Sync,
{
    fn get(&self, name: &str) -> Option<String> {
        self(name)
    }
}

fn default_dotenv_path() -> Option<PathBuf> {
    std::env::current_dir().ok().map(|dir| dir.join(".env"))
}

/// Parse a dotenv file: `KEY=value`, optional `export`, optional quotes.
pub fn read_dotenv(path: &Path) -> BTreeMap<String, String> {
    let Ok(raw) = fs::read(path) else {
        return BTreeMap::new();
    };
    let raw = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&raw);
    let text = String::from_utf8_lossy(raw);
    let mut values = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let mut value = value.trim();
        if value.len() >= 2 {
            let bytes = value.as_bytes();
            let quoted = (bytes[0] == b'"' && bytes[value.len() - 1] == b'"')
                || (bytes[0] == b'\'' && bytes[value.len() - 1] == b'\'');
            if quoted {
                value = &value[1..value.len() - 1];
            }
        }
        values.insert(key.to_string(), value.to_string());
    }
    values
}

/// Environment-backed, read-only storage.
pub struct EnvVarStorage {
    env_mapping: BTreeMap<String, String>,
    dotenv_path: Option<PathBuf>,
    source: Arc<dyn EnvSource>,
}

impl EnvVarStorage {
    /// Default pattern: `{ID}_API_KEY` with `-` replaced by `_`.
    pub fn new(env_mapping: BTreeMap<String, String>) -> Self {
        Self::with_source(env_mapping, default_dotenv_path(), Arc::new(ProcessEnv))
    }

    pub fn with_source(
        env_mapping: BTreeMap<String, String>,
        dotenv_path: Option<PathBuf>,
        source: Arc<dyn EnvSource>,
    ) -> Self {
        Self {
            env_mapping,
            dotenv_path,
            source,
        }
    }

    pub fn add_mapping(&mut self, credential_id: impl Into<String>, env_var: impl Into<String>) {
        self.env_mapping
            .insert(credential_id.into(), env_var.into());
    }

    fn env_var_name(&self, credential_id: &str) -> String {
        if let Some(name) = self.env_mapping.get(credential_id) {
            return name.clone();
        }
        format!("{}_API_KEY", credential_id.to_uppercase().replace('-', "_"))
    }

    fn read_env_value(&self, env_var: &str) -> Option<String> {
        if let Some(value) = self.source.get(env_var).filter(|value| !value.is_empty()) {
            return Some(value);
        }
        let path = self.dotenv_path.as_ref()?;
        read_dotenv(path).remove(env_var)
    }
}

impl CredentialStorage for EnvVarStorage {
    fn save(&self, _credential: &CredentialObject) -> Result<()> {
        Err(CredentialError::ReadOnly(
            ENV_STORAGE_READ_ONLY_SAVE.to_string(),
        ))
    }

    fn load(&self, credential_id: &str) -> Result<Option<CredentialObject>> {
        let env_var = self.env_var_name(credential_id);
        let Some(value) = self.read_env_value(&env_var) else {
            return Ok(None);
        };
        let mut credential = CredentialObject::new(credential_id);
        credential.credential_type = CredentialType::ApiKey;
        credential.set_key("api_key", value, None, None);
        credential.description = format!("Loaded from {env_var}");
        Ok(Some(credential))
    }

    fn delete(&self, _credential_id: &str) -> Result<bool> {
        Err(CredentialError::ReadOnly(
            ENV_STORAGE_READ_ONLY_DELETE.to_string(),
        ))
    }

    fn list_all(&self) -> Result<Vec<String>> {
        // Upstream only enumerates explicitly mapped ids.
        Ok(self
            .env_mapping
            .keys()
            .filter(|id| self.read_env_value(&self.env_var_name(id)).is_some())
            .cloned()
            .collect())
    }

    fn exists(&self, credential_id: &str) -> Result<bool> {
        Ok(self
            .read_env_value(&self.env_var_name(credential_id))
            .is_some())
    }

    fn load_all_for_provider(&self, provider: &str) -> Result<Option<Vec<CredentialObject>>> {
        Ok(Some(self.load(provider)?.into_iter().collect()))
    }
}

// ---------------------------------------------------------------------------
// In-memory storage
// ---------------------------------------------------------------------------

/// Process-local storage (tests, `for_testing`).
pub struct InMemoryStorage {
    data: Mutex<indexmap::IndexMap<String, CredentialObject>>,
}

impl Default for InMemoryStorage {
    fn default() -> Self {
        Self::new(indexmap::IndexMap::new())
    }
}

impl InMemoryStorage {
    pub fn new(initial: indexmap::IndexMap<String, CredentialObject>) -> Self {
        Self {
            data: Mutex::new(initial),
        }
    }

    fn lock(&self) -> MutexGuard<'_, indexmap::IndexMap<String, CredentialObject>> {
        self.data
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn clear(&self) {
        self.lock().clear();
    }
}

impl CredentialStorage for InMemoryStorage {
    fn save(&self, credential: &CredentialObject) -> Result<()> {
        self.lock()
            .insert(credential.id.clone(), credential.clone());
        Ok(())
    }

    fn load(&self, credential_id: &str) -> Result<Option<CredentialObject>> {
        Ok(self.lock().get(credential_id).cloned())
    }

    fn delete(&self, credential_id: &str) -> Result<bool> {
        Ok(self.lock().shift_remove(credential_id).is_some())
    }

    fn list_all(&self) -> Result<Vec<String>> {
        let mut ids: Vec<String> = self.lock().keys().cloned().collect();
        ids.sort();
        Ok(ids)
    }

    fn exists(&self, credential_id: &str) -> Result<bool> {
        Ok(self.lock().contains_key(credential_id))
    }
}

// ---------------------------------------------------------------------------
// Composite storage
// ---------------------------------------------------------------------------

/// Writes to the primary; reads primary first, then fallbacks.
pub struct CompositeStorage {
    primary: Box<dyn CredentialStorage>,
    fallbacks: Vec<Box<dyn CredentialStorage>>,
}

impl CompositeStorage {
    pub fn new(
        primary: Box<dyn CredentialStorage>,
        fallbacks: Vec<Box<dyn CredentialStorage>>,
    ) -> Self {
        Self { primary, fallbacks }
    }
}

impl CredentialStorage for CompositeStorage {
    fn save(&self, credential: &CredentialObject) -> Result<()> {
        self.primary.save(credential)
    }

    fn load(&self, credential_id: &str) -> Result<Option<CredentialObject>> {
        if let Some(credential) = self.primary.load(credential_id)? {
            return Ok(Some(credential));
        }
        for fallback in &self.fallbacks {
            if let Some(credential) = fallback.load(credential_id)? {
                return Ok(Some(credential));
            }
        }
        Ok(None)
    }

    fn delete(&self, credential_id: &str) -> Result<bool> {
        self.primary.delete(credential_id)
    }

    fn list_all(&self) -> Result<Vec<String>> {
        let mut ids: BTreeSet<String> = self.primary.list_all()?.into_iter().collect();
        for fallback in &self.fallbacks {
            ids.extend(fallback.list_all()?);
        }
        Ok(ids.into_iter().collect())
    }

    fn exists(&self, credential_id: &str) -> Result<bool> {
        if self.primary.exists(credential_id)? {
            return Ok(true);
        }
        for fallback in &self.fallbacks {
            if fallback.exists(credential_id)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn load_all_for_provider(&self, provider: &str) -> Result<Option<Vec<CredentialObject>>> {
        for storage in std::iter::once(&self.primary).chain(self.fallbacks.iter()) {
            if let Some(credentials) = storage.load_all_for_provider(provider)?
                && !credentials.is_empty()
            {
                return Ok(Some(credentials));
            }
        }
        Ok(Some(self.load(provider)?.into_iter().collect()))
    }

    fn load_by_alias(&self, provider: &str, alias: &str) -> Result<Option<CredentialObject>> {
        for storage in std::iter::once(&self.primary).chain(self.fallbacks.iter()) {
            if let Some(credential) = storage.load_by_alias(provider, alias)? {
                return Ok(Some(credential));
            }
        }
        Ok(None)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    const TEST_KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

    fn encrypted_storage(dir: &Path) -> EncryptedFileStorage {
        EncryptedFileStorage::new(Some(dir.to_path_buf()), Some(TEST_KEY)).unwrap()
    }

    fn credential(id: &str, key: &str, value: &str) -> CredentialObject {
        let mut credential = CredentialObject::new(id);
        credential.set_key(key, value, None, None);
        credential
    }

    fn indexed_credential(id: &str) -> CredentialObject {
        let mut credential = CredentialObject::new(id);
        credential.credential_type = CredentialType::OAuth2;
        credential.auto_refresh = true;
        credential.set_key(
            "access_token",
            "at-secret",
            Some(utc_now() + chrono::Duration::hours(2)),
            None,
        );
        credential.set_key(
            "refresh_token",
            "rt-secret",
            Some(utc_now() + chrono::Duration::hours(1)),
            None,
        );
        credential.set_key("_alias", "work", None, None);
        credential.set_key("_integration_type", "google", None, None);
        credential.set_identity([("email", "dev@example.com")]);
        credential
    }

    // Parity: test_credential_store.py::TestInMemoryStorage
    #[test]
    fn in_memory_storage_roundtrip() {
        let storage = InMemoryStorage::default();
        storage.save(&credential("test", "key", "value")).unwrap();

        let loaded = storage.load("test").unwrap().unwrap();
        assert_eq!(loaded.get_key("key"), Some("value"));
        assert!(storage.load("nonexistent").unwrap().is_none());

        assert!(storage.delete("test").unwrap());
        assert!(!storage.delete("test").unwrap());
        assert!(storage.load("test").unwrap().is_none());

        storage.save(&CredentialObject::new("b")).unwrap();
        storage.save(&CredentialObject::new("a")).unwrap();
        assert_eq!(storage.list_all().unwrap(), ["a", "b"]);
        assert!(storage.exists("a").unwrap());
        assert!(!storage.exists("zzz").unwrap());

        storage.clear();
        assert!(storage.list_all().unwrap().is_empty());
    }

    // Parity: test_credential_store.py::TestEnvVarStorage
    #[test]
    fn env_var_storage_mapping_and_default_pattern() {
        let mut values = BTreeMap::new();
        values.insert("TEST_API_KEY".to_string(), "test-value".to_string());
        values.insert("MY_SERVICE_API_KEY".to_string(), "value".to_string());
        let source = Arc::new(move |name: &str| values.get(name).cloned());

        let mut mapping = BTreeMap::new();
        mapping.insert("test".to_string(), "TEST_API_KEY".to_string());
        let storage = EnvVarStorage::with_source(mapping, None, source.clone());

        let loaded = storage.load("test").unwrap().unwrap();
        assert_eq!(loaded.get_key("api_key"), Some("test-value"));
        assert_eq!(loaded.description, "Loaded from TEST_API_KEY");

        let default_pattern = EnvVarStorage::with_source(BTreeMap::new(), None, source);
        let loaded = default_pattern.load("my_service").unwrap().unwrap();
        assert_eq!(loaded.get_key("api_key"), Some("value"));
        assert!(default_pattern.load("missing").unwrap().is_none());

        let error = storage.save(&CredentialObject::new("test")).unwrap_err();
        assert!(matches!(error, CredentialError::ReadOnly(ref message)
            if message == ENV_STORAGE_READ_ONLY_SAVE));
        let error = storage.delete("test").unwrap_err();
        assert!(matches!(error, CredentialError::ReadOnly(ref message)
            if message == ENV_STORAGE_READ_ONLY_DELETE));
    }

    // Parity: storage.py::EnvVarStorage._read_env_value (dotenv fallback).
    #[test]
    fn env_var_storage_reads_dotenv_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let dotenv = dir.path().join(".env");
        fs::write(
            &dotenv,
            "# comment\nexport QUOTED_API_KEY=\"double-value\"\nSINGLE_API_KEY='single-value'\nBARE_API_KEY=bare-value\n",
        )
        .unwrap();
        let source: Arc<dyn EnvSource> = Arc::new(|_: &str| -> Option<String> { None });
        let storage = EnvVarStorage::with_source(BTreeMap::new(), Some(dotenv), source);
        assert_eq!(
            storage.load("quoted").unwrap().unwrap().get_key("api_key"),
            Some("double-value")
        );
        assert_eq!(
            storage.load("single").unwrap().unwrap().get_key("api_key"),
            Some("single-value")
        );
        assert_eq!(
            storage.load("bare").unwrap().unwrap().get_key("api_key"),
            Some("bare-value")
        );
    }

    // Parity: test_credential_store.py::TestEnvVarStorage::test_list_all shape
    // (upstream only enumerates mapped ids); Go sorts the result.
    #[test]
    fn env_var_storage_lists_only_mapped_available_ids() {
        let mut values: BTreeMap<String, String> = BTreeMap::new();
        values.insert("A_API_KEY".into(), "1".into());
        values.insert("B_API_KEY".into(), "2".into());
        let source = Arc::new(move |name: &str| values.get(name).cloned());
        let mut mapping = BTreeMap::new();
        mapping.insert("b".into(), "B_API_KEY".into());
        mapping.insert("a".into(), "A_API_KEY".into());
        mapping.insert("missing".into(), "MISSING_API_KEY".into());
        let storage = EnvVarStorage::with_source(mapping, None, source);
        assert_eq!(storage.list_all().unwrap(), ["a", "b"]);
    }

    // Parity: test_credential_store.py::TestEncryptedFileStorage
    #[test]
    fn encrypted_storage_roundtrip_and_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let storage = encrypted_storage(dir.path());
        storage
            .save(&credential("test", "api_key", "secret-value"))
            .unwrap();

        let loaded = storage.load("test").unwrap().unwrap();
        assert_eq!(loaded.id, "test");
        assert_eq!(loaded.get_key("api_key"), Some("secret-value"));
        assert!(dir.path().join("credentials").join("test.enc").is_file());
        assert!(storage.load("missing").unwrap().is_none());

        storage.save(&CredentialObject::new("cred1")).unwrap();
        storage.save(&CredentialObject::new("cred2")).unwrap();
        assert_eq!(storage.list_all().unwrap(), ["cred1", "cred2", "test"]);

        assert!(storage.delete("test").unwrap());
        assert!(!storage.delete("test").unwrap());
        assert!(storage.load("test").unwrap().is_none());

        let reopened = encrypted_storage(dir.path());
        assert!(reopened.load("cred1").unwrap().is_some());
    }

    // Parity: storage.py::_index_entry_for (secret-free metadata index)
    #[test]
    fn encrypted_storage_writes_secret_free_index() {
        let dir = tempfile::tempdir().unwrap();
        let storage = encrypted_storage(dir.path());
        storage.save(&indexed_credential("google_work")).unwrap();

        let raw = fs::read_to_string(dir.path().join("metadata").join("index.json")).unwrap();
        assert!(!raw.contains("at-secret"));
        assert!(!raw.contains("rt-secret"));

        let index: IndexEnvelope = serde_json::from_str(&raw).unwrap();
        assert_eq!(index.version, INDEX_VERSION);
        assert_eq!(
            index.store_path.as_deref(),
            Some(dir.path().to_string_lossy().as_ref())
        );
        assert!(index.generated_at.is_some());
        let entry = &index.credentials["google_work"];
        assert_eq!(entry.credential_type, "oauth2");
        assert!(entry.auto_refresh);
        assert_eq!(entry.provider.as_deref(), Some("google"));
        assert_eq!(entry.alias.as_deref(), Some("work"));
        assert_eq!(
            entry.identity["email"],
            Value::String("dev@example.com".into())
        );
        assert_eq!(entry.key_names, ["access_token", "refresh_token"]);
        assert!(entry.expires_at.is_some());
    }

    // Parity-exempt: decryption-failure typing has no Python unit test; the
    // upstream wrapper is CredentialDecryptionError.
    #[test]
    fn encrypted_storage_reports_decryption_errors() {
        let dir = tempfile::tempdir().unwrap();
        let storage = encrypted_storage(dir.path());
        storage.save(&credential("broken", "k", "v")).unwrap();
        fs::write(
            dir.path().join("credentials").join("broken.enc"),
            b"not-a-fernet-token",
        )
        .unwrap();

        let error = storage.load("broken").unwrap_err();
        assert!(matches!(error, CredentialError::Decryption(ref message)
            if message.starts_with("Failed to decrypt credential 'broken'")));

        let other_key = Fernet::generate_key();
        let wrong =
            EncryptedFileStorage::new(Some(dir.path().to_path_buf()), Some(other_key.as_str()))
                .unwrap();
        assert!(matches!(
            wrong.load("broken"),
            Err(CredentialError::Decryption(_))
        ));
    }

    // Parity: storage.py::_maybe_rebuild_index (missing/malformed index).
    #[test]
    fn encrypted_storage_rebuilds_corrupt_index_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let storage = encrypted_storage(dir.path());
        storage.save(&credential("alpha", "k", "1")).unwrap();
        storage.save(&credential("beta", "k", "2")).unwrap();

        fs::write(
            dir.path().join("metadata").join("index.json"),
            b"{\"version\":\"2.0\",\"credentials\":{",
        )
        .unwrap();

        let reopened = encrypted_storage(dir.path());
        assert_eq!(reopened.list_all().unwrap(), ["alpha", "beta"]);
        let raw = fs::read(dir.path().join("metadata").join("index.json")).unwrap();
        let index: IndexEnvelope = serde_json::from_slice(&raw).unwrap();
        assert_eq!(index.credentials.len(), 2);
    }

    // Parity: storage.py::_index_upsert (stale schema rebuilds before write).
    #[test]
    fn encrypted_storage_save_rebuilds_stale_index() {
        let dir = tempfile::tempdir().unwrap();
        let storage = encrypted_storage(dir.path());
        storage.save(&credential("alpha", "k", "1")).unwrap();

        fs::write(
            dir.path().join("metadata").join("index.json"),
            br#"{"version":"1.0","credentials":{}}"#,
        )
        .unwrap();
        storage.save(&credential("beta", "k", "2")).unwrap();
        assert_eq!(storage.list_all().unwrap(), ["alpha", "beta"]);
    }

    // Parity-exempt: Go-only filesystem hardening (storage-compat SC-04).
    #[cfg(unix)]
    #[test]
    fn encrypted_storage_uses_private_modes() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let storage = encrypted_storage(dir.path());
        storage
            .save(&credential("perm_test", "api_key", "value"))
            .unwrap();

        let checks = [
            (dir.path().to_path_buf(), 0o700),
            (dir.path().join("credentials"), 0o700),
            (dir.path().join("metadata"), 0o700),
            (dir.path().join("credentials").join("perm_test.enc"), 0o600),
            (dir.path().join("metadata").join("index.json"), 0o600),
        ];
        for (path, want) in checks {
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, want, "mode of {}", path.display());
        }
    }

    // Parity-exempt: Go-only hardening: Python-written 0755/0644 artifacts are
    // tightened when the store opens.
    #[cfg(unix)]
    #[test]
    fn encrypted_storage_tightens_existing_modes_on_open() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let storage = encrypted_storage(dir.path());
        storage
            .save(&credential("python_written", "k", "v"))
            .unwrap();
        for path in [
            dir.path().to_path_buf(),
            dir.path().join("credentials"),
            dir.path().join("metadata"),
        ] {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        for path in [
            dir.path().join("credentials").join("python_written.enc"),
            dir.path().join("metadata").join("index.json"),
        ] {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        }

        let reopened = encrypted_storage(dir.path());
        let checks = [
            (dir.path().to_path_buf(), 0o700),
            (dir.path().join("credentials"), 0o700),
            (dir.path().join("metadata"), 0o700),
            (
                dir.path().join("credentials").join("python_written.enc"),
                0o600,
            ),
            (dir.path().join("metadata").join("index.json"), 0o600),
        ];
        for (path, want) in checks {
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, want, "mode of {}", path.display());
        }
        assert!(reopened.load("python_written").unwrap().is_some());
    }

    // Parity-exempt: Go-only hardening: a removed directory is recreated
    // private by the write path.
    #[cfg(unix)]
    #[test]
    fn encrypted_storage_recreates_private_dirs_on_save() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let storage = encrypted_storage(dir.path());
        storage.save(&credential("first", "k", "1")).unwrap();
        fs::remove_dir_all(dir.path().join("credentials")).unwrap();
        fs::remove_dir_all(dir.path().join("metadata")).unwrap();

        storage.save(&credential("second", "k", "2")).unwrap();
        for path in [
            dir.path().to_path_buf(),
            dir.path().join("credentials"),
            dir.path().join("metadata"),
        ] {
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "mode of {}", path.display());
        }
        assert!(storage.load("second").unwrap().is_some());
    }

    // Parity-exempt: Python sanitizes ids the same way; there is no test for it.
    #[test]
    fn encrypted_storage_sanitizes_path_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let storage = encrypted_storage(dir.path());
        storage.save(&credential("../evil\\id", "k", "v")).unwrap();
        let file = dir.path().join("credentials").join("__evil_id.enc");
        assert!(file.is_file(), "expected {file:?} to exist");
        assert_eq!(
            storage.load("../evil\\id").unwrap().unwrap().get_key("k"),
            Some("v")
        );
    }

    // Parity-exempt: store lookup by provider/alias lives in the Go encrypted
    // backend (upstream serves it through AdenCachedStorage/local registry).
    #[test]
    fn encrypted_storage_alias_and_provider_index() {
        let dir = tempfile::tempdir().unwrap();
        let storage = encrypted_storage(dir.path());
        for (id, provider, alias, token) in [
            ("google_work", "google", "work", "at-work"),
            ("google_personal", "google", "personal", "at-personal"),
            ("hubspot_default", "hubspot", "default", "hubspot-key"),
        ] {
            let mut credential = CredentialObject::new(id);
            credential.credential_type = CredentialType::OAuth2;
            credential.set_key("access_token", token, None, None);
            credential.set_key("_alias", alias, None, None);
            credential.set_key("_integration_type", provider, None, None);
            storage.save(&credential).unwrap();
        }

        let found = storage.load_by_alias("google", "work").unwrap().unwrap();
        assert_eq!(found.id, "google_work");
        assert_eq!(found.get_key("access_token"), Some("at-work"));
        assert!(storage.load_by_alias("hubspot", "work").unwrap().is_none());
        assert!(storage.load_by_alias("google", "nope").unwrap().is_none());

        let all = storage.load_all_for_provider("google").unwrap().unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, "google_personal");
        assert_eq!(all[1].id, "google_work");
        assert!(
            storage
                .load_all_for_provider("nope")
                .unwrap()
                .unwrap()
                .is_empty()
        );
    }

    // Parity: R-012 deterministic output; concurrent saves keep every entry.
    #[test]
    fn encrypted_storage_concurrent_saves_do_not_lose_entries() {
        let dir = tempfile::tempdir().unwrap();
        let storage = Arc::new(encrypted_storage(dir.path()));
        let mut handles = Vec::new();
        for index in 0..8 {
            let storage = Arc::clone(&storage);
            handles.push(std::thread::spawn(move || {
                storage
                    .save(&credential(&format!("cred-{index}"), "k", "v"))
                    .unwrap();
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        let ids = storage.list_all().unwrap();
        assert_eq!(ids.len(), 8);
        for index in 0..8 {
            assert!(ids.contains(&format!("cred-{index}")));
        }
    }

    // Parity: test_credential_store.py::TestCompositeStorage
    #[test]
    fn composite_storage_primary_wins_and_writes_primary() {
        let primary = InMemoryStorage::default();
        let fallback = InMemoryStorage::default();
        primary.save(&credential("test", "k", "primary")).unwrap();
        fallback.save(&credential("test", "k", "fallback")).unwrap();
        fallback
            .save(&credential("only_fallback", "k", "fallback"))
            .unwrap();

        let storage = CompositeStorage::new(Box::new(primary), vec![Box::new(fallback)]);
        assert_eq!(
            storage.load("test").unwrap().unwrap().get_key("k"),
            Some("primary")
        );
        assert_eq!(
            storage.load("only_fallback").unwrap().unwrap().get_key("k"),
            Some("fallback")
        );
        assert!(storage.exists("only_fallback").unwrap());
        assert_eq!(storage.list_all().unwrap(), ["only_fallback", "test"]);

        let primary = InMemoryStorage::default();
        let fallback = InMemoryStorage::default();
        let storage = CompositeStorage::new(Box::new(primary), vec![Box::new(fallback)]);
        storage.save(&CredentialObject::new("written")).unwrap();
        assert!(storage.exists("written").unwrap());
    }
}
