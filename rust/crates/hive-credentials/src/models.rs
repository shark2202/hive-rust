//! Credential data models.
//!
//! Trace: DATA-09. Parity: `framework/credentials/models.py`. Keys keep
//! insertion order (`IndexMap`, like a Python dict), unknown fields survive a
//! round trip (`extra`, like pydantic `extra="allow"`), and timestamps use
//! Python's `datetime.isoformat()` shape on the wire.

use chrono::{DateTime, NaiveDateTime, SecondsFormat, Utc};
use indexmap::IndexMap;
use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Map, Value};

/// Current UTC time (`models.py::_utc_now`).
pub fn utc_now() -> DateTime<Utc> {
    Utc::now()
}

/// Python `datetime.isoformat()` string (microseconds only when non-zero,
/// `+00:00` offset instead of `Z`).
pub fn format_py_datetime(value: &DateTime<Utc>) -> String {
    if value.timestamp_subsec_nanos() == 0 {
        value.to_rfc3339_opts(SecondsFormat::Secs, false)
    } else {
        value.to_rfc3339_opts(SecondsFormat::Micros, false)
    }
}

/// Parse the RFC3339 forms pydantic accepts; a naive timestamp is UTC.
pub fn parse_py_datetime(text: &str) -> Option<DateTime<Utc>> {
    if let Ok(parsed) = DateTime::parse_from_rfc3339(text) {
        return Some(parsed.with_timezone(&Utc));
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(text, format) {
            return Some(naive.and_utc());
        }
    }
    None
}

/// Serde adapter for a required UTC datetime.
pub mod py_datetime {
    use super::*;

    pub fn serialize<S: Serializer>(
        value: &DateTime<Utc>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&format_py_datetime(value))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<DateTime<Utc>, D::Error> {
        let text = String::deserialize(deserializer)?;
        parse_py_datetime(&text)
            .ok_or_else(|| de::Error::custom(format!("invalid datetime {text:?}")))
    }
}

/// Serde adapter for an optional UTC datetime.
pub mod opt_py_datetime {
    use super::*;

    pub fn serialize<S: Serializer>(
        value: &Option<DateTime<Utc>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match value {
            Some(value) => serializer.serialize_str(&format_py_datetime(value)),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<DateTime<Utc>>, D::Error> {
        let text = Option::<String>::deserialize(deserializer)?;
        match text {
            Some(text) => parse_py_datetime(&text)
                .map(Some)
                .ok_or_else(|| de::Error::custom(format!("invalid datetime {text:?}"))),
            None => Ok(None),
        }
    }
}

/// A secret value. Serializes as a plain string for storage, but `Debug`
/// never prints it (`SecretStr` behaviour).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Reveal the value (upstream `get_secret_value`).
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for SecretString {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SecretString(**********)")
    }
}

impl std::fmt::Display for SecretString {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("**********")
    }
}

impl From<&str> for SecretString {
    fn from(value: &str) -> Self {
        Self(value.to_string())
    }
}

impl From<String> for SecretString {
    fn from(value: String) -> Self {
        Self(value)
    }
}

/// `models.py::CredentialType`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CredentialType {
    #[default]
    #[serde(rename = "api_key")]
    ApiKey,
    #[serde(rename = "oauth2")]
    OAuth2,
    #[serde(rename = "basic_auth")]
    BasicAuth,
    #[serde(rename = "bearer_token")]
    BearerToken,
    #[serde(rename = "custom")]
    Custom,
}

impl CredentialType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ApiKey => "api_key",
            Self::OAuth2 => "oauth2",
            Self::BasicAuth => "basic_auth",
            Self::BearerToken => "bearer_token",
            Self::Custom => "custom",
        }
    }
}

impl std::fmt::Display for CredentialType {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// `models.py::CredentialKey`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CredentialKey {
    #[serde(default)]
    pub name: String,
    pub value: SecretString,
    #[serde(default, with = "opt_py_datetime")]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub metadata: Map<String, Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl CredentialKey {
    pub fn new(name: impl Into<String>, value: impl Into<SecretString>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            expires_at: None,
            metadata: Map::new(),
            extra: Map::new(),
        }
    }

    /// `is_expired` property.
    pub fn is_expired(&self) -> bool {
        match self.expires_at {
            Some(expires_at) => Utc::now() >= expires_at,
            None => false,
        }
    }

    /// `get_secret_value()`.
    pub fn get_secret_value(&self) -> &str {
        self.value.expose()
    }
}

/// Ordered key map (`dict[str, CredentialKey]`). Names are the JSON object
/// keys; an entry whose embedded `name` is missing inherits the object key,
/// which is what Go's `KeyMap.UnmarshalJSON` does for Aden-written files.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CredentialKeys(pub IndexMap<String, CredentialKey>);

impl CredentialKeys {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, name: &str) -> Option<&CredentialKey> {
        self.0.get(name)
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut CredentialKey> {
        self.0.get_mut(name)
    }

    pub fn contains_key(&self, name: &str) -> bool {
        self.0.contains_key(name)
    }

    pub fn insert(&mut self, name: impl Into<String>, key: CredentialKey) -> Option<CredentialKey> {
        self.0.insert(name.into(), key)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn names(&self) -> impl Iterator<Item = &String> {
        self.0.keys()
    }

    pub fn values(&self) -> impl Iterator<Item = &CredentialKey> {
        self.0.values()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &CredentialKey)> {
        self.0.iter()
    }

    pub fn first(&self) -> Option<(&String, &CredentialKey)> {
        self.0.iter().next()
    }
}

impl Serialize for CredentialKeys {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for CredentialKeys {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut map = IndexMap::<String, CredentialKey>::deserialize(deserializer)?;
        for (name, key) in &mut map {
            if key.name.is_empty() {
                key.name.clone_from(name);
            }
        }
        Ok(Self(map))
    }
}

/// `models.py::CredentialIdentity`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialIdentity {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_id: Option<String>,
}

fn first_non_empty(values: [Option<&String>; 4]) -> Option<&str> {
    values
        .into_iter()
        .flatten()
        .map(String::as_str)
        .find(|value| !value.is_empty())
}

impl CredentialIdentity {
    /// Best human-readable identifier (`label` property).
    pub fn label(&self) -> &str {
        first_non_empty([
            self.email.as_ref(),
            self.username.as_ref(),
            self.workspace.as_ref(),
            self.account_id.as_ref(),
        ])
        .unwrap_or("unknown")
    }

    /// Whether any identity field is populated (empty strings are falsy).
    pub fn is_known(&self) -> bool {
        first_non_empty([
            self.email.as_ref(),
            self.username.as_ref(),
            self.workspace.as_ref(),
            self.account_id.as_ref(),
        ])
        .is_some()
    }

    /// `to_dict()`: only non-None fields, in model order.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut out = Map::new();
        for (name, value) in [
            ("email", &self.email),
            ("username", &self.username),
            ("workspace", &self.workspace),
            ("account_id", &self.account_id),
        ] {
            if let Some(value) = value {
                out.insert(name.to_string(), Value::String(value.clone()));
            }
        }
        out
    }
}

/// `models.py::CredentialObject`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CredentialObject {
    pub id: String,
    #[serde(default)]
    pub credential_type: CredentialType,
    #[serde(default)]
    pub keys: CredentialKeys,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default, with = "opt_py_datetime")]
    pub last_refreshed: Option<DateTime<Utc>>,
    #[serde(default)]
    pub auto_refresh: bool,
    #[serde(default, with = "opt_py_datetime")]
    pub last_used: Option<DateTime<Utc>>,
    #[serde(default)]
    pub use_count: i64,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default = "utc_now", with = "py_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(default = "utc_now", with = "py_datetime")]
    pub updated_at: DateTime<Utc>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl CredentialObject {
    pub fn new(id: impl Into<String>) -> Self {
        let now = utc_now();
        Self {
            id: id.into(),
            credential_type: CredentialType::ApiKey,
            keys: CredentialKeys::new(),
            provider_id: None,
            last_refreshed: None,
            auto_refresh: false,
            last_used: None,
            use_count: 0,
            description: String::new(),
            tags: Vec::new(),
            created_at: now,
            updated_at: now,
            extra: Map::new(),
        }
    }

    /// `get_key`.
    pub fn get_key(&self, key_name: &str) -> Option<&str> {
        self.keys.get(key_name).map(CredentialKey::get_secret_value)
    }

    /// `set_key`: replaces the key and bumps `updated_at`.
    pub fn set_key(
        &mut self,
        key_name: impl Into<String>,
        value: impl Into<SecretString>,
        expires_at: Option<DateTime<Utc>>,
        metadata: Option<Map<String, Value>>,
    ) {
        let name = key_name.into();
        let key = CredentialKey {
            name: name.clone(),
            value: value.into(),
            expires_at,
            metadata: metadata.unwrap_or_default(),
            extra: Map::new(),
        };
        self.keys.insert(name, key);
        self.updated_at = utc_now();
    }

    pub fn has_key(&self, key_name: &str) -> bool {
        self.keys.contains_key(key_name)
    }

    /// `needs_refresh`: any key expired.
    pub fn needs_refresh(&self) -> bool {
        self.keys.values().any(CredentialKey::is_expired)
    }

    /// `is_valid`: at least one key, not all expired.
    pub fn is_valid(&self) -> bool {
        if self.keys.is_empty() {
            return false;
        }
        self.keys.values().any(|key| !key.is_expired())
    }

    /// `record_usage`.
    pub fn record_usage(&mut self) {
        self.last_used = Some(utc_now());
        self.use_count += 1;
    }

    /// Default key priority: `value` > `api_key` > `access_token` > first.
    pub fn get_default_key(&self) -> Option<&str> {
        for name in ["value", "api_key", "access_token"] {
            if let Some(key) = self.keys.get(name) {
                return Some(key.get_secret_value());
            }
        }
        self.keys.first().map(|(_, key)| key.get_secret_value())
    }

    /// `identity` property from `_identity_*` keys.
    pub fn identity(&self) -> CredentialIdentity {
        let mut identity = CredentialIdentity::default();
        for (name, key) in self.keys.iter() {
            let Some(field) = name.strip_prefix("_identity_") else {
                continue;
            };
            let value = key.get_secret_value().to_string();
            match field {
                "email" => identity.email = Some(value),
                "username" => identity.username = Some(value),
                "workspace" => identity.workspace = Some(value),
                "account_id" => identity.account_id = Some(value),
                _ => {}
            }
        }
        identity
    }

    /// `provider_type`: the `_integration_type` vault key.
    pub fn provider_type(&self) -> Option<&str> {
        self.keys
            .get("_integration_type")
            .map(CredentialKey::get_secret_value)
    }

    /// `alias`: the `_alias` vault key.
    pub fn alias(&self) -> Option<&str> {
        self.keys.get("_alias").map(CredentialKey::get_secret_value)
    }

    /// `set_identity(**fields)`: persists non-empty fields as `_identity_*`.
    pub fn set_identity<I, S, T>(&mut self, fields: I)
    where
        I: IntoIterator<Item = (S, T)>,
        S: Into<String>,
        T: Into<String>,
    {
        for (field, value) in fields {
            let value = value.into();
            if !value.is_empty() {
                let key_name = format!("_identity_{}", field.into());
                self.set_key(key_name, value, None, None);
            }
        }
    }
}

/// `models.py::CredentialUsageSpec`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CredentialUsageSpec {
    pub credential_id: String,
    #[serde(default)]
    pub required_keys: Vec<String>,
    #[serde(default)]
    pub headers: IndexMap<String, String>,
    #[serde(default)]
    pub query_params: IndexMap<String, String>,
    #[serde(default)]
    pub body_fields: IndexMap<String, String>,
    #[serde(default = "default_true")]
    pub required: bool,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub help_url: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn default_true() -> bool {
    true
}

impl CredentialUsageSpec {
    pub fn new(credential_id: impl Into<String>) -> Self {
        Self {
            credential_id: credential_id.into(),
            required_keys: Vec::new(),
            headers: IndexMap::new(),
            query_params: IndexMap::new(),
            body_fields: IndexMap::new(),
            required: true,
            description: String::new(),
            help_url: String::new(),
            extra: Map::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn past() -> DateTime<Utc> {
        Utc::now() - chrono::Duration::hours(1)
    }

    fn future() -> DateTime<Utc> {
        Utc::now() + chrono::Duration::hours(1)
    }

    // Parity: core/framework/credentials/tests/test_credential_store.py::TestCredentialKey
    #[test]
    fn credential_key_basics_and_expiry() {
        let key = CredentialKey::new("api_key", "test-value");
        assert_eq!(key.name, "api_key");
        assert_eq!(key.get_secret_value(), "test-value");
        assert!(key.expires_at.is_none());
        assert!(!key.is_expired());

        let mut with_future = key.clone();
        with_future.expires_at = Some(future());
        assert!(!with_future.is_expired());

        let mut with_past = key.clone();
        with_past.expires_at = Some(past());
        assert!(with_past.is_expired());

        let mut metadata = Map::new();
        metadata.insert("client_id".into(), json!("abc"));
        let key = CredentialKey {
            metadata,
            ..CredentialKey::new("token", "xxx")
        };
        assert_eq!(key.metadata["client_id"], json!("abc"));
    }

    // Parity: core/framework/credentials/tests/test_credential_store.py::TestCredentialObject::test_create_simple_credential,
    // ::test_create_multi_key_credential, ::test_set_key
    #[test]
    fn credential_object_keys_and_set_key() {
        let mut credential = CredentialObject::new("brave_search");
        credential.set_key("api_key", "test-key", None, None);
        assert_eq!(credential.get_key("api_key"), Some("test-key"));
        assert!(credential.updated_at >= credential.created_at);

        let mut multi = CredentialObject::new("github_oauth");
        multi.credential_type = CredentialType::OAuth2;
        multi.set_key("access_token", "ghp_xxx", None, None);
        multi.set_key("refresh_token", "ghr_xxx", None, None);
        assert_eq!(multi.get_key("access_token"), Some("ghp_xxx"));
        assert_eq!(multi.get_key("refresh_token"), Some("ghr_xxx"));
        assert_eq!(multi.get_key("nonexistent"), None);

        let expiry = future();
        multi.set_key("token", "xxx", Some(expiry), None);
        assert_eq!(
            multi.keys.get("token").and_then(|k| k.expires_at),
            Some(expiry)
        );
    }

    // Parity: core/framework/credentials/tests/test_credential_store.py::TestCredentialObject::test_needs_refresh,
    // ::test_get_default_key, ::test_record_usage
    #[test]
    fn credential_object_lifecycle() {
        let mut expired = CredentialObject::new("test");
        expired.set_key("token", "xxx", Some(past()), None);
        assert!(expired.needs_refresh());
        assert!(!expired.is_valid());

        let mut api_key = CredentialObject::new("test");
        api_key.set_key("api_key", "key-value", None, None);
        assert_eq!(api_key.get_default_key(), Some("key-value"));

        let mut access = CredentialObject::new("test");
        access.set_key("access_token", "token-value", None, None);
        assert_eq!(access.get_default_key(), Some("token-value"));

        let mut by_value = CredentialObject::new("test");
        by_value.set_key("api_key", "second", None, None);
        by_value.set_key("value", "first", None, None);
        assert_eq!(by_value.get_default_key(), Some("first"));

        let mut by_first = CredentialObject::new("test");
        by_first.set_key("custom_a", "a", None, None);
        by_first.set_key("custom_b", "b", None, None);
        assert_eq!(by_first.get_default_key(), Some("a"));

        let empty = CredentialObject::new("test");
        assert_eq!(empty.get_default_key(), None);

        let mut usage = CredentialObject::new("test");
        assert_eq!(usage.use_count, 0);
        assert!(usage.last_used.is_none());
        usage.record_usage();
        assert_eq!(usage.use_count, 1);
        assert!(usage.last_used.is_some());
    }

    // Parity: core/framework/credentials/tests/test_credential_store.py::TestCredentialUsageSpec
    #[test]
    fn usage_spec_defaults() {
        let spec = CredentialUsageSpec::new("brave_search");
        assert!(spec.required);
        assert!(spec.required_keys.is_empty());

        let mut spec = CredentialUsageSpec::new("brave_search");
        spec.required_keys.push("api_key".into());
        spec.headers
            .insert("X-Subscription-Token".into(), "{{api_key}}".into());
        assert_eq!(spec.headers["X-Subscription-Token"], "{{api_key}}");
    }

    // Parity-exempt: Python exposes identity/alias/set_identity without a unit test.
    #[test]
    fn identity_markers_and_aliases() {
        let mut credential = CredentialObject::new("google");
        credential.set_key("_integration_type", "google", None, None);
        credential.set_key("_alias", "work", None, None);
        credential.set_identity([("email", "dev@example.com"), ("username", "")]);

        assert_eq!(credential.provider_type(), Some("google"));
        assert_eq!(credential.alias(), Some("work"));
        let identity = credential.identity();
        assert_eq!(identity.label(), "dev@example.com");
        assert!(identity.is_known());
        let dict = identity.to_dict();
        assert_eq!(dict["email"], json!("dev@example.com"));
        assert_eq!(dict.len(), 1);
        assert!(!credential.has_key("_identity_username"));
    }

    // Parity-exempt: JSON key order/preservation is Rust-specific; Python dicts
    // already preserve insertion order.
    #[test]
    fn json_roundtrip_preserves_key_order_and_unknown_fields() {
        let mut credential = CredentialObject::new("ordered");
        credential.credential_type = CredentialType::Custom;
        credential.set_key("first", "1", None, None);
        credential.set_key("second", "2", None, None);
        credential.set_key("third", "3", None, None);
        credential.set_key("second", "2b", None, None);
        credential
            .extra
            .insert("future_field".into(), json!({"nested": [1, 2]}));

        let data = serde_json::to_string(&credential).unwrap();
        let decoded: CredentialObject = serde_json::from_str(&data).unwrap();
        let names: Vec<&String> = decoded.keys.names().collect();
        assert_eq!(names, ["first", "second", "third"]);
        assert_eq!(decoded.get_default_key(), Some("1"));
        assert_eq!(decoded.get_key("second"), Some("2b"));
        assert_eq!(decoded.extra["future_field"], json!({"nested": [1, 2]}));
        assert!(data.contains("\"credential_type\":\"custom\""));
    }

    // Parity: models.py::SecretStr redaction (repr hides the value).
    #[test]
    fn secret_string_redacts_debug_but_serializes_plaintext() {
        let secret = SecretString::new("hunter2");
        assert!(!format!("{secret:?}").contains("hunter2"));
        assert!(!format!("{secret}").contains("hunter2"));
        assert_eq!(serde_json::to_string(&secret).unwrap(), "\"hunter2\"");
        assert_eq!(secret.expose(), "hunter2");
    }

    // Parity-exempt: Python's pydantic accepts naive datetimes; the wire form
    // produced by upstream is offset-aware and is what we lock here.
    #[test]
    fn datetime_wire_format_matches_python_isoformat() {
        let value = parse_py_datetime("2026-11-29T12:34:56.123456+00:00").unwrap();
        assert_eq!(
            format_py_datetime(&value),
            "2026-11-29T12:34:56.123456+00:00"
        );
        let whole = parse_py_datetime("2026-11-29T12:34:56+00:00").unwrap();
        assert_eq!(format_py_datetime(&whole), "2026-11-29T12:34:56+00:00");
        let naive = parse_py_datetime("2026-11-29T12:34:56").unwrap();
        assert_eq!(format_py_datetime(&naive), "2026-11-29T12:34:56+00:00");
    }

    // Parity: models.py key vault from files written without an embedded name
    // (Go KeyMap.UnmarshalJSON keeps the object key).
    #[test]
    fn missing_embedded_key_name_inherits_object_key() {
        let json = r#"{"id":"cred","keys":{"api_key":{"value":"v"}}}"#;
        let decoded: CredentialObject = serde_json::from_str(json).unwrap();
        assert_eq!(decoded.get_key("api_key"), Some("v"));
        assert_eq!(decoded.keys.get("api_key").unwrap().name, "api_key");
    }

    // Parity: models.py CredentialIdentity.label falls back to "unknown" and
    // treats empty strings as absent.
    #[test]
    fn identity_label_non_ascii_and_empty() {
        let identity = CredentialIdentity {
            email: Some(String::new()),
            username: Some("用户".into()),
            ..CredentialIdentity::default()
        };
        assert_eq!(identity.label(), "用户");
        assert!(identity.is_known());
        assert_eq!(CredentialIdentity::default().label(), "unknown");
        assert!(!CredentialIdentity::default().is_known());
    }
}
