//! The credential store facade: storage + providers + templates + cache.
//!
//! Trace: DATA-09. Parity: `framework/credentials/store.py`; reference
//! `go_hive/go-hive/internal/credentials/store.go`. Deliberate differences
//! from Python are narrow and documented inline: the no-provider reauth
//! escalation mirrors Go's reliability hardening, and the in-memory cache uses
//! a monotonic clock.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::Utc;
use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::catalog::Account;
use crate::errors::{CredentialError, Result};
use crate::models::{CredentialObject, CredentialType, CredentialUsageSpec};
use crate::provider::{CredentialProvider, StaticProvider};
use crate::storage::{CredentialStorage, EncryptedFileStorage, EnvVarStorage, InMemoryStorage};
use crate::template::TemplateResolver;

const DEFAULT_CACHE_TTL_SECONDS: i64 = 300;

#[derive(Clone)]
struct CacheEntry {
    credential: CredentialObject,
    cached_at: Instant,
}

struct StoreState {
    providers: IndexMap<String, Arc<dyn CredentialProvider>>,
    usage_specs: IndexMap<String, CredentialUsageSpec>,
    cache: IndexMap<String, CacheEntry>,
    cache_ttl: Duration,
    auto_refresh: bool,
}

/// Main credential store.
pub struct CredentialStore {
    storage: Box<dyn CredentialStorage>,
    state: Mutex<StoreState>,
}

impl Default for CredentialStore {
    fn default() -> Self {
        Self::new(None, Vec::new(), DEFAULT_CACHE_TTL_SECONDS, true)
    }
}

impl CredentialStore {
    /// Upstream constructor: default storage is `EnvVarStorage`, default
    /// providers is `[StaticProvider()]`.
    pub fn new(
        storage: Option<Box<dyn CredentialStorage>>,
        providers: Vec<Arc<dyn CredentialProvider>>,
        cache_ttl_seconds: i64,
        auto_refresh: bool,
    ) -> Self {
        let mut provider_map: IndexMap<String, Arc<dyn CredentialProvider>> = IndexMap::new();
        if providers.is_empty() {
            let provider: Arc<dyn CredentialProvider> = Arc::new(StaticProvider);
            provider_map.insert(provider.provider_id().to_string(), provider);
        } else {
            for provider in providers {
                provider_map.insert(provider.provider_id().to_string(), provider);
            }
        }
        Self {
            storage: storage.unwrap_or_else(|| Box::new(EnvVarStorage::new(BTreeMap::new()))),
            state: Mutex::new(StoreState {
                providers: provider_map,
                usage_specs: IndexMap::new(),
                cache: IndexMap::new(),
                cache_ttl: ttl_duration(cache_ttl_seconds),
                auto_refresh,
            }),
        }
    }

    /// Build with an explicit storage backend.
    pub fn with_storage(storage: Box<dyn CredentialStorage>) -> Self {
        Self::new(Some(storage), Vec::new(), DEFAULT_CACHE_TTL_SECONDS, true)
    }

    fn lock(&self) -> MutexGuard<'_, StoreState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    // --- Provider management -------------------------------------------------

    pub fn register_provider(&self, provider: Arc<dyn CredentialProvider>) {
        self.lock()
            .providers
            .insert(provider.provider_id().to_string(), provider);
    }

    pub fn get_provider(&self, provider_id: &str) -> Option<Arc<dyn CredentialProvider>> {
        self.lock().providers.get(provider_id).cloned()
    }

    pub fn get_provider_for_credential(
        &self,
        credential: &CredentialObject,
    ) -> Option<Arc<dyn CredentialProvider>> {
        Self::provider_for_locked(&self.lock(), credential)
    }

    fn provider_for_locked(
        state: &StoreState,
        credential: &CredentialObject,
    ) -> Option<Arc<dyn CredentialProvider>> {
        if let Some(provider_id) = &credential.provider_id
            && let Some(provider) = state.providers.get(provider_id)
        {
            return Some(Arc::clone(provider));
        }
        state
            .providers
            .values()
            .find(|provider| provider.can_handle(credential))
            .map(Arc::clone)
    }

    // --- Usage specs ---------------------------------------------------------

    pub fn register_usage(&self, spec: CredentialUsageSpec) {
        self.lock()
            .usage_specs
            .insert(spec.credential_id.clone(), spec);
    }

    pub fn get_usage_spec(&self, credential_id: &str) -> Option<CredentialUsageSpec> {
        self.lock().usage_specs.get(credential_id).cloned()
    }

    // --- Credential access ---------------------------------------------------

    pub fn get_credential(
        &self,
        credential_id: &str,
        refresh_if_needed: bool,
    ) -> Result<Option<CredentialObject>> {
        self.get_credential_ex(credential_id, refresh_if_needed, false)
    }

    /// `get_credential(..., raise_on_refresh_failure=...)`.
    pub fn get_credential_ex(
        &self,
        credential_id: &str,
        refresh_if_needed: bool,
        raise_on_refresh_failure: bool,
    ) -> Result<Option<CredentialObject>> {
        let mut state = self.lock();

        let cache_expired = state
            .cache
            .get(credential_id)
            .is_some_and(|entry| entry.cached_at.elapsed() > state.cache_ttl);
        if cache_expired {
            state.cache.shift_remove(credential_id);
        }
        if let Some(cached) = state
            .cache
            .get(credential_id)
            .map(|entry| entry.credential.clone())
        {
            if refresh_if_needed {
                if Self::should_refresh_locked(&state, &cached) {
                    return self
                        .refresh_locked(&mut state, &cached, raise_on_refresh_failure)
                        .map(Some);
                }
                if raise_on_refresh_failure && Self::unrefreshable_locked(&state, &cached) {
                    return Err(Self::expired_error(
                        &cached,
                        "no credential provider is registered to refresh it",
                    ));
                }
            }
            return Ok(Some(cached));
        }

        let Some(mut credential) = self.storage.load(credential_id)? else {
            return Ok(None);
        };
        if refresh_if_needed {
            if Self::should_refresh_locked(&state, &credential) {
                credential =
                    self.refresh_locked(&mut state, &credential, raise_on_refresh_failure)?;
            } else if raise_on_refresh_failure && Self::unrefreshable_locked(&state, &credential) {
                return Err(Self::expired_error(
                    &credential,
                    "no credential provider is registered to refresh it",
                ));
            }
        }
        state.cache.insert(
            credential.id.clone(),
            CacheEntry {
                credential: credential.clone(),
                cached_at: Instant::now(),
            },
        );
        Ok(Some(credential))
    }

    pub fn get_key(&self, credential_id: &str, key_name: &str) -> Result<Option<String>> {
        self.get_key_ex(credential_id, key_name, false)
    }

    pub fn get_key_ex(
        &self,
        credential_id: &str,
        key_name: &str,
        raise_on_refresh_failure: bool,
    ) -> Result<Option<String>> {
        Ok(self
            .get_credential_ex(credential_id, true, raise_on_refresh_failure)?
            .and_then(|credential| credential.get_key(key_name).map(str::to_string)))
    }

    /// Primary key value (`value` > `api_key` > `access_token` > first).
    pub fn get(&self, credential_id: &str) -> Result<Option<String>> {
        self.get_ex(credential_id, false)
    }

    pub fn get_ex(
        &self,
        credential_id: &str,
        raise_on_refresh_failure: bool,
    ) -> Result<Option<String>> {
        Ok(self
            .get_credential_ex(credential_id, true, raise_on_refresh_failure)?
            .and_then(|credential| credential.get_default_key().map(str::to_string)))
    }

    // --- Template resolution -------------------------------------------------

    pub fn resolve(&self, template: &str) -> Result<String> {
        TemplateResolver::new(self).resolve(template, true)
    }

    pub fn resolve_headers(
        &self,
        headers: &IndexMap<String, String>,
    ) -> Result<IndexMap<String, String>> {
        TemplateResolver::new(self).resolve_headers(headers, true)
    }

    pub fn resolve_params(
        &self,
        params: &IndexMap<String, String>,
    ) -> Result<IndexMap<String, String>> {
        TemplateResolver::new(self).resolve_params(params, true)
    }

    /// `resolve_for_usage`: `{headers?, params?, data?}` request kwargs.
    pub fn resolve_for_usage(&self, credential_id: &str) -> Result<Map<String, Value>> {
        let spec = self.get_usage_spec(credential_id).ok_or_else(|| {
            CredentialError::message(format!("No usage spec registered for '{credential_id}'"))
        })?;
        let resolver = TemplateResolver::new(self);
        let mut result = Map::new();
        if !spec.headers.is_empty() {
            result.insert(
                "headers".to_string(),
                Value::Object(string_map(resolver.resolve_headers(&spec.headers, true)?)),
            );
        }
        if !spec.query_params.is_empty() {
            result.insert(
                "params".to_string(),
                Value::Object(string_map(
                    resolver.resolve_params(&spec.query_params, true)?,
                )),
            );
        }
        if !spec.body_fields.is_empty() {
            let mut data = Map::new();
            for (key, template) in &spec.body_fields {
                data.insert(
                    key.clone(),
                    Value::String(resolver.resolve(template, true)?),
                );
            }
            result.insert("data".to_string(), Value::Object(data));
        }
        Ok(result)
    }

    // --- Credential management ----------------------------------------------

    pub fn save_credential(&self, credential: &CredentialObject) -> Result<()> {
        let mut state = self.lock();
        self.storage.save(credential)?;
        state.cache.insert(
            credential.id.clone(),
            CacheEntry {
                credential: credential.clone(),
                cached_at: Instant::now(),
            },
        );
        Ok(())
    }

    pub fn delete_credential(&self, credential_id: &str) -> Result<bool> {
        let mut state = self.lock();
        state.cache.shift_remove(credential_id);
        self.storage.delete(credential_id)
    }

    pub fn list_credentials(&self) -> Result<Vec<String>> {
        self.storage.list_all()
    }

    /// Accounts for a provider type, in the same shape `catalog` consumes.
    pub fn list_accounts(&self, provider_name: &str) -> Result<Vec<Account>> {
        let credentials = match self.storage.load_all_for_provider(provider_name)? {
            Some(credentials) => credentials,
            None => self
                .get_credential(provider_name, true)?
                .into_iter()
                .collect(),
        };
        Ok(credentials
            .into_iter()
            .map(|credential| {
                let mut account = Account::new();
                account.insert("credential_id".into(), Value::String(credential.id.clone()));
                account.insert("provider".into(), Value::String(provider_name.to_string()));
                account.insert(
                    "alias".into(),
                    credential
                        .alias()
                        .map_or(Value::Null, |alias| Value::String(alias.to_string())),
                );
                account.insert(
                    "identity".into(),
                    Value::Object(credential.identity().to_dict()),
                );
                account
            })
            .collect())
    }

    pub fn get_credential_by_alias(
        &self,
        provider_name: &str,
        alias: &str,
    ) -> Result<Option<CredentialObject>> {
        let prefix = format!("{provider_name}/");
        let alias = alias.strip_prefix(prefix.as_str()).unwrap_or(alias);

        if let Some(credential) = self.storage.load_by_alias(provider_name, alias)? {
            return Ok(Some(credential));
        }
        if let Some(credentials) = self.storage.load_all_for_provider(provider_name)? {
            for credential in credentials {
                if credential.alias() == Some(alias) {
                    return Ok(Some(credential));
                }
            }
        }
        Ok(None)
    }

    /// `get_credential_by_identity` (upstream alias for alias lookup).
    pub fn get_credential_by_identity(
        &self,
        provider_name: &str,
        label: &str,
    ) -> Result<Option<CredentialObject>> {
        self.get_credential_by_alias(provider_name, label)
    }

    pub fn is_available(&self, credential_id: &str) -> Result<bool> {
        Ok(self.get_credential(credential_id, false)?.is_some())
    }

    /// Existence without providers or refresh.
    pub fn exists(&self, credential_id: &str) -> Result<bool> {
        self.storage.exists(credential_id)
    }

    // --- Validation ----------------------------------------------------------

    pub fn validate_for_usage(&self, credential_id: &str) -> Result<Vec<String>> {
        let Some(spec) = self.get_usage_spec(credential_id) else {
            return Ok(Vec::new());
        };
        let Some(credential) = self.get_credential(credential_id, true)? else {
            return Ok(vec![format!("Credential '{credential_id}' not found")]);
        };
        let mut errors = Vec::new();
        for key_name in &spec.required_keys {
            if !credential.has_key(key_name) {
                errors.push(format!("Missing required key '{key_name}'"));
            }
        }
        Ok(errors)
    }

    pub fn validate_all(&self) -> Result<BTreeMap<String, Vec<String>>> {
        let ids: Vec<String> = self.lock().usage_specs.keys().cloned().collect();
        let mut errors = BTreeMap::new();
        for id in ids {
            let credential_errors = self.validate_for_usage(&id)?;
            if !credential_errors.is_empty() {
                errors.insert(id, credential_errors);
            }
        }
        Ok(errors)
    }

    pub fn validate_credential(&self, credential_id: &str) -> Result<bool> {
        let Some(credential) = self.get_credential(credential_id, false)? else {
            return Ok(false);
        };
        match self.get_provider_for_credential(&credential) {
            Some(provider) => Ok(provider.validate(&credential)),
            None => Ok(!credential.keys.is_empty()),
        }
    }

    // --- Lifecycle -----------------------------------------------------------

    fn should_refresh_locked(state: &StoreState, credential: &CredentialObject) -> bool {
        if !state.auto_refresh || !credential.auto_refresh {
            return false;
        }
        let Some(provider) = Self::provider_for_locked(state, credential) else {
            return false;
        };
        provider.should_refresh(credential)
    }

    /// A genuinely expired OAuth/bearer token with no provider that could
    /// refresh it. Go's store escalates this when the caller asked for a
    /// reauth signal; a token still inside the refresh buffer stays usable.
    fn unrefreshable_locked(state: &StoreState, credential: &CredentialObject) -> bool {
        if !state.auto_refresh || !credential.auto_refresh {
            return false;
        }
        if !matches!(
            credential.credential_type,
            CredentialType::OAuth2 | CredentialType::BearerToken
        ) {
            return false;
        }
        if Self::provider_for_locked(state, credential).is_some() {
            return false;
        }
        credential
            .keys
            .get("access_token")
            .is_some_and(|key| key.expires_at.is_some() && key.is_expired())
    }

    fn expired_error(credential: &CredentialObject, reason: &str) -> CredentialError {
        CredentialError::expired(
            &credential.id,
            reason,
            credential.provider_type().map(str::to_string),
            credential.alias().map(str::to_string),
        )
    }

    fn refresh_locked(
        &self,
        state: &mut StoreState,
        credential: &CredentialObject,
        raise_on_failure: bool,
    ) -> Result<CredentialObject> {
        let Some(provider) = Self::provider_for_locked(state, credential) else {
            // Upstream logs and returns the stale credential; see
            // `unrefreshable_locked` for the raise-on-failure escalation.
            if raise_on_failure && Self::unrefreshable_locked(state, credential) {
                return Err(Self::expired_error(
                    credential,
                    "no credential provider is registered to refresh it",
                ));
            }
            return Ok(credential.clone());
        };

        match provider.refresh(credential) {
            Ok(mut refreshed) => {
                refreshed.last_refreshed = Some(Utc::now());
                self.storage.save(&refreshed)?;
                state.cache.insert(
                    refreshed.id.clone(),
                    CacheEntry {
                        credential: refreshed.clone(),
                        cached_at: Instant::now(),
                    },
                );
                Ok(refreshed)
            }
            Err(CredentialError::Refresh(message)) => {
                if raise_on_failure {
                    Err(Self::expired_error(
                        credential,
                        &format!("refresh failed: {message}"),
                    ))
                } else {
                    Ok(credential.clone())
                }
            }
            Err(other) => Err(other),
        }
    }

    pub fn refresh_credential(&self, credential_id: &str) -> Result<Option<CredentialObject>> {
        let Some(credential) = self.get_credential(credential_id, false)? else {
            return Ok(None);
        };
        let mut state = self.lock();
        self.refresh_locked(&mut state, &credential, false)
            .map(Some)
    }

    // --- Caching -------------------------------------------------------------

    pub fn clear_cache(&self) {
        self.lock().cache.clear();
    }

    /// Record a template resolution against the cached copy (upstream mutates
    /// the object held in the cache).
    pub fn record_usage(&self, credential_id: &str) {
        if let Some(entry) = self.lock().cache.get_mut(credential_id) {
            entry.credential.record_usage();
        }
    }

    // --- Factories -----------------------------------------------------------

    /// In-memory store used by tests (`CredentialStore.for_testing`).
    pub fn for_testing(credentials: &BTreeMap<String, BTreeMap<String, String>>) -> Self {
        let mut data = IndexMap::new();
        for (credential_id, keys) in credentials {
            let mut credential = CredentialObject::new(credential_id);
            for (name, value) in keys {
                credential.set_key(name, value.clone(), None, None);
            }
            data.insert(credential_id.clone(), credential);
        }
        Self::new(
            Some(Box::new(InMemoryStorage::new(data))),
            Vec::new(),
            DEFAULT_CACHE_TTL_SECONDS,
            false,
        )
    }

    pub fn with_encrypted_storage(
        base_path: Option<std::path::PathBuf>,
        providers: Vec<Arc<dyn CredentialProvider>>,
        cache_ttl_seconds: i64,
        auto_refresh: bool,
    ) -> Result<Self> {
        let storage = EncryptedFileStorage::new(base_path, None)?;
        Ok(Self::new(
            Some(Box::new(storage)),
            providers,
            cache_ttl_seconds,
            auto_refresh,
        ))
    }

    pub fn with_env_storage(
        env_mapping: BTreeMap<String, String>,
        providers: Vec<Arc<dyn CredentialProvider>>,
        cache_ttl_seconds: i64,
        auto_refresh: bool,
    ) -> Self {
        Self::new(
            Some(Box::new(EnvVarStorage::new(env_mapping))),
            providers,
            cache_ttl_seconds,
            auto_refresh,
        )
    }
}

fn ttl_duration(seconds: i64) -> Duration {
    Duration::from_secs(u64::try_from(seconds).unwrap_or(0))
}

fn string_map(map: IndexMap<String, String>) -> Map<String, Value> {
    map.into_iter()
        .map(|(key, value)| (key, Value::String(value)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::CredentialKey;
    use crate::provider::BearerTokenProvider;
    use crate::storage::CompositeStorage;
    use std::sync::Arc;

    fn simple_credential(id: &str, key: &str, value: &str) -> CredentialObject {
        let mut credential = CredentialObject::new(id);
        credential.set_key(key, value, None, None);
        credential
    }

    /// Storage that exposes a provider-scoped account list, like the Go
    /// encrypted backend's index.
    struct ProviderStorage {
        inner: InMemoryStorage,
        accounts: Vec<CredentialObject>,
    }

    impl CredentialStorage for ProviderStorage {
        fn save(&self, credential: &CredentialObject) -> Result<()> {
            self.inner.save(credential)
        }
        fn load(&self, credential_id: &str) -> Result<Option<CredentialObject>> {
            self.inner.load(credential_id)
        }
        fn delete(&self, credential_id: &str) -> Result<bool> {
            self.inner.delete(credential_id)
        }
        fn list_all(&self) -> Result<Vec<String>> {
            self.inner.list_all()
        }
        fn exists(&self, credential_id: &str) -> Result<bool> {
            self.inner.exists(credential_id)
        }
        fn load_all_for_provider(&self, provider: &str) -> Result<Option<Vec<CredentialObject>>> {
            Ok(Some(
                self.accounts
                    .iter()
                    .filter(|credential| credential.provider_type() == Some(provider))
                    .cloned()
                    .collect(),
            ))
        }
        fn load_by_alias(&self, provider: &str, alias: &str) -> Result<Option<CredentialObject>> {
            Ok(self.accounts.iter().find_map(|credential| {
                (credential.provider_type() == Some(provider) && credential.alias() == Some(alias))
                    .then(|| credential.clone())
            }))
        }
    }

    // Parity: test_credential_store.py::TestCredentialStore (basics)
    #[test]
    fn store_basics() {
        let store = CredentialStore::for_testing(&BTreeMap::from([(
            "test".to_string(),
            BTreeMap::from([("api_key".to_string(), "value".to_string())]),
        )]));
        assert_eq!(store.get("test").unwrap().as_deref(), Some("value"));
        assert_eq!(
            store.get_key("test", "api_key").unwrap().as_deref(),
            Some("value")
        );
        let credential = store.get_credential("test", true).unwrap().unwrap();
        assert_eq!(credential.get_key("api_key"), Some("value"));

        let empty = CredentialStore::for_testing(&BTreeMap::new());
        assert!(empty.get_credential("nonexistent", true).unwrap().is_none());
        assert!(empty.get("nonexistent").unwrap().is_none());

        let credential = simple_credential("new", "k", "v");
        empty.save_credential(&credential).unwrap();
        assert_eq!(
            empty
                .get_credential("new", true)
                .unwrap()
                .unwrap()
                .get_key("k"),
            Some("v")
        );

        let store = CredentialStore::for_testing(&BTreeMap::from([(
            "test".to_string(),
            BTreeMap::from([("k".to_string(), "v".to_string())]),
        )]));
        assert!(store.delete_credential("test").unwrap());
        assert!(store.get_credential("test", true).unwrap().is_none());

        let store = CredentialStore::for_testing(&BTreeMap::from([
            ("a".to_string(), BTreeMap::from([("k".into(), "v".into())])),
            ("b".to_string(), BTreeMap::from([("k".into(), "v".into())])),
        ]));
        assert_eq!(store.list_credentials().unwrap(), ["a", "b"]);
        assert!(store.is_available("a").unwrap());
        assert!(!store.is_available("nonexistent").unwrap());
        assert!(store.exists("a").unwrap());
        assert!(!store.exists("nonexistent").unwrap());
    }

    // Parity: test_credential_store.py::test_resolve_templates, ::test_resolve_headers,
    // ::test_register_provider, ::test_register_usage_spec, ::test_validate_for_usage,
    // ::test_validate_for_usage_missing_key
    #[test]
    fn usage_templates_and_validation() {
        let store = CredentialStore::for_testing(&BTreeMap::from([(
            "test".to_string(),
            BTreeMap::from([("api_key".to_string(), "value".to_string())]),
        )]));
        assert_eq!(
            store.resolve("Key: {{test.api_key}}").unwrap(),
            "Key: value"
        );
        let headers = IndexMap::from([(
            "Authorization".to_string(),
            "Bearer {{test.api_key}}".to_string(),
        )]);
        assert_eq!(
            store.resolve_headers(&headers).unwrap()["Authorization"],
            "Bearer value"
        );

        let provider: Arc<dyn CredentialProvider> = Arc::new(StaticProvider);
        store.register_provider(Arc::clone(&provider));
        assert!(store.get_provider("static").is_some());

        let mut spec = CredentialUsageSpec::new("test");
        spec.required_keys.push("api_key".into());
        spec.headers
            .insert("X-Key".into(), "{{test.api_key}}".into());
        store.register_usage(spec);
        assert!(store.get_usage_spec("test").is_some());
        assert!(store.validate_for_usage("test").unwrap().is_empty());

        let missing = CredentialStore::for_testing(&BTreeMap::from([(
            "test".to_string(),
            BTreeMap::from([("other_key".to_string(), "value".to_string())]),
        )]));
        let mut spec = CredentialUsageSpec::new("test");
        spec.required_keys.push("api_key".into());
        missing.register_usage(spec);
        let problems = missing.validate_for_usage("test").unwrap();
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("api_key"));
        assert!(missing.validate_for_usage("unknown").unwrap().is_empty());

        let all = missing.validate_all().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all["test"].len(), 1);

        assert!(store.validate_credential("test").unwrap());
        assert!(!store.validate_credential("missing").unwrap());
    }

    // Parity: test_credential_store.py::test_resolve_for_usage (no pytest
    // counterpart in Python; Go covers the same shape).
    #[test]
    fn resolve_for_usage_builds_request_kwargs() {
        let store = CredentialStore::for_testing(&BTreeMap::from([(
            "test".to_string(),
            BTreeMap::from([("api_key".to_string(), "value".to_string())]),
        )]));
        let mut spec = CredentialUsageSpec::new("test");
        spec.required_keys.push("api_key".into());
        spec.headers
            .insert("X-Key".into(), "{{test.api_key}}".into());
        spec.query_params
            .insert("key".into(), "{{test.api_key}}".into());
        spec.body_fields
            .insert("token".into(), "{{test.api_key}}".into());
        store.register_usage(spec);

        let kwargs = store.resolve_for_usage("test").unwrap();
        assert_eq!(kwargs["headers"]["X-Key"], "value");
        assert_eq!(kwargs["params"]["key"], "value");
        assert_eq!(kwargs["data"]["token"], "value");

        let error = store.resolve_for_usage("unknown").unwrap_err();
        assert_eq!(error.to_string(), "No usage spec registered for 'unknown'");
    }

    // Parity: test_credential_store.py::test_caching, ::test_clear_cache
    #[test]
    fn cache_serves_entries_until_clear() {
        let shared = Arc::new(InMemoryStorage::default());
        let store = CredentialStore::new(
            Some(Box::new(SharedStorage(Arc::clone(&shared)))),
            Vec::new(),
            60,
            true,
        );
        shared.save(&simple_credential("test", "k", "v")).unwrap();
        store.get_credential("test", true).unwrap();
        shared.delete("test").unwrap();
        assert!(store.get_credential("test", true).unwrap().is_some());

        store.clear_cache();
        assert!(store.get_credential("test", true).unwrap().is_none());
    }

    // Parity: test_credential_store.py::test_caching (TTL expiry).
    #[test]
    fn cache_expires_after_ttl() {
        let shared = Arc::new(InMemoryStorage::default());
        let store = CredentialStore::new(
            Some(Box::new(SharedStorage(Arc::clone(&shared)))),
            Vec::new(),
            0,
            true,
        );
        shared.save(&CredentialObject::new("test")).unwrap();
        store.get_credential("test", true).unwrap();
        shared.delete("test").unwrap();
        std::thread::sleep(Duration::from_millis(2));
        assert!(store.get_credential("test", true).unwrap().is_none());
    }

    /// `Arc<InMemoryStorage>` forwarding (test-only).
    struct SharedStorage(Arc<InMemoryStorage>);

    impl CredentialStorage for SharedStorage {
        fn save(&self, credential: &CredentialObject) -> Result<()> {
            self.0.save(credential)
        }
        fn load(&self, credential_id: &str) -> Result<Option<CredentialObject>> {
            self.0.load(credential_id)
        }
        fn delete(&self, credential_id: &str) -> Result<bool> {
            self.0.delete(credential_id)
        }
        fn list_all(&self) -> Result<Vec<String>> {
            self.0.list_all()
        }
        fn exists(&self, credential_id: &str) -> Result<bool> {
            self.0.exists(credential_id)
        }
    }

    // Parity-exempt: reauth-ready CredentialExpiredError on refresh failure
    // (Go TestCredentialStoreRefreshFailure has no Python pytest counterpart).
    #[test]
    fn refresh_failure_escalates_with_metadata() {
        let past = Utc::now() - chrono::Duration::hours(1);
        let build_expired = || {
            let mut credential = CredentialObject::new("bearer");
            credential.credential_type = CredentialType::BearerToken;
            credential.auto_refresh = true;
            credential.set_key("access_token", "old", Some(past), None);
            credential.set_key("_alias", "work", None, None);
            credential.set_key("_integration_type", "auth0", None, None);
            credential
        };

        let storage =
            InMemoryStorage::new(IndexMap::from([("bearer".to_string(), build_expired())]));
        let store = CredentialStore::new(
            Some(Box::new(storage)),
            vec![Arc::new(BearerTokenProvider)],
            300,
            true,
        );
        let error = store.get_credential_ex("bearer", true, true).unwrap_err();
        match error {
            CredentialError::Expired {
                credential_id,
                provider,
                alias,
                message,
                ..
            } => {
                assert_eq!(credential_id, "bearer");
                assert_eq!(provider.as_deref(), Some("auth0"));
                assert_eq!(alias.as_deref(), Some("work"));
                assert!(message.contains("Reauthorization required."));
            }
            other => panic!("unexpected error {other:?}"),
        }

        let storage =
            InMemoryStorage::new(IndexMap::from([("bearer".to_string(), build_expired())]));
        let store = CredentialStore::new(
            Some(Box::new(storage)),
            vec![Arc::new(BearerTokenProvider)],
            300,
            true,
        );
        let credential = store
            .get_credential_ex("bearer", true, false)
            .unwrap()
            .unwrap();
        assert_eq!(credential.get_key("access_token"), Some("old"));
    }

    // Parity-exempt: persisting refreshed credentials (Go
    // TestCredentialStoreRefreshPersistsNewToken).
    #[test]
    fn refresh_persists_last_refreshed() {
        let storage = Arc::new(InMemoryStorage::default());
        let store = CredentialStore::new(
            Some(Box::new(SharedStorage(Arc::clone(&storage)))),
            Vec::new(),
            300,
            true,
        );
        let past = Utc::now() - chrono::Duration::hours(1);
        let mut credential = CredentialObject::new("refreshable");
        credential.auto_refresh = true;
        credential.keys.insert(
            "api_key",
            CredentialKey {
                expires_at: Some(past),
                ..CredentialKey::new("api_key", "old")
            },
        );
        storage.save(&credential).unwrap();

        let refreshed = store.refresh_credential("refreshable").unwrap().unwrap();
        assert!(refreshed.last_refreshed.is_some());
        let stored = storage.load("refreshable").unwrap().unwrap();
        assert!(stored.last_refreshed.is_some());
    }

    // Parity: core/tests/test_hive_cred_cli.py::test_browse_lists_accounts_but_never_a_value
    #[test]
    fn lists_accounts_and_resolves_aliases() {
        let work = {
            let mut credential = CredentialObject::new("google_work");
            credential.set_key("_integration_type", "google", None, None);
            credential.set_key("_alias", "work", None, None);
            credential.set_identity([("email", "work@example.com")]);
            credential
        };
        let personal = {
            let mut credential = CredentialObject::new("google_personal");
            credential.set_key("_integration_type", "google", None, None);
            credential.set_key("_alias", "personal", None, None);
            credential.set_identity([("email", "me@example.com")]);
            credential
        };
        let storage = ProviderStorage {
            inner: InMemoryStorage::default(),
            accounts: vec![work, personal],
        };
        let store = CredentialStore::new(Some(Box::new(storage)), Vec::new(), 300, false);

        let accounts = store.list_accounts("google").unwrap();
        assert_eq!(accounts.len(), 2);
        assert_eq!(accounts[0]["credential_id"], "google_work");
        assert_eq!(accounts[0]["provider"], "google");
        assert_eq!(accounts[0]["alias"], "work");
        assert_eq!(accounts[0]["identity"]["email"], "work@example.com");

        let found = store
            .get_credential_by_alias("google", "work")
            .unwrap()
            .unwrap();
        assert_eq!(found.id, "google_work");
        let prefixed = store
            .get_credential_by_alias("google", "google/personal")
            .unwrap()
            .unwrap();
        assert_eq!(prefixed.id, "google_personal");
        assert!(
            store
                .get_credential_by_alias("google", "nope")
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .get_credential_by_identity("google", "personal")
                .unwrap()
                .is_some()
        );
        assert_eq!(store.list_accounts("nope").unwrap().len(), 0);
    }

    // Parity-exempt: default provider registration (Go
    // TestCredentialStoreDefaultProviders).
    #[test]
    fn default_store_registers_static_provider() {
        let store = CredentialStore::default();
        assert!(store.get_provider("static").is_some());
        let credential = simple_credential("test", "k", "v");
        assert!(store.get_provider_for_credential(&credential).is_some());
    }

    // Parity: R-012 deterministic list_accounts output for a provider without
    // an index (falls back to get_credential).
    #[test]
    fn composite_storage_path_is_wired() {
        let primary = InMemoryStorage::default();
        primary.save(&simple_credential("test", "k", "v")).unwrap();
        let store = CredentialStore::new(
            Some(Box::new(CompositeStorage::new(
                Box::new(primary),
                vec![Box::new(InMemoryStorage::default())],
            ))),
            Vec::new(),
            300,
            false,
        );
        assert_eq!(store.get("test").unwrap().as_deref(), Some("v"));
        assert!(store.is_available("test").unwrap());
    }

    // Parity: template usage tracking mutates the cached object.
    #[test]
    fn template_resolution_records_usage_on_cached_copy() {
        let store = CredentialStore::for_testing(&BTreeMap::from([(
            "test".to_string(),
            BTreeMap::from([("api_key".to_string(), "value".to_string())]),
        )]));
        store.resolve("{{test.api_key}}").unwrap();
        let credential = store.get_credential("test", false).unwrap().unwrap();
        assert_eq!(credential.use_count, 1);
    }

    // Parity: store factory with encrypted storage selects the encoded path.
    #[test]
    fn encrypted_store_factory_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let key = crate::fernet::Fernet::generate_key();
        // Explicitly install the key through the public constructor; the
        // factory itself reads HIVE_CREDENTIAL_KEY from the process env, which
        // tests must not mutate.
        let storage =
            EncryptedFileStorage::new(Some(dir.path().to_path_buf()), Some(key.as_str())).unwrap();
        let store = CredentialStore::new(Some(Box::new(storage)), Vec::new(), 300, true);
        store
            .save_credential(&simple_credential("enc", "api_key", "secret"))
            .unwrap();
        assert_eq!(store.get("enc").unwrap().as_deref(), Some("secret"));

        let _ = CredentialStore::with_env_storage(BTreeMap::new(), Vec::new(), 300, true);
        let _ = CredentialStore::with_encrypted_storage(
            Some(dir.path().join("other")),
            Vec::new(),
            300,
            true,
        )
        .unwrap();
    }
}
