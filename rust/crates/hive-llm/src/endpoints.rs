//! Named OpenAI-compatible endpoints: configuration, names, keys and model lists.
//!
//! Trace: RT-02. Upstream: `framework/llm/endpoints.py`. Reference:
//! `go_hive/go-hive/internal/llm/endpoints.go`.
//!
//! The upstream module performs HTTP itself. The pure core splits that in two:
//! [`parse_models_response`] holds the status/JSON/label/context/sort rules,
//! and [`EndpointClient`] drives them through an injected
//! [`EndpointTransport`]. No network code lives here (RT-03 owns transport).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Map, Value};

use crate::clock::{ClockFn, default_clock};
use crate::error::{LlmError, LlmResult};
use crate::py_repr;

/// The built-in gateway endpoint.
pub const MAGPIE: &str = "magpie";
/// Magpie's default address on this computer.
pub const MAGPIE_API_BASE: &str = "http://127.0.0.1:3425/v1";
/// Keyless endpoints are sent this placeholder so no ambient key leaks in.
pub const NO_KEY: &str = "no-key";
/// Model-list cache lifetime in seconds.
pub const LIST_TTL_S: f64 = 60.0;
/// Model-list fetch timeout in seconds.
pub const LIST_TIMEOUT_S: f64 = 10.0;
/// Probe timeout in seconds.
pub const PROBE_TIMEOUT_S: f64 = 1.0;

/// Fields an endpoint's `/models` may carry a context window in.
pub const CONTEXT_FIELDS: &[&str] = &[
    "context_length",
    "max_model_len",
    "max_context_tokens",
    "context_window",
];
/// Fields it may carry a readable name in.
pub const LABEL_FIELDS: &[&str] = &["magpie_label", "display_name", "name"];

/// One configured endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub name: String,
    pub api_base: String,
    /// Magpie is present without being configured.
    pub builtin: bool,
}

/// Configured endpoints, Magpie first, then `model_endpoints` document order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Endpoints {
    entries: Vec<(String, Endpoint)>,
}

impl Endpoints {
    /// Read `model_endpoints` from a `configuration.json` object.
    ///
    /// Parity: `endpoints.py::endpoints`.
    pub fn from_config(config: &Map<String, Value>) -> Self {
        let mut entries = vec![(
            MAGPIE.to_string(),
            Endpoint {
                name: MAGPIE.to_string(),
                api_base: MAGPIE_API_BASE.to_string(),
                builtin: true,
            },
        )];
        let Some(Value::Object(raw)) = config.get("model_endpoints") else {
            return Self { entries };
        };
        for (name, entry) in raw {
            if !valid_name(name) {
                continue;
            }
            let Value::Object(entry) = entry else {
                continue;
            };
            let Some(base) = entry.get("api_base").and_then(Value::as_str) else {
                continue;
            };
            let base = base.trim();
            if base.is_empty() {
                continue;
            }
            let endpoint = Endpoint {
                name: name.clone(),
                api_base: base.trim_end_matches('/').to_string(),
                builtin: name == MAGPIE,
            };
            if name == MAGPIE {
                // A configured Magpie updates the builtin in place.
                entries[0].1 = endpoint;
            } else {
                entries.push((name.clone(), endpoint));
            }
        }
        Self { entries }
    }

    pub fn get(&self, name: &str) -> Option<&Endpoint> {
        self.entries
            .iter()
            .find(|(entry_name, _)| entry_name == name)
            .map(|(_, endpoint)| endpoint)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Endpoint> {
        self.entries.iter().map(|(_, endpoint)| endpoint)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Lowercase letters, digits, `_` and `-`; 1..=40 characters.
///
/// Parity: `endpoints.py::valid_name` (`^[a-z0-9][a-z0-9_-]{0,39}$`).
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return false;
    }
    let rest: Vec<char> = chars.collect();
    if rest.len() > 39 {
        return false;
    }
    rest.iter()
        .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || *ch == '_' || *ch == '-')
}

/// The credential id an endpoint's key lives under.
pub fn credential_id(name: &str) -> String {
    format!("endpoint_{name}")
}

/// Injected credential lookup (the credential store lands with DATA-10).
pub type CredentialResolver = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The endpoint's key, when a credential store is enabled and has one.
///
/// Parity: `endpoints.py::stored_key` (no key at all, as opposed to an empty
/// one, is treated as absent).
pub fn stored_key_with(
    name: &str,
    credentials_enabled: bool,
    resolver: &CredentialResolver,
) -> Option<String> {
    if !credentials_enabled {
        return None;
    }
    resolver(&credential_id(name)).filter(|key| !key.is_empty())
}

/// The key to send an endpoint: its own, Magpie's placeholder, or `no-key`.
///
/// Parity: `endpoints.py::key_for`.
pub fn key_for_with(
    name: &str,
    credentials_enabled: bool,
    resolver: &CredentialResolver,
) -> String {
    if let Some(key) = stored_key_with(name, credentials_enabled, resolver) {
        return key;
    }
    if name == MAGPIE {
        MAGPIE.to_string()
    } else {
        NO_KEY.to_string()
    }
}

/// `key_for` with the process environment deciding whether the credential
/// store is reachable. The store itself is injected later (DATA-10).
pub fn key_for(name: &str) -> String {
    let enabled = std::env::var("HIVE_CREDENTIAL_KEY")
        .map(|value| !value.is_empty())
        .unwrap_or(false);
    let resolver: CredentialResolver = Arc::new(|_| None);
    key_for_with(name, enabled, &resolver)
}

/// One model entry listed live from `GET {api_base}/models`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndpointModel {
    pub id: String,
    pub label: Option<String>,
    pub max_context_tokens: Option<i64>,
}

impl EndpointModel {
    /// The upstream dictionary shape (`id`, `label`, `max_context_tokens`),
    /// with absent label/context serialized as `null` like the Python dict.
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("id".into(), Value::String(self.id.clone()));
        map.insert(
            "label".into(),
            self.label.clone().map_or(Value::Null, Value::String),
        );
        map.insert(
            "max_context_tokens".into(),
            self.max_context_tokens.map_or(Value::Null, Value::from),
        );
        Value::Object(map)
    }
}

/// A bounded GET response returned by an [`EndpointTransport`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransportResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Transport failure, classified like the Python exception class name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransportError {
    /// `httpx.TimeoutException`.
    Timeout,
    /// `httpx.ConnectError`.
    Connect,
    /// Any other `httpx.HTTPError`.
    Other(String),
}

impl TransportError {
    /// The Python class name appended to `Can't reach ...`.
    pub fn class_name(&self) -> &'static str {
        match self {
            Self::Timeout => "TimeoutException",
            Self::Connect => "ConnectError",
            Self::Other(_) => "HTTPError",
        }
    }
}

/// Outbound GET seam. RT-03 supplies the real HTTP client.
pub trait EndpointTransport: Send + Sync {
    fn get(
        &self,
        url: &str,
        headers: &BTreeMap<String, String>,
        timeout_s: f64,
    ) -> Result<TransportResponse, TransportError>;
}

#[derive(Clone, Debug)]
struct CacheEntry {
    stamp: f64,
    api_base: String,
    models: Vec<EndpointModel>,
}

/// Endpoint configuration plus a TTL cache over an injected transport/clock.
pub struct EndpointClient {
    config: Map<String, Value>,
    transport: Arc<dyn EndpointTransport>,
    clock: ClockFn,
    credentials_enabled: bool,
    resolver: CredentialResolver,
    cache: Mutex<HashMap<String, CacheEntry>>,
}

impl EndpointClient {
    pub fn new(config: Map<String, Value>, transport: Arc<dyn EndpointTransport>) -> Self {
        let credentials_enabled = std::env::var("HIVE_CREDENTIAL_KEY")
            .map(|value| !value.is_empty())
            .unwrap_or(false);
        Self {
            config,
            transport,
            clock: default_clock(),
            credentials_enabled,
            resolver: Arc::new(|_| None),
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Inject a fake/monotonic clock (test seam).
    pub fn with_clock(mut self, clock: ClockFn) -> Self {
        self.clock = clock;
        self
    }

    /// Inject credential-store availability and lookup.
    pub fn with_credentials(
        mut self,
        credentials_enabled: bool,
        resolver: CredentialResolver,
    ) -> Self {
        self.credentials_enabled = credentials_enabled;
        self.resolver = resolver;
        self
    }

    pub fn endpoints(&self) -> Endpoints {
        Endpoints::from_config(&self.config)
    }

    /// The key to send `name`.
    pub fn key_for(&self, name: &str) -> String {
        key_for_with(name, self.credentials_enabled, &self.resolver)
    }

    fn lock_cache(&self) -> MutexGuard<'_, HashMap<String, CacheEntry>> {
        self.cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Its models from `GET {api_base}/models`, cached for [`LIST_TTL_S`].
    ///
    /// Parity: `endpoints.py::list_models`.
    pub fn list_models(&self, name: &str, fresh: bool) -> LlmResult<Vec<EndpointModel>> {
        let endpoints = self.endpoints();
        let endpoint = endpoints
            .get(name)
            .ok_or_else(|| LlmError::endpoint(format!("There's no endpoint {}", py_repr(name))))?;
        if !fresh {
            let cache = self.lock_cache();
            if let Some(entry) = cache.get(name)
                && entry.api_base == endpoint.api_base
                && (self.clock)() - entry.stamp < LIST_TTL_S
            {
                return Ok(entry.models.clone());
            }
        }
        let models = self.fetch(endpoint, LIST_TIMEOUT_S)?;
        let mut cache = self.lock_cache();
        cache.insert(
            name.to_string(),
            CacheEntry {
                stamp: (self.clock)(),
                api_base: endpoint.api_base.clone(),
                models: models.clone(),
            },
        );
        Ok(models)
    }

    /// Whether `name` answers its `/models` within [`PROBE_TIMEOUT_S`].
    ///
    /// Parity: `endpoints.py::probe` (a successful probe warms the cache).
    pub fn probe(&self, name: &str) -> bool {
        let endpoints = self.endpoints();
        let Some(endpoint) = endpoints.get(name) else {
            return false;
        };
        let Ok(models) = self.fetch(endpoint, PROBE_TIMEOUT_S) else {
            return false;
        };
        let mut cache = self.lock_cache();
        cache.insert(
            name.to_string(),
            CacheEntry {
                stamp: (self.clock)(),
                api_base: endpoint.api_base.clone(),
                models,
            },
        );
        true
    }

    /// Drop a cached model list.
    pub fn forget(&self, name: &str) {
        self.lock_cache().remove(name);
    }

    fn fetch(&self, endpoint: &Endpoint, timeout_s: f64) -> LlmResult<Vec<EndpointModel>> {
        let url = format!("{}/models", endpoint.api_base);
        let mut headers = BTreeMap::new();
        headers.insert(
            "Authorization".to_string(),
            format!("Bearer {}", self.key_for(&endpoint.name)),
        );
        let response = self
            .transport
            .get(&url, &headers, timeout_s)
            .map_err(|err| {
                LlmError::endpoint(format!("Can't reach {url}: {}", err.class_name()))
            })?;
        parse_models_response(&url, response.status, &response.body)
    }
}

/// Parse a `/models` response into sorted entries.
///
/// Handles the status codes, `{"data": [...]}` or a bare list, object or bare
/// string entries, the label/context field precedence and the lowercase-id
/// sort from `endpoints.py::_fetch`.
pub fn parse_models_response(url: &str, status: u16, body: &[u8]) -> LlmResult<Vec<EndpointModel>> {
    if status == 401 || status == 403 {
        return Err(LlmError::endpoint(format!(
            "{url} refused the key (HTTP {status})"
        )));
    }
    if status != 200 {
        return Err(LlmError::endpoint(format!("{url} answered HTTP {status}")));
    }
    let payload: Value = serde_json::from_slice(body)
        .map_err(|_| LlmError::endpoint(format!("{url} didn't answer with JSON")))?;
    let items = match &payload {
        Value::Object(object) => object.get("data").unwrap_or(&Value::Null),
        other => other,
    };
    let Value::Array(items) = items else {
        return Err(LlmError::endpoint(format!(
            "{url} didn't answer with a list of models"
        )));
    };

    let empty = Map::new();
    let mut models = Vec::with_capacity(items.len());
    for item in items {
        let (model_id, details) = match item {
            Value::Object(object) => (object.get("id").and_then(Value::as_str), object),
            Value::String(id) => (Some(id.as_str()), &empty),
            _ => (None, &empty),
        };
        let Some(model_id) = model_id.filter(|id| !id.is_empty()) else {
            continue;
        };
        models.push(EndpointModel {
            id: model_id.to_string(),
            label: label_of(details),
            max_context_tokens: context_of(details),
        });
    }
    models.sort_by_key(|model| model.id.to_lowercase());
    Ok(models)
}

/// First non-blank `_LABEL_FIELDS` value, trimmed.
fn label_of(item: &Map<String, Value>) -> Option<String> {
    for field in LABEL_FIELDS {
        if let Some(Value::String(value)) = item.get(*field) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// First positive integer `_CONTEXT_FIELDS` value (booleans and floats excluded).
fn context_of(item: &Map<String, Value>) -> Option<i64> {
    for field in CONTEXT_FIELDS {
        if let Some(Value::Number(number)) = item.get(*field)
            && let Some(value) = number.as_i64()
            && value > 0
        {
            return Some(value);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    fn config(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    fn no_credentials() -> CredentialResolver {
        Arc::new(|_| None)
    }

    #[derive(Default)]
    struct FakeTransport {
        responses: Mutex<VecDeque<Result<TransportResponse, TransportError>>>,
        urls: Mutex<Vec<String>>,
        headers: Mutex<Vec<BTreeMap<String, String>>>,
        hits: AtomicUsize,
    }

    impl FakeTransport {
        fn with_responses(responses: Vec<Result<TransportResponse, TransportError>>) -> Arc<Self> {
            let transport = FakeTransport::default();
            transport.responses.lock().unwrap().extend(responses);
            Arc::new(transport)
        }

        fn ok(body: &str) -> Result<TransportResponse, TransportError> {
            Ok(TransportResponse {
                status: 200,
                body: body.as_bytes().to_vec(),
            })
        }

        fn status(status: u16) -> Result<TransportResponse, TransportError> {
            Ok(TransportResponse {
                status,
                body: Vec::new(),
            })
        }

        fn hits(&self) -> usize {
            self.hits.load(Ordering::SeqCst)
        }

        fn last_url(&self) -> Option<String> {
            self.urls.lock().unwrap().last().cloned()
        }

        fn last_headers(&self) -> Option<BTreeMap<String, String>> {
            self.headers.lock().unwrap().last().cloned()
        }
    }

    impl EndpointTransport for FakeTransport {
        fn get(
            &self,
            url: &str,
            headers: &BTreeMap<String, String>,
            _timeout_s: f64,
        ) -> Result<TransportResponse, TransportError> {
            self.hits.fetch_add(1, Ordering::SeqCst);
            self.urls.lock().unwrap().push(url.to_string());
            self.headers.lock().unwrap().push(headers.clone());
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err(TransportError::Other("no scripted response".into())))
        }
    }

    fn client(config: Map<String, Value>, transport: Arc<FakeTransport>) -> EndpointClient {
        let transport: Arc<dyn EndpointTransport> = transport;
        EndpointClient::new(config, transport)
            .with_clock(Arc::new(|| 100.0))
            .with_credentials(false, no_credentials())
    }

    // Parity-exempt: core/framework/llm/endpoints.py has no dedicated Python test.
    #[test]
    fn valid_endpoint_name() {
        for name in ["magpie", "work", "a", "a_b-c9"] {
            assert!(valid_name(name), "{name}");
        }
        let long = "a".repeat(41);
        for name in ["", "Work", "-bad", "_bad", "has space", long.as_str()] {
            assert!(!valid_name(name), "{name}");
        }
        assert!(!valid_name("é"));
    }

    // Parity-exempt: see `valid_endpoint_name`.
    #[test]
    fn endpoints_always_include_magpie() {
        let endpoints = Endpoints::from_config(&Map::new());
        let magpie = endpoints.get(MAGPIE).unwrap();
        assert_eq!(magpie.api_base, MAGPIE_API_BASE);
        assert!(magpie.builtin);
        assert_eq!(endpoints.len(), 1);
        assert!(!endpoints.is_empty());
    }

    // Parity-exempt: see `valid_endpoint_name`.
    #[test]
    fn endpoints_read_configuration_and_reject_bad_entries() {
        let endpoints = Endpoints::from_config(&config(json!({
            "model_endpoints": {
                "work": {"api_base": "  http://127.0.0.1:8080/v1/  "},
                "Bad": {"api_base": "http://bad.test/v1"},
                "blank": {"api_base": "   "},
                "notbase": {"api_base": 7},
                "notdict": "http://nope.test",
                "localhost": {"api_base": "/"}
            }
        })));
        let work = endpoints.get("work").unwrap();
        assert_eq!(work.api_base, "http://127.0.0.1:8080/v1");
        assert!(!work.builtin);
        assert!(endpoints.get("Bad").is_none());
        assert!(endpoints.get("blank").is_none());
        assert!(endpoints.get("notbase").is_none());
        assert!(endpoints.get("notdict").is_none());
        assert_eq!(endpoints.get("localhost").unwrap().api_base, "");
    }

    // Parity-exempt: see `valid_endpoint_name`.
    #[test]
    fn configured_magpie_stays_builtin_and_replaces_address() {
        let endpoints = Endpoints::from_config(&config(json!({
            "model_endpoints": {"magpie": {"api_base": "http://127.0.0.1:9999/v1/"}}
        })));
        let magpie = endpoints.get(MAGPIE).unwrap();
        assert_eq!(magpie.api_base, "http://127.0.0.1:9999/v1");
        assert!(magpie.builtin);
        assert_eq!(endpoints.len(), 1);
    }

    // Parity-exempt: see `valid_endpoint_name`.
    #[test]
    fn non_object_model_endpoints_fall_back_to_builtins() {
        for value in [
            json!({"model_endpoints": []}),
            json!({"model_endpoints": "x"}),
            json!({}),
        ] {
            let endpoints = Endpoints::from_config(&config(value));
            assert_eq!(endpoints.len(), 1);
            assert!(endpoints.get(MAGPIE).is_some());
        }
    }

    // Parity-exempt: see `valid_endpoint_name`.
    #[test]
    fn credential_id_and_key_for() {
        assert_eq!(credential_id("work"), "endpoint_work");
        assert_eq!(key_for_with(MAGPIE, false, &no_credentials()), "magpie");
        assert_eq!(key_for_with("work", false, &no_credentials()), "no-key");
        assert!(stored_key_with("work", false, &no_credentials()).is_none());

        let resolver: CredentialResolver =
            Arc::new(|id| (id == "endpoint_work").then(|| "sk-123".to_string()));
        assert_eq!(key_for_with("work", true, &resolver), "sk-123");
        let empty: CredentialResolver = Arc::new(|_| Some(String::new()));
        assert_eq!(key_for_with("work", true, &empty), "no-key");
    }

    // Parity-exempt: see `valid_endpoint_name`.
    #[test]
    fn list_models_parses_sorts_and_filters() {
        let body = r#"{"data":[
            {"id":"Zeta","name":" Zeta label ","context_length":128000},
            {"id":"alpha","display_name":"Alpha","max_model_len":4096},
            {"id":"bad","context_length":true},
            {"id":"float","context_length":5.0},
            {"id":"neg","context_window":-1},
            {"id":"strctx","context_window":"7"},
            "bare-model",
            3,
            {"name":"no id"}
        ]}"#;
        let transport = FakeTransport::with_responses(vec![FakeTransport::ok(body)]);
        let client = client(
            config(json!({"model_endpoints": {"work": {"api_base": "http://work.test/v1/"}}})),
            Arc::clone(&transport),
        );
        let models = client.list_models("work", false).unwrap();
        let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "alpha",
                "bad",
                "bare-model",
                "float",
                "neg",
                "strctx",
                "Zeta"
            ]
        );
        let zeta = models.iter().find(|model| model.id == "Zeta").unwrap();
        assert_eq!(
            zeta.to_json(),
            json!({"id": "Zeta", "label": "Zeta label", "max_context_tokens": 128000})
        );
        let alpha = models.iter().find(|model| model.id == "alpha").unwrap();
        assert_eq!(
            alpha.to_json(),
            json!({"id": "alpha", "label": "Alpha", "max_context_tokens": 4096})
        );
        for id in ["bad", "float", "neg", "strctx", "bare-model"] {
            let model = models.iter().find(|model| model.id == id).unwrap();
            assert_eq!(
                model.to_json(),
                json!({"id": id, "label": null, "max_context_tokens": null})
            );
        }
        assert_eq!(transport.hits(), 1);
        assert_eq!(
            transport.last_url().as_deref(),
            Some("http://work.test/v1/models")
        );
        assert_eq!(
            transport.last_headers().unwrap()["Authorization"],
            "Bearer no-key"
        );
    }

    // Parity-exempt: see `valid_endpoint_name`.
    #[test]
    fn list_models_accepts_a_bare_list() {
        let transport =
            FakeTransport::with_responses(vec![FakeTransport::ok(r#"[{"id":"b"},{"id":"a"}]"#)]);
        let client = client(
            config(json!({"model_endpoints": {"barelist": {"api_base": "http://x.test/v1"}}})),
            transport,
        );
        let models = client.list_models("barelist", false).unwrap();
        let ids: Vec<&str> = models.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(ids, ["a", "b"]);
    }

    // Parity-exempt: see `valid_endpoint_name`.
    #[test]
    fn list_models_error_messages() {
        let cases = [
            (FakeTransport::status(401), "refused the key (HTTP 401)"),
            (FakeTransport::status(403), "refused the key (HTTP 403)"),
            (FakeTransport::status(500), "answered HTTP 500"),
            (FakeTransport::ok("not json"), "didn't answer with JSON"),
            (
                FakeTransport::ok(r#"{"data":5}"#),
                "didn't answer with a list of models",
            ),
            (
                FakeTransport::ok("5"),
                "didn't answer with a list of models",
            ),
        ];
        for (response, needle) in cases {
            let transport = FakeTransport::with_responses(vec![response]);
            let client = client(
                config(json!({"model_endpoints": {"ep": {"api_base": "http://ep.test/v1"}}})),
                transport,
            );
            let err = client.list_models("ep", false).unwrap_err();
            assert!(err.to_string().contains(needle), "{err}");
        }
    }

    // Parity-exempt: see `valid_endpoint_name`.
    #[test]
    fn unknown_endpoint_message_matches_python_repr() {
        let transport = FakeTransport::with_responses(Vec::new());
        let client = client(Map::new(), transport);
        let err = client.list_models("nope", false).unwrap_err();
        assert_eq!(err.to_string(), "There's no endpoint 'nope'");
    }

    // Parity-exempt: see `valid_endpoint_name`.
    #[test]
    fn unreachable_endpoint_names_python_error_class() {
        let cases = [
            (TransportError::Connect, "ConnectError"),
            (TransportError::Timeout, "TimeoutException"),
            (TransportError::Other("boom".into()), "HTTPError"),
        ];
        for (error, class) in cases {
            let transport = FakeTransport::with_responses(vec![Err(error)]);
            let client = client(
                config(
                    json!({"model_endpoints": {"unreachable": {"api_base": "http://127.0.0.1:1/v1"}}}),
                ),
                transport,
            );
            let err = client.list_models("unreachable", true).unwrap_err();
            assert_eq!(
                err.to_string(),
                format!("Can't reach http://127.0.0.1:1/v1/models: {class}")
            );
        }
    }

    // Parity-exempt: see `valid_endpoint_name`.
    #[test]
    fn list_models_cache_fresh_forget_and_ttl() {
        let now = Arc::new(AtomicU64::new(1000));
        let clock_now = Arc::clone(&now);
        let clock: ClockFn = Arc::new(move || clock_now.load(Ordering::SeqCst) as f64);
        let transport = FakeTransport::with_responses(vec![
            FakeTransport::ok(r#"[{"id":"one"}]"#),
            FakeTransport::ok(r#"[{"id":"one"}]"#),
            FakeTransport::ok(r#"[{"id":"one"}]"#),
        ]);
        let dyn_transport: Arc<dyn EndpointTransport> = transport.clone();
        let client = EndpointClient::new(
            config(json!({"model_endpoints": {"cachetest": {"api_base": "http://cache.test/v1"}}})),
            dyn_transport,
        )
        .with_clock(clock)
        .with_credentials(false, no_credentials());

        client.list_models("cachetest", false).unwrap();
        client.list_models("cachetest", false).unwrap();
        assert_eq!(transport.hits(), 1);

        now.store(1059, Ordering::SeqCst);
        client.list_models("cachetest", false).unwrap();
        assert_eq!(transport.hits(), 1);

        now.store(1060, Ordering::SeqCst);
        client.list_models("cachetest", false).unwrap();
        assert_eq!(transport.hits(), 2);

        client.list_models("cachetest", true).unwrap();
        assert_eq!(transport.hits(), 3);

        client.forget("cachetest");
        // No scripted response left: a cached read would succeed, so this
        // proves `forget` really dropped the entry.
        assert!(client.list_models("cachetest", false).is_err());
    }

    // Parity-exempt: see `valid_endpoint_name`.
    #[test]
    fn probe_reports_reachability_and_warms_cache() {
        let transport = FakeTransport::with_responses(vec![
            FakeTransport::ok(r#"[{"id":"one"}]"#),
            FakeTransport::status(401),
        ]);
        let client = client(
            config(json!({
                "model_endpoints": {
                    "probeok": {"api_base": "http://ok.test/v1"},
                    "probebad": {"api_base": "http://bad.test/v1"}
                }
            })),
            Arc::clone(&transport),
        );
        assert!(client.probe("probeok"));
        client.list_models("probeok", false).unwrap();
        assert_eq!(transport.hits(), 1, "probe should warm the cache");
        assert!(!client.probe("probebad"));
        assert!(!client.probe("missing"));
    }
}
