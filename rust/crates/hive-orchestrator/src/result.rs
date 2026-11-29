//! Execution result aggregation and quality metrics.
//!
//! Trace: RT-13. Upstream: `framework/orchestrator/orchestrator.py`
//! (`ExecutionResult`, the terminal-output assembly and quality assessment near
//! the end of `Orchestrator.execute`). Go reference: the prior orchestrator
//! result assembly in the session backup (`untracked_*_orchestrator_*.go`).
//!
//! The aggregation is pure: [`aggregate_execution`] takes the run facts and the
//! shared buffer and produces the same `ExecutionResult` upstream builds after a
//! graph run. Quality values are `"clean"`, `"degraded"` and `"failed"`.
//!
//! `Parity-exempt`: Python builds `nodes_with_failures` from a set (arbitrary
//! order); this implementation sorts it for deterministic output (R-012).
//! `retry_details` and `node_visit_counts` use `BTreeMap` for the same reason.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::buffer::DataBuffer;

/// Execution quality assessment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExecutionQuality {
    /// Succeeded with no retries or failures.
    #[default]
    Clean,
    /// Succeeded, but at least one node was retried or recovered from failure.
    Degraded,
    /// Failed (an unrecovered failure or execution error occurred).
    Failed,
}

impl ExecutionQuality {
    /// Wire value used by runtime logs and session state.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Degraded => "degraded",
            Self::Failed => "failed",
        }
    }
}

impl fmt::Display for ExecutionQuality {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Result of executing a graph.
///
/// Trace: RT-13. Upstream: `ExecutionResult` dataclass. Field names and
/// defaults match the dataclass; `execution_quality` serializes as the upstream
/// string.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExecutionResult {
    /// Whether the run succeeded.
    pub success: bool,
    /// Terminal node output (or the buffer snapshot when no terminal output).
    pub output: Map<String, Value>,
    /// Combined failure description, if any.
    pub error: Option<String>,
    /// Number of nodes traversed.
    pub steps_executed: usize,
    /// Total tokens reported by nodes.
    pub total_tokens: u64,
    /// Total node latency in milliseconds.
    pub total_latency_ms: u64,
    /// Node IDs traversed, in execution order.
    pub path: Vec<String>,
    /// Node ID where execution paused for human-in-the-loop, if any.
    pub paused_at: Option<String>,
    /// State needed to resume the run.
    pub session_state: Map<String, Value>,
    /// Total retries across all nodes.
    pub total_retries: u64,
    /// Nodes that failed but recovered, plus nodes retried.
    pub nodes_with_failures: Vec<String>,
    /// Retry count per node.
    pub retry_details: BTreeMap<String, u64>,
    /// True when any node failed or was retried.
    pub had_partial_failures: bool,
    /// Overall execution quality.
    pub execution_quality: ExecutionQuality,
    /// Visit count per node (feedback/callback edges).
    pub node_visit_counts: BTreeMap<String, u64>,
}

impl ExecutionResult {
    /// True only for a success with no retries or failures.
    pub fn is_clean_success(&self) -> bool {
        self.success && self.execution_quality == ExecutionQuality::Clean
    }

    /// True for a success that had retries or partial failures.
    pub fn is_degraded_success(&self) -> bool {
        self.success && self.execution_quality == ExecutionQuality::Degraded
    }
}

/// Facts gathered by the orchestrator before building an [`ExecutionResult`].
///
/// Trace: RT-13. Upstream locals in `orchestrator.py` (`all_completions`,
/// `terminal_worker_ids`, `failed_workers`, `execution_error`,
/// `gc.retry_counts`, `gc.nodes_with_retries`, `gc.path`,
/// `gc.node_visit_counts`).
#[derive(Debug, Clone, Default)]
pub struct RunAggregate {
    /// Completed worker outputs, in completion order (`all_completions`).
    pub completed_outputs: Vec<(String, Map<String, Value>)>,
    /// Terminal worker IDs selected by graph reachability.
    pub terminal_worker_ids: Vec<String>,
    /// Count of terminal workers that completed successfully.
    pub completed_terminal_count: usize,
    /// Failed worker ID to error message (`failed_workers`).
    pub failed_workers: BTreeMap<String, String>,
    /// Execution-level error, if any.
    pub execution_error: Option<String>,
    /// Retry count per worker (`gc.retry_counts`).
    pub retry_counts: BTreeMap<String, u64>,
    /// Workers that were retried (`gc.nodes_with_retries`).
    pub nodes_with_retries: BTreeSet<String>,
    /// Node IDs traversed (`gc.path`).
    pub path: Vec<String>,
    /// Visit count per node (`gc.node_visit_counts`).
    pub node_visit_counts: BTreeMap<String, u64>,
    /// Total tokens reported by the run.
    pub total_tokens: u64,
    /// Total latency in milliseconds.
    pub total_latency_ms: u64,
    /// Node ID where execution paused, if any.
    pub paused_at: Option<String>,
    /// Run identifier stored in session state.
    pub run_id: String,
}

/// Compute the quality bucket from failure/retry facts.
pub fn execution_quality(has_failures: bool, has_retries: bool) -> ExecutionQuality {
    if has_failures {
        ExecutionQuality::Failed
    } else if has_retries {
        ExecutionQuality::Degraded
    } else {
        ExecutionQuality::Clean
    }
}

/// Assemble terminal output: merge terminal worker outputs in the given order,
/// falling back to the last traversed node's output when none is terminal.
pub fn assemble_terminal_output(
    terminal_worker_ids: &[String],
    completed_outputs: &[(String, Map<String, Value>)],
    path: &[String],
) -> Map<String, Value> {
    let mut terminal_output = Map::new();
    for worker_id in terminal_worker_ids {
        if let Some((_, output)) = completed_outputs
            .iter()
            .find(|(candidate, _)| candidate == worker_id)
        {
            for (key, value) in output {
                terminal_output.insert(key.clone(), value.clone());
            }
        }
    }
    if terminal_output.is_empty()
        && !completed_outputs.is_empty()
        && let Some(last_id) = path.last()
        && let Some((_, output)) = completed_outputs
            .iter()
            .find(|(candidate, _)| candidate == last_id)
    {
        terminal_output = output.clone();
    }
    terminal_output
}

/// Build an [`ExecutionResult`] from run facts and the shared buffer.
///
/// Mirrors upstream's quality assessment:
/// * any failure (or execution error) makes quality `failed`;
/// * when all terminal workers completed, only terminal failures count against
///   success (intermediate failures recovered through `ON_FAILURE` edges do
///   not);
/// * otherwise retries make quality `degraded`, and a clean run is `clean`.
pub fn aggregate_execution(aggregate: RunAggregate, buffer: &DataBuffer) -> ExecutionResult {
    let RunAggregate {
        completed_outputs,
        terminal_worker_ids,
        completed_terminal_count,
        failed_workers,
        execution_error,
        retry_counts,
        nodes_with_retries,
        path,
        node_visit_counts,
        total_tokens,
        total_latency_ms,
        paused_at,
        run_id,
    } = aggregate;

    let terminal_output = assemble_terminal_output(&terminal_worker_ids, &completed_outputs, &path);

    let mut has_failures = !failed_workers.is_empty() || execution_error.is_some();
    if !terminal_worker_ids.is_empty() && completed_terminal_count >= terminal_worker_ids.len() {
        let terminal_ids: BTreeSet<&String> = terminal_worker_ids.iter().collect();
        let terminal_failures = failed_workers
            .keys()
            .any(|worker_id| terminal_ids.contains(worker_id));
        has_failures = terminal_failures || execution_error.is_some();
    }
    let has_retries = !nodes_with_retries.is_empty();
    let quality = execution_quality(has_failures, has_retries);

    let saved_buffer: Map<String, Value> = buffer.read_all().into_iter().collect();
    let output = if terminal_output.is_empty() {
        saved_buffer.clone()
    } else {
        terminal_output
    };

    let mut error_parts: Vec<String> = failed_workers
        .iter()
        .map(|(worker_id, message)| format!("{worker_id}: {message}"))
        .collect();
    if let Some(execution_error) = &execution_error {
        error_parts.push(execution_error.clone());
    }
    let error = if error_parts.is_empty() {
        None
    } else {
        Some(error_parts.join("; "))
    };

    let mut nodes_with_failures: BTreeSet<String> = failed_workers.keys().cloned().collect();
    nodes_with_failures.extend(nodes_with_retries.iter().cloned());

    let mut session_state = Map::new();
    session_state.insert("data_buffer".to_owned(), Value::Object(saved_buffer));
    session_state.insert(
        "execution_path".to_owned(),
        Value::Array(path.iter().cloned().map(Value::String).collect()),
    );
    session_state.insert(
        "node_visit_counts".to_owned(),
        Value::Object(
            node_visit_counts
                .iter()
                .map(|(node_id, count)| (node_id.clone(), Value::from(*count)))
                .collect(),
        ),
    );
    session_state.insert("run_id".to_owned(), Value::String(run_id));

    ExecutionResult {
        success: !has_failures,
        output,
        error,
        steps_executed: path.len(),
        total_tokens,
        total_latency_ms,
        path,
        paused_at,
        session_state,
        total_retries: retry_counts.values().copied().sum(),
        nodes_with_failures: nodes_with_failures.into_iter().collect(),
        retry_details: retry_counts,
        had_partial_failures: has_failures || has_retries,
        execution_quality: quality,
        node_visit_counts,
    }
}
