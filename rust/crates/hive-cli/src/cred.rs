//! `hive-cred token|browse|inspect`.
//!
//! Trace: CLI-07. Parity: `framework/credentials/cli.py`,
//! `framework/credentials/resolve.py`, `framework/credentials/catalog.py`;
//! reference `go_hive/go-hive/internal/cli/cred.go`.
//!
//! The encrypted file store is the backend. The upstream adapter's
//! `aden_tools` credential-spec catalog (G5) is not ported, so `browse`
//! reports connected accounts only and no connectable providers — the same
//! result upstream produces when `aden_tools` is not importable.

use std::collections::BTreeMap;

use hive_credentials::catalog::{self, Account, CatalogAdapter};
use hive_credentials::key_storage::{EnvVars, KeyStorage};
use hive_credentials::models::format_py_datetime;
use hive_credentials::storage::{CompositeStorage, EncryptedFileStorage, EnvVarStorage};
use hive_credentials::{CredentialError, CredentialStore};
use hive_home::Home;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::CliError;
use crate::util::{Output, json_pretty, py_str, py_truthy};

const EXIT_REAUTH: i32 = 1;
const EXIT_UNAVAILABLE: i32 = 3;
const EXIT_NOT_FOUND: i32 = 4;
const EXIT_VALIDATION: i32 = 6;

/// The credential-store adapter surface `catalog` needs.
struct Adapter {
    store: CredentialStore,
}

impl Adapter {
    fn open(home: &Home) -> Result<Self, CredentialError> {
        // Upstream bootstraps the Fernet key (env > `<HIVE_HOME>/secrets/
        // credential_key`); a fresh key is generated and persisted on first
        // use so a later process can decrypt what an earlier one stored.
        let mut env = EnvVars::from_process();
        let key_store = KeyStorage::new(home.clone());
        let key = match key_store.load_credential_key(&mut env) {
            Some(key) => key,
            None => key_store.generate_and_save_credential_key(&mut env)?.0,
        };
        let encrypted =
            EncryptedFileStorage::new(Some(home.credentials_dir()), Some(key.as_str()))?;
        let env = EnvVarStorage::new(BTreeMap::new());
        let storage = CompositeStorage::new(Box::new(encrypted), vec![Box::new(env)]);
        Ok(Self {
            store: CredentialStore::new(Some(Box::new(storage)), Vec::new(), 300, true),
        })
    }

    fn all_accounts(&self) -> Vec<Account> {
        let mut accounts = Vec::new();
        let Ok(ids) = self.store.list_credentials() else {
            return accounts;
        };
        for id in ids {
            let Ok(Some(credential)) = self.store.get_credential(&id, false) else {
                continue;
            };
            // Local accounts key by their logical credential id (`provider` in
            // upstream's `to_account_dict`), read from `_integration_type`.
            // Plain un-aliased store entries fall back to the storage id.
            let provider = credential
                .provider_type()
                .map(str::to_string)
                .or_else(|| {
                    credential
                        .provider_id
                        .clone()
                        .filter(|value| !value.is_empty())
                })
                .unwrap_or_else(|| id.clone());
            let status = match credential.get_key("_status") {
                Some(status) => status.to_string(),
                // `_to_account_info` defaults to "unknown"; raw store entries
                // (no local markers) keep the historical "active" label.
                None if credential.provider_type().is_some() => "unknown".to_string(),
                None => "active".to_string(),
            };
            let identity = credential.identity().to_dict();
            let mut account = Account::new();
            account.insert("provider".into(), Value::String(provider.clone()));
            account.insert("credential_id".into(), Value::String(provider));
            account.insert(
                "alias".into(),
                Value::String(credential.alias().unwrap_or("default").to_string()),
            );
            account.insert(
                "identity".into(),
                if identity.is_empty() {
                    Value::Null
                } else {
                    Value::Object(identity)
                },
            );
            account.insert("source".into(), Value::String("local".into()));
            account.insert("status".into(), Value::String(status));
            accounts.push(account);
        }
        accounts
    }
}

impl CatalogAdapter for Adapter {
    fn store(&self) -> Option<&CredentialStore> {
        Some(&self.store)
    }

    fn all_account_info(&self) -> Vec<Account> {
        self.all_accounts()
    }
}

fn failure(
    code: &str,
    message: impl Into<String>,
    exit_code: i32,
    details: Map<String, Value>,
    as_json: bool,
) -> Output {
    let message = message.into();
    if !as_json {
        return Output::error(format!("error: {message}\n"), exit_code);
    }
    let mut body = Map::new();
    body.insert("code".into(), Value::String(code.to_string()));
    body.insert("message".into(), Value::String(message));
    for (key, value) in details {
        body.insert(key, value);
    }
    let envelope = json!({"ok": false, "error": Value::Object(body)});
    Output::error_stdout(format!("{}\n", json_pretty(&envelope)), exit_code)
}

fn validation(message: impl Into<String>, as_json: bool) -> Output {
    failure("validation", message, EXIT_VALIDATION, Map::new(), as_json)
}

fn unavailable(error: impl std::fmt::Display, as_json: bool) -> Output {
    failure(
        "unavailable",
        format!("credential store unavailable: {error}"),
        EXIT_UNAVAILABLE,
        Map::new(),
        as_json,
    )
}

fn known_credential_ids_hint(adapter: &Adapter) -> String {
    let mut ids: Vec<String> = adapter
        .all_accounts()
        .iter()
        .filter_map(|account| account.get("credential_id"))
        .filter(|value| py_truthy(value))
        .map(py_str)
        .collect();
    ids.sort();
    ids.dedup();
    if ids.is_empty() {
        String::new()
    } else {
        format!(" Known credential ids: {}.", ids.join(", "))
    }
}

fn default_key_name(credential: &hive_credentials::CredentialObject) -> Option<String> {
    for name in ["value", "api_key", "access_token"] {
        if credential.keys.contains_key(name) {
            return Some(name.to_string());
        }
    }
    if let Some(name) = credential.keys.names().find(|name| !name.starts_with('_')) {
        return Some(name.clone());
    }
    credential.keys.names().next().cloned()
}

struct Resolved {
    credential_id: String,
    account: Option<String>,
    key: String,
    value: String,
    expires_at: Option<String>,
    expires_in_seconds: Option<i64>,
}

fn from_credential(
    credential: &hive_credentials::CredentialObject,
    account: &str,
    key: &str,
) -> Option<Resolved> {
    let key_name = if key.is_empty() {
        default_key_name(credential)?
    } else {
        key.to_string()
    };
    let credential_key = credential.keys.get(&key_name)?;
    let expires_at = credential_key
        .expires_at
        .map(|value| format_py_datetime(&value));
    let expires_in_seconds = credential_key.expires_at.map(|value| {
        let seconds = (value - hive_credentials::utc_now()).num_seconds();
        seconds.max(0)
    });
    Some(Resolved {
        credential_id: credential.id.clone(),
        account: if account.is_empty() {
            credential.alias().map(str::to_string)
        } else {
            Some(account.to_string())
        },
        key: key_name,
        value: credential_key.get_secret_value().to_string(),
        expires_at,
        expires_in_seconds,
    })
}

fn resolve_secret(
    store: &CredentialStore,
    credential_id: &str,
    account: &str,
    key: &str,
) -> Result<Resolved, ResolveError> {
    if !account.is_empty() {
        let credential = store
            .get_credential_by_alias(credential_id, account)
            .map_err(ResolveError::Credential)?;
        let Some(credential) = credential else {
            return Err(ResolveError::NotFound {
                message: format!("{credential_id}/{account}"),
                account: account.to_string(),
            });
        };
        let fresh = store
            .get_credential_ex(&credential.id, true, true)
            .map_err(ResolveError::Credential)?
            .unwrap_or(credential);
        return from_credential(&fresh, account, key).ok_or_else(|| ResolveError::NotFound {
            message: format!("{credential_id}/{account} key '{key}'"),
            account: account.to_string(),
        });
    }

    let credential = store
        .get_credential_ex(credential_id, true, true)
        .map_err(ResolveError::Credential)?;
    if let Some(credential) = credential
        && let Some(resolved) = from_credential(&credential, "", key)
    {
        return Ok(resolved);
    }
    Err(ResolveError::NotFound {
        message: if key.is_empty() {
            credential_id.to_string()
        } else {
            format!("{credential_id} key '{key}'")
        },
        account: String::new(),
    })
}

enum ResolveError {
    NotFound { message: String, account: String },
    Credential(CredentialError),
}

#[derive(Serialize)]
struct TokenResult {
    ok: bool,
    credential_id: String,
    account: Option<String>,
    key: String,
    value: String,
    expires_at: Option<String>,
    expires_in_seconds: Option<i64>,
}

/// `hive-cred token <credential_id> [--account ALIAS] [--key NAME] [--json]`.
pub fn token(
    home: &Home,
    credential_id: &str,
    account: &str,
    key: &str,
    as_json: bool,
) -> Result<Output, CliError> {
    let credential_id = credential_id.trim();
    if credential_id.is_empty() {
        return Ok(validation("credential_id is required.", as_json));
    }
    let account = account.trim();
    let key = key.trim();
    let adapter = match Adapter::open(home) {
        Ok(adapter) => adapter,
        Err(error) => return Ok(unavailable(error, as_json)),
    };

    let resolved = match resolve_secret(&adapter.store, credential_id, account, key) {
        Ok(resolved) => resolved,
        Err(ResolveError::NotFound { message, account }) => {
            let message = format!(
                "no value stored for {message}. `credential_id` is the credential name (e.g. `google`), \
                 not the opaque account id reported by get_account_info.{} Run `hive-cred browse` for the \
                 accounts and their aliases, then retry with the right --account.",
                known_credential_ids_hint(&adapter)
            );
            let mut details = Map::new();
            details.insert(
                "credential_id".into(),
                Value::String(credential_id.to_string()),
            );
            details.insert(
                "account".into(),
                if account.is_empty() {
                    Value::Null
                } else {
                    Value::String(account)
                },
            );
            return Ok(failure(
                "not_found",
                message,
                EXIT_NOT_FOUND,
                details,
                as_json,
            ));
        }
        Err(ResolveError::Credential(error)) => {
            if let CredentialError::Expired { help_url, .. } = &error {
                let message = format!(
                    "{credential_id}{} is expired and could not be refreshed. \
                     The user must reconnect it; do not retry.",
                    if account.is_empty() {
                        String::new()
                    } else {
                        format!("/{account}")
                    }
                );
                let mut details = Map::new();
                details.insert(
                    "credential_id".into(),
                    Value::String(credential_id.to_string()),
                );
                details.insert(
                    "account".into(),
                    if account.is_empty() {
                        Value::Null
                    } else {
                        Value::String(account.to_string())
                    },
                );
                details.insert(
                    "help_url".into(),
                    help_url.clone().map(Value::String).unwrap_or(Value::Null),
                );
                return Ok(failure(
                    "reauth_required",
                    message,
                    EXIT_REAUTH,
                    details,
                    as_json,
                ));
            }
            return Ok(failure(
                "domain_error",
                error.to_string(),
                1,
                Map::new(),
                as_json,
            ));
        }
    };

    let result = TokenResult {
        ok: true,
        credential_id: resolved.credential_id,
        account: resolved.account,
        key: resolved.key,
        value: resolved.value,
        expires_at: resolved.expires_at,
        expires_in_seconds: resolved.expires_in_seconds,
    };
    if as_json {
        Ok(Output::ok(format!(
            "{}\n",
            json_pretty(&serde_json::to_value(&result).unwrap_or(Value::Null))
        )))
    } else {
        Ok(Output::ok(format!("{}\n", result.value)))
    }
}

/// `hive-cred browse [query] [--json]`.
pub fn browse(home: &Home, query: Option<&str>, as_json: bool) -> Result<Output, CliError> {
    let adapter = match Adapter::open(home) {
        Ok(adapter) => adapter,
        Err(error) => return Ok(unavailable(error, as_json)),
    };
    let specs = hive_credentials::specs_generated::upstream_specs();
    let result = catalog::browse(Some(&adapter), query, &specs);
    if as_json {
        return Ok(Output::ok(format!(
            "{}\n",
            json_pretty(&serde_json::to_value(&result).unwrap_or(Value::Null))
        )));
    }
    Ok(Output::ok(format!("{}\n", catalog::render_browse(&result))))
}

/// `hive-cred inspect <credential_id> [--account ALIAS] [--json]`.
pub fn inspect(
    home: &Home,
    credential_id: &str,
    account: &str,
    as_json: bool,
) -> Result<Output, CliError> {
    let credential_id = credential_id.trim();
    if credential_id.is_empty() {
        return Ok(validation("credential_id is required.", as_json));
    }
    let adapter = match Adapter::open(home) {
        Ok(adapter) => adapter,
        Err(error) => return Ok(unavailable(error, as_json)),
    };
    let result = catalog::inspect(Some(&adapter), credential_id, account.trim());
    if as_json {
        return Ok(Output::ok(format!(
            "{}\n",
            json_pretty(&serde_json::to_value(&result).unwrap_or(Value::Null))
        )));
    }
    Ok(Output::ok(format!(
        "{}\n",
        catalog::render_inspect(&result)
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hive_credentials::{CredentialKey, CredentialObject};

    fn home() -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("hive"));
        std::fs::create_dir_all(home.credentials_dir()).unwrap();
        (dir, home)
    }

    fn save_credential(home: &Home, id: &str, alias: &str, key: &str, value: &str) {
        let adapter = Adapter::open(home).unwrap();
        let mut credential = CredentialObject::new(id);
        credential.set_key(key, value.to_string(), None, None);
        credential.set_key("_alias", alias.to_string(), None, None);
        adapter.store.save_credential(&credential).unwrap();
    }

    /// The object shape `LocalCredentialRegistry::save_account` writes:
    /// storage id `{credential_id}/{alias}` plus the local marker keys.
    fn save_local_credential(home: &Home, id: &str, alias: &str, key: &str, value: &str) {
        let adapter = Adapter::open(home).unwrap();
        let mut credential = CredentialObject::new(format!("{id}/{alias}"));
        credential.set_key(key, value.to_string(), None, None);
        credential.set_key("_alias", alias.to_string(), None, None);
        credential.set_key("_integration_type", id.to_string(), None, None);
        credential.set_key("_status", "active".to_string(), None, None);
        adapter.store.save_credential(&credential).unwrap();
    }

    #[test]
    fn token_prints_only_the_value() {
        let (_dir, home) = home();
        save_credential(&home, "brave_search", "default", "api_key", "secret-value");
        let output = token(&home, "brave_search", "", "", false).unwrap();
        assert_eq!(output.code, 0);
        assert_eq!(output.stdout, "secret-value\n");
    }

    #[test]
    fn token_json_envelope_shape() {
        let (_dir, home) = home();
        save_credential(&home, "brave_search", "work", "api_key", "secret-value");
        let output = token(&home, "brave_search", "work", "", true).unwrap();
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        assert_eq!(parsed["ok"], Value::Bool(true));
        assert_eq!(parsed["credential_id"], "brave_search");
        assert_eq!(parsed["account"], "work");
        assert_eq!(parsed["key"], "api_key");
        assert_eq!(parsed["value"], "secret-value");
        assert_eq!(parsed["expires_at"], Value::Null);
        assert_eq!(parsed["expires_in_seconds"], Value::Null);
    }

    #[test]
    fn token_missing_credential_is_not_found() {
        let (_dir, home) = home();
        let output = token(&home, "google", "", "", true).unwrap();
        assert_eq!(output.code, EXIT_NOT_FOUND);
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        assert_eq!(parsed["ok"], Value::Bool(false));
        assert_eq!(parsed["error"]["code"], "not_found");
        assert_eq!(parsed["error"]["credential_id"], "google");
        assert_eq!(parsed["error"]["account"], Value::Null);
        assert!(
            parsed["error"]["message"]
                .as_str()
                .unwrap()
                .contains("no value stored for google")
        );
    }

    #[test]
    fn token_missing_credential_non_json_writes_stderr() {
        let (_dir, home) = home();
        let output = token(&home, "google", "", "", false).unwrap();
        assert_eq!(output.code, EXIT_NOT_FOUND);
        assert!(output.stdout.is_empty());
        assert!(
            output
                .stderr
                .starts_with("error: no value stored for google.")
        );
    }

    #[test]
    fn expired_token_requires_reauth() {
        let (_dir, home) = home();
        let adapter = Adapter::open(&home).unwrap();
        let mut credential = CredentialObject::new("google");
        credential.credential_type = hive_credentials::CredentialType::OAuth2;
        credential.auto_refresh = true;
        let mut key_entry = CredentialKey::new("access_token", "expired-value");
        key_entry.expires_at =
            hive_credentials::models::parse_py_datetime("2000-01-01T00:00:00+00:00");
        credential
            .keys
            .insert("access_token".to_string(), key_entry);
        adapter.store.save_credential(&credential).unwrap();
        let output = token(&home, "google", "", "", true).unwrap();
        assert_eq!(output.code, EXIT_REAUTH);
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        assert_eq!(parsed["error"]["code"], "reauth_required");
        assert_eq!(
            parsed["error"]["message"],
            "google is expired and could not be refreshed. The user must reconnect it; do not retry."
        );
    }

    #[test]
    fn empty_credential_id_is_validation() {
        let (_dir, home) = home();
        let output = token(&home, "  ", "", "", true).unwrap();
        assert_eq!(output.code, EXIT_VALIDATION);
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        assert_eq!(parsed["error"]["code"], "validation");
        assert_eq!(parsed["error"]["message"], "credential_id is required.");
    }

    #[test]
    fn browse_lists_connected_accounts_as_json() {
        let (_dir, home) = home();
        save_credential(&home, "brave_search", "work", "api_key", "secret");
        let output = browse(&home, None, true).unwrap();
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        assert_eq!(parsed["ok"], Value::Bool(true));
        assert_eq!(parsed["connected"][0]["provider"], "brave_search");
        assert_eq!(parsed["connected"][0]["alias"], "work");
        assert_eq!(parsed["connected"][0]["source"], "local");
        // Upstream credential specs are wired: 114 providers, 40 shown, and
        // the connected brave_search provider is filtered out.
        let connectable = parsed["connectable"].as_array().expect("connectable");
        assert_eq!(connectable.len(), 40);
        assert_eq!(connectable[0]["credential_id"], "airtable_pat");
        assert_eq!(parsed["connectable_truncated"], 73);
    }

    // Parity: local/registry.py accounts key by logical credential id, so
    // `inspect <credential_id>` and `token --account` find them.
    #[test]
    fn local_accounts_use_logical_provider_and_status() {
        let (_dir, home) = home();
        save_local_credential(&home, "brave_search", "work", "api_key", "work-secret");
        save_local_credential(
            &home,
            "brave_search",
            "personal",
            "api_key",
            "personal-secret",
        );

        let output = browse(&home, None, true).unwrap();
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        let connected = parsed["connected"].as_array().unwrap();
        assert_eq!(connected.len(), 2);
        for account in connected {
            assert_eq!(account["provider"], "brave_search");
            assert_eq!(account["source"], "local");
            assert_eq!(account["status"], "active");
        }
        assert!(connected.iter().any(|account| account["alias"] == "work"));

        let output = inspect(&home, "brave_search", "work", true).unwrap();
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        assert_eq!(parsed["accounts"].as_array().unwrap().len(), 1);
        assert_eq!(parsed["accounts"][0]["provider"], "brave_search");
        assert_eq!(parsed["accounts"][0]["alias"], "work");
        assert_eq!(parsed["accounts"][0]["source"], "local");

        let output = token(&home, "brave_search", "work", "", true).unwrap();
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        assert_eq!(parsed["value"], "work-secret");
    }

    #[test]
    fn inspect_reports_key_names_but_not_values() {
        let (_dir, home) = home();
        save_credential(&home, "brave_search", "work", "api_key", "secret");
        let output = inspect(&home, "brave_search", "", true).unwrap();
        let parsed: Value = serde_json::from_str(output.stdout.trim()).unwrap();
        assert_eq!(parsed["ok"], Value::Bool(true));
        assert_eq!(parsed["credential_id"], "brave_search");
        assert_eq!(parsed["keys"], json!(["api_key"]));
        assert_eq!(parsed["type"], "api_key");
        assert!(!output.stdout.contains("secret"));
    }
}
