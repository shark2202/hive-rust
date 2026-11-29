//! Parity tests for execution-result aggregation and quality metrics.
//!
//! Trace: RT-13. Mirrors the `ExecutionResult` assembly and quality assessment
//! in `framework/orchestrator/orchestrator.py`.

use std::collections::{BTreeMap, BTreeSet};

use hive_orchestrator::{
    DataBuffer, ExecutionQuality, ExecutionResult, RunAggregate, aggregate_execution,
    assemble_terminal_output,
};
use serde_json::{Map, Value, json};

fn output(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect()
}

fn aggregate() -> RunAggregate {
    RunAggregate {
        path: vec!["start".to_owned(), "worker".to_owned()],
        run_id: "run-1".to_owned(),
        ..RunAggregate::default()
    }
}

#[test]
fn clean_success_merges_terminal_output() {
    let mut facts = aggregate();
    facts.completed_outputs = vec![
        ("w1".to_owned(), output(&[("a", json!(1)), ("b", json!(1))])),
        ("w2".to_owned(), output(&[("b", json!(2)), ("c", json!(3))])),
    ];
    facts.terminal_worker_ids = vec!["w1".to_owned(), "w2".to_owned()];
    facts.completed_terminal_count = 2;
    facts.total_tokens = 100;
    facts.total_latency_ms = 250;

    let result = aggregate_execution(facts, &DataBuffer::new());
    assert!(result.success);
    assert_eq!(result.execution_quality, ExecutionQuality::Clean);
    assert!(result.is_clean_success());
    assert!(!result.is_degraded_success());
    assert_eq!(
        result.output,
        output(&[("a", json!(1)), ("b", json!(2)), ("c", json!(3))])
    );
    assert_eq!(result.error, None);
    assert_eq!(result.steps_executed, 2);
    assert_eq!(result.total_tokens, 100);
    assert_eq!(result.total_latency_ms, 250);
    assert_eq!(result.path, vec!["start".to_owned(), "worker".to_owned()]);
    assert_eq!(result.total_retries, 0);
    assert!(!result.had_partial_failures);
    assert!(result.session_state.contains_key("data_buffer"));
    assert_eq!(
        result.session_state["execution_path"],
        json!(["start", "worker"])
    );
    assert_eq!(result.session_state["run_id"], json!("run-1"));
}

#[test]
fn degraded_success_when_retries_occurred() {
    let mut facts = aggregate();
    facts.retry_counts = BTreeMap::from([("worker".to_owned(), 2)]);
    facts.nodes_with_retries = BTreeSet::from(["worker".to_owned()]);

    let result = aggregate_execution(facts, &DataBuffer::new());
    assert!(result.success);
    assert_eq!(result.execution_quality, ExecutionQuality::Degraded);
    assert!(result.is_degraded_success());
    assert_eq!(result.total_retries, 2);
    assert_eq!(
        result.retry_details,
        BTreeMap::from([("worker".to_owned(), 2)])
    );
    assert_eq!(result.nodes_with_failures, vec!["worker".to_owned()]);
    assert!(result.had_partial_failures);
}

#[test]
fn failed_run_combines_failure_messages() {
    let mut facts = aggregate();
    facts.failed_workers = BTreeMap::from([("worker".to_owned(), "boom".to_owned())]);
    facts.execution_error = Some("execution crashed".to_owned());

    let result = aggregate_execution(facts, &DataBuffer::new());
    assert!(!result.success);
    assert_eq!(result.execution_quality, ExecutionQuality::Failed);
    assert!(!result.is_clean_success());
    assert_eq!(
        result.error.as_deref(),
        Some("worker: boom; execution crashed")
    );
    assert_eq!(result.nodes_with_failures, vec!["worker".to_owned()]);
    assert!(result.had_partial_failures);
}

#[test]
fn execution_error_alone_fails() {
    let mut facts = aggregate();
    facts.execution_error = Some("boom".to_owned());
    let result = aggregate_execution(facts, &DataBuffer::new());
    assert!(!result.success);
    assert_eq!(result.execution_quality, ExecutionQuality::Failed);
    assert_eq!(result.error.as_deref(), Some("boom"));
}

#[test]
fn terminal_successes_ignore_intermediate_failures() {
    let mut facts = aggregate();
    facts.failed_workers = BTreeMap::from([("intermediate".to_owned(), "recovered".to_owned())]);
    facts.terminal_worker_ids = vec!["t1".to_owned(), "t2".to_owned()];
    facts.completed_terminal_count = 2;

    let result = aggregate_execution(facts, &DataBuffer::new());
    assert!(result.success);
    assert_eq!(result.execution_quality, ExecutionQuality::Clean);
    assert_eq!(result.error.as_deref(), Some("intermediate: recovered"));
    assert_eq!(result.nodes_with_failures, vec!["intermediate".to_owned()]);
    // Upstream reassigns `has_failures` from terminal failures only, so
    // `had_partial_failures` is false even though the error text and
    // `nodes_with_failures` still include the recovered failure.
    assert!(!result.had_partial_failures);
}

#[test]
fn terminal_failures_count_against_success() {
    let mut facts = aggregate();
    facts.failed_workers = BTreeMap::from([("t2".to_owned(), "terminal boom".to_owned())]);
    facts.terminal_worker_ids = vec!["t1".to_owned(), "t2".to_owned()];
    facts.completed_terminal_count = 2;

    let result = aggregate_execution(facts, &DataBuffer::new());
    assert!(!result.success);
    assert_eq!(result.execution_quality, ExecutionQuality::Failed);
}

#[test]
fn incomplete_terminal_completion_uses_all_failures() {
    let mut facts = aggregate();
    facts.failed_workers = BTreeMap::from([("intermediate".to_owned(), "recovered".to_owned())]);
    facts.terminal_worker_ids = vec!["t1".to_owned(), "t2".to_owned()];
    facts.completed_terminal_count = 1;

    let result = aggregate_execution(facts, &DataBuffer::new());
    assert!(!result.success);
    assert_eq!(result.execution_quality, ExecutionQuality::Failed);
}

#[test]
fn falls_back_to_last_path_output() {
    let mut facts = aggregate();
    facts.path = vec!["start".to_owned(), "w1".to_owned()];
    facts.completed_outputs = vec![("w1".to_owned(), output(&[("answer", json!(42))]))];
    facts.terminal_worker_ids = vec!["missing-terminal".to_owned()];

    let result = aggregate_execution(facts, &DataBuffer::new());
    assert_eq!(result.output, output(&[("answer", json!(42))]));
}

#[test]
fn falls_back_to_buffer_snapshot() {
    let buffer = DataBuffer::new();
    buffer.write("answer", 42).expect("buffer write");
    let mut facts = aggregate();
    facts.path = vec!["start".to_owned()];
    facts.node_visit_counts = BTreeMap::from([("start".to_owned(), 1)]);

    let result = aggregate_execution(facts, &buffer);
    assert_eq!(result.output, output(&[("answer", json!(42))]));
    assert_eq!(result.session_state["data_buffer"], json!({"answer": 42}));
    assert_eq!(
        result.session_state["node_visit_counts"],
        json!({"start": 1})
    );
}

#[test]
fn assemble_terminal_output_merges_in_order() {
    let completed = vec![
        ("w1".to_owned(), output(&[("a", json!(1)), ("b", json!(1))])),
        ("w2".to_owned(), output(&[("b", json!(2)), ("c", json!(3))])),
    ];
    let merged = assemble_terminal_output(
        &["w1".to_owned(), "w2".to_owned()],
        &completed,
        &["start".to_owned()],
    );
    assert_eq!(
        merged,
        output(&[("a", json!(1)), ("b", json!(2)), ("c", json!(3))])
    );
}

#[test]
fn paused_at_is_preserved() {
    let mut facts = aggregate();
    facts.paused_at = Some("worker".to_owned());
    let result = aggregate_execution(facts, &DataBuffer::new());
    assert_eq!(result.paused_at.as_deref(), Some("worker"));
}

#[test]
fn quality_wire_values_and_serialization() {
    assert_eq!(ExecutionQuality::Clean.as_str(), "clean");
    assert_eq!(ExecutionQuality::Degraded.as_str(), "degraded");
    assert_eq!(ExecutionQuality::Failed.as_str(), "failed");
    assert_eq!(ExecutionQuality::Clean.to_string(), "clean");
    assert_eq!(ExecutionQuality::default(), ExecutionQuality::Clean);

    assert_eq!(
        serde_json::to_string(&ExecutionQuality::Clean).unwrap(),
        "\"clean\""
    );
    assert_eq!(
        serde_json::from_str::<ExecutionQuality>("\"degraded\"").unwrap(),
        ExecutionQuality::Degraded
    );
}

#[test]
fn execution_result_round_trips_through_json() {
    let result = ExecutionResult {
        success: true,
        output: output(&[("ok", json!(true))]),
        execution_quality: ExecutionQuality::Degraded,
        total_retries: 1,
        ..ExecutionResult::default()
    };
    let encoded = serde_json::to_string(&result).expect("serialize");
    let decoded: ExecutionResult = serde_json::from_str(&encoded).expect("deserialize");
    assert_eq!(decoded, result);
}
