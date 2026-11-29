//! Cost calculation from token counts and curated catalogue pricing.
//!
//! Trace: RT-04. Parity: `framework/llm/litellm.py`
//! (`_cost_from_catalog_pricing`, `_extract_cost`, `_cost_from_tokens`,
//! `_extract_cache_tokens`) and `framework/llm/model_catalog.py`
//! (`get_model_pricing`).
//!
//! The catalogue itself belongs to `hive-llm` (RT-02). This module accepts any
//! [`PricingTable`] built from that catalogue's `pricing_usd_per_mtok` entries;
//! [`PricingTable::from_catalog_json`] parses the upstream `model_catalog.json`
//! shape directly.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::types::Usage;

/// USD-per-million-token rates for one model.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pricing {
    /// Plain input rate.
    pub input: f64,
    /// Output rate.
    pub output: f64,
    /// Cache-read rate (defaults to `input` when absent).
    pub cache_read: Option<f64>,
    /// Cache-write rate (defaults to `input` when absent).
    pub cache_creation: Option<f64>,
}

/// Model-id to pricing lookup.
#[derive(Clone, Debug, Default)]
pub struct PricingTable {
    entries: BTreeMap<String, Pricing>,
}

impl PricingTable {
    /// Empty table (every model is unpriced).
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert or replace one model's rates.
    pub fn insert(&mut self, model: impl Into<String>, pricing: Pricing) {
        self.entries.insert(model.into(), pricing);
    }

    /// Look up a model exactly, then with one leading routing segment
    /// stripped (e.g. `openrouter/z-ai/glm-5` -> `z-ai/glm-5`).
    ///
    /// Parity: `model_catalog.py::get_model_pricing` plus the one-segment
    /// fallback in `_cost_from_catalog_pricing`.
    pub fn get(&self, model: &str) -> Option<&Pricing> {
        if model.is_empty() {
            return None;
        }
        if let Some(pricing) = self.entries.get(model) {
            return Some(pricing);
        }
        model
            .split_once('/')
            .and_then(|(_, rest)| self.entries.get(rest))
    }

    /// Parse the upstream curated catalogue shape:
    /// `{"providers": {"<id>": {"models": [{"id": ..., "pricing_usd_per_mtok": {...}}]}}}`.
    ///
    /// Models without a pricing block are skipped; malformed rates are ignored
    /// rather than failing the whole table (cost is a display concern and must
    /// never break the hot path).
    pub fn from_catalog_json(root: &Value) -> Self {
        let mut table = Self::new();
        let Some(providers) = root.get("providers").and_then(Value::as_object) else {
            return table;
        };
        for provider in providers.values() {
            let Some(models) = provider.get("models").and_then(Value::as_array) else {
                continue;
            };
            for model in models {
                let Some(id) = model.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let Some(pricing) = model.get("pricing_usd_per_mtok").and_then(Value::as_object)
                else {
                    continue;
                };
                let Some(input) = pricing.get("input").and_then(Value::as_f64) else {
                    continue;
                };
                let Some(output) = pricing.get("output").and_then(Value::as_f64) else {
                    continue;
                };
                table.insert(
                    id,
                    Pricing {
                        input,
                        output,
                        cache_read: pricing.get("cache_read").and_then(Value::as_f64),
                        cache_creation: pricing.get("cache_creation").and_then(Value::as_f64),
                    },
                );
            }
        }
        table
    }

    /// Build a table from the shared RT-02 curated catalogue
    /// (`hive_llm::catalog`). Models without a pricing block are skipped.
    pub fn from_hive_catalog() -> Self {
        let mut table = Self::new();
        let Ok(catalog) = hive_llm::catalog::load_model_catalog() else {
            return table;
        };
        for provider_id in &catalog.provider_order {
            let Some(provider) = catalog.providers.get(provider_id) else {
                continue;
            };
            for model in &provider.models {
                if let Some(pricing) = &model.pricing_usd_per_mtok {
                    table.insert(
                        model.id.clone(),
                        Pricing {
                            input: pricing.input,
                            output: pricing.output,
                            cache_read: pricing.cache_read,
                            cache_creation: pricing.cache_creation,
                        },
                    );
                }
            }
        }
        table
    }

    /// Number of priced models.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when no model is priced.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Compute cost from the curated catalogue.
///
/// Cache tokens are subsets of `input_tokens`, so the plain input count is
/// `input - cached - cache_creation` (floored at zero). A missing cache rate
/// falls back to the plain input rate.
///
/// Parity: `litellm.py::_cost_from_catalog_pricing`.
pub fn cost_from_catalog_pricing(
    table: &PricingTable,
    model: &str,
    input_tokens: u32,
    output_tokens: u32,
    cached_tokens: u32,
    cache_creation_tokens: u32,
) -> f64 {
    if model.is_empty() || (input_tokens == 0 && output_tokens == 0) {
        return 0.0;
    }
    let Some(pricing) = table.get(model) else {
        return 0.0;
    };
    let cache_read = pricing.cache_read.unwrap_or(pricing.input);
    let cache_write = pricing.cache_creation.unwrap_or(pricing.input);
    let plain_input = input_tokens.saturating_sub(cached_tokens + cache_creation_tokens);
    let total = (f64::from(plain_input) * pricing.input
        + f64::from(cached_tokens) * cache_read
        + f64::from(cache_creation_tokens) * cache_write
        + f64::from(output_tokens) * pricing.output)
        / 1_000_000.0;
    if total > 0.0 { total } else { 0.0 }
}

/// Compute USD cost from already-normalized token counts.
///
/// Upstream first calls `litellm.cost_per_token` and falls back to the curated
/// catalogue; this port supports the catalogue path (the transport never relies
/// on litellm).
///
/// Parity: `litellm.py::_cost_from_tokens`.
pub fn cost_from_tokens(
    table: &PricingTable,
    model: &str,
    input_tokens: u32,
    output_tokens: u32,
    cached_tokens: u32,
    cache_creation_tokens: u32,
) -> f64 {
    cost_from_catalog_pricing(
        table,
        model,
        input_tokens,
        output_tokens,
        cached_tokens,
        cache_creation_tokens,
    )
}

/// Pull the USD cost for a response, in upstream priority order:
/// `usage.cost` > LiteLLM `_hidden_params["response_cost"]` > catalogue.
///
/// Parity: `litellm.py::_extract_cost`.
pub fn extract_cost(
    usage: &Usage,
    hidden_response_cost: Option<f64>,
    model: &str,
    table: &PricingTable,
) -> f64 {
    if usage.cost_usd > 0.0 {
        return usage.cost_usd;
    }
    if let Some(cost) = hidden_response_cost
        && cost > 0.0
    {
        return cost;
    }
    cost_from_catalog_pricing(
        table,
        model,
        usage.input_tokens,
        usage.output_tokens,
        usage.cached_tokens,
        usage.cache_creation_tokens,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn table() -> PricingTable {
        let catalog = json!({
            "providers": {
                "openai": {
                    "models": [
                        {
                            "id": "gpt-5.5",
                            "pricing_usd_per_mtok": {"input": 2.0, "output": 8.0}
                        },
                        {
                            "id": "gpt-free",
                            "pricing_usd_per_mtok": {"input": 0.5, "output": 1.0, "cache_read": 0.1, "cache_creation": 0.2}
                        }
                    ]
                },
                "other": {
                    "models": [
                        {"id": "z-ai/glm-5", "pricing_usd_per_mtok": {"input": 1.0, "output": 2.0}}
                    ]
                }
            }
        });
        PricingTable::from_catalog_json(&catalog)
    }

    #[test]
    fn catalogue_parses_and_skips_unpriced() {
        let parsed = table();
        assert_eq!(parsed.len(), 3);
        assert!(parsed.get("gpt-5.5").is_some());
        assert!(parsed.get("unpriced").is_none());
    }

    #[test]
    fn cost_uses_plain_input_and_output_rates() {
        let cost = cost_from_catalog_pricing(&table(), "gpt-5.5", 1_000_000, 500_000, 0, 0);
        assert!((cost - 6.0).abs() < 1e-9);
    }

    #[test]
    fn cost_subtracts_cache_subsets_and_uses_cache_rates() {
        let cost = cost_from_catalog_pricing(&table(), "gpt-free", 1_000_000, 0, 200_000, 100_000);
        // 700k * 0.5 + 200k * 0.1 + 100k * 0.2 = 0.35 + 0.02 + 0.02
        assert!((cost - 0.39).abs() < 1e-9);
    }

    #[test]
    fn cache_rate_defaults_to_input_rate() {
        let cost = cost_from_catalog_pricing(&table(), "gpt-5.5", 1_000_000, 0, 500_000, 0);
        // 500k plain * 2 + 500k cached * 2 = 2.0
        assert!((cost - 2.0).abs() < 1e-9);
    }

    #[test]
    fn prefix_fallback_strips_one_segment() {
        let cost = cost_from_catalog_pricing(&table(), "openrouter/z-ai/glm-5", 1_000_000, 0, 0, 0);
        assert!((cost - 1.0).abs() < 1e-9);
    }

    #[test]
    fn unpriced_and_empty_models_cost_zero() {
        assert_eq!(cost_from_catalog_pricing(&table(), "", 10, 10, 0, 0), 0.0);
        assert_eq!(
            cost_from_catalog_pricing(&table(), "missing", 10, 10, 0, 0),
            0.0
        );
        assert_eq!(
            cost_from_catalog_pricing(&table(), "gpt-5.5", 0, 0, 0, 0),
            0.0
        );
    }

    #[test]
    fn shared_catalog_pricing_is_available() {
        let parsed = PricingTable::from_hive_catalog();
        assert!(!parsed.is_empty());
    }

    #[test]
    fn extract_cost_prefers_usage_then_hidden_then_catalog() {
        let mut usage = Usage {
            input_tokens: 1_000_000,
            output_tokens: 0,
            ..Usage::default()
        };
        usage.cost_usd = 9.0;
        assert!((extract_cost(&usage, Some(8.0), "gpt-5.5", &table()) - 9.0).abs() < 1e-9);

        usage.cost_usd = 0.0;
        assert!((extract_cost(&usage, Some(8.0), "gpt-5.5", &table()) - 8.0).abs() < 1e-9);
        assert!((extract_cost(&usage, None, "gpt-5.5", &table()) - 2.0).abs() < 1e-9);
    }
}
