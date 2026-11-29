//! `AgentHost` lifecycle facade (RT-12).
//!
//! Parity: `framework/host/agent_host.py` (`AgentRuntimeConfig`,
//! `register_entry_point`, `trigger`, `trigger_and_wait`, `get_stats`,
//! `_prune_idempotency_keys`) and `execution_manager.py::EntryPointSpec`.
//!
//! Upstream `AgentHost` is graph-based and delegates execution to
//! `ExecutionManager` streams. Graph/orchestrator types are a separate unit,
//! so this crate keeps the lifecycle surface and injects the graph node check
//! ([`GraphNodes`]) and the stream executor ([`StreamExecutor`]) as traits.
//! Behaviour observable at the boundary — registration rules, idempotent
//! triggers, result retention and stats — matches upstream.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::ColonyError;

/// `AgentRuntimeConfig` defaults.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentHostConfig {
    pub max_concurrent_executions: i64,
    pub cache_ttl: f64,
    pub batch_interval: f64,
    pub max_history: i64,
    pub execution_result_max: i64,
    pub execution_result_ttl_seconds: Option<f64>,
    pub idempotency_ttl_seconds: f64,
    pub idempotency_max_keys: i64,
    pub webhook_host: String,
    pub webhook_port: i64,
    pub webhook_routes: Vec<Map<String, Value>>,
}

impl Default for AgentHostConfig {
    fn default() -> Self {
        Self {
            max_concurrent_executions: 100,
            cache_ttl: 60.0,
            batch_interval: 0.1,
            max_history: 1000,
            execution_result_max: 1000,
            execution_result_ttl_seconds: None,
            idempotency_ttl_seconds: 300.0,
            idempotency_max_keys: 10_000,
            webhook_host: "127.0.0.1".to_string(),
            webhook_port: 8080,
            webhook_routes: Vec::new(),
        }
    }
}

/// Specification for a named entry point.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EntryPointSpec {
    pub id: String,
    pub name: String,
    pub entry_node: String,
    pub trigger_type: String,
    pub trigger_config: Map<String, Value>,
    pub isolation_level: String,
    pub priority: i64,
    pub max_concurrent: i64,
    pub max_resurrections: i64,
}

impl EntryPointSpec {
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        entry_node: impl Into<String>,
        trigger_type: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            entry_node: entry_node.into(),
            trigger_type: trigger_type.into(),
            trigger_config: Map::new(),
            isolation_level: "shared".to_string(),
            priority: 0,
            max_concurrent: 10,
            max_resurrections: 3,
        }
    }
}

/// Graph node lookup used to validate entry points.
pub trait GraphNodes: Send + Sync {
    fn has_node(&self, node_id: &str) -> bool;
}

/// One stream execution's terminal result.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExecutionResult {
    pub execution_id: String,
    pub success: bool,
    pub output: Map<String, Value>,
    pub error: Option<String>,
}

/// The execution manager seam (entry point → stream).
#[async_trait]
pub trait StreamExecutor: Send + Sync {
    async fn execute(
        &self,
        entry_point: &str,
        input_data: &Map<String, Value>,
        correlation_id: Option<&str>,
        run_id: &str,
    ) -> Result<String, String>;

    async fn wait_for_completion(
        &self,
        execution_id: &str,
        timeout: Option<Duration>,
    ) -> Option<ExecutionResult>;
}

#[derive(Debug, Default)]
struct HostState {
    entry_points: BTreeMap<String, EntryPointSpec>,
    idempotency: IndexMap<String, String>,
    idempotency_times: BTreeMap<String, f64>,
    results: IndexMap<String, ExecutionResult>,
    result_times: BTreeMap<String, f64>,
    timers_paused: bool,
}

/// Top-level runtime lifecycle facade.
pub struct AgentHost {
    config: AgentHostConfig,
    graph: Arc<dyn GraphNodes>,
    executor: Arc<dyn StreamExecutor>,
    state: Mutex<HostState>,
    running: AtomicBool,
}

impl AgentHost {
    pub fn new(
        config: AgentHostConfig,
        graph: Arc<dyn GraphNodes>,
        executor: Arc<dyn StreamExecutor>,
    ) -> Self {
        Self {
            config,
            graph,
            executor,
            state: Mutex::new(HostState::default()),
            running: AtomicBool::new(false),
        }
    }

    pub fn config(&self) -> &AgentHostConfig {
        &self.config
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    pub fn timers_paused(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .timers_paused
    }

    pub fn pause_timers(&self) {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .timers_paused = true;
    }

    pub fn resume_timers(&self) {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .timers_paused = false;
    }

    /// Register an entry point (refused while running, on duplicates, and when
    /// the entry node is absent from the graph).
    pub fn register_entry_point(&self, spec: EntryPointSpec) -> Result<(), ColonyError> {
        if self.is_running() {
            return Err(ColonyError::runtime(
                "Cannot register entry points while runtime is running",
            ));
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if state.entry_points.contains_key(&spec.id) {
            return Err(ColonyError::value(format!(
                "Entry point '{}' already registered",
                spec.id
            )));
        }
        if !self.graph.has_node(&spec.entry_node) {
            return Err(ColonyError::value(format!(
                "Entry node '{}' not found in graph",
                spec.entry_node
            )));
        }
        state.entry_points.insert(spec.id.clone(), spec);
        Ok(())
    }

    pub fn unregister_entry_point(&self, entry_point_id: &str) -> Result<bool, ColonyError> {
        if self.is_running() {
            return Err(ColonyError::runtime(
                "Cannot unregister entry points while runtime is running",
            ));
        }
        Ok(self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .entry_points
            .remove(entry_point_id)
            .is_some())
    }

    pub fn list_entry_points(&self) -> Vec<EntryPointSpec> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .entry_points
            .values()
            .cloned()
            .collect()
    }

    pub fn get_entry_points(&self) -> Vec<EntryPointSpec> {
        self.list_entry_points()
    }

    pub async fn start(&self) {
        self.running.store(true, Ordering::SeqCst);
    }

    pub async fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    fn prune_idempotency(state: &mut HostState, config: &AgentHostConfig) {
        if config.idempotency_ttl_seconds > 0.0 {
            let cutoff = crate::clock::epoch_seconds() - config.idempotency_ttl_seconds;
            let expired: Vec<String> = state
                .idempotency_times
                .iter()
                .filter(|(_, recorded_at)| **recorded_at < cutoff)
                .map(|(key, _)| key.clone())
                .collect();
            for key in expired {
                state.idempotency_times.remove(&key);
                state.idempotency.shift_remove(&key);
            }
        }
        if config.idempotency_max_keys > 0 {
            while state.idempotency.len() as i64 > config.idempotency_max_keys {
                if let Some((key, _)) = state.idempotency.shift_remove_index(0) {
                    state.idempotency_times.remove(&key);
                } else {
                    break;
                }
            }
        }
    }

    fn prune_results(state: &mut HostState, config: &AgentHostConfig) {
        if let Some(ttl) = config.execution_result_ttl_seconds
            && ttl > 0.0
        {
            let cutoff = crate::clock::epoch_seconds() - ttl;
            let expired: Vec<String> = state
                .result_times
                .iter()
                .filter(|(_, recorded_at)| **recorded_at < cutoff)
                .map(|(key, _)| key.clone())
                .collect();
            for key in expired {
                state.result_times.remove(&key);
                state.results.shift_remove(&key);
            }
        }
        if config.execution_result_max > 0 {
            while state.results.len() as i64 > config.execution_result_max {
                if let Some((key, _)) = state.results.shift_remove_index(0) {
                    state.result_times.remove(&key);
                } else {
                    break;
                }
            }
        }
    }

    /// Trigger an execution (non-blocking); returns its id.
    pub async fn trigger(
        &self,
        entry_point_id: &str,
        input_data: &Map<String, Value>,
        correlation_id: Option<&str>,
        idempotency_key: Option<&str>,
    ) -> Result<String, ColonyError> {
        if !self.is_running() {
            return Err(ColonyError::runtime("AgentHost is not running"));
        }
        if let Some(key) = idempotency_key {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            Self::prune_idempotency(&mut state, &self.config);
            if let Some(cached) = state.idempotency.get(key) {
                return Ok(cached.clone());
            }
        }

        let exists = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .entry_points
            .contains_key(entry_point_id);
        if !exists {
            return Err(ColonyError::value(format!(
                "Entry point '{entry_point_id}' not found"
            )));
        }

        let run_id = uuid::Uuid::new_v4().simple().to_string();
        let run_id: String = run_id.chars().take(12).collect();
        let exec_id = self
            .executor
            .execute(entry_point_id, input_data, correlation_id, &run_id)
            .await
            .map_err(ColonyError::runtime)?;

        if let Some(key) = idempotency_key {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            state.idempotency.insert(key.to_string(), exec_id.clone());
            state
                .idempotency_times
                .insert(key.to_string(), crate::clock::epoch_seconds());
        }
        Ok(exec_id)
    }

    /// Trigger and wait for the execution result.
    pub async fn trigger_and_wait(
        &self,
        entry_point_id: &str,
        input_data: &Map<String, Value>,
        timeout: Option<Duration>,
        idempotency_key: Option<&str>,
    ) -> Result<Option<ExecutionResult>, ColonyError> {
        let exec_id = self
            .trigger(entry_point_id, input_data, None, idempotency_key)
            .await?;
        let result = self.executor.wait_for_completion(&exec_id, timeout).await;
        if let Some(result) = &result {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            state.results.insert(exec_id.clone(), result.clone());
            state
                .result_times
                .insert(exec_id, crate::clock::epoch_seconds());
            Self::prune_results(&mut state, &self.config);
        }
        Ok(result)
    }

    pub fn get_execution_result(&self, execution_id: &str) -> Option<ExecutionResult> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .results
            .get(execution_id)
            .cloned()
    }

    pub fn get_stats(&self) -> Value {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut out = Map::new();
        out.insert("running".to_string(), Value::Bool(self.is_running()));
        out.insert(
            "entry_points".to_string(),
            Value::from(state.entry_points.len()),
        );
        out.insert("streams".to_string(), Value::Object(Map::new()));
        out.insert(
            "execution_results".to_string(),
            Value::from(state.results.len()),
        );
        Value::Object(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct Nodes(Vec<&'static str>);

    impl GraphNodes for Nodes {
        fn has_node(&self, node_id: &str) -> bool {
            self.0.contains(&node_id)
        }
    }

    struct FakeExecutor {
        counter: AtomicUsize,
        result: Mutex<Option<ExecutionResult>>,
    }

    impl Default for FakeExecutor {
        fn default() -> Self {
            Self {
                counter: AtomicUsize::new(0),
                result: Mutex::new(None),
            }
        }
    }

    #[async_trait]
    impl StreamExecutor for FakeExecutor {
        async fn execute(
            &self,
            entry_point: &str,
            _input_data: &Map<String, Value>,
            _correlation_id: Option<&str>,
            _run_id: &str,
        ) -> Result<String, String> {
            let count = self.counter.fetch_add(1, Ordering::SeqCst);
            Ok(format!("exec_{entry_point}_{count}"))
        }

        async fn wait_for_completion(
            &self,
            execution_id: &str,
            _timeout: Option<Duration>,
        ) -> Option<ExecutionResult> {
            self.result
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .clone()
                .map(|mut result| {
                    result.execution_id = execution_id.to_string();
                    result
                })
        }
    }

    fn host() -> AgentHost {
        AgentHost::new(
            AgentHostConfig::default(),
            Arc::new(Nodes(vec!["start"])),
            Arc::new(FakeExecutor::default()),
        )
    }

    #[test]
    fn config_defaults_match_upstream() {
        let config = AgentHostConfig::default();
        assert_eq!(config.max_concurrent_executions, 100);
        assert_eq!(config.execution_result_max, 1000);
        assert_eq!(config.idempotency_max_keys, 10_000);
        assert_eq!(config.idempotency_ttl_seconds, 300.0);
        assert!(config.execution_result_ttl_seconds.is_none());
    }

    #[tokio::test]
    async fn registration_rules() {
        let host = host();
        assert!(
            host.register_entry_point(EntryPointSpec::new("api", "API", "start", "api"))
                .is_ok()
        );
        let duplicate = host
            .register_entry_point(EntryPointSpec::new("api", "API", "start", "api"))
            .unwrap_err();
        assert_eq!(
            duplicate.to_string(),
            "Entry point 'api' already registered"
        );
        let missing = host
            .register_entry_point(EntryPointSpec::new("bad", "Bad", "nope", "api"))
            .unwrap_err();
        assert_eq!(missing.to_string(), "Entry node 'nope' not found in graph");

        host.start().await;
        let running = host
            .register_entry_point(EntryPointSpec::new("x", "X", "start", "api"))
            .unwrap_err();
        assert_eq!(
            running.to_string(),
            "Cannot register entry points while runtime is running"
        );
        let unregister = host.unregister_entry_point("api").unwrap_err();
        assert_eq!(
            unregister.to_string(),
            "Cannot unregister entry points while runtime is running"
        );
        host.stop().await;
        assert!(host.unregister_entry_point("api").unwrap_or(false));
        assert!(!host.unregister_entry_point("api").unwrap_or(true));
    }

    #[tokio::test]
    async fn trigger_requires_running_and_known_entry_point() {
        let host = host();
        let error = host
            .trigger("api", &Map::new(), None, None)
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "AgentHost is not running");

        host.start().await;
        let error = host
            .trigger("missing", &Map::new(), None, None)
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "Entry point 'missing' not found");
    }

    #[tokio::test]
    async fn trigger_is_idempotent_on_key() {
        let host = host();
        host.register_entry_point(EntryPointSpec::new("api", "API", "start", "api"))
            .unwrap_or_else(|error| panic!("register: {error}"));
        host.start().await;
        let first = host
            .trigger("api", &Map::new(), None, Some("k1"))
            .await
            .unwrap_or_else(|error| panic!("trigger: {error}"));
        let second = host
            .trigger("api", &Map::new(), None, Some("k1"))
            .await
            .unwrap_or_else(|error| panic!("trigger: {error}"));
        assert_eq!(first, second);
        let third = host
            .trigger("api", &Map::new(), None, None)
            .await
            .unwrap_or_else(|error| panic!("trigger: {error}"));
        assert_ne!(third, first);
    }

    #[tokio::test]
    async fn trigger_and_wait_stores_result() {
        let executor = Arc::new(FakeExecutor::default());
        *executor
            .result
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(ExecutionResult {
            execution_id: String::new(),
            success: true,
            output: Map::from_iter([("ok".to_string(), Value::Bool(true))]),
            error: None,
        });
        let host = AgentHost::new(
            AgentHostConfig::default(),
            Arc::new(Nodes(vec!["start"])),
            executor,
        );
        host.register_entry_point(EntryPointSpec::new("api", "API", "start", "api"))
            .unwrap_or_else(|error| panic!("register: {error}"));
        host.start().await;
        let result = host
            .trigger_and_wait("api", &Map::new(), Some(Duration::from_secs(1)), None)
            .await
            .unwrap_or_else(|error| panic!("trigger: {error}"))
            .unwrap_or_else(|| panic!("result"));
        assert!(result.success);
        let stored = host
            .get_execution_result(&result.execution_id)
            .unwrap_or_else(|| panic!("stored"));
        assert_eq!(stored, result);
        assert_eq!(
            host.get_stats().get("execution_results"),
            Some(&Value::from(1))
        );
    }

    #[test]
    fn timers_pause_state() {
        let host = host();
        assert!(!host.timers_paused());
        host.pause_timers();
        assert!(host.timers_paused());
        host.resume_timers();
        assert!(!host.timers_paused());
    }
}
