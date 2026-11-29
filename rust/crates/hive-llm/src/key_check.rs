//! LLM API-key validation: request shapes and response classification.
//!
//! Trace: RT-02. Upstream: `framework/llm/key_check.py`. Reference:
//! `go_hive/go-hive/internal/llm/keycheck.go`.
//!
//! Every check returns `{"valid": bool, "message": str}` (plus `"model"` for
//! the OpenRouter model probe). The network call is injected through
//! [`KeyCheckTransport`]; this module only builds requests and interprets
//! status codes/bodies, so it never touches the network itself.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use thiserror::Error;

use crate::error::{LlmError, LlmResult};
use crate::provider::{HIVE_LLM_ENDPOINT, KIMI_API_BASE, MINIMAX_API_BASE, OPENROUTER_API_BASE};

/// Timeout upstream applies to every check.
pub const KEY_CHECK_TIMEOUT_S: f64 = 10.0;

/// One request a check wants sent.
#[derive(Clone, Debug, PartialEq)]
pub struct KeyCheckRequest {
    pub method: &'static str,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub body: Option<Value>,
}

/// A transport response (status and raw body).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyCheckResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Network-level failure from a [`KeyCheckTransport`].
#[derive(Debug, Error)]
#[error("{0}")]
pub struct KeyCheckTransportError(pub String);

/// Outbound request seam. RT-03 supplies the real HTTP client.
pub trait KeyCheckTransport: Send + Sync {
    fn send(&self, request: &KeyCheckRequest) -> Result<KeyCheckResponse, KeyCheckTransportError>;
}

impl From<KeyCheckTransportError> for LlmError {
    fn from(err: KeyCheckTransportError) -> Self {
        LlmError::KeyCheck(err.0)
    }
}

/// A completed check (`valid` is always known).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckResult {
    pub valid: bool,
    pub message: String,
    /// Present only for a successful OpenRouter model match.
    pub model: Option<String>,
}

impl CheckResult {
    fn valid(message: impl Into<String>) -> Self {
        Self {
            valid: true,
            message: message.into(),
            model: None,
        }
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self {
            valid: false,
            message: message.into(),
            model: None,
        }
    }

    /// The upstream dictionary shape (`model` only when present).
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("valid".into(), Value::Bool(self.valid));
        map.insert("message".into(), Value::String(self.message.clone()));
        if let Some(model) = &self.model {
            map.insert("model".into(), Value::String(model.clone()));
        }
        Value::Object(map)
    }
}

/// The server wrapper's result (`valid: null` when the transport failed).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidateResult {
    pub valid: Option<bool>,
    pub message: String,
    pub model: Option<String>,
}

impl ValidateResult {
    /// The upstream dictionary shape.
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("valid".into(), self.valid.map_or(Value::Null, Value::Bool));
        map.insert("message".into(), Value::String(self.message.clone()));
        if let Some(model) = &self.model {
            map.insert("model".into(), Value::String(model.clone()));
        }
        Value::Object(map)
    }
}

impl From<CheckResult> for ValidateResult {
    fn from(result: CheckResult) -> Self {
        Self {
            valid: Some(result.valid),
            message: result.message,
            model: result.model,
        }
    }
}

fn send(
    transport: &dyn KeyCheckTransport,
    request: KeyCheckRequest,
) -> LlmResult<KeyCheckResponse> {
    Ok(transport.send(&request)?)
}

fn headers(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
        .collect()
}

/// `Authorization: Bearer ...`.
fn bearer_headers(api_key: &str) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    headers.insert("Authorization".into(), format!("Bearer {api_key}"));
    headers
}

/// Bearer auth plus a JSON content type.
fn bearer_json_headers(api_key: &str) -> BTreeMap<String, String> {
    let mut headers = bearer_headers(api_key);
    headers.insert("Content-Type".into(), "application/json".into());
    headers
}

/// `Authorization: Bearer ...` or `x-api-key` plus the Anthropic headers.
fn anthropic_headers(api_key: &str, bearer_auth: bool) -> BTreeMap<String, String> {
    let mut headers = headers(&[
        ("anthropic-version", "2023-06-01"),
        ("Content-Type", "application/json"),
    ]);
    if bearer_auth {
        headers.insert("Authorization".into(), format!("Bearer {api_key}"));
    } else {
        headers.insert("x-api-key".into(), api_key.to_string());
    }
    headers
}

fn anthropic_body(model: &str) -> Value {
    json!({"model": model, "max_tokens": 1, "messages": []})
}

/// Anthropic Messages API: empty messages yield a 400, not a 401, for a good key.
///
/// Parity: `key_check.py::check_anthropic`.
pub fn check_anthropic(transport: &dyn KeyCheckTransport, api_key: &str) -> LlmResult<CheckResult> {
    let request = KeyCheckRequest {
        method: "POST",
        url: "https://api.anthropic.com/v1/messages".into(),
        headers: anthropic_headers(api_key, false),
        body: Some(anthropic_body("claude-sonnet-5-5")),
    };
    let response = send(transport, request)?;
    Ok(match response.status {
        200 | 400 | 429 => CheckResult::valid("API key valid"),
        401 => CheckResult::invalid("Invalid API key"),
        403 => CheckResult::invalid("API key lacks permissions"),
        status => CheckResult::invalid(format!("Unexpected status {status}")),
    })
}

/// GET `/models` on any OpenAI-compatible API.
///
/// Parity: `key_check.py::check_openai_compatible`.
pub fn check_openai_compatible(
    transport: &dyn KeyCheckTransport,
    api_key: &str,
    endpoint: &str,
    name: &str,
) -> LlmResult<CheckResult> {
    let request = KeyCheckRequest {
        method: "GET",
        url: endpoint.to_string(),
        headers: bearer_headers(api_key),
        body: None,
    };
    let response = send(transport, request)?;
    Ok(match response.status {
        200 | 429 => CheckResult::valid(format!("{name} API key valid")),
        401 => CheckResult::invalid(format!("Invalid {name} API key")),
        403 => CheckResult::invalid(format!("{name} API key lacks permissions")),
        status => CheckResult::invalid(format!("{name} API returned status {status}")),
    })
}

/// OpenRouter root key check against GET `/models`.
///
/// Parity: `key_check.py::check_openrouter`.
pub fn check_openrouter(
    transport: &dyn KeyCheckTransport,
    api_key: &str,
    api_base: &str,
) -> LlmResult<CheckResult> {
    let endpoint = format!("{}/models", api_base.trim_end_matches('/'));
    let request = KeyCheckRequest {
        method: "GET",
        url: endpoint,
        headers: bearer_headers(api_key),
        body: None,
    };
    let response = send(transport, request)?;
    Ok(match response.status {
        200 | 429 => CheckResult::valid("OpenRouter API key valid"),
        401 => CheckResult::invalid("Invalid OpenRouter API key"),
        403 => CheckResult::invalid("OpenRouter API key lacks permissions"),
        status => CheckResult::invalid(format!("OpenRouter API returned status {status}")),
    })
}

/// Validate that an OpenRouter model id is available to this key/settings.
///
/// Parity: `key_check.py::check_openrouter_model`.
pub fn check_openrouter_model(
    transport: &dyn KeyCheckTransport,
    api_key: &str,
    model: &str,
    api_base: &str,
) -> LlmResult<CheckResult> {
    let requested_model = sanitize_openrouter_model_id(model);
    let endpoint = format!("{}/models/user", api_base.trim_end_matches('/'));
    let request = KeyCheckRequest {
        method: "GET",
        url: endpoint,
        headers: bearer_headers(api_key),
        body: None,
    };
    let response = send(transport, request)?;
    if response.status == 200 {
        let payload: Value = serde_json::from_slice(&response.body)?;
        let lookup = extract_openrouter_model_lookup(&payload);
        let normalized = normalize_openrouter_model_id(&requested_model);
        if let Some((_, matched)) = lookup.iter().find(|(key, _)| *key == normalized)
            && !matched.is_empty()
        {
            return Ok(CheckResult {
                valid: true,
                message: format!("OpenRouter model is available: {matched}"),
                model: Some(matched.clone()),
            });
        }
        return Ok(CheckResult::invalid(format_openrouter_model_unavailable(
            &requested_model,
            &lookup,
        )));
    }
    match response.status {
        429 => Ok(CheckResult::valid(
            "OpenRouter model check rate-limited; assuming model is reachable",
        )),
        401 => Ok(CheckResult::invalid("Invalid OpenRouter API key")),
        403 => Ok(CheckResult::invalid("OpenRouter API key lacks permissions")),
        400 | 404 | 422 => {
            let detail = extract_error_message(&response.body);
            let base = format!(
                "OpenRouter model is not available for this key/settings: {requested_model}"
            );
            Ok(CheckResult::invalid(if detail.is_empty() {
                base
            } else {
                format!("{base}. {detail}")
            }))
        }
        status => {
            let detail = extract_error_message(&response.body);
            let suffix = if detail.is_empty() {
                String::new()
            } else {
                format!(": {detail}")
            };
            Ok(CheckResult::invalid(format!(
                "OpenRouter model check returned status {status}{suffix}"
            )))
        }
    }
}

/// MiniMax does not support GET /models; probe its native chat endpoint.
///
/// Parity: `key_check.py::check_minimax`.
pub fn check_minimax(
    transport: &dyn KeyCheckTransport,
    api_key: &str,
    api_base: &str,
) -> LlmResult<CheckResult> {
    let request = KeyCheckRequest {
        method: "POST",
        url: format!("{}/text/chatcompletion_v2", api_base.trim_end_matches('/')),
        headers: bearer_json_headers(api_key),
        body: Some(json!({"model": "MiniMax-M2.5", "messages": []})),
    };
    let response = send(transport, request)?;
    Ok(match response.status {
        200 | 400 | 422 | 429 => CheckResult::valid("MiniMax API key valid"),
        401 => CheckResult::invalid("Invalid MiniMax API key"),
        403 => CheckResult::invalid("MiniMax API key lacks permissions"),
        status => CheckResult::invalid(format!("MiniMax API returned status {status}")),
    })
}

/// POST empty messages to an Anthropic-compatible endpoint.
///
/// Parity: `key_check.py::check_anthropic_compatible`.
pub fn check_anthropic_compatible(
    transport: &dyn KeyCheckTransport,
    api_key: &str,
    endpoint: &str,
    name: &str,
    model: &str,
    bearer_auth: bool,
) -> LlmResult<CheckResult> {
    let request = KeyCheckRequest {
        method: "POST",
        url: endpoint.to_string(),
        headers: anthropic_headers(api_key, bearer_auth),
        body: Some(anthropic_body(model)),
    };
    let response = send(transport, request)?;
    Ok(match response.status {
        200 | 400 | 429 => CheckResult::valid(format!("{name} API key valid")),
        401 => CheckResult::invalid(format!("Invalid {name} API key")),
        403 => CheckResult::invalid(format!("{name} API key lacks permissions")),
        status => CheckResult::invalid(format!("{name} API returned status {status}")),
    })
}

/// Gemini: list models with query-param auth.
///
/// Parity: `key_check.py::check_gemini`.
pub fn check_gemini(transport: &dyn KeyCheckTransport, api_key: &str) -> LlmResult<CheckResult> {
    let request = KeyCheckRequest {
        method: "GET",
        url: format!(
            "https://generativelanguage.googleapis.com/v1beta/models?key={}",
            percent_encode(api_key)
        ),
        headers: BTreeMap::new(),
        body: None,
    };
    let response = send(transport, request)?;
    Ok(match response.status {
        200 | 429 => CheckResult::valid("Gemini API key valid"),
        400 | 401 | 403 => CheckResult::invalid("Invalid Gemini API key"),
        status => CheckResult::invalid(format!("Gemini API returned status {status}")),
    })
}

/// Validate `api_key` for `provider`, honouring a custom `api_base`.
///
/// Providers without a known check are reported valid with "No health check".
///
/// Parity: `key_check.py::check_key`.
pub fn check_key(
    transport: &dyn KeyCheckTransport,
    provider: &str,
    api_key: &str,
    api_base: Option<&str>,
    model: Option<&str>,
) -> LlmResult<CheckResult> {
    let base = api_base.unwrap_or_default().trim();
    let model = model.unwrap_or_default();

    if provider == "openrouter" && !model.is_empty() {
        let base = if base.is_empty() {
            OPENROUTER_API_BASE
        } else {
            base
        };
        return check_openrouter_model(transport, api_key, model, base);
    }
    if !base.is_empty() && provider == "minimax" {
        return check_minimax(transport, api_key, base);
    }
    if !base.is_empty() && provider == "openrouter" {
        return check_openrouter(transport, api_key, base);
    }
    if !base.is_empty() && provider == "kimi" {
        let model = if model.is_empty() { "kimi-k2.6" } else { model };
        return check_anthropic_compatible(
            transport,
            api_key,
            &format!("{}/v1/messages", base.trim_end_matches('/')),
            "Kimi",
            model,
            false,
        );
    }
    if !base.is_empty() && provider == "hive" {
        let model = if model.is_empty() { "queen" } else { model };
        return check_anthropic_compatible(
            transport,
            api_key,
            &format!("{}/v1/messages", base.trim_end_matches('/')),
            "Hive",
            model,
            true,
        );
    }
    if !base.is_empty() {
        let name = if provider == "zai" {
            "ZAI"
        } else {
            "Custom provider"
        };
        return check_openai_compatible(
            transport,
            api_key,
            &format!("{}/models", base.trim_end_matches('/')),
            name,
        );
    }

    match provider {
        "anthropic" => check_anthropic(transport, api_key),
        "openai" => check_openai_compatible(
            transport,
            api_key,
            "https://api.openai.com/v1/models",
            "OpenAI",
        ),
        "gemini" => check_gemini(transport, api_key),
        "groq" => check_openai_compatible(
            transport,
            api_key,
            "https://api.groq.com/openai/v1/models",
            "Groq",
        ),
        "cerebras" => check_openai_compatible(
            transport,
            api_key,
            "https://api.cerebras.ai/v1/models",
            "Cerebras",
        ),
        "openrouter" => check_openrouter(transport, api_key, OPENROUTER_API_BASE),
        "deepseek" => check_openai_compatible(
            transport,
            api_key,
            "https://api.deepseek.com/v1/models",
            "DeepSeek",
        ),
        "together" => check_openai_compatible(
            transport,
            api_key,
            "https://api.together.xyz/v1/models",
            "Together AI",
        ),
        "mistral" => check_openai_compatible(
            transport,
            api_key,
            "https://api.mistral.ai/v1/models",
            "Mistral",
        ),
        "xai" => check_openai_compatible(transport, api_key, "https://api.x.ai/v1/models", "xAI"),
        "perplexity" => check_openai_compatible(
            transport,
            api_key,
            "https://api.perplexity.ai/v1/models",
            "Perplexity",
        ),
        "minimax" => check_minimax(transport, api_key, MINIMAX_API_BASE),
        "kimi" => {
            let model = if model.is_empty() { "kimi-k2.6" } else { model };
            check_anthropic_compatible(
                transport,
                api_key,
                &format!("{KIMI_API_BASE}/v1/messages"),
                "Kimi",
                model,
                false,
            )
        }
        "hive" => {
            let model = if model.is_empty() { "queen" } else { model };
            check_anthropic_compatible(
                transport,
                api_key,
                &format!("{HIVE_LLM_ENDPOINT}/v1/messages"),
                "Hive",
                model,
                true,
            )
        }
        other => Ok(CheckResult::valid(format!("No health check for {other}"))),
    }
}

/// Server wrapper: lowercases the provider and turns transport failures into
/// `valid: null`.
///
/// Parity: Go reference `keycheck.go::ValidateProviderKey`; the Python server
/// route performs the same wrapping.
pub fn validate_provider_key(
    transport: &dyn KeyCheckTransport,
    provider: &str,
    api_key: &str,
    api_base: Option<&str>,
    model: Option<&str>,
) -> ValidateResult {
    match check_key(
        transport,
        &provider.to_lowercase(),
        api_key,
        api_base,
        model,
    ) {
        Ok(result) => result.into(),
        Err(err) => ValidateResult {
            valid: None,
            message: format!("Validation error: {err}"),
            model: None,
        },
    }
}

/// Best-effort provider error message extraction.
///
/// Parity: `key_check.py::_extract_error_message`.
pub fn extract_error_message(body: &[u8]) -> String {
    let Ok(payload) = serde_json::from_slice::<Value>(body) else {
        let text = String::from_utf8_lossy(body);
        let trimmed = text.trim();
        return trimmed.chars().take(240).collect();
    };
    let Some(object) = payload.as_object() else {
        return String::new();
    };
    if let Some(Value::Object(error)) = object.get("error")
        && let Some(Value::String(message)) = error.get("message")
        && !message.trim().is_empty()
    {
        return message.trim().to_string();
    }
    if let Some(Value::String(error)) = object.get("error")
        && !error.trim().is_empty()
    {
        return error.trim().to_string();
    }
    if let Some(Value::String(message)) = object.get("message")
        && !message.trim().is_empty()
    {
        return message.trim().to_string();
    }
    String::new()
}

/// Sanitize a pasted OpenRouter model id into a comparable slug.
///
/// Parity: `key_check.py::_sanitize_openrouter_model_id`, minus NFKC
/// normalization (no Unicode-normalization crate in the RT-02 dependency set;
/// the Go reference also skips NFKC). Control/format characters, separator
/// look-alikes, whitespace and a leading `openrouter/` are handled.
pub fn sanitize_openrouter_model_id(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if is_control_or_format(ch) {
            continue;
        }
        let ch = match ch {
            '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2015}'
            | '\u{2212}' => '-',
            '\u{2044}' | '\u{2215}' | '\u{29f8}' | '\u{ff0f}' => '/',
            other => other,
        };
        if ch.is_whitespace() {
            continue;
        }
        out.push(ch);
    }
    if out.to_lowercase().starts_with("openrouter/")
        && let Some(index) = out.find('/')
    {
        out = out[index + 1..].to_string();
    }
    out
}

/// Normalized OpenRouter id for exact/alias matching.
pub fn normalize_openrouter_model_id(value: &str) -> String {
    sanitize_openrouter_model_id(value).to_lowercase()
}

/// Map normalized model ids/aliases to a preferred canonical display slug.
///
/// Parity: `key_check.py::_extract_openrouter_model_lookup`. Returns an
/// ordered map (first insertion wins its position; later values replace).
pub fn extract_openrouter_model_lookup(payload: &Value) -> Vec<(String, String)> {
    let Some(object) = payload.as_object() else {
        return Vec::new();
    };
    let Some(Value::Array(data)) = object.get("data") else {
        return Vec::new();
    };
    let mut lookup: Vec<(String, String)> = Vec::new();
    for item in data {
        let Some(details) = item.as_object() else {
            continue;
        };
        let mut candidates = Vec::with_capacity(2);
        for field in ["id", "canonical_slug"] {
            if let Some(Value::String(value)) = details.get(field) {
                let sanitized = sanitize_openrouter_model_id(value);
                if !sanitized.is_empty() {
                    candidates.push(sanitized);
                }
            }
        }
        let Some(preferred) = candidates.last().cloned() else {
            continue;
        };
        for candidate in candidates {
            let key = normalize_openrouter_model_id(&candidate);
            if let Some(entry) = lookup.iter_mut().find(|(existing, _)| *existing == key) {
                entry.1 = preferred.clone();
            } else {
                lookup.push((key, preferred.clone()));
            }
        }
    }
    lookup
}

/// The not-found message with close-match suggestions.
///
/// Parity: `key_check.py::_format_openrouter_model_unavailable`.
pub fn format_openrouter_model_unavailable(model: &str, lookup: &[(String, String)]) -> String {
    let normalized = normalize_openrouter_model_id(model);
    let possibilities: Vec<String> = lookup.iter().map(|(key, _)| key.clone()).collect();
    let suggestions: Vec<String> = best_close_match(&normalized, &possibilities, 0.6)
        .into_iter()
        .filter_map(|key| {
            lookup
                .iter()
                .find(|(candidate, _)| *candidate == key)
                .map(|(_, preferred)| preferred.clone())
        })
        .collect();
    let base = format!("OpenRouter model is not available for this key/settings: {model}");
    if suggestions.is_empty() {
        base
    } else {
        format!("{base}. Closest matches: {}", suggestions.join(", "))
    }
}

/// Best match above `cutoff`, ties broken by the lexicographically greater
/// candidate (Python `difflib.get_close_matches` sorts `(ratio, value)`
/// descending and takes the first).
fn best_close_match(word: &str, possibilities: &[String], cutoff: f64) -> Option<String> {
    let mut best: Option<(f64, &String)> = None;
    for candidate in possibilities {
        let score = sequence_ratio(candidate, word);
        if score < cutoff {
            continue;
        }
        let better = match best {
            None => true,
            Some((best_score, best_candidate)) => {
                score > best_score || (score == best_score && candidate > best_candidate)
            }
        };
        if better {
            best = Some((score, candidate));
        }
    }
    best.map(|(_, candidate)| candidate.clone())
}

/// `difflib.SequenceMatcher.ratio` proxy using longest-common-subsequence
/// length: `2 * M / (len(a) + len(b))`.
fn sequence_ratio(left: &str, right: &str) -> f64 {
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();
    let total = left.len() + right.len();
    if total == 0 {
        return 1.0;
    }
    let mut previous = vec![0_usize; right.len() + 1];
    let mut current = vec![0_usize; right.len() + 1];
    for left_char in &left {
        for (index, right_char) in right.iter().enumerate() {
            current[index + 1] = if left_char == right_char {
                previous[index] + 1
            } else {
                previous[index + 1].max(current[index])
            };
        }
        std::mem::swap(&mut previous, &mut current);
        current.fill(0);
    }
    (2 * previous[right.len()]) as f64 / total as f64
}

/// Python `unicode.category(ch) in {"Cc", "Cf"}` for the ranges that appear in
/// pasted model ids. This is an explicit range list rather than a full Unicode
/// table; unknown format characters pass through (documented approximation).
fn is_control_or_format(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0000..=0x001F
            | 0x007F..=0x009F
            | 0x00AD
            | 0x061C
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

/// Percent-encode bytes outside the RFC 3986 unreserved set (httpx-compatible
/// enough for a query-parameter API key).
fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct FakeTransport {
        responses: Mutex<VecDeque<Result<KeyCheckResponse, KeyCheckTransportError>>>,
        requests: Mutex<Vec<KeyCheckRequest>>,
        hits: AtomicUsize,
    }

    impl FakeTransport {
        fn new(responses: Vec<Result<KeyCheckResponse, KeyCheckTransportError>>) -> Arc<Self> {
            let transport = FakeTransport::default();
            transport.responses.lock().unwrap().extend(responses);
            Arc::new(transport)
        }

        fn ok(status: u16, body: &str) -> Result<KeyCheckResponse, KeyCheckTransportError> {
            Ok(KeyCheckResponse {
                status,
                body: body.as_bytes().to_vec(),
            })
        }

        fn recorded(&self) -> KeyCheckRequest {
            self.requests.lock().unwrap().last().cloned().unwrap()
        }

        fn hits(&self) -> usize {
            self.hits.load(Ordering::SeqCst)
        }
    }

    impl KeyCheckTransport for FakeTransport {
        fn send(
            &self,
            request: &KeyCheckRequest,
        ) -> Result<KeyCheckResponse, KeyCheckTransportError> {
            self.hits.fetch_add(1, Ordering::SeqCst);
            self.requests.lock().unwrap().push(request.clone());
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err(KeyCheckTransportError("no scripted response".into())))
        }
    }

    fn check(
        responses: Vec<Result<KeyCheckResponse, KeyCheckTransportError>>,
        provider: &str,
        model: Option<&str>,
    ) -> (CheckResult, Arc<FakeTransport>) {
        let transport = FakeTransport::new(responses);
        let result = check_key(&*transport, provider, "test-key", None, model).unwrap();
        (result, transport)
    }

    // Parity: core/tests/test_check_llm_key_openrouter.py::test_check_openrouter_200
    #[test]
    fn check_openrouter_200() {
        let (result, transport) = check(vec![FakeTransport::ok(200, "")], "openrouter", None);
        assert_eq!(result, CheckResult::valid("OpenRouter API key valid"));
        let request = transport.recorded();
        assert_eq!(request.url, "https://openrouter.ai/api/v1/models");
        assert_eq!(
            request.headers,
            headers(&[("Authorization", "Bearer test-key")])
        );
        assert_eq!(request.method, "GET");
    }

    // Parity: core/tests/test_check_llm_key_openrouter.py::test_check_openrouter_401
    #[test]
    fn check_openrouter_401() {
        let (result, _) = check(vec![FakeTransport::ok(401, "")], "openrouter", None);
        assert_eq!(result, CheckResult::invalid("Invalid OpenRouter API key"));
    }

    // Parity: core/tests/test_check_llm_key_openrouter.py::test_check_openrouter_403
    #[test]
    fn check_openrouter_403() {
        let (result, _) = check(vec![FakeTransport::ok(403, "")], "openrouter", None);
        assert_eq!(
            result,
            CheckResult::invalid("OpenRouter API key lacks permissions")
        );
    }

    // Parity: core/tests/test_check_llm_key_openrouter.py::test_check_openrouter_429
    #[test]
    fn check_openrouter_429() {
        let (result, _) = check(vec![FakeTransport::ok(429, "")], "openrouter", None);
        assert_eq!(result, CheckResult::valid("OpenRouter API key valid"));
    }

    // Parity: core/tests/test_check_llm_key_openrouter.py::test_check_anthropic_compatible_uses_requested_model
    #[test]
    fn anthropic_compatible_uses_requested_model() {
        let (result, transport) =
            check(vec![FakeTransport::ok(400, "")], "kimi", Some("kimi-k2.6"));
        assert_eq!(result, CheckResult::valid("Kimi API key valid"));
        assert_eq!(transport.recorded().body.unwrap()["model"], "kimi-k2.6");
        assert_eq!(
            transport.recorded().url,
            "https://api.kimi.com/coding/v1/messages"
        );
    }

    // Parity: core/tests/test_check_llm_key_openrouter.py::test_check_openrouter_model_200
    #[test]
    fn check_openrouter_model_200() {
        let (result, transport) = check(
            vec![FakeTransport::ok(
                200,
                r#"{"data":[{"id":"openai/gpt-4o-mini","canonical_slug":"openai/gpt-4o-mini"}]}"#,
            )],
            "openrouter",
            Some("openai/gpt-4o-mini"),
        );
        assert_eq!(
            result,
            CheckResult {
                valid: true,
                message: "OpenRouter model is available: openai/gpt-4o-mini".into(),
                model: Some("openai/gpt-4o-mini".into()),
            }
        );
        assert_eq!(
            transport.recorded().url,
            "https://openrouter.ai/api/v1/models/user"
        );
    }

    // Parity: core/tests/test_check_llm_key_openrouter.py::test_check_openrouter_model_200_matches_canonical_slug
    #[test]
    fn check_openrouter_model_200_matches_canonical_slug() {
        let (result, _) = check(
            vec![FakeTransport::ok(
                200,
                r#"{"data":[{"id":"mistralai/mistral-small-4","canonical_slug":"mistralai/mistral-small-2603"}]}"#,
            )],
            "openrouter",
            Some("mistralai/mistral-small-2603"),
        );
        assert_eq!(
            result,
            CheckResult {
                valid: true,
                message: "OpenRouter model is available: mistralai/mistral-small-2603".into(),
                model: Some("mistralai/mistral-small-2603".into()),
            }
        );
    }

    // Parity: core/tests/test_check_llm_key_openrouter.py::test_check_openrouter_model_200_sanitizes_pasted_unicode
    #[test]
    fn check_openrouter_model_200_sanitizes_pasted_unicode() {
        let (result, _) = check(
            vec![FakeTransport::ok(
                200,
                r#"{"data":[{"id":"z-ai/glm-5-turbo","canonical_slug":"z-ai/glm-5-turbo"}]}"#,
            )],
            "openrouter",
            Some("openrouter/z-ai\u{200b}/glm\u{2011}5\u{2011}turbo"),
        );
        assert_eq!(
            result,
            CheckResult {
                valid: true,
                message: "OpenRouter model is available: z-ai/glm-5-turbo".into(),
                model: Some("z-ai/glm-5-turbo".into()),
            }
        );
    }

    // Parity: core/tests/test_check_llm_key_openrouter.py::test_check_openrouter_model_200_not_found_with_suggestions
    #[test]
    fn check_openrouter_model_200_not_found_with_suggestions() {
        let (result, _) = check(
            vec![FakeTransport::ok(
                200,
                r#"{"data":[{"id":"z-ai/glm-5-turbo"},{"id":"z-ai/glm-4.6v"}]}"#,
            )],
            "openrouter",
            Some("z-ai/glm-5-turb"),
        );
        assert_eq!(
            result,
            CheckResult::invalid(
                "OpenRouter model is not available for this key/settings: z-ai/glm-5-turb. Closest matches: z-ai/glm-5-turbo"
            )
        );
    }

    // Parity: core/tests/test_check_llm_key_openrouter.py::test_check_openrouter_model_404_with_error_message
    #[test]
    fn check_openrouter_model_404_with_error_message() {
        let (result, _) = check(
            vec![FakeTransport::ok(
                404,
                r#"{"error":{"message":"No endpoints available for this model"}}"#,
            )],
            "openrouter",
            Some("openai/gpt-4o-mini"),
        );
        assert_eq!(
            result,
            CheckResult::invalid(
                "OpenRouter model is not available for this key/settings: openai/gpt-4o-mini. No endpoints available for this model"
            )
        );
    }

    // Parity: core/tests/test_check_llm_key_openrouter.py::test_check_openrouter_model_429
    #[test]
    fn check_openrouter_model_429() {
        let (result, _) = check(
            vec![FakeTransport::ok(429, "")],
            "openrouter",
            Some("openai/gpt-4o-mini"),
        );
        assert_eq!(
            result,
            CheckResult::valid("OpenRouter model check rate-limited; assuming model is reachable")
        );
    }

    // Parity: core/tests/test_key_check_packaged.py::test_server_validates_a_key_without_the_repo_scripts_dir
    #[test]
    fn validate_provider_key_lowercases_and_hits_openai() {
        let transport = FakeTransport::new(vec![FakeTransport::ok(200, "{}")]);
        let result = validate_provider_key(&*transport, "OpenAI", "sk-test", None, None);
        assert_eq!(result.valid, Some(true));
        assert_eq!(result.message, "OpenAI API key valid");
        assert_eq!(transport.recorded().url, "https://api.openai.com/v1/models");
    }

    // Parity: core/tests/test_key_check_packaged.py::test_custom_api_base_is_checked_at_its_models_endpoint
    #[test]
    fn custom_api_base_is_checked_at_its_models_endpoint() {
        let transport = FakeTransport::new(vec![FakeTransport::ok(200, "{}")]);
        let result = validate_provider_key(
            &*transport,
            "zai",
            "sk-test",
            Some("https://api.z.ai/v1/"),
            None,
        );
        assert_eq!(result.valid, Some(true));
        assert_eq!(transport.recorded().url, "https://api.z.ai/v1/models");
    }

    // Parity-exempt: core/tests has no test for the server's exception wrapper.
    #[test]
    fn validate_provider_key_wraps_errors() {
        let transport = FakeTransport::new(vec![Err(KeyCheckTransportError("boom".into()))]);
        let result = validate_provider_key(&*transport, "OpenAI", "sk-test", None, None);
        assert_eq!(result.valid, None);
        assert!(result.message.starts_with("Validation error: "));
        assert_eq!(result.to_json()["valid"], Value::Null);
    }

    // Parity-exempt: no Python test module covers the provider dispatch table.
    #[test]
    fn unknown_provider_has_no_health_check() {
        let transport = FakeTransport::new(Vec::new());
        let result = check_key(&*transport, "mystery", "sk-test", None, None).unwrap();
        assert_eq!(result, CheckResult::valid("No health check for mystery"));
        assert_eq!(transport.hits(), 0);
    }

    // Parity-exempt: no Python test module covers the custom-base branches.
    #[test]
    fn custom_base_provider_branches() {
        let cases = [
            (
                "minimax",
                "https://mini.test/v1",
                "https://mini.test/v1/text/chatcompletion_v2",
                "MiniMax",
            ),
            (
                "kimi",
                "https://kimi.test",
                "https://kimi.test/v1/messages",
                "Kimi",
            ),
            (
                "hive",
                "https://hive.test",
                "https://hive.test/v1/messages",
                "Hive",
            ),
            (
                "zai",
                "https://zai.test/v1",
                "https://zai.test/v1/models",
                "ZAI",
            ),
        ];
        for (provider, base, url, name) in cases {
            let transport = FakeTransport::new(vec![FakeTransport::ok(200, "{}")]);
            let result = check_key(&*transport, provider, "sk-test", Some(base), None).unwrap();
            assert!(result.valid, "{provider}");
            assert_eq!(transport.recorded().url, url, "{provider}");
            assert!(
                result.message.starts_with(name),
                "{provider}: {}",
                result.message
            );
        }
    }

    #[test]
    fn hive_and_kimi_default_models_and_auth() {
        let transport = FakeTransport::new(vec![FakeTransport::ok(400, "")]);
        let result = check_key(&*transport, "hive", "key", None, None).unwrap();
        assert!(result.valid);
        let request = transport.recorded();
        assert_eq!(request.url, "https://llm.open-hive.com/v1/messages");
        assert_eq!(request.body.unwrap()["model"], "queen");
        assert_eq!(request.headers["Authorization"], "Bearer key");

        let transport = FakeTransport::new(vec![FakeTransport::ok(400, "")]);
        check_key(&*transport, "kimi", "key", None, None).unwrap();
        let request = transport.recorded();
        assert_eq!(request.headers["x-api-key"], "key");
        assert_eq!(request.body.unwrap()["model"], "kimi-k2.6");
    }

    #[test]
    fn anthropic_request_shape() {
        let transport = FakeTransport::new(vec![FakeTransport::ok(400, "")]);
        let result = check_key(&*transport, "anthropic", "sk-ant", None, None).unwrap();
        assert_eq!(result, CheckResult::valid("API key valid"));
        let request = transport.recorded();
        assert_eq!(request.url, "https://api.anthropic.com/v1/messages");
        assert_eq!(request.headers["x-api-key"], "sk-ant");
        assert_eq!(request.headers["anthropic-version"], "2023-06-01");
        assert_eq!(request.headers["Content-Type"], "application/json");
        assert_eq!(
            request.body.unwrap(),
            json!({"model": "claude-sonnet-5-5", "max_tokens": 1, "messages": []})
        );
    }

    #[test]
    fn gemini_uses_query_param_auth_and_percent_encoding() {
        let transport = FakeTransport::new(vec![FakeTransport::ok(200, "")]);
        check_key(&*transport, "gemini", "a b/c", None, None).unwrap();
        assert_eq!(
            transport.recorded().url,
            "https://generativelanguage.googleapis.com/v1beta/models?key=a%20b%2Fc"
        );
        let transport = FakeTransport::new(vec![FakeTransport::ok(401, "")]);
        let result = check_key(&*transport, "gemini", "k", None, None).unwrap();
        assert_eq!(result, CheckResult::invalid("Invalid Gemini API key"));
    }

    // Parity-exempt: no Python test module covers these helpers directly.
    #[test]
    fn extract_error_message_variants() {
        let cases: [(&str, &str); 5] = [
            (r#"{"error":{"message":" nested "}}"#, "nested"),
            (r#"{"error":"flat"}"#, "flat"),
            (r#"{"message":"top"}"#, "top"),
            (r#"{"error":{"message":7}}"#, ""),
            ("plain text", "plain text"),
        ];
        for (body, want) in cases {
            assert_eq!(extract_error_message(body.as_bytes()), want, "{body}");
        }
        let long = "x".repeat(300);
        assert_eq!(extract_error_message(long.as_bytes()).chars().count(), 240);
    }

    // Parity-exempt: no Python test module covers sanitize directly.
    #[test]
    fn sanitize_openrouter_model_id_cases() {
        let cases: [(&str, &str); 5] = [
            ("openrouter/z-ai/glm-5", "z-ai/glm-5"),
            ("OpenRouter/z-ai/glm-5", "z-ai/glm-5"),
            (" z-ai / glm\u{2014}5 ", "z-ai/glm-5"),
            ("z-ai\u{ff0f}glm-5", "z-ai/glm-5"),
            ("plain", "plain"),
        ];
        for (input, want) in cases {
            assert_eq!(sanitize_openrouter_model_id(input), want, "{input}");
        }
        assert_eq!(normalize_openrouter_model_id("Z-AI/GLM-5"), "z-ai/glm-5");
        assert_eq!(sanitize_openrouter_model_id("a\u{0007}b\u{00ad}c"), "abc");
    }

    // Parity-exempt: no Python test module covers closeMatches directly.
    #[test]
    fn close_matches_use_difflib_tie_break() {
        let possibilities = vec!["abd".to_string(), "abe".to_string()];
        assert_eq!(
            best_close_match("abc", &possibilities, 0.6).as_deref(),
            Some("abe")
        );
        assert!(best_close_match("zzz", &["abc".to_string()], 0.6).is_none());
        assert_eq!(sequence_ratio("", ""), 1.0);
        assert_eq!(sequence_ratio("abc", "abc"), 1.0);
    }

    #[test]
    fn check_result_json_shapes() {
        let valid = CheckResult {
            valid: true,
            message: "ok".into(),
            model: Some("m".into()),
        };
        assert_eq!(
            valid.to_json(),
            json!({"valid": true, "message": "ok", "model": "m"})
        );
        let invalid = CheckResult::invalid("nope");
        assert_eq!(
            invalid.to_json(),
            json!({"valid": false, "message": "nope"})
        );
        let wrapped: ValidateResult = invalid.into();
        assert_eq!(wrapped.valid, Some(false));
    }
}
