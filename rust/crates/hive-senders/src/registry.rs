//! Sender pool loader and cache.
//!
//! Trace: TOOL-07 (GAP-05). Upstream:
//! `tools/src/aden_tools/senders/registry.py`. Reference:
//! `go_hive/go-hive/internal/senders/sender.go` (model and provider helper
//! parity).
//!
//! The pool lives in Aden cloud (`GET /v1/senders/runtime`) and is cached with
//! a short TTL. A fresh sender appears within one TTL or immediately after
//! [`SenderRegistry::refresh`]. OAuth tokens are resolved on demand through the
//! credential endpoint so they never live in the senders cache.
//!
//! The cloud client is injected as [`SenderCloud`]; the Rust port does not yet
//! contain `framework/credentials/aden`, so production callers supply their
//! own implementation and tests supply a fake.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};
use thiserror::Error;

use crate::SenderError;
use crate::pyjson;

/// Default Aden base URL (`_ADEN_BASE_URL_DEFAULT`).
pub const DEFAULT_BASE_URL: &str = "https://app.open-hive.com";
/// Environment variable holding the team API key.
pub const ENV_API_KEY: &str = "ADEN_API_KEY";
/// Environment variable overriding the Aden base URL.
pub const ENV_API_URL: &str = "ADEN_API_URL";
/// Cache TTL; short because it gates the `daily_limit` safety rail.
pub const DEFAULT_TTL_SECONDS: f64 = 60.0;

/// A failure from the injected Aden cloud client.
///
/// Upstream catches (almost) every cloud exception and converts it to a
/// warning or a failure dictionary; this type keeps the message for those
/// paths without leaking secrets.
#[derive(Clone, Debug, Error)]
#[error("{message}")]
pub struct CloudError {
    message: String,
}

impl CloudError {
    /// Build an error with the upstream/client message.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// The underlying message.
    pub fn message(&self) -> &str {
        &self.message
    }
}

/// The fields the senders package reads from `GET /v1/credentials/{id}`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CloudCredential {
    /// Fresh OAuth access token.
    pub access_token: Option<String>,
}

/// One connected integration (`client.list_integrations()`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IntegrationInfo {
    /// Platform-assigned integration id.
    pub integration_id: String,
    /// Provider family (`google`, `hubspot`, ...).
    pub provider: String,
    /// Integration status (`active` is the one setup binds to).
    pub status: String,
    /// Connected account email, when the provider reports one.
    pub email: Option<String>,
}

/// The subset of the Aden credential client used by the senders package.
///
/// Every method returns `Result` so the sender code can reproduce the
/// upstream `try/except` policies (fail closed for a capped sender, degrade to
/// an `{"error": ...}` dictionary elsewhere). Default implementations return
/// an explicit "cloud method unavailable" error rather than pretending a call
/// succeeded (R-021); a real client overrides all of them.
pub trait SenderCloud: Send + Sync {
    /// `client.list_team_senders()`.
    fn list_team_senders(&self) -> Result<Vec<Value>, CloudError> {
        Err(CloudError::new(
            "cloud method list_team_senders is unavailable",
        ))
    }

    /// `client.get_credential(integration_id)`.
    fn get_credential(&self, _integration_id: &str) -> Result<Option<CloudCredential>, CloudError> {
        Err(CloudError::new(
            "cloud method get_credential is unavailable",
        ))
    }

    /// `client.reserve_send(payload)`.
    fn reserve_send(&self, _payload: &Map<String, Value>) -> Result<Value, CloudError> {
        Err(CloudError::new("cloud method reserve_send is unavailable"))
    }

    /// `client.complete_send(send_id, outcome)`.
    fn complete_send(
        &self,
        _send_id: &str,
        _outcome: &Map<String, Value>,
    ) -> Result<(), CloudError> {
        Err(CloudError::new("cloud method complete_send is unavailable"))
    }

    /// `client.sender_usage_today()`.
    fn sender_usage_today(&self) -> Result<Map<String, Value>, CloudError> {
        Err(CloudError::new(
            "cloud method sender_usage_today is unavailable",
        ))
    }

    /// `client.suppress_recipient(email, reason, note)`.
    fn suppress_recipient(
        &self,
        _email: &str,
        _reason: &str,
        _note: &str,
    ) -> Result<Value, CloudError> {
        Err(CloudError::new(
            "cloud method suppress_recipient is unavailable",
        ))
    }

    /// `client.list_suppressions()`.
    fn list_suppressions(&self) -> Result<Vec<Value>, CloudError> {
        Err(CloudError::new(
            "cloud method list_suppressions is unavailable",
        ))
    }

    /// `client.list_sends(**filters)`.
    fn list_sends(&self, _filters: &Map<String, Value>) -> Result<Vec<Value>, CloudError> {
        Err(CloudError::new("cloud method list_sends is unavailable"))
    }

    /// `client.list_integrations()`.
    fn list_integrations(&self) -> Result<Vec<IntegrationInfo>, CloudError> {
        Err(CloudError::new(
            "cloud method list_integrations is unavailable",
        ))
    }

    /// `client.list_provider_verified_senders(provider, secret)`.
    fn list_provider_verified_senders(
        &self,
        _provider: &str,
        _secret: &Map<String, Value>,
    ) -> Result<Vec<Value>, CloudError> {
        Err(CloudError::new(
            "cloud method list_provider_verified_senders is unavailable",
        ))
    }

    /// `client.create_team_sender(payload)`.
    fn create_team_sender(&self, _payload: &Map<String, Value>) -> Result<Value, CloudError> {
        Err(CloudError::new(
            "cloud method create_team_sender is unavailable",
        ))
    }
}

/// One sender the agent can send from (registry.py `SenderConfig`).
#[derive(Clone, Debug, PartialEq)]
pub struct SenderConfig {
    /// Cloud-assigned sender id.
    pub id: String,
    /// Human-readable sender name.
    pub name: String,
    /// `google | mailjet | sendgrid | hubspot | smtp`.
    pub provider: String,
    /// `oauth | api_key`.
    pub auth_type: String,
    /// Envelope/from address.
    pub from_email: String,
    /// Optional display name.
    pub from_name: Option<String>,
    /// OAuth integration id (never a token).
    pub integration_id: Option<String>,
    /// Provider credential, only when the row carries a JSON object.
    pub secret: Option<Map<String, Value>>,
    /// Rotation weight.
    pub weight: i64,
    /// Per-day send cap; `None` means unlimited.
    pub daily_limit: Option<i64>,
    /// Whether rotation may pick this sender.
    pub enabled: bool,
    /// Free-form tags.
    pub tags: Vec<String>,
    /// True when the sender has an inbox the reply poller can watch.
    pub can_receive: bool,
}

impl SenderConfig {
    /// `SenderConfig.from_dict` with Python's coercions.
    ///
    /// Upstream raises `ValueError`/`TypeError` for impossible field types
    /// (e.g. `int("abc")` or `list(7)`); those become [`SenderError::Message`]
    /// so the registry keeps its previous cache exactly like the `except`
    /// branch upstream.
    pub fn from_dict(dict: &Map<String, Value>) -> Result<Self, SenderError> {
        let string_field = |key: &str| -> String {
            match dict.get(key) {
                Some(value) => pyjson::py_str(value),
                None => String::new(),
            }
        };
        let optional_string = |key: &str| -> Option<String> {
            match dict.get(key) {
                None | Some(Value::Null) => None,
                Some(value) => Some(pyjson::py_str(value)),
            }
        };

        let weight_raw = dict.get("weight").cloned().unwrap_or(Value::from(1));
        let weight = if pyjson::truthy(&weight_raw) {
            pyjson::int_of(&weight_raw).ok_or_else(|| {
                SenderError::Message(format!(
                    "invalid literal for int() with base 10: {}",
                    pyjson::repr(&weight_raw)
                ))
            })?
        } else {
            0
        };

        let daily_limit = match dict.get("daily_limit") {
            None | Some(Value::Null) => None,
            Some(value) => Some(pyjson::int_of(value).ok_or_else(|| {
                SenderError::Message(format!(
                    "invalid literal for int() with base 10: {}",
                    pyjson::repr(value)
                ))
            })?),
        };

        let enabled = dict.get("enabled").map(pyjson::truthy).unwrap_or(true);

        let tags = match dict.get("tags") {
            None | Some(Value::Null) => Vec::new(),
            Some(value) if !pyjson::truthy(value) => Vec::new(),
            Some(Value::Array(items)) => items.iter().map(pyjson::py_str).collect(),
            Some(Value::String(text)) => text.chars().map(|ch| ch.to_string()).collect(),
            Some(Value::Object(map)) => map.keys().cloned().collect(),
            Some(other) => {
                return Err(SenderError::Message(format!(
                    "{} object is not iterable",
                    pyjson::repr(other)
                )));
            }
        };

        let secret = match dict.get("secret") {
            Some(Value::Object(map)) => Some(map.clone()),
            _ => None,
        };

        Ok(Self {
            id: string_field("id"),
            name: string_field("name"),
            provider: string_field("provider"),
            auth_type: string_field("auth_type"),
            from_email: string_field("from_email"),
            from_name: optional_string("from_name"),
            integration_id: optional_string("integration_id"),
            secret,
            weight,
            daily_limit,
            enabled,
            tags,
            can_receive: dict.get("can_receive").map(pyjson::truthy).unwrap_or(false),
        })
    }

    /// `SenderConfig.public_view`: the same keys in the same order, with
    /// `from_name`/`daily_limit` emitted as JSON null when unset and `secret`
    /// omitted entirely.
    pub fn public_view(&self) -> Value {
        let mut map = Map::new();
        map.insert("id".into(), Value::String(self.id.clone()));
        map.insert("name".into(), Value::String(self.name.clone()));
        map.insert("provider".into(), Value::String(self.provider.clone()));
        map.insert("auth_type".into(), Value::String(self.auth_type.clone()));
        map.insert("from_email".into(), Value::String(self.from_email.clone()));
        map.insert(
            "from_name".into(),
            self.from_name
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        map.insert("weight".into(), Value::from(self.weight));
        map.insert(
            "daily_limit".into(),
            self.daily_limit.map(Value::from).unwrap_or(Value::Null),
        );
        map.insert("enabled".into(), Value::Bool(self.enabled));
        map.insert(
            "tags".into(),
            Value::Array(self.tags.iter().cloned().map(Value::String).collect()),
        );
        map.insert("can_receive".into(), Value::Bool(self.can_receive));
        Value::Object(map)
    }
}

/// Clock used for the TTL cache, in seconds since the Unix epoch.
pub type SecondsClock = Arc<dyn Fn() -> f64 + Send + Sync>;

/// Wall clock used by default.
pub fn system_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

struct Inner {
    cache: Vec<SenderConfig>,
    loaded_at: f64,
    client: Option<Arc<dyn SenderCloud>>,
}

impl Inner {
    fn new(client: Option<Arc<dyn SenderCloud>>) -> Self {
        Self {
            cache: Vec::new(),
            loaded_at: 0.0,
            client,
        }
    }
}

/// Loads and caches the team sender pool (registry.py `SenderRegistry`).
pub struct SenderRegistry {
    ttl: f64,
    now: SecondsClock,
    inner: Mutex<Inner>,
}

impl SenderRegistry {
    /// An empty registry with no cloud client (`_get_client` returns `None`
    /// when the device has no API key).
    pub fn new() -> Self {
        Self::with_options(None, DEFAULT_TTL_SECONDS, Arc::new(system_now))
    }

    /// A registry backed by an injected cloud client.
    pub fn with_cloud(cloud: Arc<dyn SenderCloud>) -> Self {
        Self::with_options(Some(cloud), DEFAULT_TTL_SECONDS, Arc::new(system_now))
    }

    /// Full constructor with the cache TTL and clock used by tests.
    pub fn with_options(
        client: Option<Arc<dyn SenderCloud>>,
        ttl_seconds: f64,
        now: SecondsClock,
    ) -> Self {
        Self {
            ttl: ttl_seconds,
            now,
            inner: Mutex::new(Inner::new(client)),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // INFALLIBLE: the mutex only guards the cache; a poisoned lock means a
        // previous holder panicked, and the data is still structurally sound.
        self.inner.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn is_stale(&self, loaded_at: f64) -> bool {
        (self.now)() - loaded_at >= self.ttl
    }

    /// The Aden cloud client, or `None` when the device has no API key.
    pub fn cloud(&self) -> Option<Arc<dyn SenderCloud>> {
        self.lock().client.clone()
    }

    /// Force an immediate reload from cloud (used after config changes).
    pub fn refresh(&self) {
        let mut inner = self.lock();
        inner.loaded_at = 0.0;
        self.load_locked(&mut inner);
    }

    fn ensure_loaded(&self, inner: &mut Inner) {
        if inner.loaded_at == 0.0 || self.is_stale(inner.loaded_at) {
            self.load_locked(inner);
        }
    }

    fn load_locked(&self, inner: &mut Inner) {
        let Some(client) = inner.client.clone() else {
            inner.cache.clear();
            inner.loaded_at = (self.now)();
            return;
        };
        match client.list_team_senders() {
            Ok(rows) => {
                let parsed: Result<Vec<SenderConfig>, SenderError> = rows
                    .iter()
                    .filter_map(Value::as_object)
                    .map(SenderConfig::from_dict)
                    .collect();
                match parsed {
                    Ok(senders) => inner.cache = senders,
                    // Keep the previous pool on a transient/malformed load
                    // rather than wiping it mid-campaign.
                    Err(_) if inner.cache.is_empty() => inner.cache.clear(),
                    Err(_) => {}
                }
            }
            Err(error) => {
                // Upstream logs a warning and keeps the previous cache.
                eprintln!("Sender registry: failed to load senders: {error}");
            }
        }
        inner.loaded_at = (self.now)();
    }

    /// `SenderRegistry.list(include_disabled)`.
    pub fn list(&self, include_disabled: bool) -> Vec<SenderConfig> {
        let mut inner = self.lock();
        self.ensure_loaded(&mut inner);
        if include_disabled {
            return inner.cache.clone();
        }
        inner
            .cache
            .iter()
            .filter(|sender| sender.enabled)
            .cloned()
            .collect()
    }

    /// `SenderRegistry.get`: id exact, else name case-insensitive (trimmed).
    pub fn get(&self, id_or_name: &str) -> Option<SenderConfig> {
        let mut inner = self.lock();
        self.ensure_loaded(&mut inner);
        if let Some(sender) = inner.cache.iter().find(|sender| sender.id == id_or_name) {
            return Some(sender.clone());
        }
        let lowered = id_or_name.trim().to_lowercase();
        inner
            .cache
            .iter()
            .find(|sender| sender.name.trim().to_lowercase() == lowered)
            .cloned()
    }

    /// Resolve a fresh access token for an OAuth sender, or `None`.
    pub fn resolve_oauth_token(&self, sender: &SenderConfig) -> Option<String> {
        if sender.auth_type != "oauth" {
            return None;
        }
        let integration_id = sender.integration_id.as_deref()?;
        let client = self.cloud()?;
        match client.get_credential(integration_id) {
            Ok(credential) => credential.and_then(|credential| credential.access_token),
            Err(error) => {
                eprintln!(
                    "Sender registry: token resolve failed for {}: {error}",
                    sender.id
                );
                None
            }
        }
    }
}

impl Default for SenderRegistry {
    fn default() -> Self {
        Self::new()
    }
}

static REGISTRY: OnceLock<Arc<SenderRegistry>> = OnceLock::new();

/// Process-wide sender registry singleton (upstream `get_registry`).
pub fn get_registry() -> Arc<SenderRegistry> {
    REGISTRY
        .get_or_init(|| Arc::new(SenderRegistry::new()))
        .clone()
}

/// Install the process-wide registry once (production wiring point).
///
/// Returns `false` when a registry was already installed.
pub fn set_global_registry(registry: Arc<SenderRegistry>) -> bool {
    REGISTRY.set(registry).is_ok()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;

    use super::{CloudCredential, SenderConfig, SenderRegistry};
    use crate::SenderError;
    use crate::test_support::FakeCloud;

    fn dict(value: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
        value.as_object().expect("object").clone()
    }

    fn sender_row(id: &str, name: &str, enabled: bool) -> serde_json::Value {
        json!({
            "id": id,
            "name": name,
            "provider": "sendgrid",
            "auth_type": "api_key",
            "from_email": "a@example.com",
            "enabled": enabled,
        })
    }

    #[test]
    fn from_dict_applies_upstream_defaults_and_coercions() {
        let config =
            SenderConfig::from_dict(&dict(json!({"id": 7, "weight": "2"}))).expect("config");
        assert_eq!(config.id, "7");
        assert_eq!(config.weight, 2);
        assert_eq!(config.daily_limit, None);
        assert!(config.enabled);
        assert_eq!(config.from_name, None);
        assert!(config.tags.is_empty());

        let null_weight = SenderConfig::from_dict(&dict(json!({"weight": null}))).expect("config");
        assert_eq!(null_weight.weight, 0);

        let falsy =
            SenderConfig::from_dict(&dict(json!({"weight": "", "enabled": 0}))).expect("config");
        assert_eq!(falsy.weight, 0);
        assert!(!falsy.enabled);
    }

    #[test]
    fn from_dict_rejects_non_integer_fields() {
        let error =
            SenderConfig::from_dict(&dict(json!({"weight": "abc"}))).expect_err("invalid weight");
        assert!(
            matches!(error, SenderError::Message(message) if message.contains("invalid literal"))
        );
        assert!(SenderConfig::from_dict(&dict(json!({"tags": 7}))).is_err());
        assert!(SenderConfig::from_dict(&dict(json!({"daily_limit": "x"}))).is_err());
    }

    #[test]
    fn public_view_is_secret_free_and_keeps_null_keys() {
        let config = SenderConfig::from_dict(&dict(json!({
            "id": "s1",
            "name": "Work",
            "provider": "sendgrid",
            "auth_type": "api_key",
            "from_email": "work@example.com",
            "secret": {"api_key": "fake"},
            "tags": ["a", "b"],
        })))
        .expect("config");
        let view = config.public_view();
        let keys: Vec<&String> = view.as_object().expect("object").keys().collect();
        assert_eq!(
            keys,
            [
                "id",
                "name",
                "provider",
                "auth_type",
                "from_email",
                "from_name",
                "weight",
                "daily_limit",
                "enabled",
                "tags",
                "can_receive"
            ]
        );
        assert!(view.get("secret").is_none());
        assert_eq!(view.get("from_name"), Some(&serde_json::Value::Null));
        assert_eq!(view.get("daily_limit"), Some(&serde_json::Value::Null));
        assert_eq!(view.get("weight"), Some(&json!(1)));
    }

    #[test]
    fn registry_caches_by_ttl_and_refresh_forces_reload() {
        let clock = Arc::new(AtomicU64::new(1_000));
        let clock_for_registry = clock.clone();
        let cloud = Arc::new(FakeCloud::default());
        cloud.set_team_senders(Ok(vec![sender_row("a", "Alpha", true)]));
        let registry = SenderRegistry::with_options(
            Some(cloud.clone()),
            60.0,
            Arc::new(move || clock_for_registry.load(Ordering::SeqCst) as f64),
        );

        assert_eq!(registry.list(false).len(), 1);
        assert_eq!(cloud.team_sender_calls(), 1);
        // Still inside the TTL: no second cloud call.
        clock.store(1_030, Ordering::SeqCst);
        assert_eq!(registry.list(false).len(), 1);
        assert_eq!(cloud.team_sender_calls(), 1);
        // TTL expired: reload.
        clock.store(1_061, Ordering::SeqCst);
        cloud.set_team_senders(Ok(vec![
            sender_row("a", "Alpha", true),
            sender_row("b", "Beta", true),
        ]));
        assert_eq!(registry.list(false).len(), 2);
        assert_eq!(cloud.team_sender_calls(), 2);
        registry.refresh();
        assert_eq!(cloud.team_sender_calls(), 3);
    }

    #[test]
    fn registry_keeps_cache_when_cloud_fails_and_filters_disabled() {
        let cloud = Arc::new(FakeCloud::default());
        cloud.set_team_senders(Ok(vec![
            sender_row("a", "Alpha", true),
            sender_row("b", "Beta", false),
        ]));
        let registry = SenderRegistry::with_cloud(cloud.clone());
        assert_eq!(registry.list(false).len(), 1);
        assert_eq!(registry.list(true).len(), 2);

        cloud.set_team_senders(Err(super::CloudError::new("offline")));
        registry.refresh();
        assert_eq!(registry.list(true).len(), 2);
    }

    #[test]
    fn get_matches_id_then_case_insensitive_name() {
        let cloud = Arc::new(FakeCloud::default());
        cloud.set_team_senders(Ok(vec![
            sender_row("ID-1", "Alpha Team", true),
            sender_row("id-2", "Beta", true),
        ]));
        let registry = SenderRegistry::with_cloud(cloud);
        assert_eq!(registry.get("ID-1").expect("by id").name, "Alpha Team");
        assert_eq!(registry.get("  alpha team ").expect("by name").id, "ID-1");
        assert!(registry.get("missing").is_none());
    }

    #[test]
    fn resolve_oauth_token_requires_oauth_and_integration() {
        let cloud = Arc::new(FakeCloud::default());
        cloud.set_team_senders(Ok(vec![json!({
            "id": "g",
            "name": "Gmail",
            "provider": "google",
            "auth_type": "oauth",
            "from_email": "g@example.com",
            "integration_id": "int-1",
        })]));
        cloud.set_credential(
            "int-1",
            Ok(Some(CloudCredential {
                access_token: Some("tok".into()),
            })),
        );
        let registry = SenderRegistry::with_cloud(cloud);
        let sender = registry.get("g").expect("sender");
        assert_eq!(
            registry.resolve_oauth_token(&sender).as_deref(),
            Some("tok")
        );

        let mut api_key_sender = sender.clone();
        api_key_sender.auth_type = "api_key".into();
        assert_eq!(registry.resolve_oauth_token(&api_key_sender), None);

        let mut no_integration = sender.clone();
        no_integration.integration_id = None;
        assert_eq!(registry.resolve_oauth_token(&no_integration), None);
    }
}
