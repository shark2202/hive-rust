//! `LoopConfig` — the event loop's tunables.
//!
//! Parity: `framework/agent_loop/internals/types.py::LoopConfig`. Only the
//! fields the Rust loop consumes are modelled; the omitted ones belong to
//! subsystems not ported in this pass (background tools, stream watchdog
//! budgets, image retention, subagent delegation) and are reported as risk.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

/// Configuration for the event loop.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LoopConfig {
    /// Maximum outer (judge) iterations.
    pub max_iterations: i64,
    /// Extra iterations granting a terminal-tool wind-down. 0 disables.
    pub grace_iterations: i64,
    /// Per-turn-loop tool-call pacing budget. 0 disables soft/hard limits.
    pub tool_call_budget: i64,
    /// Hard-stop multiple for [`Self::tool_call_budget`].
    pub tool_call_hard_multiple: i64,
    /// Cumulative lifetime tool-call budget across one `execute()`. 0 off.
    pub tool_call_lifetime_budget: i64,
    /// Judge cadence (outer iterations). 1 = judge every iteration.
    pub judge_every_n_turns: i64,
    /// Consecutive similar replies that count as a stall.
    pub stall_detection_threshold: i64,
    /// N-gram Jaccard similarity that counts as "the same reply".
    pub stall_similarity_threshold: f64,
    /// Prompt token budget.
    pub max_context_tokens: i64,
    /// Absolute headroom reserved before compaction fires.
    pub compaction_buffer_tokens: i64,
    /// Ratio headroom reserved before compaction fires.
    pub compaction_buffer_ratio: f64,
    /// Warning headroom (telemetry only).
    pub compaction_warning_buffer_tokens: i64,
    /// Optional conversation-store key prefix.
    pub store_prefix: String,
    /// Tool results larger than this are spilled and previewed.
    pub max_tool_result_chars: i64,
    /// Directory for spilled tool results / output values.
    pub spillover_dir: Option<String>,
    /// Max retained screenshots in history (image eviction).
    pub max_retained_screenshots: i64,
    /// Values larger than this are spilled by `OutputAccumulator`.
    pub max_output_value_chars: i64,
    /// Bounded stream retry count (unused without transport; kept for config
    /// parity).
    pub max_stream_retries: i64,
    /// Tool doom-loop threshold in consecutive outer turns.
    pub tool_doom_loop_threshold: i64,
    /// Enable the tool doom-loop breaker.
    pub tool_doom_loop_enabled: bool,
    /// Enable the replay detector.
    pub replay_detector_enabled: bool,
    /// Replay detector look-back window in assistant turns.
    pub replay_detector_within_last_turns: i64,
    /// Tools exempt from the replay detector and doom-loop breaker.
    pub replay_exempt_tools: HashSet<String>,
    /// Per-tool-call timeout in seconds (executor-enforced).
    pub tool_call_timeout_seconds: f64,
}

impl Default for LoopConfig {
    fn default() -> Self {
        Self {
            max_iterations: 50,
            grace_iterations: 0,
            tool_call_budget: 0,
            tool_call_hard_multiple: 5,
            tool_call_lifetime_budget: 0,
            judge_every_n_turns: 1,
            stall_detection_threshold: 3,
            stall_similarity_threshold: 0.85,
            max_context_tokens: 180_000,
            compaction_buffer_tokens: 8_000,
            compaction_buffer_ratio: 0.4,
            compaction_warning_buffer_tokens: 12_000,
            store_prefix: String::new(),
            max_tool_result_chars: 30_000,
            spillover_dir: None,
            max_retained_screenshots: 2,
            max_output_value_chars: 2_000,
            max_stream_retries: 5,
            tool_doom_loop_threshold: 3,
            tool_doom_loop_enabled: true,
            replay_detector_enabled: true,
            replay_detector_within_last_turns: 3,
            replay_exempt_tools: default_replay_exempt_tools(),
            tool_call_timeout_seconds: 60.0,
        }
    }
}

impl LoopConfig {
    /// Worker profile from upstream (`worker_definition.DEFAULT_LOOP_CONFIG`):
    /// one grace turn and a lifetime tool-call budget.
    pub fn worker_defaults() -> Self {
        Self {
            grace_iterations: 1,
            tool_call_lifetime_budget: 250,
            ..Self::default()
        }
    }

    /// Effective headroom before compaction fires.
    pub fn effective_compaction_buffer(&self) -> f64 {
        self.compaction_buffer_tokens as f64
            + self.compaction_buffer_ratio * self.max_context_tokens as f64
    }

    /// Per-turn hard stop for tool calls; 0 when pacing is disabled.
    pub fn tool_call_hard_limit(&self) -> i64 {
        if self.tool_call_budget <= 0 {
            0
        } else {
            self.tool_call_budget * self.tool_call_hard_multiple.max(1)
        }
    }
}

fn default_replay_exempt_tools() -> HashSet<String> {
    [
        "ask_user",
        "escalate",
        "collect_result",
        "terminal_job_logs",
        "terminal_job_manage",
        "terminal_output_get",
        "search_tools",
        "search_messages",
        "get_current_time",
        "get_account_info",
    ]
    .into_iter()
    .map(str::to_string)
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // Parity: internals/types.py::LoopConfig defaults
    #[test]
    fn defaults_match_upstream() {
        let config = LoopConfig::default();
        assert_eq!(config.max_iterations, 50);
        assert_eq!(config.grace_iterations, 0);
        assert_eq!(config.tool_call_budget, 0);
        assert_eq!(config.tool_call_hard_multiple, 5);
        assert_eq!(config.max_context_tokens, 180_000);
        assert_eq!(config.compaction_buffer_tokens, 8_000);
        assert_eq!(config.compaction_buffer_ratio, 0.4);
        assert_eq!(config.compaction_warning_buffer_tokens, 12_000);
        assert_eq!(config.max_tool_result_chars, 30_000);
        assert_eq!(config.max_output_value_chars, 2_000);
        assert_eq!(config.max_retained_screenshots, 2);
        assert_eq!(config.tool_doom_loop_threshold, 3);
        assert!(config.tool_doom_loop_enabled);
        assert!(config.replay_detector_enabled);
        assert_eq!(config.replay_detector_within_last_turns, 3);
        assert!(config.replay_exempt_tools.contains("search_tools"));
    }

    #[test]
    fn hybrid_buffer_and_hard_limit() {
        let config = LoopConfig::default();
        assert!((config.effective_compaction_buffer() - 80_000.0).abs() < 1e-9);
        assert_eq!(config.tool_call_hard_limit(), 0);
        let paced = LoopConfig {
            tool_call_budget: 30,
            ..LoopConfig::default()
        };
        assert_eq!(paced.tool_call_hard_limit(), 150);
        let tight = LoopConfig {
            tool_call_budget: 30,
            tool_call_hard_multiple: 0,
            ..LoopConfig::default()
        };
        assert_eq!(tight.tool_call_hard_limit(), 30);
    }

    #[test]
    fn config_round_trips_json() {
        let config = LoopConfig::default();
        let value = serde_json::to_value(&config).unwrap();
        assert_eq!(value["max_iterations"], json!(50));
        let back: LoopConfig = serde_json::from_value(value).unwrap();
        assert_eq!(back, config);
    }
}
