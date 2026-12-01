//! Local credential registry: named API-key accounts.
//!
//! Trace: DATA-11 / REG-137. Upstream: `framework/credentials/local/models.py`
//! and `framework/credentials/local/registry.py`; reference
//! `go_hive/go-hive/internal/credentials/local.go`.
//!
//! Storage convention (identical to upstream):
//!
//! ```text
//! {credential_id}/{alias}  ->  CredentialObject
//! e.g. "brave_search/work" ->  { api_key: "BSA-xxx", _alias: "work",
//!                                _integration_type: "brave_search",
//!                                _status: "active", ... }
//! ```
//!
//! The encrypted backend sanitizes the separator when naming the file, so the
//! object above lives in `credentials/brave_search_work.enc`; the metadata
//! index keeps the unsanitized `brave_search/work` key, exactly like the
//! Python store.
//!
//! Health checks (`aden_tools.credentials.health_check`) are not ported (G5).
//! `save_account(run_health_check = false)` matches the upstream behaviour when
//! no checker is registered: the account is stored with `status = "active"`
//! and no identity/last-validation metadata. Passing `true` mirrors the
//! upstream exception branch: the account is still saved, with
//! `status = "unknown"` and `last_refreshed` set, so a later validator can
//! retry.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::errors::Result;
use crate::models::{CredentialIdentity, CredentialObject, utc_now};
use crate::storage::{CredentialStorage, EncryptedFileStorage};

const SEPARATOR: char = '/';

fn default_status() -> String {
    "unknown".to_string()
}

/// One locally-stored named credential account.
///
/// Parity: `local/models.py::LocalAccountInfo`. The field set and defaults
/// mirror the dataclass (`status = "unknown"`, empty identity, no last
/// validation, `created_at` defaulting to now).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LocalAccountInfo {
    /// The logical credential name (e.g. `"brave_search"`, `"github"`).
    pub credential_id: String,
    /// The user-provided account name (e.g. `"work"`, `"personal"`).
    pub alias: String,
    /// `"active"` | `"failed"` | `"unknown"`.
    #[serde(default = "default_status")]
    pub status: String,
    /// Email, username, workspace or account id extracted by a health check.
    #[serde(default)]
    pub identity: CredentialIdentity,
    /// When the key was last verified against the live API.
    #[serde(default, with = "crate::models::opt_py_datetime")]
    pub last_validated: Option<DateTime<Utc>>,
    /// When this account was first stored.
    #[serde(default = "utc_now", with = "crate::models::py_datetime")]
    pub created_at: DateTime<Utc>,
}

impl LocalAccountInfo {
    /// The key used in `EncryptedFileStorage`: `"{credential_id}/{alias}"`.
    pub fn storage_id(&self) -> String {
        format!("{}{SEPARATOR}{}", self.credential_id, self.alias)
    }

    /// Account shape used by `AccountSelectionScreen` / `configure_for_account`
    /// (the same shape as Aden account dicts, plus `source = "local"`).
    ///
    /// Parity: `local/models.py::LocalAccountInfo.to_account_dict`.
    pub fn to_account_dict(&self) -> Map<String, Value> {
        let mut account = Map::new();
        account.insert(
            "provider".to_string(),
            Value::String(self.credential_id.clone()),
        );
        account.insert("alias".to_string(), Value::String(self.alias.clone()));
        account.insert(
            "identity".to_string(),
            Value::Object(self.identity.to_dict()),
        );
        account.insert("integration_id".to_string(), Value::Null);
        account.insert("source".to_string(), Value::String("local".to_string()));
        account.insert("status".to_string(), Value::String(self.status.clone()));
        account
    }
}

/// Named local API-key account store backed by an encrypted storage backend.
///
/// Parity: `local/registry.py::LocalCredentialRegistry`. The construction
/// helpers are fallible in Rust because opening the encrypted store can fail
/// (Python raises in the constructor).
pub struct LocalCredentialRegistry {
    storage: Box<dyn CredentialStorage>,
}

impl LocalCredentialRegistry {
    /// Wrap an existing storage backend (tests, host-owned stores).
    pub fn new(storage: impl CredentialStorage + 'static) -> Self {
        Self {
            storage: Box::new(storage),
        }
    }

    /// Upstream `LocalCredentialRegistry.default()`: encrypted storage under
    /// `$HIVE_HOME/credentials` (or `~/.hive/credentials`).
    pub fn from_default_storage() -> Result<Self> {
        Ok(Self::new(EncryptedFileStorage::new(None, None)?))
    }

    /// Upstream `LocalCredentialRegistry.at_path(path)`.
    pub fn at_path(path: impl Into<std::path::PathBuf>) -> Result<Self> {
        Ok(Self::new(EncryptedFileStorage::new(
            Some(path.into()),
            None,
        )?))
    }

    /// List stored local accounts, optionally filtered to one credential type.
    ///
    /// Entries without the `{credential_id}/{alias}` shape (legacy un-aliased
    /// credentials) and entries without `_integration_type` are skipped, and an
    /// unreadable single file never hides the rest. Results are sorted by
    /// `(credential_id, alias)` (R-012).
    pub fn list_accounts(&self, credential_id: &str) -> Result<Vec<LocalAccountInfo>> {
        let mut accounts = Vec::new();
        for storage_id in self.storage.list_all()? {
            if !storage_id.contains(SEPARATOR) {
                continue; // Skip legacy un-aliased entries
            }
            let Ok(Some(credential)) = self.storage.load(&storage_id) else {
                continue; // Upstream logs and continues on unreadable entries
            };
            let Some(info) = to_account_info(&credential) else {
                continue;
            };
            if !credential_id.is_empty() && info.credential_id != credential_id {
                continue;
            }
            accounts.push(info);
        }
        accounts.sort_by(|left, right| {
            left.credential_id
                .cmp(&right.credential_id)
                .then_with(|| left.alias.cmp(&right.alias))
        });
        Ok(accounts)
    }

    /// Store a named account.
    ///
    /// Parity: `local/registry.py::save_account`. `extra_keys` are stored under
    /// their real names after the marker keys (so multi-field credentials such
    /// as username+password survive), in the caller's order. Re-saving the same
    /// `(credential_id, alias)` overwrites the encrypted object, including its
    /// `created_at`, exactly like the upstream constructor call.
    pub fn save_account(
        &self,
        credential_id: &str,
        alias: &str,
        api_key: &str,
        run_health_check: bool,
        extra_keys: &[(String, String)],
    ) -> Result<LocalAccountInfo> {
        let alias = if alias.is_empty() { "default" } else { alias };

        let now = utc_now();
        // HEALTH_CHECKERS live in the unported aden_tools runtime (G5). When a
        // caller asks for a check anyway, mirror the upstream `except Exception`
        // branch: save the account with status "unknown" so it can be retried.
        let (status, last_refreshed) = if run_health_check {
            ("unknown".to_string(), Some(now))
        } else {
            ("active".to_string(), None)
        };

        let storage_id = format!("{credential_id}{SEPARATOR}{alias}");
        let mut credential = CredentialObject::new(storage_id);
        credential.set_key("api_key", api_key, None, None);
        credential.set_key("_alias", alias, None, None);
        credential.set_key("_integration_type", credential_id, None, None);
        credential.set_key("_status", status.clone(), None, None);
        for (name, value) in extra_keys {
            credential.set_key(name.clone(), value.clone(), None, None);
        }
        credential.last_refreshed = last_refreshed;

        self.storage.save(&credential)?;

        Ok(LocalAccountInfo {
            credential_id: credential_id.to_string(),
            alias: alias.to_string(),
            status,
            identity: credential.identity(),
            last_validated: last_refreshed,
            created_at: credential.created_at,
        })
    }

    /// Load the raw `CredentialObject` for one account.
    pub fn get_account(
        &self,
        credential_id: &str,
        alias: &str,
    ) -> Result<Option<CredentialObject>> {
        self.storage
            .load(&format!("{credential_id}{SEPARATOR}{alias}"))
    }

    /// Return one stored secret value (`api_key` by default at call sites).
    pub fn get_key(
        &self,
        credential_id: &str,
        alias: &str,
        key_name: &str,
    ) -> Result<Option<String>> {
        Ok(self
            .get_account(credential_id, alias)?
            .and_then(|credential| credential.get_key(key_name).map(str::to_string)))
    }

    /// Load the account metadata for one stored account.
    pub fn get_account_info(
        &self,
        credential_id: &str,
        alias: &str,
    ) -> Result<Option<LocalAccountInfo>> {
        Ok(self
            .get_account(credential_id, alias)?
            .as_ref()
            .and_then(to_account_info))
    }

    /// Remove one stored account; `false` when it did not exist.
    pub fn delete_account(&self, credential_id: &str, alias: &str) -> Result<bool> {
        self.storage
            .delete(&format!("{credential_id}{SEPARATOR}{alias}"))
    }
}

/// Build `LocalAccountInfo` from a stored object.
///
/// Parity: `local/registry.py::_to_account_info`. An object without
/// `_integration_type` is not a named local account.
fn to_account_info(credential: &CredentialObject) -> Option<LocalAccountInfo> {
    let credential_id = credential.get_key("_integration_type")?;
    let alias = credential
        .get_key("_alias")
        .map(str::to_string)
        .unwrap_or_else(|| after_first_separator(&credential.id));
    let status = credential
        .get_key("_status")
        .unwrap_or("unknown")
        .to_string();

    Some(LocalAccountInfo {
        credential_id: credential_id.to_string(),
        alias,
        status,
        identity: credential.identity(),
        last_validated: credential.last_refreshed,
        created_at: credential.created_at,
    })
}

/// Python `id.split("/", 1)[-1]`: everything after the first separator, or the
/// whole id when there is none.
fn after_first_separator(id: &str) -> String {
    id.split_once(SEPARATOR)
        .map_or_else(|| id.to_string(), |(_, alias)| alias.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{self, Account, CatalogAdapter, NamedSpec};
    use crate::fernet::Fernet;
    use crate::models::CredentialType;
    use crate::store::CredentialStore;
    use std::fs;
    use std::path::Path;

    const TEST_KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

    fn registry(dir: &Path) -> LocalCredentialRegistry {
        LocalCredentialRegistry::new(
            EncryptedFileStorage::new(Some(dir.to_path_buf()), Some(TEST_KEY)).unwrap(),
        )
    }

    fn extra(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect()
    }

    // Parity: local/registry.py::save_account + local/models.py::LocalAccountInfo
    #[test]
    fn save_account_writes_the_upstream_object_shape() {
        let dir = tempfile::tempdir().unwrap();
        let registry = registry(dir.path());
        let info = registry
            .save_account(
                "brave_search",
                "work",
                "BSA-secret",
                false,
                &extra(&[("cse_id", "cx-123")]),
            )
            .unwrap();

        assert_eq!(info.credential_id, "brave_search");
        assert_eq!(info.alias, "work");
        assert_eq!(info.status, "active");
        assert!(!info.identity.is_known());
        assert!(info.last_validated.is_none());
        assert_eq!(info.storage_id(), "brave_search/work");
        assert_eq!(
            info.to_account_dict()["provider"],
            Value::String("brave_search".into())
        );
        assert_eq!(
            info.to_account_dict()["source"],
            Value::String("local".into())
        );
        assert_eq!(info.to_account_dict()["integration_id"], Value::Null);

        // File layout: base_path/credentials/<sanitized id>.enc
        let path = dir.path().join("credentials").join("brave_search_work.enc");
        assert!(path.is_file(), "missing {}", path.display());
        assert!(dir.path().join("metadata").join("index.json").is_file());

        // Wire shape: a plain CredentialObject with the upstream marker keys.
        let token = fs::read_to_string(&path).unwrap();
        let plaintext = Fernet::new(TEST_KEY).unwrap().decrypt(&token).unwrap();
        let stored: CredentialObject = serde_json::from_slice(&plaintext).unwrap();
        assert_eq!(stored.id, "brave_search/work");
        let names: Vec<&String> = stored.keys.names().collect();
        assert_eq!(
            names,
            [
                "api_key",
                "_alias",
                "_integration_type",
                "_status",
                "cse_id"
            ]
        );
        assert_eq!(stored.get_key("api_key"), Some("BSA-secret"));
        assert_eq!(stored.get_key("_alias"), Some("work"));
        assert_eq!(stored.get_key("_integration_type"), Some("brave_search"));
        assert_eq!(stored.get_key("_status"), Some("active"));
        assert_eq!(stored.get_key("cse_id"), Some("cx-123"));
        assert!(stored.last_refreshed.is_none());
        assert_eq!(stored.credential_type, CredentialType::ApiKey);

        // The secret-free metadata index keeps the unsanitized storage id.
        let raw = fs::read_to_string(dir.path().join("metadata").join("index.json")).unwrap();
        assert!(!raw.contains("BSA-secret"));
        let index: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let entry = &index["credentials"]["brave_search/work"];
        assert_eq!(entry["provider"], "brave_search");
        assert_eq!(entry["alias"], "work");
        // `_status` is not an internal index key upstream, so it stays visible.
        assert_eq!(
            entry["key_names"],
            serde_json::json!(["_status", "api_key", "cse_id"])
        );

        assert_eq!(
            registry
                .get_key("brave_search", "work", "api_key")
                .unwrap()
                .as_deref(),
            Some("BSA-secret")
        );
        assert_eq!(
            registry
                .get_account_info("brave_search", "work")
                .unwrap()
                .unwrap(),
            info
        );
        assert_eq!(registry.list_accounts("").unwrap(), vec![info.clone()]);
        assert_eq!(registry.list_accounts("brave_search").unwrap().len(), 1);
        assert!(registry.list_accounts("other").unwrap().is_empty());
    }

    // Parity-exempt: Go hardening documents the private modes; upstream Python
    // relies on the process umask.
    #[cfg(unix)]
    #[test]
    fn save_account_uses_private_modes() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let registry = registry(dir.path());
        registry
            .save_account("brave_search", "work", "secret", false, &[])
            .unwrap();
        for (path, want) in [
            (dir.path().join("credentials"), 0o700),
            (dir.path().join("metadata"), 0o700),
            (
                dir.path().join("credentials").join("brave_search_work.enc"),
                0o600,
            ),
            (dir.path().join("metadata").join("index.json"), 0o600),
        ] {
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, want, "mode of {}", path.display());
        }
    }

    // Parity: local/registry.py::save_account overwrite semantics (same key
    // resolves to the newest object; one file, one index entry).
    #[test]
    fn saving_the_same_alias_overwrites_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let registry = registry(dir.path());
        registry
            .save_account("github", "work", "old", false, &[])
            .unwrap();
        let replaced = registry
            .save_account(
                "github",
                "work",
                "new",
                false,
                &extra(&[("username", "acme")]),
            )
            .unwrap();

        assert_eq!(replaced.alias, "work");
        assert_eq!(
            registry
                .get_key("github", "work", "api_key")
                .unwrap()
                .as_deref(),
            Some("new")
        );
        assert_eq!(
            registry
                .get_key("github", "work", "username")
                .unwrap()
                .as_deref(),
            Some("acme")
        );
        assert_eq!(registry.list_accounts("github").unwrap().len(), 1);
        let index: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(dir.path().join("metadata").join("index.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(index["credentials"].as_object().unwrap().len(), 1);
    }

    // Parity: local/registry.py::save_account `alias = alias or "default"`.
    #[test]
    fn empty_alias_defaults_to_default() {
        let dir = tempfile::tempdir().unwrap();
        let registry = registry(dir.path());
        let info = registry
            .save_account("brave_search", "", "secret", false, &[])
            .unwrap();
        assert_eq!(info.alias, "default");
        assert_eq!(
            registry.list_accounts("").unwrap()[0].storage_id(),
            "brave_search/default"
        );
    }

    // Parity: local/registry.py::delete_account + get_account.
    #[test]
    fn delete_account_reports_existence_and_removes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let registry = registry(dir.path());
        registry
            .save_account("brave_search", "work", "secret", false, &[])
            .unwrap();
        assert!(registry.delete_account("brave_search", "work").unwrap());
        assert!(!registry.delete_account("brave_search", "work").unwrap());
        assert!(
            !dir.path()
                .join("credentials")
                .join("brave_search_work.enc")
                .exists()
        );
        assert!(
            registry
                .get_account("brave_search", "work")
                .unwrap()
                .is_none()
        );
        assert!(registry.list_accounts("").unwrap().is_empty());
    }

    // Parity: local/registry.py::list_accounts skips legacy un-aliased entries
    // and objects without `_integration_type`.
    #[test]
    fn list_accounts_skips_non_local_and_legacy_entries() {
        let dir = tempfile::tempdir().unwrap();
        let storage =
            EncryptedFileStorage::new(Some(dir.path().to_path_buf()), Some(TEST_KEY)).unwrap();

        let mut legacy = CredentialObject::new("legacy");
        legacy.set_key("api_key", "v", None, None);
        legacy.set_key("_integration_type", "legacy", None, None);
        storage.save(&legacy).unwrap();

        let mut untyped = CredentialObject::new("typed/untyped");
        untyped.set_key("api_key", "v", None, None);
        storage.save(&untyped).unwrap();

        let registry = LocalCredentialRegistry::new(storage);
        assert!(registry.list_accounts("").unwrap().is_empty());
    }

    // Parity: local/registry.py::_to_account_info status/identity/alias
    // fallbacks and validate-style metadata.
    #[test]
    fn list_accounts_reports_status_identity_and_timestamps() {
        let dir = tempfile::tempdir().unwrap();
        let storage =
            EncryptedFileStorage::new(Some(dir.path().to_path_buf()), Some(TEST_KEY)).unwrap();
        let last_validated = crate::models::parse_py_datetime("2026-01-02T03:04:05+00:00").unwrap();
        let mut credential = CredentialObject::new("hubspot/work");
        credential.set_key("api_key", "secret", None, None);
        credential.set_key("_integration_type", "hubspot", None, None);
        credential.set_key("_status", "failed", None, None);
        credential.set_identity([("email", "dev@example.com")]);
        credential.last_refreshed = Some(last_validated);
        storage.save(&credential).unwrap();

        let registry = LocalCredentialRegistry::new(storage);
        let info = &registry.list_accounts("hubspot").unwrap()[0];
        assert_eq!(info.alias, "work"); // _alias absent -> id suffix
        assert_eq!(info.status, "failed");
        assert_eq!(info.identity.email.as_deref(), Some("dev@example.com"));
        assert_eq!(info.last_validated, Some(last_validated));
        assert_eq!(info.created_at, credential.created_at);
    }

    // Parity-exempt: Go's health checker is not ported; requesting a check
    // degrades to the upstream exception branch (saved, status unknown).
    #[test]
    fn unported_health_check_uses_the_unknown_status_branch() {
        let dir = tempfile::tempdir().unwrap();
        let registry = registry(dir.path());
        let info = registry
            .save_account("brave_search", "work", "secret", true, &[])
            .unwrap();
        assert_eq!(info.status, "unknown");
        assert!(info.last_validated.is_some());
        let stored = registry
            .get_account("brave_search", "work")
            .unwrap()
            .unwrap();
        assert_eq!(stored.get_key("_status"), Some("unknown"));
        assert!(stored.last_refreshed.is_some());
    }

    // Parity: the saved account is visible to the shared CredentialStore and
    // to catalog::inspect's account list.
    #[test]
    fn saved_account_is_visible_through_store_and_catalog() {
        struct Adapter {
            store: CredentialStore,
            accounts: Vec<Account>,
        }
        impl CatalogAdapter for Adapter {
            fn store(&self) -> Option<&CredentialStore> {
                Some(&self.store)
            }
            fn all_account_info(&self) -> Vec<Account> {
                self.accounts.clone()
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let registry = registry(dir.path());
        let info = registry
            .save_account("brave_search", "work", "secret", false, &[])
            .unwrap();

        let storage =
            EncryptedFileStorage::new(Some(dir.path().to_path_buf()), Some(TEST_KEY)).unwrap();
        let store = CredentialStore::new(Some(Box::new(storage)), Vec::new(), 300, false);
        assert!(
            store
                .list_credentials()
                .unwrap()
                .contains(&"brave_search/work".to_string())
        );
        let stored = store
            .get_credential("brave_search/work", false)
            .unwrap()
            .unwrap();
        assert_eq!(stored.get_key("api_key"), Some("secret"));

        let adapter = Adapter {
            store,
            accounts: vec![info.to_account_dict()],
        };
        let inspected = catalog::inspect(Some(&adapter), "brave_search", "work");
        assert!(inspected.ok);
        assert_eq!(inspected.accounts.len(), 1);
        assert_eq!(inspected.accounts[0].provider, "brave_search");
        assert_eq!(inspected.accounts[0].alias, "work");
        assert_eq!(inspected.accounts[0].source, Value::String("local".into()));
        // Upstream catalog.inspect reads key names from `store.get_credential
        // (credential_id)`, which does not match the aliased storage id; the
        // account list is what proves connectivity.
        assert!(inspected.keys.is_empty());

        // Browse sees the local provider as connected.
        let browsed = catalog::browse(
            Some(&adapter),
            None,
            &[NamedSpec::new(
                "Brave Search",
                catalog::CredentialSpec {
                    credential_id: Some("brave_search".into()),
                    ..catalog::CredentialSpec::default()
                },
            )],
        );
        assert_eq!(browsed.connected.len(), 1);
        assert_eq!(browsed.connected[0].provider, "brave_search");
        assert!(browsed.connectable.is_empty());
    }

    // R-013: non-ASCII ids/aliases/values survive the file round trip.
    #[test]
    fn non_ascii_ids_and_values_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let registry = registry(dir.path());
        registry
            .save_account(
                "搜索",
                "工作",
                "密钥-值",
                false,
                &extra(&[("备注", "测试")]),
            )
            .unwrap();
        assert_eq!(
            registry
                .get_key("搜索", "工作", "api_key")
                .unwrap()
                .as_deref(),
            Some("密钥-值")
        );
        assert_eq!(
            registry.get_key("搜索", "工作", "备注").unwrap().as_deref(),
            Some("测试")
        );
        let info = registry.list_accounts("搜索").unwrap();
        assert_eq!(info.len(), 1);
        assert_eq!(info[0].alias, "工作");
    }

    // R-012: deterministic ordering by (credential_id, alias).
    #[test]
    fn list_accounts_sorts_by_id_then_alias() {
        let dir = tempfile::tempdir().unwrap();
        let registry = registry(dir.path());
        for (id, alias) in [("zeta", "b"), ("alpha", "z"), ("alpha", "a"), ("zeta", "a")] {
            registry
                .save_account(id, alias, "secret", false, &[])
                .unwrap();
        }
        let ordered: Vec<(String, String)> = registry
            .list_accounts("")
            .unwrap()
            .into_iter()
            .map(|info| (info.credential_id, info.alias))
            .collect();
        assert_eq!(
            ordered,
            [
                ("alpha".to_string(), "a".to_string()),
                ("alpha".to_string(), "z".to_string()),
                ("zeta".to_string(), "a".to_string()),
                ("zeta".to_string(), "b".to_string()),
            ]
        );
    }
}
