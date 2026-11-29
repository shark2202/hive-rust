//! Colony-adaptive worker operating budget.
//!
//! Trace: RT-11. Parity: `framework/host/colony_runtime.py`
//! (`_maybe_adapt_colony_budget`, `_apply_adaptive_budget`) and
//! `tests/test_adaptive_tool_budget.py`; reference
//! `go_hive/go-hive/internal/colony/adaptive_budget.go`.
//!
//! Within a colony, successful workers define the norm: the nominal
//! `tool_call_lifetime_budget` shrinks toward what successful workers actually
//! consume, so likely-failing workers wind down early. It shrinks on the
//! statistical estimate but raises only on the max-guard (an uncensored,
//! observed success cost), so the norm can recover when work gets more
//! expensive. In-memory, colony-wide, restart = cold start.

use std::collections::VecDeque;

use serde_json::{Map, Value};

use crate::config::{
    ADAPTIVE_BUDGET_DISPERSION_LIMIT, ADAPTIVE_BUDGET_MAX_GUARD, ADAPTIVE_BUDGET_MULTIPLIER,
    ADAPTIVE_BUDGET_SAMPLE_WINDOW, py_int, py_truthy,
};
use crate::worker::WorkerResult;

/// Tunable constants. Tests override the policy to pin floors/min samples.
#[derive(Clone, Debug, PartialEq)]
pub struct BudgetPolicy {
    /// Successes required before the colony trusts its norm at all.
    pub min_samples: usize,
    /// Never clamp below this many tool calls.
    pub floor: i64,
    /// Headroom over the typical success (median multiplier).
    pub multiplier: f64,
    /// Max-guard multiplier over the most expensive observed success.
    pub max_guard: f64,
    /// Skip shrinking when p90 exceeds this multiple of the median.
    pub dispersion_limit: f64,
    /// Rolling sample window.
    pub sample_window: usize,
    /// The worker profile's configured ceiling.
    pub base: i64,
}

impl Default for BudgetPolicy {
    fn default() -> Self {
        Self {
            min_samples: 3,
            floor: 30,
            multiplier: ADAPTIVE_BUDGET_MULTIPLIER,
            max_guard: ADAPTIVE_BUDGET_MAX_GUARD,
            dispersion_limit: ADAPTIVE_BUDGET_DISPERSION_LIMIT,
            sample_window: ADAPTIVE_BUDGET_SAMPLE_WINDOW,
            base: crate::config::WorkerLoopConfig::default().tool_call_lifetime_budget,
        }
    }
}

/// Colony-wide adaptive budget state.
#[derive(Clone, Debug)]
pub struct AdaptiveBudget {
    enabled: bool,
    policy: BudgetPolicy,
    samples: VecDeque<i64>,
    max_success: i64,
    applied: Option<i64>,
}

impl AdaptiveBudget {
    pub fn new(enabled: bool) -> Self {
        Self::with_policy(enabled, BudgetPolicy::default())
    }

    pub fn with_policy(enabled: bool, policy: BudgetPolicy) -> Self {
        let window = policy.sample_window.max(1);
        Self {
            enabled,
            policy,
            samples: VecDeque::with_capacity(window),
            max_success: 0,
            applied: None,
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Hot-apply the global feature flag; disabling stops new sampling.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn policy(&self) -> &BudgetPolicy {
        &self.policy
    }

    /// The current nominal, or `None` until the first shrink.
    pub fn nominal(&self) -> Option<i64> {
        self.applied
    }

    pub fn sample_count(&self) -> usize {
        self.samples.len()
    }

    pub fn samples(&self) -> &VecDeque<i64> {
        &self.samples
    }

    pub fn max_success(&self) -> i64 {
        self.max_success
    }

    /// Admission clamp: the nominal a worker should start under, if any.
    pub fn admission_nominal(&self) -> Option<i64> {
        self.enabled.then_some(self.applied).flatten()
    }

    /// Feed one terminal result into the norm.
    ///
    /// Returns `Some(nominal)` only when the norm shrank (the caller clamps
    /// in-flight workers); a raise returns `None` (in-flight workers keep their
    /// lower cap; newly spawned/promoted ones pick it up at admission).
    pub fn maybe_adapt(&mut self, result: &WorkerResult) -> Option<i64> {
        if !self.enabled {
            return None;
        }
        if result.status != "success" || result.budget_limited || result.budget_pinned {
            return None;
        }
        let used = result.tool_calls_used;
        if used <= 0 {
            return None;
        }
        self.observe(used)
    }

    /// Feed one raw terminal report payload into the norm.
    ///
    /// Same admission rules as [`Self::maybe_adapt`], accepting the report
    /// dict the worker publishes on the bus.
    pub fn maybe_adapt_payload(&mut self, payload: &Map<String, Value>) -> Option<i64> {
        if !self.enabled {
            return None;
        }
        let status = payload.get("status").and_then(Value::as_str).unwrap_or("");
        if status != "success" {
            return None;
        }
        if py_truthy(payload.get("budget_limited")) || py_truthy(payload.get("budget_pinned")) {
            return None;
        }
        let used = payload.get("tool_calls_used").and_then(py_int)?;
        if used <= 0 {
            return None;
        }
        self.observe(used)
    }

    fn observe(&mut self, used: i64) -> Option<i64> {
        self.samples.push_back(used);
        while self.samples.len() > self.policy.sample_window.max(1) {
            self.samples.pop_front();
        }
        self.max_success = self.max_success.max(used);
        if self.samples.len() < self.policy.min_samples {
            return None;
        }

        let mut samples: Vec<i64> = self.samples.iter().copied().collect();
        samples.sort_unstable();
        let median = median_i64(&samples);
        let p90_index = ((0.9 * samples.len() as f64).ceil() as usize)
            .saturating_sub(1)
            .min(samples.len() - 1);
        let p90 = samples[p90_index] as f64;
        if p90 > self.policy.dispersion_limit * median {
            return None;
        }
        let base = self.policy.base;
        if base <= 0 {
            return None;
        }

        let nominal = ((self.policy.multiplier * median).ceil() as i64)
            .max((self.policy.max_guard * self.max_success as f64).ceil() as i64);
        let nominal = nominal.clamp(self.policy.floor, base);
        let current = self.applied.unwrap_or(base);
        if nominal < current {
            self.applied = Some(nominal);
            return Some(nominal);
        }

        // Evidence-driven raise: only the max-guard (an uncensored, observed
        // success cost) may push the nominal back up, never the median.
        let evidence_floor = base.min(
            self.policy
                .floor
                .max((self.policy.max_guard * self.max_success as f64).ceil() as i64),
        );
        if evidence_floor <= current {
            return None;
        }
        self.applied = Some(evidence_floor);
        None
    }
}

/// Median as an `f64` (mean of the two middle values for an even count).
fn median_i64(samples: &[i64]) -> f64 {
    let count = samples.len();
    if count == 0 {
        return 0.0;
    }
    if count % 2 == 1 {
        samples[count / 2] as f64
    } else {
        (samples[count / 2 - 1] + samples[count / 2]) as f64 / 2.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn success(used: i64) -> WorkerResult {
        WorkerResult {
            status: "success".to_string(),
            tool_calls_used: used,
            ..WorkerResult::default()
        }
    }

    fn payload(used: i64) -> Map<String, Value> {
        let mut map = Map::new();
        map.insert("status".to_string(), Value::String("success".to_string()));
        map.insert("tool_calls_used".to_string(), Value::from(used));
        map
    }

    // Parity: test_no_shrink_below_min_samples
    #[test]
    fn no_shrink_below_min_samples() {
        let mut budget = AdaptiveBudget::new(true);
        budget.maybe_adapt(&success(10));
        budget.maybe_adapt(&success(10));
        assert_eq!(budget.nominal(), None);
    }

    // Parity: test_shrink_hits_floor
    #[test]
    fn shrink_hits_floor() {
        let mut budget = AdaptiveBudget::new(true);
        for _ in 0..3 {
            budget.maybe_adapt(&success(10));
        }
        assert_eq!(budget.nominal(), Some(30));
    }

    // Parity: test_formula_max_guard_keeps_headroom_over_observed_max
    #[test]
    fn max_guard_keeps_headroom() {
        let mut budget = AdaptiveBudget::new(true);
        for used in [40, 40, 100] {
            budget.maybe_adapt(&success(used));
        }
        assert_eq!(budget.nominal(), Some(125));
    }

    // Parity: test_median_driven_raise_is_refused
    #[test]
    fn median_driven_raise_is_refused() {
        let mut budget = AdaptiveBudget::new(true);
        for _ in 0..3 {
            budget.maybe_adapt(&success(30));
        }
        assert_eq!(budget.nominal(), Some(60));
        for _ in 0..5 {
            budget.maybe_adapt(&success(48));
        }
        assert_eq!(budget.nominal(), Some(60));
    }

    // Parity: test_evidence_driven_raise_recovers_from_a_stale_low_norm
    #[test]
    fn evidence_driven_raise_recovers() {
        let mut budget = AdaptiveBudget::new(true);
        for _ in 0..3 {
            budget.maybe_adapt(&success(30));
        }
        assert_eq!(budget.nominal(), Some(60));
        budget.maybe_adapt(&success(59));
        assert_eq!(budget.nominal(), Some(74));
        budget.maybe_adapt(&success(73));
        assert_eq!(budget.nominal(), Some(92));
    }

    // Parity: test_raise_is_capped_at_the_profile_base
    #[test]
    fn raise_capped_at_base() {
        let mut budget = AdaptiveBudget::new(true);
        // Seed a low norm, then observe an expensive success.
        for _ in 0..3 {
            budget.maybe_adapt(&success(10));
        }
        assert_eq!(budget.nominal(), Some(30));
        for _ in 0..3 {
            budget.maybe_adapt(&success(180));
        }
        assert_eq!(budget.nominal(), Some(200));
    }

    // Parity: test_max_guard_survives_window_eviction
    #[test]
    fn max_guard_survives_window_eviction() {
        let mut budget = AdaptiveBudget::new(true);
        for used in [40, 40, 100] {
            budget.maybe_adapt(&success(used));
        }
        assert_eq!(budget.nominal(), Some(125));
        for _ in 0..60 {
            budget.maybe_adapt(&success(10));
        }
        assert!(!budget.samples().contains(&100));
        assert_eq!(budget.nominal(), Some(125));
    }

    // Parity: test_dispersion_guard_skips_heterogeneous_samples
    #[test]
    fn dispersion_guard_skips_heterogeneous() {
        let mut budget = AdaptiveBudget::new(true);
        for used in [10, 10, 100] {
            budget.maybe_adapt(&success(used));
        }
        assert_eq!(budget.nominal(), None);
    }

    // Parity: test_nominal_capped_at_base_no_shrink_when_typical_is_expensive
    #[test]
    fn no_shrink_when_typical_is_expensive() {
        let mut budget = AdaptiveBudget::new(true);
        for _ in 0..3 {
            budget.maybe_adapt(&success(120));
        }
        assert_eq!(budget.nominal(), None);
    }

    // Parity: test_sampler_exclusions
    #[test]
    fn sampler_exclusions() {
        let mut budget = AdaptiveBudget::new(true);
        let mut failed = Map::new();
        failed.insert("status".to_string(), Value::String("failed".to_string()));
        failed.insert("tool_calls_used".to_string(), Value::from(10));
        budget.maybe_adapt_payload(&failed);

        let mut partial = failed.clone();
        partial.insert("status".to_string(), Value::String("partial".to_string()));
        budget.maybe_adapt_payload(&partial);

        let mut limited = payload(10);
        limited.insert("budget_limited".to_string(), Value::Bool(true));
        budget.maybe_adapt_payload(&limited);

        let mut pinned = payload(10);
        pinned.insert("budget_pinned".to_string(), Value::Bool(true));
        budget.maybe_adapt_payload(&pinned);

        budget.maybe_adapt_payload(&payload(0));

        let mut string_used = Map::new();
        string_used.insert("status".to_string(), Value::String("success".to_string()));
        string_used.insert(
            "tool_calls_used".to_string(),
            Value::String("10".to_string()),
        );
        budget.maybe_adapt_payload(&string_used);

        assert_eq!(budget.sample_count(), 0);
        assert_eq!(budget.nominal(), None);
    }

    // Parity: test_config_kill_switch
    #[test]
    fn config_kill_switch() {
        let mut budget = AdaptiveBudget::new(false);
        for _ in 0..5 {
            budget.maybe_adapt(&success(10));
        }
        assert_eq!(budget.sample_count(), 0);
        assert_eq!(budget.nominal(), None);
        assert_eq!(budget.admission_nominal(), None);
    }

    // Parity: test_admission_clamp_applies_current_nominal
    #[test]
    fn admission_nominal_is_the_applied_value() {
        let mut budget = AdaptiveBudget::new(true);
        assert_eq!(budget.admission_nominal(), None);
        for _ in 0..3 {
            budget.maybe_adapt(&success(10));
        }
        assert_eq!(budget.admission_nominal(), Some(30));
        budget.set_enabled(false);
        assert_eq!(budget.admission_nominal(), None);
    }

    #[test]
    fn policy_override_changes_floor_and_min_samples() {
        let policy = BudgetPolicy {
            min_samples: 2,
            floor: 5,
            ..BudgetPolicy::default()
        };
        let mut budget = AdaptiveBudget::with_policy(true, policy);
        budget.maybe_adapt(&success(1));
        assert_eq!(budget.nominal(), None);
        budget.maybe_adapt(&success(1));
        assert_eq!(budget.nominal(), Some(5));
    }

    #[test]
    fn even_median_averages_middle_values() {
        assert_eq!(median_i64(&[10, 20]), 15.0);
        assert_eq!(median_i64(&[10, 20, 100, 400]), 60.0);
        assert_eq!(median_i64(&[]), 0.0);
    }
}
