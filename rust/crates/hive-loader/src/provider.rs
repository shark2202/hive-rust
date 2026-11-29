//! Model, provider and token resolution.
//!
//! Trace: RT-23. Parity: `framework/config.py::{get_preferred_model,
//! get_preferred_worker_model, get_queen_llm_section, get_api_key}` and
//! `framework/loader/agent_loader.py`'s `_get_api_key_env_var`,
//! `_get_api_key_from_credential_store`, `_is_local_model`, and the Claude
//! Code / Codex / Kimi / Antigravity token readers.
//!
//! Resolution order (upstream `get_api_key`, minus the named-endpoint slot that
//! belongs to RT-02):
//! 1. explicit key pool (`llm.api_keys`, first entry),
//! 2. literal `llm.api_key`,
//! 3. subscription flags in order Claude Code, Codex, Kimi Code, Antigravity,
//! 4. encrypted credential store (only when `HIVE_CREDENTIAL_KEY` is set),
//! 5. `llm.api_key_env_var`.
//!
//! R-020: nothing here opens a socket. Subscription readers only read local
//! files; upstream's refresh requests are skipped, and the existing token is
//! returned exactly as upstream does after a refresh failure. The macOS
//! Keychain readers require spawning `security` and are out of scope for this
//! pass (documented, never faked); the file fallbacks are the Linux/Windows
//! paths upstream uses too.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use chrono::{DateTime, NaiveDateTime};
use hive_credentials::CredentialStore;
use hive_home::Home;
use serde_json::{Map, Value};

/// Upstream fallback model (`get_preferred_model`).
pub const DEFAULT_MODEL: &str = "anthropic/claude-sonnet-5-5";

/// Proactive refresh window before expiry.
pub const TOKEN_REFRESH_BUFFER_SECS: i64 = 300;
/// Codex has no explicit expiry; lifetime is one hour.
pub const CODEX_TOKEN_LIFETIME_SECS: i64 = 3600;
/// Antigravity/Google access tokens live one hour.
pub const ANTIGRAVITY_TOKEN_LIFETIME_SECS: i64 = 3600;

/// Environment-variable reader seam so tests never mutate process env
/// (R-020; `std::env::set_var` is unsafe under edition 2024).
pub trait EnvSource {
    /// Read a variable; `None` when unset (empty strings are `Some("")`).
    fn get(&self, name: &str) -> Option<String>;

    /// Whether the variable is set to a non-empty value (Python truthiness).
    fn non_empty(&self, name: &str) -> bool {
        self.get(name).is_some_and(|value| !value.is_empty())
    }
}

/// The process environment.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProcessEnv;

impl EnvSource for ProcessEnv {
    fn get(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }

    fn non_empty(&self, name: &str) -> bool {
        hive_foundation::pyenv::non_empty(name)
    }
}

/// A fixed environment map, for tests and host-provided environments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MapEnv {
    values: BTreeMap<String, String>,
}

impl MapEnv {
    /// An empty environment.
    pub fn new() -> Self {
        Self::default()
    }

    /// Build from pairs.
    pub fn from_pairs<I, K, V>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: Into<String>,
        V: Into<String>,
    {
        let values = pairs
            .into_iter()
            .map(|(key, value)| (key.into(), value.into()))
            .collect();
        Self { values }
    }

    /// Add/replace a variable.
    pub fn insert(&mut self, key: impl Into<String>, value: impl Into<String>) -> &mut Self {
        self.values.insert(key.into(), value.into());
        self
    }
}

impl EnvSource for MapEnv {
    fn get(&self, name: &str) -> Option<String> {
        self.values.get(name).cloned()
    }
}

/// Python truthiness for JSON values (`null`/false/0/""/[]/{} are false).
fn py_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|value| value != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

/// One `llm`/`worker_llm` configuration section, normalized.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LlmConfig {
    pub provider: String,
    pub model: String,
    pub literal_api_key: Option<String>,
    pub api_keys: Vec<String>,
    pub api_key_env_var: Option<String>,
    pub use_claude_code_subscription: bool,
    pub use_codex_subscription: bool,
    pub use_kimi_code_subscription: bool,
    pub use_antigravity_subscription: bool,
}

impl LlmConfig {
    /// Read a normalized view of one section object.
    pub fn from_section(section: &Map<String, Value>) -> Self {
        let string = |key: &str| section.get(key).and_then(Value::as_str).map(str::to_string);
        let api_keys = section
            .get("api_keys")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|key| !key.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        Self {
            provider: string("provider").unwrap_or_default(),
            model: string("model").unwrap_or_default(),
            literal_api_key: string("api_key").filter(|key| !key.is_empty()),
            api_keys,
            api_key_env_var: string("api_key_env_var"),
            use_claude_code_subscription: py_truthy(section.get("use_claude_code_subscription")),
            use_codex_subscription: py_truthy(section.get("use_codex_subscription")),
            use_kimi_code_subscription: py_truthy(section.get("use_kimi_code_subscription")),
            use_antigravity_subscription: py_truthy(section.get("use_antigravity_subscription")),
        }
    }

    /// Read the main `llm` section from `~/.hive/configuration.json`.
    pub fn from_home(home: &Home) -> Self {
        hive_conf::llm_section(home)
            .map(|section| Self::from_section(&section))
            .unwrap_or_default()
    }
}

/// Where a resolved API key came from (observability/tests).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiKeySource {
    /// `llm.api_keys[0]`.
    KeyPool,
    /// `llm.api_key`.
    Literal,
    /// `use_claude_code_subscription`.
    ClaudeCode,
    /// `use_codex_subscription`.
    Codex,
    /// `use_kimi_code_subscription`.
    KimiCode,
    /// `use_antigravity_subscription`.
    Antigravity,
    /// Encrypted credential store.
    CredentialStore,
    /// `llm.api_key_env_var`.
    EnvVar,
}

/// A resolved key plus the slot that produced it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiKeyResolution {
    pub key: String,
    pub source: ApiKeySource,
}

/// The preferred queen/main model string.
///
/// Parity: `get_preferred_model` (OpenRouter's redundant prefix stripped by
/// `hive-conf`; terminal fallback [`DEFAULT_MODEL`]).
pub fn preferred_model(home: &Home) -> String {
    hive_conf::preferred_model(home)
}

/// The preferred worker model, or `None` when `worker_llm` is unset.
pub fn preferred_worker_model(home: &Home) -> Option<String> {
    hive_conf::preferred_worker_model(home)
}

/// The model slot being resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelSlot {
    /// Main/queen model (`~/.hive/configuration.json` `llm`).
    Main,
    /// Worker model (`worker_llm`, falling back to the main model).
    Worker,
}

/// Resolve a slot's model: caller override, then config, then the default.
pub fn resolve_model(home: &Home, slot: ModelSlot, requested: Option<&str>) -> String {
    if let Some(requested) = requested.filter(|model| !model.trim().is_empty()) {
        return requested.to_string();
    }
    match slot {
        ModelSlot::Main => preferred_model(home),
        ModelSlot::Worker => preferred_worker_model(home).unwrap_or_else(|| preferred_model(home)),
    }
}

/// Whether a model is served locally and needs no API key.
///
/// Parity: `AgentLoader._is_local_model`.
pub fn is_local_model(model: &str) -> bool {
    let model = model.to_lowercase();
    [
        "ollama/",
        "ollama_chat/",
        "vllm/",
        "lm_studio/",
        "llamacpp/",
    ]
    .iter()
    .any(|prefix| model.starts_with(prefix))
}

/// The API-key environment variable for a model.
///
/// Parity: `AgentLoader._get_api_key_env_var`; local models return `None`,
/// unknown providers assume an OpenAI-compatible endpoint.
pub fn api_key_env_var(model: &str) -> Option<&'static str> {
    let model = model.to_lowercase();
    let starts = |prefix: &str| model.starts_with(prefix);
    if starts("cerebras/") {
        Some("CEREBRAS_API_KEY")
    } else if starts("openai/") || starts("gpt-") {
        Some("OPENAI_API_KEY")
    } else if starts("anthropic/") || starts("claude") {
        Some("ANTHROPIC_API_KEY")
    } else if starts("gemini/") || starts("google/") {
        Some("GEMINI_API_KEY")
    } else if starts("mistral/") {
        Some("MISTRAL_API_KEY")
    } else if starts("groq/") {
        Some("GROQ_API_KEY")
    } else if starts("openrouter/") {
        Some("OPENROUTER_API_KEY")
    } else if is_local_model(&model) {
        None
    } else if starts("azure/") {
        Some("AZURE_API_KEY")
    } else if starts("cohere/") {
        Some("COHERE_API_KEY")
    } else if starts("replicate/") {
        Some("REPLICATE_API_KEY")
    } else if starts("together/") {
        Some("TOGETHER_API_KEY")
    } else if starts("minimax/") || starts("minimax-") {
        Some("MINIMAX_API_KEY")
    } else if starts("kimi/") {
        Some("KIMI_API_KEY")
    } else if starts("hive/") {
        Some("HIVE_API_KEY")
    } else {
        Some("OPENAI_API_KEY")
    }
}

/// Map a model prefix to the credential-store id.
///
/// Parity: `AgentLoader._get_api_key_from_credential_store`.
pub fn credential_id_for_model(model: &str) -> Option<&'static str> {
    let model = model.to_lowercase();
    let starts = |prefix: &str| model.starts_with(prefix);
    if starts("anthropic/") || starts("claude") {
        Some("anthropic")
    } else if starts("openai/") || starts("gpt") {
        Some("openai")
    } else if starts("gemini/") {
        Some("gemini")
    } else if starts("minimax/") || starts("minimax-") {
        Some("minimax")
    } else if starts("groq/") {
        Some("groq")
    } else if starts("cerebras/") {
        Some("cerebras")
    } else if starts("openrouter/") {
        Some("openrouter")
    } else if starts("mistral/") {
        Some("mistral")
    } else if starts("together_ai/") || starts("together/") {
        Some("together")
    } else if starts("deepseek/") {
        Some("deepseek")
    } else if starts("kimi/") {
        Some("kimi")
    } else if starts("hive/") {
        Some("hive")
    } else {
        None
    }
}

/// Map a provider name to the credential-store id.
///
/// Parity: `framework/config.py::_PROVIDER_CRED_MAP`.
pub fn credential_id_for_provider(provider: &str) -> Option<&'static str> {
    match provider.to_lowercase().as_str() {
        "anthropic" => Some("anthropic"),
        "openai" => Some("openai"),
        "gemini" | "google" => Some("gemini"),
        "minimax" => Some("minimax"),
        "groq" => Some("groq"),
        "cerebras" => Some("cerebras"),
        "openrouter" => Some("openrouter"),
        "mistral" => Some("mistral"),
        "together" | "together_ai" => Some("together"),
        "deepseek" => Some("deepseek"),
        "kimi" => Some("kimi"),
        "hive" => Some("hive"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Subscription token readers (local files only)
// ---------------------------------------------------------------------------

fn read_json(path: &Path) -> Option<Value> {
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn file_mtime_secs(path: &Path) -> Option<f64> {
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_secs_f64())
}

/// `~/.claude/.credentials.json`.
pub fn claude_credentials_path(home_dir: &Path) -> PathBuf {
    home_dir.join(".claude").join(".credentials.json")
}

/// `~/.codex/auth.json`.
pub fn codex_auth_path(home_dir: &Path) -> PathBuf {
    home_dir.join(".codex").join("auth.json")
}

/// `~/.kimi/config.toml`.
pub fn kimi_config_path(home_dir: &Path) -> PathBuf {
    home_dir.join(".kimi").join("config.toml")
}

/// `$HIVE_HOME/antigravity-accounts.json`.
pub fn antigravity_accounts_path(hive_home: &Path) -> PathBuf {
    hive_home.join("antigravity-accounts.json")
}

/// Read Claude Code's OAuth access token from the credentials file.
///
/// Parity-exempt: the macOS Keychain branch requires spawning `security`; the
/// file branch is the same source upstream falls back to. The refresh request
/// is skipped (R-020) and the existing token returned, matching upstream's
/// refresh-failure result.
pub fn get_claude_code_token(home_dir: &Path) -> Option<String> {
    let credentials = read_json(&claude_credentials_path(home_dir))?;
    let token = credentials
        .get("claudeAiOauth")?
        .get("accessToken")?
        .as_str()?;
    (!token.is_empty()).then(|| token.to_string())
}

/// Whether the Claude token is expired/near expiry.
///
/// Parity: `get_claude_code_token`'s `expiresAt` (milliseconds) check.
pub fn claude_token_expired(credentials: &Value, now_ms: i64) -> bool {
    let expires_at_ms = credentials
        .get("claudeAiOauth")
        .and_then(|oauth| oauth.get("expiresAt"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    expires_at_ms <= now_ms + TOKEN_REFRESH_BUFFER_SECS * 1000
}

/// Read Codex's OAuth access token from `~/.codex/auth.json`.
///
/// Parity-exempt: Keychain read skipped (see [`get_claude_code_token`]).
pub fn get_codex_token(home_dir: &Path) -> Option<String> {
    let auth = read_json(&codex_auth_path(home_dir))?;
    let token = auth.get("tokens")?.get("access_token")?.as_str()?;
    (!token.is_empty()).then(|| token.to_string())
}

/// The ChatGPT account id for the `ChatGPT-Account-Id` header.
///
/// Parity: `get_codex_account_id` — `tokens.account_id` first, then the
/// `https://api.openai.com/auth.chatgpt_account_id` JWT claim.
pub fn get_codex_account_id(home_dir: &Path) -> Option<String> {
    let auth = read_json(&codex_auth_path(home_dir))?;
    let tokens = auth.get("tokens")?;
    if let Some(account_id) = tokens.get("account_id").and_then(Value::as_str)
        && !account_id.is_empty()
    {
        return Some(account_id.to_string());
    }
    let access_token = tokens.get("access_token").and_then(Value::as_str)?;
    jwt_claim(access_token, "https://api.openai.com/auth")
        .and_then(|auth| auth.get("chatgpt_account_id").cloned())
        .and_then(|value| value.as_str().map(str::to_string))
        .filter(|value| !value.is_empty())
}

fn parse_iso_epoch_secs(text: &str) -> Option<f64> {
    if let Ok(parsed) = DateTime::parse_from_rfc3339(text) {
        return Some(parsed.timestamp() as f64);
    }
    // Naive timestamps: upstream `datetime.fromisoformat` then `.timestamp()`
    // uses the local zone; the loader treats them as UTC (documented divergence,
    // Codex writes an explicit offset).
    NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f")
        .ok()
        .map(|naive| naive.and_utc().timestamp() as f64)
}

/// Whether the Codex token is expired/near expiry.
///
/// Parity: `_is_codex_token_expired` — `last_refresh` (ISO string or epoch),
/// else the auth-file mtime; lifetime is one hour.
pub fn codex_token_expired(auth: &Value, file_mtime: Option<f64>, now_secs: f64) -> bool {
    let last_refresh = match auth.get("last_refresh") {
        None | Some(Value::Null) => match file_mtime {
            Some(mtime) => mtime,
            None => return true,
        },
        Some(Value::String(text)) => match parse_iso_epoch_secs(text) {
            Some(epoch) => epoch,
            None => return true,
        },
        Some(Value::Number(number)) => match number.as_f64() {
            Some(value) => value,
            None => return true,
        },
        Some(_) => return true,
    };
    let expires_at = last_refresh + CODEX_TOKEN_LIFETIME_SECS as f64;
    now_secs >= expires_at - TOKEN_REFRESH_BUFFER_SECS as f64
}

/// Whether the Codex auth file's token is expired (reads mtime).
pub fn codex_auth_expired(home_dir: &Path, now_secs: f64) -> bool {
    let path = codex_auth_path(home_dir);
    let Some(auth) = read_json(&path) else {
        return true;
    };
    codex_token_expired(&auth, file_mtime_secs(&path), now_secs)
}

/// Read the Kimi Code API key from `~/.kimi/config.toml`.
///
/// Parity: `get_kimi_code_token` walks `providers.*` for the first `api_key`.
/// This is a focused reader for that shape, not a general TOML implementation.
pub fn get_kimi_code_token(home_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(kimi_config_path(home_dir)).ok()?;
    parse_kimi_config_api_key(&text)
}

/// Extract the first `api_key` under any `[providers.*]` table.
pub fn parse_kimi_config_api_key(text: &str) -> Option<String> {
    let mut in_providers = false;
    for raw_line in text.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            in_providers = line.starts_with("[providers.");
            continue;
        }
        if !in_providers {
            continue;
        }
        let Some(rest) = line.strip_prefix("api_key") else {
            continue;
        };
        let Some(rest) = rest.trim_start().strip_prefix('=') else {
            continue;
        };
        let value = rest.trim().trim_matches('"').trim_matches('\'');
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

/// Read the Antigravity OAuth access token from the JSON accounts file.
///
/// Parity-exempt: the IDE SQLite state database would require a SQLite
/// dependency; only the native OAuth JSON source is read.
pub fn get_antigravity_token(hive_home: &Path) -> Option<String> {
    let auth = read_json(&antigravity_accounts_path(hive_home))?;
    let token = auth
        .get("accounts")?
        .as_array()?
        .first()?
        .get("accessToken")?
        .as_str()?;
    (!token.is_empty()).then(|| token.to_string())
}

/// Whether the Antigravity JSON token is expired/near expiry.
///
/// Parity: `_is_antigravity_token_expired` for JSON credentials.
pub fn antigravity_token_expired(auth: &Value, file_mtime: Option<f64>, now_secs: f64) -> bool {
    let last_refresh = match auth.get("last_refresh") {
        None | Some(Value::Null) => match file_mtime {
            Some(mtime) => mtime,
            None => return true,
        },
        Some(Value::String(text)) => match parse_iso_epoch_secs(text) {
            Some(epoch) => epoch,
            None => return true,
        },
        Some(Value::Number(number)) => match number.as_f64() {
            Some(value) => value,
            None => return true,
        },
        Some(_) => return true,
    };
    let expires_at = last_refresh + ANTIGRAVITY_TOKEN_LIFETIME_SECS as f64;
    now_secs >= expires_at - TOKEN_REFRESH_BUFFER_SECS as f64
}

// ---------------------------------------------------------------------------
// JWT / base64url helpers
// ---------------------------------------------------------------------------

fn base64url_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'-' | b'_' => Some(63),
        _ => None,
    }
}

/// Decode unpadded URL-safe base64.
pub fn base64url_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.trim_end_matches('=').as_bytes();
    let mut output = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for &byte in bytes {
        let value = base64url_value(byte)?;
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    Some(output)
}

/// Read one claim object from a JWT payload (no signature verification).
pub fn jwt_claim(token: &str, claim: &str) -> Option<Value> {
    let mut parts = token.split('.');
    let _header = parts.next()?;
    let payload = parts.next()?;
    let _signature = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let decoded = base64url_decode(payload)?;
    let claims: Value = serde_json::from_slice(&decoded).ok()?;
    claims.get(claim).cloned()
}

// ---------------------------------------------------------------------------
// API key resolution
// ---------------------------------------------------------------------------

/// Subscription tokens pre-read from the local credential files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubscriptionTokens {
    pub claude_code: Option<String>,
    pub codex: Option<String>,
    pub kimi_code: Option<String>,
    pub antigravity: Option<String>,
}

impl SubscriptionTokens {
    /// Read every supported local subscription source.
    pub fn from_home(home_dir: &Path, hive_home: &Path) -> Self {
        Self {
            claude_code: get_claude_code_token(home_dir),
            codex: get_codex_token(home_dir),
            kimi_code: get_kimi_code_token(home_dir),
            antigravity: get_antigravity_token(hive_home),
        }
    }
}

fn credential_store_key(
    llm: &LlmConfig,
    env: &dyn EnvSource,
    store: Option<&CredentialStore>,
) -> Option<String> {
    if !env.non_empty("HIVE_CREDENTIAL_KEY") {
        return None;
    }
    let credential_id = credential_id_for_provider(&llm.provider)?;
    store?.get(credential_id).ok().flatten()
}

/// Resolve the API key using the upstream priority order.
///
/// The credential store is only consulted when the caller provides one and
/// `HIVE_CREDENTIAL_KEY` is set, mirroring `_get_api_key_from_credential_store`.
pub fn resolve_api_key(
    llm: &LlmConfig,
    env: &dyn EnvSource,
    store: Option<&CredentialStore>,
    tokens: &SubscriptionTokens,
) -> Option<ApiKeyResolution> {
    if let Some(key) = llm.api_keys.first().filter(|key| !key.is_empty()) {
        return Some(ApiKeyResolution {
            key: key.clone(),
            source: ApiKeySource::KeyPool,
        });
    }
    if let Some(key) = llm.literal_api_key.clone() {
        return Some(ApiKeyResolution {
            key,
            source: ApiKeySource::Literal,
        });
    }
    if llm.use_claude_code_subscription
        && let Some(key) = tokens.claude_code.clone()
    {
        return Some(ApiKeyResolution {
            key,
            source: ApiKeySource::ClaudeCode,
        });
    }
    if llm.use_codex_subscription
        && let Some(key) = tokens.codex.clone()
    {
        return Some(ApiKeyResolution {
            key,
            source: ApiKeySource::Codex,
        });
    }
    if llm.use_kimi_code_subscription
        && let Some(key) = tokens.kimi_code.clone()
    {
        return Some(ApiKeyResolution {
            key,
            source: ApiKeySource::KimiCode,
        });
    }
    if llm.use_antigravity_subscription
        && let Some(key) = tokens.antigravity.clone()
    {
        return Some(ApiKeyResolution {
            key,
            source: ApiKeySource::Antigravity,
        });
    }
    if let Some(key) = credential_store_key(llm, env, store) {
        return Some(ApiKeyResolution {
            key,
            source: ApiKeySource::CredentialStore,
        });
    }
    if let Some(env_var) = llm.api_key_env_var.as_deref()
        && let Some(key) = env.get(env_var).filter(|key| !key.is_empty())
    {
        return Some(ApiKeyResolution {
            key,
            source: ApiKeySource::EnvVar,
        });
    }
    None
}

/// Whether the model's conventional environment variable is set.
///
/// The `validate()` fallback path upstream uses when `aden_tools` is absent.
pub fn model_env_key_present(model: &str, env: &dyn EnvSource) -> bool {
    api_key_env_var(model).is_some_and(|name| env.non_empty(name))
}

/// Resolve a model's key from the credential store for the pre-load check.
pub fn model_store_key_present(
    model: &str,
    env: &dyn EnvSource,
    store: Option<&CredentialStore>,
) -> bool {
    if !env.non_empty("HIVE_CREDENTIAL_KEY") {
        return false;
    }
    let Some(credential_id) = credential_id_for_model(model) else {
        return false;
    };
    store
        .and_then(|store| store.get(credential_id).ok().flatten())
        .is_some_and(|key| !key.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn write_json(path: &Path, value: Value) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, serde_json::to_vec(&value).unwrap()).unwrap();
    }

    fn temp_home(configuration: Option<Value>) -> (tempfile::TempDir, Home) {
        let temp = tempfile::tempdir().unwrap();
        if let Some(configuration) = configuration {
            fs::write(
                temp.path().join("configuration.json"),
                serde_json::to_vec(&configuration).unwrap(),
            )
            .unwrap();
        }
        let home = Home::new(temp.path());
        (temp, home)
    }

    #[test]
    fn preferred_model_defaults_and_reads_config() {
        let (_temp, home) = temp_home(None);
        assert_eq!(preferred_model(&home), DEFAULT_MODEL);
        let (_temp, home) = temp_home(Some(
            json!({"llm": {"provider": "anthropic", "model": "claude-x"}}),
        ));
        assert_eq!(preferred_model(&home), "anthropic/claude-x");
    }

    #[test]
    fn preferred_model_strips_openrouter_prefix() {
        let (_temp, home) = temp_home(Some(json!({
            "llm": {"provider": "openrouter", "model": "openrouter/google/gemini"}
        })));
        assert_eq!(preferred_model(&home), "openrouter/google/gemini");
    }

    #[test]
    fn worker_and_main_model_slots_resolve_in_order() {
        let (_temp, home) = temp_home(Some(json!({
            "llm": {"provider": "anthropic", "model": "claude-main"},
            "worker_llm": {"provider": "openai", "model": "gpt-worker"}
        })));
        assert_eq!(
            resolve_model(&home, ModelSlot::Main, None),
            "anthropic/claude-main"
        );
        assert_eq!(
            resolve_model(&home, ModelSlot::Worker, None),
            "openai/gpt-worker"
        );
        assert_eq!(
            resolve_model(&home, ModelSlot::Worker, Some("ollama/llama3")),
            "ollama/llama3"
        );
        assert_eq!(
            resolve_model(&home, ModelSlot::Worker, Some("  ")),
            "openai/gpt-worker"
        );
    }

    #[test]
    fn api_key_env_var_mapping_matches_upstream() {
        for (model, expected) in [
            ("cerebras/llama", Some("CEREBRAS_API_KEY")),
            ("openai/gpt-4", Some("OPENAI_API_KEY")),
            ("gpt-4o", Some("OPENAI_API_KEY")),
            ("anthropic/claude", Some("ANTHROPIC_API_KEY")),
            ("claude-sonnet", Some("ANTHROPIC_API_KEY")),
            ("gemini/gemini", Some("GEMINI_API_KEY")),
            ("google/gemini", Some("GEMINI_API_KEY")),
            ("mistral/large", Some("MISTRAL_API_KEY")),
            ("groq/llama", Some("GROQ_API_KEY")),
            ("openrouter/x", Some("OPENROUTER_API_KEY")),
            ("ollama/llama3", None),
            ("ollama_chat/llama3", None),
            ("vllm/x", None),
            ("lm_studio/x", None),
            ("llamacpp/x", None),
            ("azure/x", Some("AZURE_API_KEY")),
            ("cohere/x", Some("COHERE_API_KEY")),
            ("replicate/x", Some("REPLICATE_API_KEY")),
            ("together/x", Some("TOGETHER_API_KEY")),
            ("minimax/x", Some("MINIMAX_API_KEY")),
            ("minimax-abab", Some("MINIMAX_API_KEY")),
            ("kimi/x", Some("KIMI_API_KEY")),
            ("hive/x", Some("HIVE_API_KEY")),
            ("mystery/x", Some("OPENAI_API_KEY")),
        ] {
            assert_eq!(api_key_env_var(model), expected, "model {model}");
        }
    }

    #[test]
    fn credential_ids_match_upstream_maps() {
        assert_eq!(
            credential_id_for_model("anthropic/claude"),
            Some("anthropic")
        );
        assert_eq!(credential_id_for_model("claude-x"), Some("anthropic"));
        assert_eq!(credential_id_for_model("gpt-4"), Some("openai"));
        assert_eq!(credential_id_for_model("together_ai/x"), Some("together"));
        assert_eq!(credential_id_for_model("together/x"), Some("together"));
        assert_eq!(credential_id_for_model("ollama/x"), None);
        assert_eq!(credential_id_for_provider("google"), Some("gemini"));
        assert_eq!(credential_id_for_provider("unknown"), None);
    }

    fn tokens_none() -> SubscriptionTokens {
        SubscriptionTokens::default()
    }

    #[test]
    fn resolve_api_key_prefers_pool_then_literal_then_subscription() {
        let env = MapEnv::from_pairs([
            ("ANTHROPIC_API_KEY", "env-key"),
            ("HIVE_CREDENTIAL_KEY", "seed"),
        ]);
        let mut llm = LlmConfig {
            provider: "anthropic".into(),
            literal_api_key: Some("literal".into()),
            api_keys: vec!["pool".into()],
            api_key_env_var: Some("ANTHROPIC_API_KEY".into()),
            ..LlmConfig::default()
        };
        let resolved = resolve_api_key(&llm, &env, None, &tokens_none()).unwrap();
        assert_eq!(
            (resolved.key.as_str(), resolved.source),
            ("pool", ApiKeySource::KeyPool)
        );

        llm.api_keys.clear();
        let resolved = resolve_api_key(&llm, &env, None, &tokens_none()).unwrap();
        assert_eq!(
            (resolved.key.as_str(), resolved.source),
            ("literal", ApiKeySource::Literal)
        );
    }

    #[test]
    fn resolve_api_key_subscriptions_follow_their_flags() {
        let env = MapEnv::new();
        let tokens = SubscriptionTokens {
            claude_code: Some("claude-token".into()),
            codex: Some("codex-token".into()),
            kimi_code: Some("kimi-token".into()),
            antigravity: Some("ag-token".into()),
        };
        let cases = [
            (
                "use_claude_code_subscription",
                "claude-token",
                ApiKeySource::ClaudeCode,
            ),
            ("use_codex_subscription", "codex-token", ApiKeySource::Codex),
            (
                "use_kimi_code_subscription",
                "kimi-token",
                ApiKeySource::KimiCode,
            ),
            (
                "use_antigravity_subscription",
                "ag-token",
                ApiKeySource::Antigravity,
            ),
        ];
        for (flag, key, source) in cases {
            let mut llm = LlmConfig::default();
            match flag {
                "use_claude_code_subscription" => llm.use_claude_code_subscription = true,
                "use_codex_subscription" => llm.use_codex_subscription = true,
                "use_kimi_code_subscription" => llm.use_kimi_code_subscription = true,
                _ => llm.use_antigravity_subscription = true,
            }
            let resolved = resolve_api_key(&llm, &env, None, &tokens).unwrap();
            assert_eq!((resolved.key.as_str(), resolved.source), (key, source));
        }
    }

    fn store_with_anthropic() -> CredentialStore {
        let mut keys = BTreeMap::new();
        keys.insert("api_key".to_string(), "store-key".to_string());
        let mut credentials = BTreeMap::new();
        credentials.insert("anthropic".to_string(), keys);
        CredentialStore::for_testing(&credentials)
    }

    #[test]
    fn resolve_api_key_uses_store_before_env() {
        let store = store_with_anthropic();
        let env = MapEnv::from_pairs([
            ("ANTHROPIC_API_KEY", "env-key"),
            ("HIVE_CREDENTIAL_KEY", "seed"),
        ]);
        let llm = LlmConfig {
            provider: "anthropic".into(),
            api_key_env_var: Some("ANTHROPIC_API_KEY".into()),
            ..LlmConfig::default()
        };
        let resolved = resolve_api_key(&llm, &env, Some(&store), &tokens_none()).unwrap();
        assert_eq!(
            (resolved.key.as_str(), resolved.source),
            ("store-key", ApiKeySource::CredentialStore)
        );

        // Without the bootstrap key the store is not consulted (upstream guard).
        let env = MapEnv::from_pairs([("ANTHROPIC_API_KEY", "env-key")]);
        let resolved = resolve_api_key(&llm, &env, Some(&store), &tokens_none()).unwrap();
        assert_eq!(
            (resolved.key.as_str(), resolved.source),
            ("env-key", ApiKeySource::EnvVar)
        );
    }

    #[test]
    fn resolve_api_key_returns_none_when_nothing_is_configured() {
        let llm = LlmConfig {
            provider: "anthropic".into(),
            api_key_env_var: Some("ANTHROPIC_API_KEY".into()),
            ..LlmConfig::default()
        };
        assert!(resolve_api_key(&llm, &MapEnv::new(), None, &tokens_none()).is_none());
    }

    #[test]
    fn model_env_and_store_presence_helpers() {
        let env = MapEnv::from_pairs([("ANTHROPIC_API_KEY", "x"), ("HIVE_CREDENTIAL_KEY", "seed")]);
        assert!(model_env_key_present("anthropic/claude", &env));
        assert!(!model_env_key_present("ollama/llama", &env));
        let store = store_with_anthropic();
        assert!(model_store_key_present(
            "anthropic/claude",
            &env,
            Some(&store)
        ));
        assert!(!model_store_key_present("ollama/llama", &env, Some(&store)));
    }

    #[test]
    fn claude_token_reads_file_and_reports_expiry() {
        let temp = tempfile::tempdir().unwrap();
        assert!(get_claude_code_token(temp.path()).is_none());
        write_json(
            &claude_credentials_path(temp.path()),
            json!({"claudeAiOauth": {"accessToken": "sk-ant-oat-1", "expiresAt": 2_000_000}}),
        );
        assert_eq!(
            get_claude_code_token(temp.path()).as_deref(),
            Some("sk-ant-oat-1")
        );
        let credentials = read_json(&claude_credentials_path(temp.path())).unwrap();
        assert!(!claude_token_expired(&credentials, 1_000_000));
        assert!(claude_token_expired(&credentials, 1_900_000));
    }

    #[test]
    fn claude_bad_json_is_none_not_a_panic() {
        let temp = tempfile::tempdir().unwrap();
        let path = claude_credentials_path(temp.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, b"{not json").unwrap();
        assert!(get_claude_code_token(temp.path()).is_none());
    }

    #[test]
    fn codex_token_account_and_expiry() {
        let temp = tempfile::tempdir().unwrap();
        let path = codex_auth_path(temp.path());
        write_json(
            &path,
            json!({
                "tokens": {"access_token": "codex-token", "account_id": "acct-1"},
                "last_refresh": "2026-01-01T00:00:00Z"
            }),
        );
        assert_eq!(get_codex_token(temp.path()).as_deref(), Some("codex-token"));
        assert_eq!(get_codex_account_id(temp.path()).as_deref(), Some("acct-1"));
        let auth = read_json(&path).unwrap();
        let last = parse_iso_epoch_secs("2026-01-01T00:00:00Z").unwrap();
        assert!(!codex_token_expired(&auth, None, last + 100.0));
        assert!(codex_token_expired(&auth, None, last + 3600.0));
        assert!(codex_auth_expired(temp.path(), last + 3600.0));
    }

    #[test]
    fn codex_account_id_falls_back_to_jwt_claim() {
        let temp = tempfile::tempdir().unwrap();
        let payload = json!({"https://api.openai.com/auth": {"chatgpt_account_id": "acct-jwt"}});
        let encoded = base64url_encode(&serde_json::to_vec(&payload).unwrap());
        let token = format!("header.{encoded}.signature");
        write_json(
            &codex_auth_path(temp.path()),
            json!({"tokens": {"access_token": token}}),
        );
        assert_eq!(
            get_codex_account_id(temp.path()).as_deref(),
            Some("acct-jwt")
        );
    }

    #[test]
    fn codex_account_id_without_token_is_none() {
        let temp = tempfile::tempdir().unwrap();
        assert!(get_codex_account_id(temp.path()).is_none());
        write_json(&codex_auth_path(temp.path()), json!({"tokens": {}}));
        assert!(get_codex_account_id(temp.path()).is_none());
    }

    fn base64url_encode(bytes: &[u8]) -> String {
        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut output = String::new();
        for chunk in bytes.chunks(3) {
            let b0 = u32::from(chunk[0]);
            let b1 = chunk.get(1).copied().map(u32::from).unwrap_or(0);
            let b2 = chunk.get(2).copied().map(u32::from).unwrap_or(0);
            let triple = (b0 << 16) | (b1 << 8) | b2;
            output.push(ALPHABET[((triple >> 18) & 0x3f) as usize] as char);
            output.push(ALPHABET[((triple >> 12) & 0x3f) as usize] as char);
            if chunk.len() > 1 {
                output.push(ALPHABET[((triple >> 6) & 0x3f) as usize] as char);
            }
            if chunk.len() > 2 {
                output.push(ALPHABET[(triple & 0x3f) as usize] as char);
            }
        }
        output
    }

    #[test]
    fn base64url_round_trips() {
        for text in ["", "f", "fo", "foo", "foob", "fooba", "foobar"] {
            let encoded = base64url_encode(text.as_bytes());
            assert_eq!(base64url_decode(&encoded).unwrap(), text.as_bytes());
        }
    }

    #[test]
    fn kimi_config_reader_walks_providers() {
        let temp = tempfile::tempdir().unwrap();
        let path = kimi_config_path(temp.path());
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            "[providers.other]\napi_key = \"\"\n[providers.kimi-for-coding]\napi_key = \"kimi-key\" # comment\n",
        )
        .unwrap();
        assert_eq!(
            get_kimi_code_token(temp.path()).as_deref(),
            Some("kimi-key")
        );
        assert_eq!(parse_kimi_config_api_key("api_key = \"top-level\""), None);
    }

    #[test]
    fn antigravity_accounts_file_token() {
        let temp = tempfile::tempdir().unwrap();
        assert!(get_antigravity_token(temp.path()).is_none());
        write_json(
            &antigravity_accounts_path(temp.path()),
            json!({"accounts": [{"accessToken": "ya29.token", "refreshToken": "1//r"}]}),
        );
        assert_eq!(
            get_antigravity_token(temp.path()).as_deref(),
            Some("ya29.token")
        );
        let auth = read_json(&antigravity_accounts_path(temp.path())).unwrap();
        let last = 1_000_000.0;
        assert!(!antigravity_token_expired(&auth, Some(last), last + 100.0));
        assert!(antigravity_token_expired(&auth, Some(last), last + 3600.0));
    }

    #[test]
    fn subscription_tokens_from_home_collects_all_sources() {
        let temp = tempfile::tempdir().unwrap();
        let home_dir = temp.path().join("home");
        let hive_home = temp.path().join("hive");
        fs::create_dir_all(&home_dir).unwrap();
        fs::create_dir_all(&hive_home).unwrap();
        write_json(
            &claude_credentials_path(&home_dir),
            json!({"claudeAiOauth": {"accessToken": "c"}}),
        );
        write_json(
            &codex_auth_path(&home_dir),
            json!({"tokens": {"access_token": "x"}}),
        );
        write_json(
            &antigravity_accounts_path(&hive_home),
            json!({"accounts": [{"accessToken": "a"}]}),
        );
        let tokens = SubscriptionTokens::from_home(&home_dir, &hive_home);
        assert_eq!(tokens.claude_code.as_deref(), Some("c"));
        assert_eq!(tokens.codex.as_deref(), Some("x"));
        assert_eq!(tokens.antigravity.as_deref(), Some("a"));
        assert_eq!(tokens.kimi_code, None);
    }
}
