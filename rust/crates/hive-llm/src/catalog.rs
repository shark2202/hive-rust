//! Curated model catalogue: `model_catalog.json` parsing, validation and lookups.
//!
//! Trace: RT-02. Upstream: `framework/llm/model_catalog.py` and
//! `framework/llm/model_catalog.json` (copied verbatim into `src/` so the
//! binary is self-contained). Reference: `go_hive/go-hive/internal/llm/catalog.go`.
//!
//! The catalogue is embedded with [`include_str!`] and validated with the same
//! rules as upstream: providers must declare a non-empty `default_model` that
//! appears in a non-empty `models` list, model ids are unique per provider,
//! token limits are positive integers, and optional pricing only accepts the
//! four recognised USD-per-million-token keys.
//!
//! Key order is preserved (the workspace enables `serde_json/preserve_order`),
//! so provider, model and preset iteration matches the JSON document exactly.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use serde_json::{Map, Value};

use crate::error::{LlmError, LlmResult};
use crate::py_repr;

/// The embedded curated catalogue.
pub const EMBEDDED_CATALOG: &str = include_str!("model_catalog.json");

/// Providers usable only through Hive's managed cloud proxy.
pub const MANAGED_CLOUD_PROVIDERS: &[&str] = &["hive"];

/// Upstream error type name kept on messages.
pub const MODEL_CATALOG_ERROR: &str = "ModelCatalogError";

/// One model entry from a provider's curated list.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelEntry {
    pub id: String,
    pub label: String,
    pub recommended: bool,
    pub max_tokens: i64,
    pub max_context_tokens: i64,
    /// `None` means the field was absent (unknown models default to vision).
    pub supports_vision: Option<bool>,
    pub pricing_usd_per_mtok: Option<Pricing>,
}

/// Optional `pricing_usd_per_mtok` block.
#[derive(Clone, Debug, PartialEq)]
pub struct Pricing {
    pub input: f64,
    pub output: f64,
    pub cache_read: Option<f64>,
    pub cache_creation: Option<f64>,
}

impl Pricing {
    /// Look up one rate by its upstream key.
    pub fn get(&self, key: &str) -> Option<f64> {
        match key {
            "input" => Some(self.input),
            "output" => Some(self.output),
            "cache_read" => self.cache_read,
            "cache_creation" => self.cache_creation,
            _ => None,
        }
    }

    /// The upstream dictionary shape (key order: input, output, cache_read,
    /// cache_creation; absent optional keys are omitted).
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("input".into(), number(self.input));
        map.insert("output".into(), number(self.output));
        if let Some(rate) = self.cache_read {
            map.insert("cache_read".into(), number(rate));
        }
        if let Some(rate) = self.cache_creation {
            map.insert("cache_creation".into(), number(rate));
        }
        Value::Object(map)
    }
}

fn number(value: f64) -> Value {
    // INFALLIBLE: catalogue prices are finite JSON numbers; fall back to 0.0
    // only if a caller hands us a non-finite float.
    Value::from(serde_json::Number::from_f64(value).unwrap_or_else(|| serde_json::Number::from(0)))
}

impl ModelEntry {
    /// The upstream dictionary shape for this entry (file key order).
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("id".into(), Value::String(self.id.clone()));
        map.insert("label".into(), Value::String(self.label.clone()));
        map.insert("recommended".into(), Value::Bool(self.recommended));
        map.insert("max_tokens".into(), Value::from(self.max_tokens));
        map.insert(
            "max_context_tokens".into(),
            Value::from(self.max_context_tokens),
        );
        if let Some(pricing) = &self.pricing_usd_per_mtok {
            map.insert("pricing_usd_per_mtok".into(), pricing.to_json());
        }
        if let Some(vision) = self.supports_vision {
            map.insert("supports_vision".into(), Value::Bool(vision));
        }
        Value::Object(map)
    }
}

/// One provider's default and curated models.
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderInfo {
    pub default_model: String,
    pub models: Vec<ModelEntry>,
}

/// One selectable model inside a preset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelChoice {
    pub id: String,
    pub label: String,
    pub recommended: bool,
}

/// One subscription/routing preset.
#[derive(Clone, Debug, PartialEq)]
pub struct Preset {
    pub provider: String,
    pub model: Option<String>,
    pub api_base: Option<String>,
    pub api_key_env_var: Option<String>,
    pub max_tokens: i64,
    pub max_context_tokens: i64,
    pub model_choices: Option<Vec<ModelChoice>>,
}

impl Preset {
    /// The upstream dictionary shape for this preset.
    pub fn to_json(&self) -> Value {
        let mut map = Map::new();
        map.insert("provider".into(), Value::String(self.provider.clone()));
        if let Some(model) = &self.model {
            map.insert("model".into(), Value::String(model.clone()));
        }
        if let Some(api_base) = &self.api_base {
            map.insert("api_base".into(), Value::String(api_base.clone()));
        }
        if let Some(env) = &self.api_key_env_var {
            map.insert("api_key_env_var".into(), Value::String(env.clone()));
        }
        map.insert("max_tokens".into(), Value::from(self.max_tokens));
        map.insert(
            "max_context_tokens".into(),
            Value::from(self.max_context_tokens),
        );
        if let Some(choices) = &self.model_choices {
            let choices = choices
                .iter()
                .map(|choice| {
                    let mut choice_map = Map::new();
                    choice_map.insert("id".into(), Value::String(choice.id.clone()));
                    choice_map.insert("label".into(), Value::String(choice.label.clone()));
                    choice_map.insert("recommended".into(), Value::Bool(choice.recommended));
                    Value::Object(choice_map)
                })
                .collect();
            map.insert("model_choices".into(), Value::Array(choices));
        }
        Value::Object(map)
    }
}

/// The validated catalogue with document order preserved.
#[derive(Clone, Debug, PartialEq)]
pub struct Catalog {
    pub provider_order: Vec<String>,
    pub providers: HashMap<String, ProviderInfo>,
    pub preset_order: Vec<String>,
    pub presets: HashMap<String, Preset>,
}

impl Catalog {
    pub fn provider(&self, provider: &str) -> Option<&ProviderInfo> {
        self.providers.get(provider)
    }

    pub fn preset(&self, preset_id: &str) -> Option<&Preset> {
        self.presets.get(preset_id)
    }
}

fn require_object<'a>(value: &'a Value, path: &str) -> LlmResult<&'a Map<String, Value>> {
    value
        .as_object()
        .ok_or_else(|| LlmError::catalog(format!("{path} must be an object")))
}

fn require_array<'a>(value: &'a Value, path: &str) -> LlmResult<&'a Vec<Value>> {
    value
        .as_array()
        .ok_or_else(|| LlmError::catalog(format!("{path} must be an array")))
}

fn non_empty_string(value: Option<&Value>, path: &str) -> LlmResult<String> {
    match value {
        Some(Value::String(text)) if !text.trim().is_empty() => Ok(text.clone()),
        _ => Err(LlmError::catalog(format!(
            "{path} must be a non-empty string"
        ))),
    }
}

fn optional_non_empty_string(value: Option<&Value>, path: &str) -> LlmResult<Option<String>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) if !text.trim().is_empty() => Ok(Some(text.clone())),
        _ => Err(LlmError::catalog(format!(
            "{path} must be a non-empty string when present"
        ))),
    }
}

fn bool_value(value: Option<&Value>, path: &str) -> LlmResult<bool> {
    match value {
        Some(Value::Bool(flag)) => Ok(*flag),
        _ => Err(LlmError::catalog(format!("{path} must be a boolean"))),
    }
}

fn positive_int(value: Option<&Value>, path: &str) -> LlmResult<i64> {
    match value {
        Some(Value::Number(number)) => number
            .as_i64()
            .filter(|n| *n > 0)
            .ok_or_else(|| LlmError::catalog(format!("{path} must be a positive integer"))),
        _ => Err(LlmError::catalog(format!(
            "{path} must be a positive integer"
        ))),
    }
}

fn parse_pricing(value: &Value, path: &str) -> LlmResult<Pricing> {
    let map = require_object(value, path)?;
    for key in ["input", "output"] {
        if !map.contains_key(key) {
            return Err(LlmError::catalog(format!("{path}.{key} is required")));
        }
    }

    let mut input = None;
    let mut output = None;
    let mut cache_read = None;
    let mut cache_creation = None;
    for (key, rate) in map {
        if !matches!(
            key.as_str(),
            "input" | "output" | "cache_read" | "cache_creation"
        ) {
            return Err(LlmError::catalog(format!(
                "{path}.{key} is not a recognized pricing field"
            )));
        }
        let Some(rate) = rate.as_f64().filter(|rate| *rate >= 0.0) else {
            return Err(LlmError::catalog(format!(
                "{path}.{key} must be a non-negative number"
            )));
        };
        match key.as_str() {
            "input" => input = Some(rate),
            "output" => output = Some(rate),
            "cache_read" => cache_read = Some(rate),
            _ => cache_creation = Some(rate),
        }
    }

    // Present because the required-key check above passed.
    let input = input.ok_or_else(|| LlmError::catalog(format!("{path}.input is required")))?;
    let output = output.ok_or_else(|| LlmError::catalog(format!("{path}.output is required")))?;
    Ok(Pricing {
        input,
        output,
        cache_read,
        cache_creation,
    })
}

/// Parse and validate a catalogue document.
///
/// Mirrors `_validate_model_catalog` in `framework/llm/model_catalog.py`.
pub fn parse_catalog(raw: &str) -> LlmResult<Catalog> {
    let root: Value = serde_json::from_str(raw)
        .map_err(|err| LlmError::catalog(format!("Model catalogue JSON is invalid: {err}")))?;
    let root_map = root
        .as_object()
        .ok_or_else(|| LlmError::catalog("root must be an object"))?;

    let providers_value = root_map.get("providers").unwrap_or(&Value::Null);
    let providers_map = require_object(providers_value, "providers")?;

    let mut provider_order = Vec::with_capacity(providers_map.len());
    let mut providers = HashMap::with_capacity(providers_map.len());
    for (provider_id, provider_value) in providers_map {
        let provider_path = format!("providers.{provider_id}");
        let provider_map = require_object(provider_value, &provider_path)?;
        let default_model = non_empty_string(
            provider_map.get("default_model"),
            &format!("{provider_path}.default_model"),
        )?;

        let models_value = provider_map.get("models").unwrap_or(&Value::Null);
        let models_array = require_array(models_value, &format!("{provider_path}.models"))?;
        if models_array.is_empty() {
            return Err(LlmError::catalog(format!(
                "{provider_path}.models must not be empty"
            )));
        }

        let mut seen: HashSet<String> = HashSet::with_capacity(models_array.len());
        let mut default_found = false;
        let mut models = Vec::with_capacity(models_array.len());
        for (index, model_value) in models_array.iter().enumerate() {
            let model_path = format!("{provider_path}.models[{index}]");
            let model_map = require_object(model_value, &model_path)?;
            let id = non_empty_string(model_map.get("id"), &format!("{model_path}.id"))?;
            if !seen.insert(id.clone()) {
                return Err(LlmError::catalog(format!(
                    "Duplicate model id {} in {provider_path}.models",
                    py_repr(&id)
                )));
            }
            if id == default_model {
                default_found = true;
            }
            let label = non_empty_string(model_map.get("label"), &format!("{model_path}.label"))?;
            let recommended = bool_value(
                model_map.get("recommended"),
                &format!("{model_path}.recommended"),
            )?;
            let max_tokens = positive_int(
                model_map.get("max_tokens"),
                &format!("{model_path}.max_tokens"),
            )?;
            let max_context_tokens = positive_int(
                model_map.get("max_context_tokens"),
                &format!("{model_path}.max_context_tokens"),
            )?;
            let pricing_usd_per_mtok = match model_map.get("pricing_usd_per_mtok") {
                None | Some(Value::Null) => None,
                Some(pricing) => Some(parse_pricing(
                    pricing,
                    &format!("{model_path}.pricing_usd_per_mtok"),
                )?),
            };
            let supports_vision = match model_map.get("supports_vision") {
                None | Some(Value::Null) => None,
                Some(Value::Bool(flag)) => Some(*flag),
                Some(_) => {
                    return Err(LlmError::catalog(format!(
                        "{model_path}.supports_vision must be a boolean when present"
                    )));
                }
            };
            models.push(ModelEntry {
                id,
                label,
                recommended,
                max_tokens,
                max_context_tokens,
                supports_vision,
                pricing_usd_per_mtok,
            });
        }
        if !default_found {
            return Err(LlmError::catalog(format!(
                "{provider_path}.default_model={} is not present in {provider_path}.models",
                py_repr(&default_model)
            )));
        }

        provider_order.push(provider_id.clone());
        providers.insert(
            provider_id.clone(),
            ProviderInfo {
                default_model,
                models,
            },
        );
    }

    let presets_value = root_map.get("presets").unwrap_or(&Value::Null);
    let presets_map = require_object(presets_value, "presets")?;
    let mut preset_order = Vec::with_capacity(presets_map.len());
    let mut presets = HashMap::with_capacity(presets_map.len());
    for (preset_id, preset_value) in presets_map {
        let preset_path = format!("presets.{preset_id}");
        let preset_map = require_object(preset_value, &preset_path)?;
        let provider = non_empty_string(
            preset_map.get("provider"),
            &format!("{preset_path}.provider"),
        )?;
        let model =
            optional_non_empty_string(preset_map.get("model"), &format!("{preset_path}.model"))?;
        let api_base = optional_non_empty_string(
            preset_map.get("api_base"),
            &format!("{preset_path}.api_base"),
        )?;
        let api_key_env_var = optional_non_empty_string(
            preset_map.get("api_key_env_var"),
            &format!("{preset_path}.api_key_env_var"),
        )?;
        let max_tokens = positive_int(
            preset_map.get("max_tokens"),
            &format!("{preset_path}.max_tokens"),
        )?;
        let max_context_tokens = positive_int(
            preset_map.get("max_context_tokens"),
            &format!("{preset_path}.max_context_tokens"),
        )?;

        let model_choices = match preset_map.get("model_choices") {
            None | Some(Value::Null) => None,
            Some(choices_value) => {
                let choices_array =
                    require_array(choices_value, &format!("{preset_path}.model_choices"))?;
                let mut choices = Vec::with_capacity(choices_array.len());
                for (index, choice_value) in choices_array.iter().enumerate() {
                    let choice_path = format!("{preset_path}.model_choices[{index}]");
                    let choice_map = require_object(choice_value, &choice_path)?;
                    let id = non_empty_string(choice_map.get("id"), &format!("{choice_path}.id"))?;
                    let label =
                        non_empty_string(choice_map.get("label"), &format!("{choice_path}.label"))?;
                    let recommended = bool_value(
                        choice_map.get("recommended"),
                        &format!("{choice_path}.recommended"),
                    )?;
                    choices.push(ModelChoice {
                        id,
                        label,
                        recommended,
                    });
                }
                Some(choices)
            }
        };

        preset_order.push(preset_id.clone());
        presets.insert(
            preset_id.clone(),
            Preset {
                provider,
                model,
                api_base,
                api_key_env_var,
                max_tokens,
                max_context_tokens,
                model_choices,
            },
        );
    }

    Ok(Catalog {
        provider_order,
        providers,
        preset_order,
        presets,
    })
}

/// Load and validate the embedded catalogue (process-wide memoized).
///
/// Parity: `model_catalog.py::load_model_catalog` (`lru_cache(maxsize=1)`).
pub fn load_model_catalog() -> LlmResult<&'static Catalog> {
    static CACHE: OnceLock<Result<Catalog, String>> = OnceLock::new();
    match CACHE.get_or_init(|| parse_catalog(EMBEDDED_CATALOG).map_err(|err| err.to_string())) {
        Ok(catalog) => Ok(catalog),
        Err(message) => Err(LlmError::catalog(message.clone())),
    }
}

/// Whether managed cloud providers are hidden (no `HIVE_CLOUD_BASE`).
///
/// Parity: `model_catalog.py::_hide_managed_providers`.
pub fn hide_managed_providers() -> bool {
    std::env::var("HIVE_CLOUD_BASE")
        .map(|value| value.trim().is_empty())
        .unwrap_or(true)
}

/// `provider -> models`, hiding managed providers unless a cloud base is set.
///
/// The explicit `hide_managed` argument keeps the decision testable without
/// touching the process environment.
pub fn get_models_catalogue_with(hide_managed: bool) -> LlmResult<Vec<(String, Vec<ModelEntry>)>> {
    let catalog = load_model_catalog()?;
    let mut out = Vec::with_capacity(catalog.provider_order.len());
    for provider_id in &catalog.provider_order {
        if hide_managed && MANAGED_CLOUD_PROVIDERS.contains(&provider_id.as_str()) {
            continue;
        }
        if let Some(info) = catalog.providers.get(provider_id) {
            out.push((provider_id.clone(), info.models.clone()));
        }
    }
    Ok(out)
}

/// `provider -> models` with the environment-driven managed-provider rule.
pub fn get_models_catalogue() -> LlmResult<Vec<(String, Vec<ModelEntry>)>> {
    get_models_catalogue_with(hide_managed_providers())
}

/// `provider -> default model id`.
pub fn get_default_models() -> LlmResult<Vec<(String, String)>> {
    let catalog = load_model_catalog()?;
    Ok(catalog
        .provider_order
        .iter()
        .filter_map(|provider_id| {
            catalog
                .providers
                .get(provider_id)
                .map(|info| (provider_id.clone(), info.default_model.clone()))
        })
        .collect())
}

/// Curated models for one provider (empty for an unknown provider).
pub fn get_provider_models(provider: &str) -> LlmResult<Vec<ModelEntry>> {
    let catalog = load_model_catalog()?;
    Ok(catalog
        .providers
        .get(provider)
        .map(|info| info.models.clone())
        .unwrap_or_default())
}

/// Curated default model id for one provider.
pub fn get_default_model(provider: &str) -> LlmResult<Option<String>> {
    let catalog = load_model_catalog()?;
    Ok(catalog
        .providers
        .get(provider)
        .map(|info| info.default_model.clone()))
}

/// One model entry for a provider, if present.
pub fn find_model(provider: &str, model_id: &str) -> LlmResult<Option<ModelEntry>> {
    let catalog = load_model_catalog()?;
    Ok(catalog.providers.get(provider).and_then(|info| {
        info.models
            .iter()
            .find(|model| model.id == model_id)
            .cloned()
    }))
}

/// First curated provider/model entry matching a model id (provider order).
pub fn find_model_any_provider(model_id: &str) -> LlmResult<Option<(String, ModelEntry)>> {
    let catalog = load_model_catalog()?;
    for provider_id in &catalog.provider_order {
        if let Some(info) = catalog.providers.get(provider_id)
            && let Some(model) = info.models.iter().find(|model| model.id == model_id)
        {
            return Ok(Some((provider_id.clone(), model.clone())));
        }
    }
    Ok(None)
}

/// `(max_tokens, max_context_tokens)` for one provider/model pair.
pub fn get_model_limits(provider: &str, model_id: &str) -> LlmResult<Option<(i64, i64)>> {
    Ok(find_model(provider, model_id)?.map(|model| (model.max_tokens, model.max_context_tokens)))
}

/// `pricing_usd_per_mtok` for a model id, searching all providers.
///
/// A model present without pricing returns `None` (upstream does not keep
/// searching other providers once the id matches).
pub fn get_model_pricing(model_id: &str) -> LlmResult<Option<Pricing>> {
    if model_id.is_empty() {
        return Ok(None);
    }
    let catalog = load_model_catalog()?;
    for provider_id in &catalog.provider_order {
        if let Some(info) = catalog.providers.get(provider_id)
            && let Some(model) = info.models.iter().find(|model| model.id == model_id)
        {
            return Ok(model.pricing_usd_per_mtok.clone());
        }
    }
    Ok(None)
}

/// Whether a model supports image inputs per the catalogue.
///
/// Unknown models (and entries without the flag) default to `true`, exactly
/// like `model_supports_vision`.
pub fn model_supports_vision(model_id: &str) -> LlmResult<bool> {
    if model_id.is_empty() {
        return Ok(true);
    }
    let mut candidates = vec![model_id];
    if let Some(index) = model_id.find('/') {
        candidates.push(&model_id[index + 1..]);
    }
    let catalog = load_model_catalog()?;
    for candidate in candidates {
        for provider_id in &catalog.provider_order {
            if let Some(info) = catalog.providers.get(provider_id)
                && let Some(model) = info.models.iter().find(|model| model.id == candidate)
            {
                return Ok(model.supports_vision.unwrap_or(true));
            }
        }
    }
    Ok(true)
}

/// One preset entry.
pub fn get_preset(preset_id: &str) -> LlmResult<Option<Preset>> {
    let catalog = load_model_catalog()?;
    Ok(catalog.presets.get(preset_id).cloned())
}

/// All preset entries in document order.
pub fn get_presets() -> LlmResult<Vec<(String, Preset)>> {
    let catalog = load_model_catalog()?;
    Ok(catalog
        .preset_order
        .iter()
        .filter_map(|preset_id| {
            catalog
                .presets
                .get(preset_id)
                .map(|preset| (preset_id.clone(), preset.clone()))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(provider: &str) -> Vec<ModelEntry> {
        get_provider_models(provider).unwrap()
    }

    fn ids(models: &[ModelEntry]) -> Vec<&str> {
        models.iter().map(|model| model.id.as_str()).collect()
    }

    // Parity: core/tests/test_model_catalog.py::test_default_models_exist_in_each_provider_catalogue
    #[test]
    fn default_models_exist_in_each_surfaced_provider_catalogue() {
        let defaults = get_default_models().unwrap();
        let catalogue = get_models_catalogue_with(true).unwrap();
        for (provider_id, default_model) in defaults {
            let Some((_, models)) = catalogue.iter().find(|(id, _)| *id == provider_id) else {
                continue;
            };
            assert!(
                models.iter().any(|model| model.id == default_model),
                "{provider_id} default {default_model} missing"
            );
        }
    }

    // Parity: core/tests/test_model_catalog.py::test_find_model_returns_curated_token_limits
    #[test]
    fn find_model_returns_curated_token_limits() {
        let model = find_model("openai", "gpt-5.5").unwrap().unwrap();
        assert_eq!(model.label, "GPT-5.5 - Frontier coding + reasoning");
        assert_eq!(model.max_tokens, 128_000);
        assert_eq!(model.max_context_tokens, 1_050_000);
        assert_eq!(model.supports_vision, Some(true));
        let pricing = model.pricing_usd_per_mtok.unwrap();
        assert_eq!(pricing.input, 5.0);
        assert_eq!(pricing.output, 30.0);
    }

    // Parity: core/tests/test_model_catalog.py::test_anthropic_curated_limits_track_documented_caps_with_safe_input_budget
    #[test]
    fn anthropic_curated_limits_track_documented_caps_with_safe_input_budget() {
        for (id, max_tokens, max_context) in [
            ("claude-haiku-4-5-20251001", 64_000, 136_000),
            ("claude-sonnet-4-5-20250929", 64_000, 136_000),
            ("claude-opus-4-6", 128_000, 872_000),
        ] {
            let model = find_model("anthropic", id).unwrap().unwrap();
            assert_eq!(model.max_tokens, max_tokens, "{id}");
            assert_eq!(model.max_context_tokens, max_context, "{id}");
        }
    }

    // Parity: core/tests/test_model_catalog.py::test_groq_catalog_tracks_current_production_models
    #[test]
    fn groq_catalog_tracks_current_production_models() {
        assert_eq!(
            get_default_model("groq").unwrap().as_deref(),
            Some("openai/gpt-oss-120b")
        );
        let models = entries("groq");
        assert_eq!(
            ids(&models),
            [
                "openai/gpt-oss-120b",
                "openai/gpt-oss-20b",
                "llama-3.3-70b-versatile",
                "llama-3.1-8b-instant",
            ]
        );
        assert_eq!(models[0].max_tokens, 65_536);
        assert_eq!(models[0].max_context_tokens, 131_072);
        assert_eq!(models[0].supports_vision, Some(false));
    }

    // Parity: core/tests/test_model_catalog.py::test_cerebras_catalog_tracks_public_models_endpoint
    #[test]
    fn cerebras_catalog_tracks_public_models_endpoint() {
        assert_eq!(
            get_default_model("cerebras").unwrap().as_deref(),
            Some("gpt-oss-120b")
        );
        let models = entries("cerebras");
        assert_eq!(
            ids(&models),
            [
                "gpt-oss-120b",
                "zai-glm-4.7",
                "qwen-3-235b-a22b-instruct-2507",
            ]
        );
        assert!(models.iter().all(|model| model.max_tokens == 40_960));
        assert!(
            models
                .iter()
                .all(|model| model.max_context_tokens == 131_072)
        );
    }

    // Parity: core/tests/test_model_catalog.py::test_minimax_catalog_tracks_current_non_legacy_text_models
    #[test]
    fn minimax_catalog_tracks_current_non_legacy_text_models() {
        assert_eq!(
            get_default_model("minimax").unwrap().as_deref(),
            Some("MiniMax-M2.7")
        );
        let models = entries("minimax");
        assert_eq!(ids(&models), ["MiniMax-M2.7", "MiniMax-M2.5"]);
        assert!(models.iter().all(|model| model.max_tokens == 40_960));
        assert!(
            models
                .iter()
                .all(|model| model.max_context_tokens == 180_000)
        );
    }

    // Parity: core/tests/test_model_catalog.py::test_mistral_catalog_tracks_current_curated_models
    #[test]
    fn mistral_catalog_tracks_current_curated_models() {
        assert_eq!(
            get_default_model("mistral").unwrap().as_deref(),
            Some("mistral-large-2512")
        );
        let models = entries("mistral");
        assert_eq!(
            ids(&models),
            [
                "mistral-large-2512",
                "mistral-medium-2508",
                "mistral-small-2603",
                "codestral-2508",
            ]
        );
        assert_eq!(
            models
                .iter()
                .map(|model| model.max_context_tokens)
                .collect::<Vec<_>>(),
            [256_000, 128_000, 256_000, 128_000]
        );
    }

    // Parity: core/tests/test_model_catalog.py::test_together_catalog_tracks_current_serverless_recommendations
    #[test]
    fn together_catalog_tracks_current_serverless_recommendations() {
        assert_eq!(
            get_default_model("together").unwrap().as_deref(),
            Some("deepseek-ai/DeepSeek-V3.1")
        );
        let models = entries("together");
        assert_eq!(
            ids(&models),
            [
                "deepseek-ai/DeepSeek-V3.1",
                "Qwen/Qwen3-Coder-480B-A35B-Instruct-FP8",
                "openai/gpt-oss-120b",
                "meta-llama/Llama-3.3-70B-Instruct-Turbo",
            ]
        );
        assert_eq!(
            models
                .iter()
                .map(|model| model.max_context_tokens)
                .collect::<Vec<_>>(),
            [128_000, 262_144, 128_000, 131_072]
        );
    }

    // Parity: core/tests/test_model_catalog.py::test_deepseek_catalog_tracks_current_api_models
    #[test]
    fn deepseek_catalog_tracks_current_api_models() {
        assert_eq!(
            get_default_model("deepseek").unwrap().as_deref(),
            Some("deepseek-v4-pro")
        );
        let models = entries("deepseek");
        assert_eq!(
            ids(&models),
            ["deepseek-v4-pro", "deepseek-v4-flash", "deepseek-reasoner"]
        );
        assert_eq!(
            (models[0].max_tokens, models[0].max_context_tokens),
            (384_000, 1_000_000)
        );
        assert_eq!(models[0].pricing_usd_per_mtok.as_ref().unwrap().input, 1.74);
        assert_eq!(
            models[0].pricing_usd_per_mtok.as_ref().unwrap().output,
            3.48
        );
        assert_eq!(models[1].pricing_usd_per_mtok.as_ref().unwrap().input, 0.14);
        assert_eq!(
            models[1].pricing_usd_per_mtok.as_ref().unwrap().output,
            0.28
        );
        assert_eq!(
            (models[2].max_tokens, models[2].max_context_tokens),
            (64_000, 128_000)
        );
    }

    // Parity: core/tests/test_model_catalog.py::test_openrouter_catalog_tracks_current_frontier_set
    #[test]
    fn openrouter_catalog_tracks_current_frontier_set() {
        assert_eq!(
            get_default_model("openrouter").unwrap().as_deref(),
            Some("openai/gpt-5.4")
        );
        let models = entries("openrouter");
        assert_eq!(
            ids(&models),
            [
                "openai/gpt-5.4",
                "anthropic/claude-sonnet-4.6",
                "anthropic/claude-opus-4.6",
                "google/gemini-3.1-pro-preview-customtools",
                "qwen/qwen3.6-plus",
                "z-ai/glm-5v-turbo",
                "z-ai/glm-5.1",
                "minimax/minimax-m2.7",
                "xiaomi/mimo-v2-pro",
            ]
        );
        assert_eq!(
            (models[0].max_tokens, models[0].max_context_tokens),
            (128_000, 872_000)
        );
        assert!((1..=3).all(|index| models[index].max_context_tokens == 872_000));
        assert_eq!(models[4].max_context_tokens, 240_000);
    }

    // Parity: core/tests/test_model_catalog.py::test_find_model_any_provider_returns_provider_and_model
    #[test]
    fn find_model_any_provider_returns_provider_and_model() {
        let (provider, model) =
            find_model_any_provider("google/gemini-3.1-pro-preview-customtools")
                .unwrap()
                .unwrap();
        assert_eq!(provider, "openrouter");
        assert_eq!(model.max_context_tokens, 872_000);
    }

    // Parity: core/tests/test_model_catalog.py::test_get_preset_returns_subscription_specific_limits
    #[test]
    fn get_preset_returns_subscription_specific_limits() {
        let preset = get_preset("kimi_code").unwrap().unwrap();
        assert_eq!(preset.provider, "kimi");
        assert_eq!(preset.model.as_deref(), Some("kimi-k2.6"));
        assert_eq!(preset.max_tokens, 32_768);
        assert_eq!(preset.max_context_tokens, 262_144);
        assert_eq!(
            preset.api_base.as_deref(),
            Some("https://api.kimi.com/coding")
        );
        assert_eq!(preset.api_key_env_var.as_deref(), Some("KIMI_API_KEY"));
    }

    // Parity: core/tests/test_model_catalog.py::test_minimax_preset_uses_current_default_model
    #[test]
    fn minimax_preset_uses_current_default_model() {
        let preset = get_preset("minimax_code").unwrap().unwrap();
        assert_eq!(preset.model.as_deref(), Some("MiniMax-M2.7"));
        assert_eq!(preset.max_tokens, 40_960);
        assert_eq!(preset.max_context_tokens, 180_800);
    }

    // Parity: core/tests/test_model_catalog.py::test_load_model_catalog_rejects_duplicate_model_ids
    #[test]
    fn load_model_catalog_rejects_duplicate_model_ids() {
        let bad = r#"{
            "providers": {
                "anthropic": {
                    "default_model": "dup-model",
                    "models": [
                        {"id": "dup-model", "label": "First", "recommended": true, "max_tokens": 1, "max_context_tokens": 1},
                        {"id": "dup-model", "label": "Second", "recommended": false, "max_tokens": 1, "max_context_tokens": 1}
                    ]
                }
            },
            "presets": {}
        }"#;
        let err = parse_catalog(bad).unwrap_err();
        assert!(err.to_string().contains("Duplicate model id"), "{err}");
    }

    // Parity-exempt: HIVE_CLOUD_BASE gating is a Python catalogue behaviour.
    #[test]
    fn managed_providers_hidden_unless_cloud_base_set() {
        assert!(
            get_models_catalogue_with(true)
                .unwrap()
                .iter()
                .all(|(id, _)| id != "hive")
        );
        assert!(
            get_models_catalogue_with(false)
                .unwrap()
                .iter()
                .any(|(id, _)| id == "hive")
        );
    }

    // Parity: model_catalog.py::find_model (unknown provider/model -> None).
    #[test]
    fn unknown_provider_and_model_lookups_are_empty() {
        assert!(entries("nope").is_empty());
        assert!(get_default_model("nope").unwrap().is_none());
        assert!(find_model("nope", "x").unwrap().is_none());
        assert!(find_model("openai", "nope").unwrap().is_none());
        assert!(find_model_any_provider("nope").unwrap().is_none());
        assert!(get_model_limits("nope", "x").unwrap().is_none());
        assert!(get_model_pricing("nope").unwrap().is_none());
        assert!(get_model_pricing("").unwrap().is_none());
        assert!(get_preset("nope").unwrap().is_none());
    }

    // Parity: model_catalog.py::get_model_pricing (pricing absent -> None, not another provider).
    #[test]
    fn pricing_is_none_when_model_entry_has_no_pricing() {
        assert!(get_model_pricing("gpt-5.4").unwrap().is_none());
        let pricing = get_model_pricing("deepseek-v4-pro").unwrap().unwrap();
        assert_eq!(pricing.get("cache_read"), Some(0.145));
        assert_eq!(pricing.get("cache_creation"), None);
        assert_eq!(pricing.get("bogus"), None);
    }

    // Parity: model_catalog.py::model_supports_vision (unknown -> true, prefix stripped).
    #[test]
    fn vision_defaults_true_and_strips_provider_prefix() {
        assert!(model_supports_vision("").unwrap());
        assert!(model_supports_vision("some-future-model").unwrap());
        assert!(!model_supports_vision("deepseek/deepseek-reasoner").unwrap());
        assert!(!model_supports_vision("hive/glm-5.1").unwrap());
        assert!(model_supports_vision("openrouter/openai/gpt-5.4").unwrap());
    }

    // Parity: model_catalog.py::get_presets / get_preset deep-copy behaviour.
    #[test]
    fn presets_are_returned_in_document_order_with_choices() {
        let presets = get_presets().unwrap();
        let order: Vec<&str> = presets.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(
            order,
            [
                "claude_code",
                "zai_code",
                "codex",
                "minimax_code",
                "kimi_code",
                "hive_llm",
                "antigravity",
                "ollama_local",
            ]
        );
        let hive = get_preset("hive_llm").unwrap().unwrap();
        let choices = hive.model_choices.as_ref().unwrap();
        assert_eq!(
            choices
                .iter()
                .map(|choice| choice.id.as_str())
                .collect::<Vec<_>>(),
            [
                "queen",
                "kimi-k2.6",
                "kimi-k2.5",
                "glm-5.1",
                "hive-2.1",
                "hive-swarm"
            ]
        );
        assert_eq!(hive.to_json()["provider"], "hive");
    }

    // Parity-exempt: validation-only paths not exercised by the shipped catalogue.
    #[test]
    fn validation_rejects_malformed_documents() {
        let cases = [
            ("[]", "root must be an object"),
            (
                r#"{"providers":[],"presets":{}}"#,
                "providers must be an object",
            ),
            (
                r#"{"providers":{},"presets":[]}"#,
                "presets must be an object",
            ),
            (
                r#"{"providers":{"p":{"default_model":"","models":[]}},"presets":{}}"#,
                "providers.p.default_model must be a non-empty string",
            ),
            (
                r#"{"providers":{"p":{"default_model":"m","models":[]}},"presets":{}}"#,
                "providers.p.models must not be empty",
            ),
            (
                r#"{"providers":{"p":{"default_model":"m","models":[{"id":"m","label":"L","recommended":true,"max_tokens":0,"max_context_tokens":1}]}},"presets":{}}"#,
                "max_tokens must be a positive integer",
            ),
            (
                r#"{"providers":{"p":{"default_model":"m","models":[{"id":"m","label":"L","recommended":"yes","max_tokens":1,"max_context_tokens":1}]}},"presets":{}}"#,
                "recommended must be a boolean",
            ),
            (
                r#"{"providers":{"p":{"default_model":"m","models":[{"id":"m","label":"L","recommended":true,"max_tokens":1,"max_context_tokens":1,"pricing_usd_per_mtok":{"input":1}}]}},"presets":{}}"#,
                "pricing_usd_per_mtok.output is required",
            ),
            (
                r#"{"providers":{"p":{"default_model":"m","models":[{"id":"m","label":"L","recommended":true,"max_tokens":1,"max_context_tokens":1,"pricing_usd_per_mtok":{"input":1,"output":-1}}]}},"presets":{}}"#,
                "must be a non-negative number",
            ),
            (
                r#"{"providers":{"p":{"default_model":"m","models":[{"id":"m","label":"L","recommended":true,"max_tokens":1,"max_context_tokens":1,"pricing_usd_per_mtok":{"input":1,"output":1,"bogus":1}}]}},"presets":{}}"#,
                "is not a recognized pricing field",
            ),
            (
                r#"{"providers":{"p":{"default_model":"x","models":[{"id":"m","label":"L","recommended":true,"max_tokens":1,"max_context_tokens":1}]}},"presets":{}}"#,
                "is not present in providers.p.models",
            ),
            (
                r#"{"providers":{},"presets":{"p":{"provider":"openai","max_tokens":1}}}"#,
                "presets.p.max_context_tokens must be a positive integer",
            ),
        ];
        for (raw, needle) in cases {
            let err = parse_catalog(raw).unwrap_err();
            assert!(err.to_string().contains(needle), "{raw} -> {err}");
        }
    }

    #[test]
    fn py_repr_matches_python_quoting() {
        assert_eq!(py_repr("plain"), "'plain'");
        assert_eq!(py_repr("it's"), "\"it's\"");
        assert_eq!(py_repr("a'b\"c"), "'a\\'b\"c'");
        assert_eq!(py_repr("line\nnext"), "'line\\nnext'");
    }
}
