//! Shared state for the configuration/credentials/models route group.
//!
//! Trace: SRV-05/SRV-07. Parity: `framework/server/app.py` (`credential_store`,
//! `manager`, `started_at`, `janitor_running`) plus the module-level helpers
//! the route modules call.
//!
//! # Design
//!
//! [`GroupState`] is cheap to clone (one `Arc`). Everything that needs a live
//! runtime — session hot-swap, queen profiles, the adaptive-budget apply,
//! Sentinel listener refresh, the janitor safety snapshot, key/HTTP checks —
//! enters through [`RuntimeHooks`]. The defaults are deliberately inert and
//! every route that cannot do its job answers with the explicit upstream
//! failure instead of a fabricated success (R-021).
//!
//! Secrets never leave through logs or errors: token lookups return the value
//! only to the caller that needs it, and error text passes through
//! [`py::redact`](crate::py::redact) before a response is built.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use hive_conf::retention::RetentionConfig;
use hive_credentials::CredentialStore;
use hive_credentials::catalog::NamedSpec;
use hive_credentials::key_storage::{EnvVars, KeyStorage};
use hive_credentials::storage::{
    CredentialStorage, EncryptedFileStorage, EnvSource, EnvVarStorage,
};
use hive_foundation::observability::RecentLogs;
use hive_llm::endpoints::{EndpointClient, EndpointTransport, TransportError, TransportResponse};
use hive_llm::key_check::ValidateResult;
use hive_maintenance::SafetyContext;
use hive_sentinel::{HttpNotifier, HttpRequest, HttpResponse, HttpTransport};
use serde_json::{Map, Value};

use crate::py;

/// Process environment name for the Fernet key (upstream
/// `HIVE_CREDENTIAL_KEY`).
pub const CREDENTIAL_KEY_ENV: &str = "HIVE_CREDENTIAL_KEY";
/// Credential id used by the Aden API key special case.
pub const ADEN_CREDENTIAL_ID: &str = "aden_api_key";

/// Environment variable per provider, in the upstream order (which is also
/// `connected_providers` order).
///
/// Parity: `framework/server/routes_config.py::PROVIDER_ENV_VARS`.
pub const PROVIDER_ENV_VARS: &[(&str, &str)] = &[
    ("anthropic", "ANTHROPIC_API_KEY"),
    ("openai", "OPENAI_API_KEY"),
    ("gemini", "GEMINI_API_KEY"),
    ("google", "GOOGLE_API_KEY"),
    ("minimax", "MINIMAX_API_KEY"),
    ("groq", "GROQ_API_KEY"),
    ("cerebras", "CEREBRAS_API_KEY"),
    ("openrouter", "OPENROUTER_API_KEY"),
    ("mistral", "MISTRAL_API_KEY"),
    ("together", "TOGETHER_API_KEY"),
    ("together_ai", "TOGETHER_API_KEY"),
    ("deepseek", "DEEPSEEK_API_KEY"),
    ("kimi", "KIMI_API_KEY"),
    ("hive", "HIVE_API_KEY"),
];

/// Provider → credential-store id.
///
/// Parity: `framework/config.py::_PROVIDER_CRED_MAP`.
pub const PROVIDER_CRED_MAP: &[(&str, &str)] = &[
    ("anthropic", "anthropic"),
    ("openai", "openai"),
    ("gemini", "gemini"),
    ("google", "gemini"),
    ("minimax", "minimax"),
    ("groq", "groq"),
    ("cerebras", "cerebras"),
    ("openrouter", "openrouter"),
    ("mistral", "mistral"),
    ("together", "together"),
    ("together_ai", "together"),
    ("deepseek", "deepseek"),
    ("kimi", "kimi"),
    ("hive", "hive"),
];

/// The env var for a provider, if the table names one.
pub fn provider_env_var(provider: &str) -> Option<&'static str> {
    let lower = provider.to_lowercase();
    PROVIDER_ENV_VARS
        .iter()
        .find(|(name, _)| *name == lower)
        .map(|(_, env)| *env)
}

/// The credential id for a provider, if the table names one.
pub fn provider_credential_id(provider: &str) -> Option<&'static str> {
    let lower = provider.to_lowercase();
    PROVIDER_CRED_MAP
        .iter()
        .find(|(name, _)| *name == lower)
        .map(|(_, id)| *id)
}

/// An env overlay: process values plus in-process writes/suppressions.
///
/// Rust 2024 makes `std::env::set_var`/`remove_var` unsafe (`unsafe_code` is
/// forbidden here), so credential deletes and `sync_email_senders_env` record
/// their effect here. Reads (key resolution, feature flags) consult the overlay
/// first, preserving the observable ordering upstream's `os.environ` gives the
/// server process.
#[derive(Debug, Default)]
pub struct EnvLayer {
    values: Mutex<BTreeMap<String, String>>,
    suppressed: Mutex<BTreeSet<String>>,
    read_process: bool,
}

impl EnvLayer {
    /// Process environment plus overlays (production).
    pub fn process() -> Self {
        Self {
            values: Mutex::new(BTreeMap::new()),
            suppressed: Mutex::new(BTreeSet::new()),
            read_process: true,
        }
    }

    /// Overlay-only (tests); the process environment is never consulted.
    pub fn empty() -> Self {
        Self::default()
    }

    fn values(&self) -> MutexGuard<'_, BTreeMap<String, String>> {
        self.values
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn suppressed(&self) -> MutexGuard<'_, BTreeSet<String>> {
        self.suppressed
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// `os.environ.get(name)` over the overlay.
    pub fn get(&self, name: &str) -> Option<String> {
        if let Some(value) = self.values().get(name) {
            return Some(value.clone());
        }
        if self.suppressed().contains(name) {
            return None;
        }
        if self.read_process {
            std::env::var(name).ok()
        } else {
            None
        }
    }

    /// `os.environ[name] = value`.
    pub fn set(&self, name: impl Into<String>, value: impl Into<String>) {
        let name = name.into();
        self.suppressed().remove(&name);
        self.values().insert(name, value.into());
    }

    /// `os.environ.pop(name)`: returns whether it was present.
    pub fn remove(&self, name: &str) -> bool {
        let removed = self.values().remove(name).is_some();
        let process = self.read_process && std::env::var_os(name).is_some();
        self.suppressed().insert(name.to_string());
        removed || process
    }
}

impl EnvSource for EnvLayer {
    fn get(&self, name: &str) -> Option<String> {
        EnvLayer::get(self, name)
    }
}

impl hive_ratelimit::Env for EnvLayer {
    fn get(&self, name: &str) -> Option<String> {
        EnvLayer::get(self, name)
    }
}

/// A live-runtime seam. All defaults are inert: routes answer explicitly when
/// a capability is absent.
#[async_trait]
pub trait RuntimeHooks: Send + Sync {
    /// Reconfigure every running session onto `full_model`; returns the count.
    ///
    /// Parity: `framework/server/routes_config.py::_hot_swap_sessions`.
    fn hot_swap_sessions(
        &self,
        _full_model: &str,
        _api_key: Option<&str>,
        _api_base: Option<&str>,
        _extra_body: Option<&Value>,
    ) -> usize {
        0
    }

    /// Switch one queen's running sessions to her own section (or the main
    /// section when `section` is `None`). Returns the count.
    fn apply_queen_model(&self, _queen_id: &str, _section: Option<&Map<String, Value>>) -> usize {
        0
    }

    /// Whether a queen profile exists (the Models page's `queen:<id>` slot).
    fn queen_exists(&self, _queen_id: &str) -> bool {
        false
    }

    /// A queen profile's display name, when it defines one.
    fn queen_name(&self, _queen_id: &str) -> Option<String> {
        None
    }

    /// Re-evaluate Sentinel inbound listeners after a config save.
    fn refresh_sentinel_listeners(&self) {}

    /// Hot-apply the adaptive tool-budget flag; returns colonies flipped.
    fn apply_adaptive_tool_budget(&self, _enabled: bool) -> i64 {
        0
    }

    /// Publish `HIVE_EMAIL_SENDERS` for subsequently spawned MCP servers.
    fn sync_email_senders_env(&self, _enabled: bool) {}

    /// Publish the credential connect/disconnect SSE events.
    fn publish_credential_event(
        &self,
        _connected: bool,
        _credential_id: &str,
        _provider: Option<&str>,
    ) {
    }

    /// Loader-based subscription detection (Claude Code, Codex, Antigravity).
    /// `None` keeps the environment-only default.
    fn detected_subscriptions(&self) -> Option<Vec<String>> {
        None
    }

    /// A subscription's token. `None` falls back to the environment table.
    fn subscription_token(&self, _subscription_id: &str) -> Option<String> {
        None
    }

    /// Process start timestamp (seconds), the janitor's tier-1 cutoff.
    fn process_start_ts(&self) -> Option<u64> {
        None
    }

    /// Snapshot the live sessions for a safe in-app janitor pass. `None` means
    /// no session manager is wired, so a destructive pass refuses to run.
    fn janitor_safety(&self, _cfg: &RetentionConfig) -> Option<SafetyContext> {
        None
    }

    /// Validate a provider key. `None` means the check is unavailable (the
    /// upstream result is `valid: null`, never a fabricated success).
    async fn validate_key(
        &self,
        _provider: &str,
        _api_key: &str,
        _api_base: Option<&str>,
        _model: Option<&str>,
    ) -> Option<ValidateResult> {
        None
    }

    /// The connected-accounts snapshot the Integrations/debug pages read.
    /// `None` yields `{}`, exactly like upstream's best-effort collector.
    fn accounts_by_provider(&self) -> Option<Map<String, Value>> {
        None
    }

    /// Mirror the user profile into global memory (`user-profile.md`).
    ///
    /// Parity: `framework/server/routes_config.py::_update_user_profile_memory`.
    /// Upstream swallows every failure here, so the default is a no-op.
    fn sync_user_profile_memory(&self, _display_name: &Value, _about: &Value) {}
}

/// The inert default runtime.
#[derive(Debug, Default)]
pub struct NoRuntimeHooks;

impl RuntimeHooks for NoRuntimeHooks {}

/// Environment-based subscription token lookup (the part upstream's
/// `_get_subscription_token` reads directly).
pub fn env_subscription_token(env: &EnvLayer, id: &str) -> Option<String> {
    let name = match id {
        "zai_code" => "ZAI_API_KEY",
        "minimax_code" => "MINIMAX_API_KEY",
        "kimi_code" => "KIMI_API_KEY",
        "hive_llm" => "HIVE_API_KEY",
        _ => return None,
    };
    env.get(name)
}

/// Environment-based subscription detection (the part upstream's
/// `_detect_subscriptions` reads directly).
pub fn env_detected_subscriptions(env: &EnvLayer) -> Vec<String> {
    let mut out = Vec::new();
    for (id, name) in [
        ("zai_code", "ZAI_API_KEY"),
        ("minimax_code", "MINIMAX_API_KEY"),
        ("kimi_code", "KIMI_API_KEY"),
        ("hive_llm", "HIVE_API_KEY"),
    ] {
        if env.get(name).is_some_and(|value| !value.is_empty()) {
            out.push(id.to_string());
        }
    }
    out
}

/// Endpoint transport used when the host did not wire one: every fetch fails
/// cleanly, so probes report `false` and list calls report the upstream
/// "Can't reach ..." error instead of a fake model list.
#[derive(Debug, Default)]
struct UnavailableEndpointTransport;

impl EndpointTransport for UnavailableEndpointTransport {
    fn get(
        &self,
        _url: &str,
        _headers: &BTreeMap<String, String>,
        _timeout_s: f64,
    ) -> Result<TransportResponse, TransportError> {
        Err(TransportError::Connect)
    }
}

/// Sentinel HTTP transport used when the host did not wire one.
#[derive(Debug, Default)]
struct UnavailableHttpTransport;

impl HttpTransport for UnavailableHttpTransport {
    fn send(
        &self,
        _request: HttpRequest,
    ) -> hive_sentinel::classifier::BoxFuture<'_, Result<HttpResponse, String>> {
        Box::pin(async { Err("http transport not configured".to_string()) })
    }
}

struct Inner {
    home: hive_home::Home,
    config_lock: Mutex<()>,
    env: Arc<EnvLayer>,
    credentials: Option<Arc<CredentialStore>>,
    credential_key: Option<String>,
    runtime: Arc<dyn RuntimeHooks>,
    logs: Arc<RecentLogs>,
    endpoint_transport: Arc<dyn EndpointTransport>,
    http_transport: Arc<dyn HttpTransport>,
    specs: Option<Arc<Vec<NamedSpec>>>,
    janitor_running: Mutex<bool>,
    process_start_ts: u64,
    telegram_api_base: String,
    slack_api_base: String,
    notifier: Arc<HttpNotifier>,
}

/// The route group's state.
#[derive(Clone)]
pub struct GroupState {
    inner: Arc<Inner>,
}

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// The persisted Fernet key: `HIVE_CREDENTIAL_KEY`, else `<home>/secrets/credential_key`.
fn load_credential_key(home: &hive_home::Home) -> Option<String> {
    if let Ok(key) = std::env::var(CREDENTIAL_KEY_ENV)
        && !key.is_empty()
    {
        return Some(key);
    }
    let path = home.secrets_dir().join("credential_key");
    std::fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

fn credential_env_mapping() -> BTreeMap<String, String> {
    let mut mapping = BTreeMap::new();
    for (provider, env_var) in PROVIDER_ENV_VARS {
        // Alias providers share a credential id; the first mapping wins.
        mapping
            .entry((*provider).to_string())
            .or_insert_with(|| (*env_var).to_string());
    }
    // `google`/`together_ai` resolve through the same store ids upstream.
    mapping.insert("gemini".into(), "GEMINI_API_KEY".into());
    mapping.insert("together".into(), "TOGETHER_API_KEY".into());
    mapping
}

fn default_credential_store(
    home: &hive_home::Home,
    env: &Arc<EnvLayer>,
    key: Option<&str>,
) -> Option<Arc<CredentialStore>> {
    if let Some(key) = key {
        let storage = EncryptedFileStorage::new(Some(home.credentials_dir()), Some(key)).ok()?;
        let boxed: Box<dyn CredentialStorage> = Box::new(storage);
        return Some(Arc::new(CredentialStore::new(
            Some(boxed),
            Vec::new(),
            300,
            true,
        )));
    }
    // No key: upstream's read-only environment fallback.
    let storage = EnvVarStorage::with_source(
        credential_env_mapping(),
        None,
        Arc::clone(env) as Arc<dyn EnvSource>,
    );
    Some(Arc::new(CredentialStore::new(
        Some(Box::new(storage)),
        Vec::new(),
        300,
        true,
    )))
}

type EnvFn = Arc<dyn Fn(&str) -> String + Send + Sync>;
type TokenResolver = Arc<dyn Fn(&str, &str) -> Option<String> + Send + Sync>;

fn build_notifier(
    transport: Arc<dyn HttpTransport>,
    env: Arc<EnvLayer>,
    credentials: Option<Arc<CredentialStore>>,
) -> Arc<HttpNotifier> {
    let env_fn: EnvFn = Arc::new(move |name| env.get(name).unwrap_or_default());
    let store = credentials.clone();
    let resolver: TokenResolver = Arc::new(move |credential_id, _env_var| {
        store
            .as_ref()
            .and_then(|store| store.get(credential_id).ok().flatten())
            .filter(|value| !value.is_empty())
    });
    Arc::new(
        HttpNotifier::new(Some(transport))
            .with_env(env_fn)
            .with_token_resolver(resolver),
    )
}

impl GroupState {
    /// Build production state for `home`.
    pub fn new(home: hive_home::Home) -> Self {
        let env = Arc::new(EnvLayer::process());
        let credential_key = load_credential_key(&home);
        let credentials = default_credential_store(&home, &env, credential_key.as_deref());
        let endpoint_transport: Arc<dyn EndpointTransport> = Arc::new(UnavailableEndpointTransport);
        let http_transport: Arc<dyn HttpTransport> = Arc::new(UnavailableHttpTransport);
        let notifier = build_notifier(
            Arc::clone(&http_transport),
            Arc::clone(&env),
            credentials.clone(),
        );
        Self {
            inner: Arc::new(Inner {
                home,
                config_lock: Mutex::new(()),
                env,
                credentials,
                credential_key,
                runtime: Arc::new(NoRuntimeHooks),
                logs: Arc::new(RecentLogs::default()),
                endpoint_transport,
                http_transport,
                specs: None,
                janitor_running: Mutex::new(false),
                process_start_ts: now_seconds(),
                telegram_api_base: "https://api.telegram.org".to_string(),
                slack_api_base: "https://slack.com/api".to_string(),
                notifier,
            }),
        }
    }

    /// Build state over an explicit environment overlay (tests).
    pub fn with_env(home: hive_home::Home, env: Arc<EnvLayer>) -> Self {
        let credential_key = load_credential_key(&home);
        let credentials = default_credential_store(&home, &env, credential_key.as_deref());
        let endpoint_transport: Arc<dyn EndpointTransport> = Arc::new(UnavailableEndpointTransport);
        let http_transport: Arc<dyn HttpTransport> = Arc::new(UnavailableHttpTransport);
        let notifier = build_notifier(
            Arc::clone(&http_transport),
            Arc::clone(&env),
            credentials.clone(),
        );
        Self {
            inner: Arc::new(Inner {
                home,
                config_lock: Mutex::new(()),
                env,
                credentials,
                credential_key,
                runtime: Arc::new(NoRuntimeHooks),
                logs: Arc::new(RecentLogs::default()),
                endpoint_transport,
                http_transport,
                specs: None,
                janitor_running: Mutex::new(false),
                process_start_ts: now_seconds(),
                telegram_api_base: "https://api.telegram.org".to_string(),
                slack_api_base: "https://slack.com/api".to_string(),
                notifier,
            }),
        }
    }

    /// Replace the credential store (tests or a host-owned store).
    pub fn with_credential_store(self, store: Arc<CredentialStore>) -> Self {
        let notifier = build_notifier(
            Arc::clone(&self.inner.http_transport),
            Arc::clone(&self.inner.env),
            Some(Arc::clone(&store)),
        );
        self.map_inner(move |mut inner| {
            inner.credentials = Some(store);
            inner.notifier = notifier;
            inner
        })
    }

    /// Replace the runtime hook bundle.
    pub fn with_runtime(self, runtime: Arc<dyn RuntimeHooks>) -> Self {
        self.map_inner(move |mut inner| {
            inner.runtime = runtime;
            inner
        })
    }

    /// Share a host-owned recent-logs ring.
    pub fn with_logs(self, logs: Arc<RecentLogs>) -> Self {
        self.map_inner(move |mut inner| {
            inner.logs = logs;
            inner
        })
    }

    /// Wire a real endpoint transport (tests use a scripted fake).
    pub fn with_endpoint_transport(self, transport: Arc<dyn EndpointTransport>) -> Self {
        self.map_inner(move |mut inner| {
            inner.endpoint_transport = transport;
            inner
        })
    }

    /// Wire a real Sentinal HTTP transport and rebuild the notifier.
    pub fn with_http_transport(self, transport: Arc<dyn HttpTransport>) -> Self {
        let notifier = build_notifier(
            Arc::clone(&transport),
            Arc::clone(&self.inner.env),
            self.inner.credentials.clone(),
        );
        self.map_inner(move |mut inner| {
            inner.http_transport = transport;
            inner.notifier = notifier;
            inner
        })
    }

    /// Inject the credential spec registry (the `aden_tools` table).
    pub fn with_credential_specs(self, specs: Vec<NamedSpec>) -> Self {
        self.map_inner(move |mut inner| {
            inner.specs = Some(Arc::new(specs));
            inner
        })
    }

    /// Override the Sentinal HTTP bases (tests).
    pub fn with_sentinel_api_bases(
        self,
        telegram: impl Into<String>,
        slack: impl Into<String>,
    ) -> Self {
        let telegram = telegram.into();
        let slack = slack.into();
        self.map_inner(move |mut inner| {
            inner.telegram_api_base = telegram.trim_end_matches('/').to_string();
            inner.slack_api_base = slack.trim_end_matches('/').to_string();
            inner
        })
    }

    /// Override the janitor's tier-1 process start timestamp.
    pub fn with_process_start_ts(self, seconds: u64) -> Self {
        self.map_inner(move |mut inner| {
            inner.process_start_ts = seconds;
            inner
        })
    }

    fn map_inner(self, f: impl FnOnce(Inner) -> Inner) -> Self {
        // `Inner` is not Clone; unwrap the `Arc` when it is uniquely owned.
        match Arc::try_unwrap(self.inner) {
            Ok(inner) => Self {
                inner: Arc::new(f(inner)),
            },
            Err(shared) => {
                // INFALLIBLE: a builder chain never shares its state before it
                // is handed to the router.
                Self { inner: shared }
            }
        }
    }

    pub fn home(&self) -> &hive_home::Home {
        &self.inner.home
    }

    pub fn env(&self) -> &Arc<EnvLayer> {
        &self.inner.env
    }

    pub fn runtime(&self) -> &Arc<dyn RuntimeHooks> {
        &self.inner.runtime
    }

    pub fn logs(&self) -> &Arc<RecentLogs> {
        &self.inner.logs
    }

    pub fn credentials(&self) -> Option<&Arc<CredentialStore>> {
        self.inner.credentials.as_ref()
    }

    pub fn credential_specs(&self) -> Option<&Arc<Vec<NamedSpec>>> {
        self.inner.specs.as_ref()
    }

    pub fn notifier(&self) -> &Arc<HttpNotifier> {
        &self.inner.notifier
    }

    pub fn http_transport(&self) -> &Arc<dyn HttpTransport> {
        &self.inner.http_transport
    }

    pub fn telegram_api_base(&self) -> &str {
        &self.inner.telegram_api_base
    }

    pub fn slack_api_base(&self) -> &str {
        &self.inner.slack_api_base
    }

    pub fn process_start_ts(&self) -> u64 {
        self.inner.process_start_ts
    }

    pub fn credential_key(&self) -> Option<&str> {
        self.inner.credential_key.as_deref()
    }

    /// Try to claim the one-at-a-time janitor guard.
    pub fn try_start_janitor(&self) -> bool {
        let mut running = self
            .inner
            .janitor_running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *running {
            return false;
        }
        *running = true;
        true
    }

    pub fn finish_janitor(&self) {
        let mut running = self
            .inner
            .janitor_running
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *running = false;
    }

    /// Read `configuration.json`.
    pub fn config(&self) -> Map<String, Value> {
        hive_conf::load(&self.inner.home)
    }

    /// Serialize and atomically write `configuration.json` (0600, pretty JSON
    /// with a trailing newline — upstream `_write_config_atomic`).
    pub fn write_config(
        &self,
        config: &Map<String, Value>,
    ) -> Result<(), Box<axum::response::Response>> {
        let text = serde_json::to_string_pretty(config)
            .map_err(|_| Box::new(crate::responses::internal()))?;
        let path = self.inner.home.configuration_file();
        hive_foundation::atomicfs::write_file(&path, format!("{text}\n").as_bytes(), Some(0o600))
            .map_err(|_| Box::new(crate::responses::internal()))
    }

    /// Read-modify-write under the per-process config lock.
    pub fn mutate_config<T>(
        &self,
        mutate: impl FnOnce(&mut Map<String, Value>) -> Result<T, Box<axum::response::Response>>,
    ) -> Result<T, Box<axum::response::Response>> {
        let _guard = self
            .inner
            .config_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut config = hive_conf::load(&self.inner.home);
        let value = mutate(&mut config)?;
        self.write_config(&config)?;
        Ok(value)
    }

    /// `_resolve_api_key`: credential store first, then the provider env var.
    ///
    /// The env var returns `Some("")` when set-but-empty, matching
    /// `os.environ.get` (which is not `None`).
    pub fn resolve_api_key(&self, provider: &str) -> Option<String> {
        if let Some(cred_id) = provider_credential_id(provider)
            && let Some(key) = self.credential_value(cred_id)
            && !key.is_empty()
        {
            return Some(key);
        }
        provider_env_var(provider).and_then(|env_var| self.inner.env.get(env_var))
    }

    /// One credential's default key, when a store is available.
    pub fn credential_value(&self, credential_id: &str) -> Option<String> {
        self.inner
            .credentials
            .as_ref()
            .and_then(|store| store.get(credential_id).ok().flatten())
    }

    /// Whether the credential store is reachable (encrypted or env-backed).
    pub fn credential_store_available(&self) -> bool {
        self.inner.credentials.is_some()
    }

    /// `get_api_key()` truthiness for `GET /api/config/llm`.
    ///
    /// Parity: `framework/config.py::get_api_key` reduced to the observable
    /// question the route asks — "is a key resolvable?".
    pub fn configured_api_key_present(&self, config: &Map<String, Value>) -> bool {
        let llm = py::section_object(config, "llm");
        if let Some(Value::String(name)) = llm.get("endpoint")
            && !name.is_empty()
            && self
                .credential_value(&format!("endpoint_{name}"))
                .is_some_and(|key| !key.is_empty())
        {
            return true;
        }
        if let Some(Value::Array(pool)) = llm.get("api_keys")
            && pool.iter().any(py::truthy)
        {
            return true;
        }
        if llm.get("api_key").is_some_and(py::truthy) {
            return true;
        }
        for id in ["claude_code", "codex", "kimi_code", "antigravity"] {
            let Some(flag) = crate::config::subscription_flag(id) else {
                continue;
            };
            if llm.get(flag).is_some_and(py::truthy)
                && self
                    .subscription_token(id)
                    .is_some_and(|token| !token.is_empty())
            {
                return true;
            }
        }
        if self.credential_key().is_some()
            && let Some(Value::String(provider)) = llm.get("provider")
            && let Some(cred_id) = provider_credential_id(provider)
            && self
                .credential_value(cred_id)
                .is_some_and(|key| !key.is_empty())
        {
            return true;
        }
        if let Some(Value::String(name)) = llm.get("api_key_env_var")
            && self
                .inner
                .env
                .get(name)
                .is_some_and(|value| !value.is_empty())
        {
            return true;
        }
        false
    }

    /// A subscription token: runtime override, then the environment table.
    pub fn subscription_token(&self, id: &str) -> Option<String> {
        if let Some(token) = self.inner.runtime.subscription_token(id) {
            return Some(token);
        }
        env_subscription_token(self.inner.env.as_ref(), id)
    }

    /// Detected subscription ids that actually have a token.
    pub fn detected_subscriptions(&self) -> Vec<String> {
        let detected = match self.inner.runtime.detected_subscriptions() {
            Some(ids) => ids,
            None => {
                let mut ids = env_detected_subscriptions(self.inner.env.as_ref());
                for id in ["claude_code", "codex", "antigravity"] {
                    if self
                        .inner
                        .runtime
                        .subscription_token(id)
                        .is_some_and(|token| !token.is_empty())
                    {
                        ids.push(id.to_string());
                    }
                }
                ids
            }
        };
        detected
            .into_iter()
            .filter(|id| {
                self.subscription_token(id)
                    .is_some_and(|token| !token.is_empty())
            })
            .collect()
    }

    /// An endpoint's stored key (non-empty), when the store has one.
    pub fn endpoint_stored_key(&self, name: &str) -> Option<String> {
        self.credential_value(&format!("endpoint_{name}"))
            .filter(|key| !key.is_empty())
    }

    /// The configured endpoints from the current config.
    pub fn endpoints(&self, config: &Map<String, Value>) -> hive_llm::endpoints::Endpoints {
        hive_llm::endpoints::Endpoints::from_config(config)
    }

    /// A fresh endpoint client (transport + credential lookup + current config).
    pub fn endpoint_client(&self, config: &Map<String, Value>) -> EndpointClient {
        let store = self.inner.credentials.clone();
        let resolver: hive_llm::endpoints::CredentialResolver = Arc::new(move |credential_id| {
            store
                .as_ref()
                .and_then(|store| store.get(credential_id).ok().flatten())
                .filter(|value| !value.is_empty())
        });
        EndpointClient::new(config.clone(), Arc::clone(&self.inner.endpoint_transport))
            .with_credentials(self.credential_key().is_some(), resolver)
    }

    /// The janitor's safety snapshot; `None` when no runtime manager is wired.
    pub fn janitor_safety(&self, cfg: &RetentionConfig) -> Option<SafetyContext> {
        self.inner.runtime.janitor_safety(cfg)
    }

    /// Whether an Aden API key is configured (env or encrypted store).
    pub fn aden_key_present(&self) -> bool {
        self.load_aden_key().is_some_and(|key| !key.is_empty())
    }

    fn key_storage_env(&self) -> EnvVars {
        let mut env = EnvVars::from_process();
        if let Some(key) = self.credential_key() {
            env.set(CREDENTIAL_KEY_ENV, key.to_string());
        }
        env
    }

    fn load_aden_key(&self) -> Option<String> {
        let storage = KeyStorage::new(self.inner.home.clone());
        let mut env = self.key_storage_env();
        storage
            .load_aden_api_key(&mut env)
            .filter(|key| !key.is_empty())
    }

    /// Save the Aden API key through the encrypted key-storage path.
    pub fn save_aden_key(&self, key: &str) -> Result<(), Box<axum::response::Response>> {
        let storage = KeyStorage::new(self.inner.home.clone());
        let mut env = self.key_storage_env();
        storage
            .save_aden_api_key(key, &mut env)
            .map_err(|_| Box::new(crate::responses::internal()))
    }

    /// Delete the Aden API key; `false` when it was not stored.
    pub fn delete_aden_key(&self) -> bool {
        let storage = KeyStorage::new(self.inner.home.clone());
        let mut env = self.key_storage_env();
        storage.delete_aden_api_key(&mut env)
    }

    /// The token status of the Sentinel channels (never the token itself).
    pub fn channel_status(&self) -> Value {
        let notifier = self.inner.notifier.clone();
        let telegram = notifier.telegram_token().is_some();
        let slack_bot = notifier.slack_bot_token().is_some();
        let slack_app = notifier.slack_app_token().is_some();
        serde_json::json!({
            "telegram": {"configured": telegram},
            "slack": {"bot": slack_bot, "app": slack_app},
        })
    }

    /// The configured Sentinal Telegram token (store, then env).
    pub fn telegram_token(&self) -> Option<String> {
        self.inner.notifier.telegram_token()
    }

    /// The configured Sentinal Slack bot token (store, then env).
    pub fn slack_bot_token(&self) -> Option<String> {
        self.inner.notifier.slack_bot_token()
    }

    /// The accounts snapshot; `{}` when the adapter is unavailable (upstream's
    /// best-effort collector returns `{}`).
    pub fn accounts_by_provider(&self) -> Value {
        self.inner
            .runtime
            .accounts_by_provider()
            .map(Value::Object)
            .unwrap_or_else(|| Value::Object(Map::new()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_overlay_shadows_and_suppresses_process() {
        let env = EnvLayer::empty();
        assert_eq!(env.get("HIVE_SRV_CONFIG_TEST_UNSET"), None);
        env.set("HIVE_SRV_CONFIG_TEST_UNSET", "1");
        assert_eq!(env.get("HIVE_SRV_CONFIG_TEST_UNSET").as_deref(), Some("1"));
        assert!(env.remove("HIVE_SRV_CONFIG_TEST_UNSET"));
        assert_eq!(env.get("HIVE_SRV_CONFIG_TEST_UNSET"), None);
    }

    #[test]
    fn provider_tables_match_upstream() {
        assert_eq!(provider_env_var("Anthropic"), Some("ANTHROPIC_API_KEY"));
        assert_eq!(provider_env_var("google"), Some("GOOGLE_API_KEY"));
        assert_eq!(provider_credential_id("google"), Some("gemini"));
        assert_eq!(provider_credential_id("nope"), None);
    }
}
