//! Per-execution decision streams.
//!
//! Trace: DATA-05. Parity: `framework/host/stream_runtime.py`
//! (`StreamDecisionTracker`, `StreamRuntimeAdapter`). Structural reference:
//! `go_hive/go-hive/internal/tracker/stream_runtime.go`.
//!
//! A stream keys runs by `execution_id`, so concurrent executions cannot
//! collide. Each execution is backed by its own run over the stream's shared
//! [`RunStore`]. `end_run` detaches the execution before writing, so a `decide`
//! racing the end either lands in the saved run or returns `""` — never in a
//! run nobody will persist. The async upstream save is synchronous here: the
//! file is on disk when `end_run` returns.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use serde_json::{Map, Value};

use crate::decision::{
    DecisionOptionInput, DecisionParams, OutcomeRecord, ProblemReport, Run, RunStatus, RunStore,
    TrackerStoreError, build_decision, build_outcome,
};
use crate::timeutil::{random_hex8, random_hex32, run_timestamp};
use crate::trace::set_trace_context;

/// The shared storage behind a family of decision streams.
#[derive(Debug)]
pub struct StreamLedger {
    storage: RunStore,
}

impl StreamLedger {
    /// Open (creating when missing) the shared ledger root.
    pub fn new(storage_path: &std::path::Path) -> Result<Self, TrackerStoreError> {
        Ok(Self {
            storage: RunStore::new(storage_path)?,
        })
    }

    /// The shared backend.
    pub fn storage(&self) -> &RunStore {
        &self.storage
    }

    /// Open a decision stream over the shared ledger.
    pub fn new_stream(&self, stream_id: &str) -> Result<StreamDecisionTracker, TrackerStoreError> {
        StreamDecisionTracker::new(stream_id, Some(self.storage.clone()))
    }
}

#[derive(Debug)]
struct Execution {
    run: Run,
    node: String,
}
#[derive(Debug)]
struct StreamState {
    executions: HashMap<String, Execution>,
    order: Vec<String>,
}

/// Tracks runs by execution id and persists each ended run as
/// `runs/<run_id>.json` through the shared storage.
#[derive(Debug)]
pub struct StreamDecisionTracker {
    stream_id: String,
    storage: RunStore,
    inner: Mutex<StreamState>,
}

fn lock_state(inner: &Mutex<StreamState>) -> MutexGuard<'_, StreamState> {
    inner
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl StreamDecisionTracker {
    /// Bind a stream to an existing backend. A missing backend is rejected:
    /// without storage a stream could accept decisions it can never persist.
    pub fn new(stream_id: &str, storage: Option<RunStore>) -> Result<Self, TrackerStoreError> {
        let storage = storage.ok_or(TrackerStoreError::StreamStorageRequired)?;
        Ok(Self {
            stream_id: stream_id.to_string(),
            storage,
            inner: Mutex::new(StreamState {
                executions: HashMap::new(),
                order: Vec::new(),
            }),
        })
    }

    /// The stream this runtime belongs to.
    pub fn stream_id(&self) -> &str {
        &self.stream_id
    }

    /// The shared backend.
    pub fn storage(&self) -> RunStore {
        self.storage.clone()
    }

    /// Open a run for an execution and return its id. A second start on the
    /// same execution replaces the previous run (upstream's dict-slot
    /// overwrite); the replaced run is never persisted.
    pub fn start_run(
        &self,
        execution_id: &str,
        goal_id: &str,
        goal_description: &str,
        input_data: Option<Map<String, Value>>,
    ) -> String {
        let run_id = format!(
            "run_{}_{}_{}",
            self.stream_id,
            run_timestamp(),
            random_hex8()
        );
        let trace_id = random_hex32();
        let otel_execution_id = random_hex32();
        set_trace_context(&[
            ("trace_id", trace_id.as_str()),
            ("execution_id", otel_execution_id.as_str()),
            ("run_id", run_id.as_str()),
            ("goal_id", goal_id),
            ("stream_id", self.stream_id.as_str()),
        ]);
        let run = Run::new_with_id(run_id.clone(), goal_id, goal_description, input_data);
        let mut state = lock_state(&self.inner);
        if !state.executions.contains_key(execution_id) {
            state.order.push(execution_id.to_string());
        }
        state.executions.insert(
            execution_id.to_string(),
            Execution {
                run,
                node: "unknown".to_string(),
            },
        );
        run_id
    }

    /// Complete, persist and stop tracking an execution.
    pub fn end_run(
        &self,
        execution_id: &str,
        success: bool,
        narrative: &str,
        output_data: Option<Map<String, Value>>,
    ) -> Result<(), TrackerStoreError> {
        let entry = {
            let mut state = lock_state(&self.inner);
            let entry = state.executions.remove(execution_id);
            if entry.is_some() {
                state.order.retain(|id| id != execution_id);
            }
            entry
        };
        let Some(mut entry) = entry else {
            return Ok(());
        };
        let status = if success {
            RunStatus::Completed
        } else {
            RunStatus::Failed
        };
        entry.run.output_data = output_data.unwrap_or_default();
        entry.run.complete(status, narrative);
        self.storage.save_run_sync(&entry.run).map_err(|error| {
            TrackerStoreError::Ledger(format!(
                "tracker: save stream run for execution {execution_id}: {error}"
            ))
        })?;
        Ok(())
    }

    /// Set the current node for an execution's decisions.
    pub fn set_node(&self, execution_id: &str, node_id: &str) {
        if let Some(entry) = lock_state(&self.inner).executions.get_mut(execution_id) {
            entry.node = node_id.to_string();
        }
    }

    /// The execution's in-flight run, if any.
    pub fn get_run(&self, execution_id: &str) -> Option<Run> {
        lock_state(&self.inner)
            .executions
            .get(execution_id)
            .map(|entry| entry.run.clone())
    }

    /// Append a decision for an execution and return its id (`""` when not
    /// running).
    pub fn decide(
        &self,
        execution_id: &str,
        intent: &str,
        options: Vec<DecisionOptionInput>,
        chosen: &str,
        reasoning: &str,
        params: DecisionParams,
    ) -> String {
        let mut state = lock_state(&self.inner);
        let Some(entry) = state.executions.get_mut(execution_id) else {
            return String::new();
        };
        let node_id = params
            .node_id
            .clone()
            .filter(|node| !node.is_empty())
            .unwrap_or_else(|| entry.node.clone());
        let node_id = if node_id.is_empty() {
            "unknown".to_string()
        } else {
            node_id
        };
        let decision = build_decision(
            &entry.run, intent, options, chosen, reasoning, &node_id, params,
        );
        let id = decision.id.clone();
        entry.run.add_decision(decision);
        id
    }

    /// Record an outcome for an execution's decision (graceful no-op when the
    /// execution is unknown).
    pub fn record_outcome(&self, execution_id: &str, record: OutcomeRecord) {
        let mut state = lock_state(&self.inner);
        let Some(entry) = state.executions.get_mut(execution_id) else {
            return;
        };
        let decision_id = record.decision_id.clone();
        let outcome = build_outcome(record);
        entry.run.record_outcome(&decision_id, outcome);
    }

    /// Append a problem for an execution and return its id.
    pub fn report_problem(&self, execution_id: &str, report: ProblemReport) -> String {
        let mut state = lock_state(&self.inner);
        let Some(entry) = state.executions.get_mut(execution_id) else {
            return String::new();
        };
        entry.run.add_problem(
            report.severity,
            report.description,
            report.decision_id,
            report.root_cause,
            report.suggested_fix,
        )
    }

    /// Record a single-action decision for an execution.
    pub fn quick_decision(
        &self,
        execution_id: &str,
        intent: &str,
        action: &str,
        reasoning: &str,
        node_id: Option<&str>,
    ) -> String {
        let mut option = DecisionOptionInput::new("action", action);
        option.action_type = "execute".to_string();
        self.decide(
            execution_id,
            intent,
            vec![option],
            "action",
            reasoning,
            DecisionParams {
                node_id: node_id.map(str::to_string),
                ..DecisionParams::default()
            },
        )
    }

    /// Live execution ids in start order.
    pub fn get_active_executions(&self) -> Vec<String> {
        lock_state(&self.inner).order.clone()
    }

    /// `get_stats()`: stream gauge dictionary.
    pub fn get_stats(&self) -> Value {
        let state = lock_state(&self.inner);
        let ids = state.order.clone();
        let mut stats = Map::new();
        stats.insert(
            "stream_id".to_string(),
            Value::String(self.stream_id.clone()),
        );
        stats.insert(
            "active_executions".to_string(),
            Value::from(ids.len() as i64),
        );
        stats.insert(
            "execution_ids".to_string(),
            Value::Array(ids.into_iter().map(Value::String).collect()),
        );
        Value::Object(stats)
    }
}

/// Binds one execution id to a stream, giving the single-run tracker surface
/// graph-era node code expects.
#[derive(Debug)]
pub struct StreamRuntimeAdapter<'a> {
    runtime: &'a StreamDecisionTracker,
    execution_id: String,
    current_node: Mutex<String>,
}

impl<'a> StreamRuntimeAdapter<'a> {
    /// Adapt a stream for one execution.
    pub fn new(runtime: &'a StreamDecisionTracker, execution_id: &str) -> Self {
        Self {
            runtime,
            execution_id: execution_id.to_string(),
            current_node: Mutex::new("unknown".to_string()),
        }
    }

    /// The execution this adapter routes to.
    pub fn execution_id(&self) -> &str {
        &self.execution_id
    }

    /// The stream's shared backend.
    pub fn storage(&self) -> RunStore {
        self.runtime.storage()
    }

    /// This execution's in-flight run.
    pub fn current_run(&self) -> Option<Run> {
        self.runtime.get_run(&self.execution_id)
    }

    /// Open a run for this execution.
    pub fn start_run(
        &self,
        goal_id: &str,
        goal_description: &str,
        input_data: Option<Map<String, Value>>,
    ) -> String {
        self.runtime
            .start_run(&self.execution_id, goal_id, goal_description, input_data)
    }

    /// End this execution's run.
    pub fn end_run(
        &self,
        success: bool,
        narrative: &str,
        output_data: Option<Map<String, Value>>,
    ) -> Result<(), TrackerStoreError> {
        self.runtime
            .end_run(&self.execution_id, success, narrative, output_data)
    }

    /// Set the adapter's node and the stream's node context.
    pub fn set_node(&self, node_id: &str) {
        *self
            .current_node
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = node_id.to_string();
        self.runtime.set_node(&self.execution_id, node_id);
    }

    fn node(&self) -> String {
        self.current_node
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Record a decision for this execution, defaulting to the adapter's
    /// current node (which starts at `"unknown"`).
    pub fn decide(
        &self,
        intent: &str,
        options: Vec<DecisionOptionInput>,
        chosen: &str,
        reasoning: &str,
        params: DecisionParams,
    ) -> String {
        let node_id = params
            .node_id
            .clone()
            .filter(|node| !node.is_empty())
            .unwrap_or_else(|| self.node());
        self.runtime.decide(
            &self.execution_id,
            intent,
            options,
            chosen,
            reasoning,
            DecisionParams {
                node_id: Some(node_id),
                ..params
            },
        )
    }

    /// Record an outcome for this execution's decision.
    pub fn record_outcome(&self, record: OutcomeRecord) {
        self.runtime.record_outcome(&self.execution_id, record);
    }

    /// Report a problem for this execution.
    pub fn report_problem(&self, report: ProblemReport) -> String {
        self.runtime.report_problem(&self.execution_id, report)
    }

    /// Record a single-action decision for this execution.
    pub fn quick_decision(
        &self,
        intent: &str,
        action: &str,
        reasoning: &str,
        node_id: Option<&str>,
    ) -> String {
        let node_id = node_id
            .map(str::to_string)
            .filter(|node| !node.is_empty())
            .unwrap_or_else(|| self.node());
        self.runtime.quick_decision(
            &self.execution_id,
            intent,
            action,
            reasoning,
            Some(&node_id),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    fn stream() -> (TempDir, StreamDecisionTracker) {
        let temp = TempDir::new().unwrap_or_else(|error| panic!("temp: {error}"));
        let store = RunStore::new(temp.path()).unwrap_or_else(|error| panic!("store: {error}"));
        let stream = StreamDecisionTracker::new("webhook", Some(store))
            .unwrap_or_else(|error| panic!("stream: {error}"));
        (temp, stream)
    }

    fn decision(stream: &StreamDecisionTracker, execution_id: &str, intent: &str) -> String {
        stream.decide(
            execution_id,
            intent,
            vec![DecisionOptionInput::new("a", "Action A")],
            "a",
            "because",
            DecisionParams::default(),
        )
    }

    // Parity-exempt: upstream stream_runtime.py has no test module; pins
    // start_run/end_run and the runs/<run_id>.json ledger.
    #[test]
    fn start_and_end_persists_and_cleans_up() {
        let (temp, stream) = stream();
        let run_id = stream.start_run(
            "exec_1",
            "support-goal",
            "Handle support tickets",
            Some(Map::from_iter([("ticket".to_string(), json!(7))])),
        );
        assert!(run_id.starts_with("run_webhook_"));
        let run = stream.get_run("exec_1").unwrap_or_else(|| panic!("run"));
        assert_eq!(run.goal_id, "support-goal");
        assert_eq!(run.status, RunStatus::Running);

        assert_eq!(decision(&stream, "exec_1", "Classify ticket"), "dec_0");
        stream.record_outcome(
            "exec_1",
            OutcomeRecord {
                decision_id: "dec_0".to_string(),
                success: true,
                summary: "classified".to_string(),
                ..OutcomeRecord::default()
            },
        );
        assert_eq!(stream.get_active_executions(), vec!["exec_1"]);

        stream
            .end_run("exec_1", true, "Ticket resolved", None)
            .unwrap_or_else(|error| panic!("end: {error}"));
        assert!(stream.get_run("exec_1").is_none());
        assert!(stream.get_active_executions().is_empty());

        let loaded = stream
            .storage()
            .load_run_sync(&run_id)
            .unwrap_or_else(|error| panic!("load: {error}"))
            .unwrap_or_else(|| panic!("missing run file"));
        assert_eq!(loaded.status, RunStatus::Completed);
        assert_eq!(loaded.narrative, "Ticket resolved");
        assert!(loaded.decisions[0].was_successful());
        let path = temp.path().join("runs").join(format!("{run_id}.json"));
        assert!(path.exists());
    }

    // Parity-exempt: pins execution_id-keyed runs.
    #[test]
    fn executions_are_independent() {
        let (_temp, stream) = stream();
        stream.start_run("exec_1", "goal-1", "first", None);
        stream.start_run("exec_2", "goal-2", "second", None);
        assert_eq!(decision(&stream, "exec_1", "first action"), "dec_0");
        assert_eq!(decision(&stream, "exec_1", "second action"), "dec_1");
        assert_eq!(decision(&stream, "exec_2", "other action"), "dec_0");
        assert_eq!(
            stream
                .get_run("exec_1")
                .unwrap_or_else(|| panic!("run"))
                .decisions
                .len(),
            2
        );
        assert_eq!(
            stream
                .get_run("exec_2")
                .unwrap_or_else(|| panic!("run"))
                .decisions
                .len(),
            1
        );

        stream
            .end_run("exec_1", true, "first done", None)
            .unwrap_or_else(|error| panic!("end: {error}"));
        assert!(stream.get_run("exec_2").is_some());
        assert_eq!(decision(&stream, "exec_2", "after other end"), "dec_1");
    }

    // Parity-exempt: pins upstream's post-end graceful no-ops.
    #[test]
    fn late_writes_are_graceful() {
        let (_temp, stream) = stream();
        stream.start_run("exec_1", "goal", "desc", None);
        decision(&stream, "exec_1", "action");
        stream
            .end_run("exec_1", false, "failed", None)
            .unwrap_or_else(|error| panic!("end: {error}"));
        assert_eq!(decision(&stream, "exec_1", "late"), "");
        stream.record_outcome(
            "exec_1",
            OutcomeRecord {
                decision_id: "dec_0".to_string(),
                success: true,
                ..OutcomeRecord::default()
            },
        );
        assert_eq!(
            stream.report_problem("exec_1", ProblemReport::default()),
            ""
        );
        assert!(stream.end_run("exec_1", true, "again", None).is_ok());
    }

    // Parity-exempt: cancellation semantics for one execution.
    #[test]
    fn cancelling_one_execution_leaves_the_other_alive() {
        let (_temp, stream) = stream();
        let cancelled_id = stream.start_run("exec_cancelled", "goal-a", "first", None);
        stream.start_run("exec_live", "goal-b", "second", None);
        decision(&stream, "exec_cancelled", "cancel me");
        decision(&stream, "exec_live", "keep me");

        stream
            .end_run("exec_cancelled", false, "cancelled", None)
            .unwrap_or_else(|error| panic!("end: {error}"));
        assert_eq!(decision(&stream, "exec_cancelled", "late"), "");
        assert_eq!(decision(&stream, "exec_live", "still running"), "dec_1");
        assert!(stream.get_run("exec_live").is_some());

        let loaded = stream
            .storage()
            .load_run_sync(&cancelled_id)
            .unwrap_or_else(|error| panic!("load: {error}"))
            .unwrap_or_else(|| panic!("run"));
        assert_eq!(loaded.status, RunStatus::Failed);
        assert_eq!(loaded.narrative, "cancelled");
        assert_eq!(loaded.decisions.len(), 1);
    }

    // Parity-exempt: Go concurrency pin for the decide/end_run race.
    #[test]
    fn end_run_race_never_loses_or_duplicates_decisions() {
        use std::sync::Arc;
        let (_temp, stream) = stream();
        let run_id = stream.start_run("exec_race", "goal", "race", None);
        for _ in 0..5 {
            assert_ne!(decision(&stream, "exec_race", "pre-race"), "");
        }

        let stream = Arc::new(stream);
        let mut handles = Vec::new();
        for _ in 0..24 {
            let clone = Arc::clone(&stream);
            handles.push(std::thread::spawn(move || {
                decision(&clone, "exec_race", "race")
            }));
        }
        let ender = {
            let clone = Arc::clone(&stream);
            std::thread::spawn(move || clone.end_run("exec_race", true, "race done", None))
        };
        let accepted: Vec<String> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap_or_default())
            .collect();
        ender
            .join()
            .unwrap_or_else(|_| panic!("ender thread panicked"))
            .unwrap_or_else(|error| panic!("end: {error}"));

        let loaded = stream
            .storage()
            .load_run_sync(&run_id)
            .unwrap_or_else(|error| panic!("load: {error}"))
            .unwrap_or_else(|| panic!("run"));
        let accepted_count = accepted.iter().filter(|id| !id.is_empty()).count();
        assert_eq!(loaded.decisions.len(), accepted_count + 5);
        let mut accepted_ids: Vec<String> = accepted
            .iter()
            .filter(|id| !id.is_empty())
            .cloned()
            .collect();
        accepted_ids.sort();
        accepted_ids.dedup();
        assert_eq!(
            accepted_ids.len(),
            accepted_count,
            "duplicate decision ids: {accepted:?}"
        );
        assert_eq!(decision(&stream, "exec_race", "very late"), "");
    }

    // Parity-exempt: pins upstream's dict-slot overwrite.
    #[test]
    fn start_replaces_the_execution_slot() {
        let (temp, stream) = stream();
        let old_id = stream.start_run("exec_1", "old-goal", "old", None);
        let new_id = stream.start_run("exec_1", "new-goal", "new", None);
        assert_ne!(old_id, new_id);
        let run = stream.get_run("exec_1").unwrap_or_else(|| panic!("run"));
        assert_eq!(run.goal_id, "new-goal");
        assert_eq!(stream.get_active_executions(), vec!["exec_1"]);
        assert!(
            !temp
                .path()
                .join("runs")
                .join(format!("{old_id}.json"))
                .exists()
        );
    }

    // Parity-exempt: Go wiring guard for a stream without storage.
    #[test]
    fn storage_is_required() {
        assert!(matches!(
            StreamDecisionTracker::new("webhook", None),
            Err(TrackerStoreError::StreamStorageRequired)
        ));
        assert!(matches!(
            StreamLedger::new(std::path::Path::new("")),
            Err(TrackerStoreError::StorageRequired)
        ));
    }

    // Parity-exempt: pins get_stats()'s shape and insertion order.
    #[test]
    fn stats_shape_and_order() {
        let (_temp, stream) = stream();
        stream.start_run("exec_b", "goal", "first", None);
        stream.start_run("exec_a", "goal", "second", None);
        let stats = stream.get_stats();
        assert_eq!(stats["stream_id"], "webhook");
        assert_eq!(stats["active_executions"], 2);
        assert_eq!(stats["execution_ids"], json!(["exec_b", "exec_a"]));
        stream
            .end_run("exec_b", true, "done", None)
            .unwrap_or_else(|error| panic!("end: {error}"));
        assert_eq!(stream.get_active_executions(), vec!["exec_a"]);
    }

    // Parity: core/tests/test_event_loop_node.py::TestExecutionId.test_stream_runtime_adapter_exposes_execution_id
    #[test]
    fn adapter_exposes_execution_id_and_storage() {
        let (_temp, stream) = stream();
        let adapter = StreamRuntimeAdapter::new(&stream, "exec_456");
        assert_eq!(adapter.execution_id(), "exec_456");
        assert!(adapter.current_run().is_none());
        assert_eq!(adapter.storage().base_path(), stream.storage().base_path());
        let run_id = adapter.start_run("goal", "desc", None);
        assert!(!run_id.is_empty());
        assert!(adapter.current_run().is_some());
    }

    // Parity-exempt: pins StreamRuntimeAdapter's node fallback.
    #[test]
    fn adapter_node_fallback() {
        let (_temp, stream) = stream();
        let adapter = StreamRuntimeAdapter::new(&stream, "exec_1");
        adapter.start_run("goal", "desc", None);
        adapter.decide(
            "first",
            vec![DecisionOptionInput::new("a", "A")],
            "a",
            "test",
            DecisionParams::default(),
        );
        assert_eq!(
            stream
                .get_run("exec_1")
                .unwrap_or_else(|| panic!("run"))
                .decisions[0]
                .node_id,
            "unknown"
        );
        adapter.set_node("node-x");
        adapter.decide(
            "second",
            vec![DecisionOptionInput::new("a", "A")],
            "a",
            "test",
            DecisionParams::default(),
        );
        adapter.decide(
            "third",
            vec![DecisionOptionInput::new("a", "A")],
            "a",
            "test",
            DecisionParams {
                node_id: Some("explicit".to_string()),
                ..DecisionParams::default()
            },
        );
        adapter.quick_decision("quick", "act", "test", None);
        let run = stream.get_run("exec_1").unwrap_or_else(|| panic!("run"));
        assert_eq!(run.decisions[1].node_id, "node-x");
        assert_eq!(run.decisions[2].node_id, "explicit");
        assert_eq!(run.decisions[3].node_id, "node-x");
    }
}
