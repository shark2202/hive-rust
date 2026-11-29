//! `ColonyRuntime` — spawn, schedule, collect and stop parallel worker clones.
//!
//! Trace: RT-11 (Colony runtime), RT-12 (binding/worker lifecycle). Parity:
//! `framework/host/colony_runtime.py`; reference
//! `go_hive/go-hive/internal/colony/runtime.go`.
//!
//! The runtime owns the worker registry, the bounded concurrency queue, the
//! colony-adaptive budget, dispatch blocking, triggers, the overseer and the
//! result-retention map. It never calls a model: workers run through an
//! injected [`RunFactory`]. Events and task lifecycle wiring go through the
//! already-ported `hive-eventbus` / `hive-tasks` crates.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hive_eventbus::{AgentEvent, EventBus, EventType};
use hive_home::Home;
use hive_tasks::TaskStore;
use hive_tracker::binding::ColonyBinding;
use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::adaptive::{AdaptiveBudget, BudgetPolicy};
use crate::config::{
    ColonyConfig, STOP_TIMEOUT_SEC, TriggerSpec, WorkerLoopConfig, build_worker_loop_config,
};
use crate::error::{ColonyError, ColonyResult};
use crate::metadata::get_worker_profile;
use crate::reap::BrowserReaper;
use crate::worker::{RunFactory, Worker, WorkerResult, WorkerSpec, WorkerStatus};

/// Options for constructing a [`ColonyRuntime`].
pub struct RuntimeOptions {
    pub config: ColonyConfig,
    /// Event-bus broadcast scope (the owning session id).
    pub stream_id: String,
    /// Session storage root (DM sessions and the overseer conversation).
    pub storage_path: PathBuf,
    /// `HIVE_HOME` root, used for colony worker dirs, metadata and the task
    /// store.
    pub home: Home,
    pub binding: Option<ColonyBinding>,
    pub queen_id: Option<String>,
    pub factory: Arc<dyn RunFactory>,
    pub event_bus: Option<Arc<EventBus>>,
    pub reaper: BrowserReaper,
    pub budget_policy: BudgetPolicy,
}

impl RuntimeOptions {
    /// Minimal constructor; everything else takes its upstream default.
    pub fn new(
        stream_id: impl Into<String>,
        storage_path: impl Into<PathBuf>,
        home: Home,
        factory: Arc<dyn RunFactory>,
    ) -> Self {
        Self {
            config: ColonyConfig::default(),
            stream_id: stream_id.into(),
            storage_path: storage_path.into(),
            home,
            binding: None,
            queen_id: None,
            factory,
            event_bus: None,
            reaper: BrowserReaper::disabled(),
            budget_policy: BudgetPolicy::default(),
        }
    }
}

/// Per-spawn options for [`ColonyRuntime::spawn`].
#[derive(Clone, Debug, Default)]
pub struct SpawnOptions {
    pub count: usize,
    pub input_data: Option<Map<String, Value>>,
    pub stream_id: Option<String>,
    pub profile_name: Option<String>,
    pub loop_config_overrides: Option<Map<String, Value>>,
    pub batch_id: String,
    pub batch_index: i64,
    pub batch_size: i64,
    pub worker_seq: i64,
    pub report_schema: Option<Map<String, Value>>,
    pub goal: Option<String>,
    pub preload_tools: Vec<String>,
}

/// One task spec in a fan-out.
#[derive(Clone, Debug, Default)]
pub struct BatchTask {
    pub task: String,
    pub data: Option<Map<String, Value>>,
    pub profile_name: Option<String>,
    pub goal: Option<String>,
    pub loop_config_overrides: Option<Map<String, Value>>,
    pub worker_seq: Option<i64>,
    pub report_schema: Option<Map<String, Value>>,
    pub preload_tools: Vec<String>,
}

/// Batch-level defaults for [`ColonyRuntime::spawn_batch`].
#[derive(Clone, Debug, Default)]
pub struct SpawnBatchOptions {
    pub loop_config_overrides: Option<Map<String, Value>>,
    pub batch_id: Option<String>,
    pub profile_name: Option<String>,
    pub preload_tools: Vec<String>,
}

/// The worker-stop sweep's summary (HTTP routes return this directly).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StopSummary {
    pub stopped: Vec<String>,
    pub queued_cancelled: usize,
    pub timed_out: Vec<String>,
    pub errors: Vec<(String, String)>,
}

impl StopSummary {
    pub fn stopped_count(&self) -> usize {
        self.stopped.len()
    }

    pub fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert(
            "stopped".to_string(),
            Value::Array(self.stopped.iter().cloned().map(Value::String).collect()),
        );
        map.insert(
            "stopped_count".to_string(),
            Value::from(self.stopped.len() as u64),
        );
        map.insert(
            "queued_cancelled".to_string(),
            Value::from(self.queued_cancelled as u64),
        );
        map.insert(
            "timed_out".to_string(),
            Value::Array(self.timed_out.iter().cloned().map(Value::String).collect()),
        );
        map.insert(
            "errors".to_string(),
            if self.errors.is_empty() {
                Value::Null
            } else {
                Value::Array(
                    self.errors
                        .iter()
                        .map(|(worker_id, error)| {
                            let mut entry = Map::new();
                            entry.insert("worker_id".to_string(), Value::String(worker_id.clone()));
                            entry.insert("error".to_string(), Value::String(error.clone()));
                            Value::Object(entry)
                        })
                        .collect(),
                )
            },
        );
        Value::Object(map)
    }
}

/// Options for [`ColonyRuntime::start_overseer`].
#[derive(Clone, Debug, Default)]
pub struct OverseerOptions {
    pub task: Option<String>,
    pub seed_conversation: Option<Vec<Map<String, Value>>>,
    pub initial_prompt: Option<String>,
    pub profile_name: Option<String>,
}

#[derive(Default)]
struct State {
    workers: BTreeMap<String, Arc<Worker>>,
    pending: VecDeque<String>,
    running: bool,
    timers_paused: bool,
    dispatch_blocked: bool,
    triggers: BTreeMap<String, TriggerSpec>,
    overseer: Option<Arc<Worker>>,
    timer_next_fire: BTreeMap<String, Instant>,
    idempotency: IndexMap<String, String>,
    idempotency_times: BTreeMap<String, f64>,
    results: IndexMap<String, WorkerResult>,
    result_times: BTreeMap<String, f64>,
    reaped: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Admission {
    Admitted,
    Queued,
    Refused,
}

/// Orchestrates a colony of parallel worker clones.
pub struct ColonyRuntime {
    config: ColonyConfig,
    stream_id: String,
    queen_id: Option<String>,
    storage_path: PathBuf,
    home: Home,
    binding: Mutex<Option<ColonyBinding>>,
    factory: Arc<dyn RunFactory>,
    event_bus: Arc<EventBus>,
    reaper: BrowserReaper,
    state: Mutex<State>,
    scheduler_lock: Mutex<()>,
    budget: Mutex<AdaptiveBudget>,
}

impl ColonyRuntime {
    pub fn new(options: RuntimeOptions) -> Self {
        let max_history = options.config.max_history.max(1) as usize;
        let event_bus = options
            .event_bus
            .unwrap_or_else(|| Arc::new(EventBus::with_max_history(max_history)));
        let budget =
            AdaptiveBudget::with_policy(options.config.adaptive_tool_budget, options.budget_policy);
        Self {
            config: options.config,
            stream_id: options.stream_id,
            queen_id: options.queen_id,
            storage_path: options.storage_path,
            home: options.home,
            binding: Mutex::new(options.binding),
            factory: options.factory,
            event_bus,
            reaper: options.reaper,
            state: Mutex::new(State::default()),
            scheduler_lock: Mutex::new(()),
            budget: Mutex::new(budget),
        }
    }

    pub fn stream_id(&self) -> &str {
        &self.stream_id
    }

    pub fn agent_id(&self) -> &str {
        &self.stream_id
    }

    pub fn queen_id(&self) -> Option<&str> {
        self.queen_id.as_deref()
    }

    pub fn config(&self) -> &ColonyConfig {
        &self.config
    }

    pub fn home(&self) -> &Home {
        &self.home
    }

    /// The session storage root (DM sessions and the overseer conversation).
    pub fn storage_path(&self) -> &std::path::Path {
        &self.storage_path
    }

    pub fn event_bus(&self) -> Arc<EventBus> {
        Arc::clone(&self.event_bus)
    }

    pub fn binding(&self) -> Option<ColonyBinding> {
        self.binding
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    pub fn colony_id(&self) -> Option<String> {
        self.binding().map(|binding| binding.name)
    }

    pub fn set_binding(&self, binding: ColonyBinding) {
        *self
            .binding
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(binding);
    }

    pub fn is_running(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .running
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

    pub fn block_dispatch(&self) {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .dispatch_blocked = true;
    }

    pub fn resume_dispatch(&self) {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .dispatch_blocked = false;
    }

    pub fn dispatch_blocked(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .dispatch_blocked
    }

    /// Start the runtime. Idempotent.
    pub async fn start(&self) -> ColonyResult<()> {
        if self.is_running() {
            return Ok(());
        }
        std::fs::create_dir_all(&self.storage_path)?;
        install_task_event_bus(Arc::clone(&self.event_bus));
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.running = true;
        state.timers_paused = false;
        let now = Instant::now();
        let timer_specs: Vec<(String, f64, bool)> = state
            .triggers
            .values()
            .filter(|trigger| trigger.trigger_type == "timer")
            .filter_map(|trigger| {
                let interval = trigger
                    .trigger_config
                    .get("interval_minutes")
                    .and_then(Value::as_f64)
                    .filter(|value| *value > 0.0)?;
                let immediate = trigger
                    .trigger_config
                    .get("run_immediately")
                    .is_some_and(|value| value.as_bool().unwrap_or(false));
                Some((trigger.id.clone(), interval, immediate))
            })
            .collect();
        for (id, interval_minutes, immediate) in timer_specs {
            let next = if immediate {
                now
            } else {
                now + Duration::from_secs_f64(interval_minutes * 60.0)
            };
            state.timer_next_fire.insert(id, next);
        }
        Ok(())
    }

    /// Stop the runtime and every worker (overseer included).
    pub async fn stop(&self) -> StopSummary {
        if !self.is_running() {
            return StopSummary::default();
        }
        let summary = self.stop_all_workers().await;
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state.running = false;
        state.timers_paused = false;
        state.timer_next_fire.clear();
        summary
    }

    // ── Worker registry / scheduling ───────────────────────────

    fn running_worker_count(state: &State, exclude: Option<&str>) -> usize {
        state
            .workers
            .iter()
            .filter(|(id, worker)| {
                exclude != Some(id.as_str())
                    && matches!(
                        worker.status(),
                        WorkerStatus::Pending | WorkerStatus::Running
                    )
            })
            .count()
    }

    fn selected(
        worker: &Worker,
        include_persistent: bool,
        targeted: bool,
        wanted: &BTreeSet<String>,
    ) -> bool {
        if !worker.is_active() {
            return false;
        }
        if !include_persistent && worker.is_persistent() {
            return false;
        }
        !targeted || wanted.contains(worker.id())
    }

    async fn admit(self: &Arc<Self>, worker: Arc<Worker>) -> bool {
        let admission = {
            let _guard = self
                .scheduler_lock
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if state.dispatch_blocked {
                Admission::Refused
            } else {
                let cap = self.config.max_concurrent_workers;
                let running = Self::running_worker_count(&state, Some(worker.id()));
                if (running as i64) < cap {
                    worker.set_status(WorkerStatus::Pending);
                    Admission::Admitted
                } else {
                    worker.set_status(WorkerStatus::Queued);
                    state.pending.push_back(worker.id().to_string());
                    Admission::Queued
                }
            }
        };
        match admission {
            Admission::Admitted => {
                self.apply_adaptive_budget(&worker);
                self.start_worker(worker);
                true
            }
            Admission::Queued => false,
            Admission::Refused => {
                worker.set_status(WorkerStatus::Stopped);
                worker
                    .publish_stopped_report("Colony was stopped — this task was never started.")
                    .await;
                false
            }
        }
    }

    fn apply_adaptive_budget(&self, worker: &Worker) {
        if worker.budget_pinned() || worker.is_persistent() {
            return;
        }
        let nominal = self
            .budget
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .admission_nominal();
        if let Some(nominal) = nominal {
            worker.apply_lifetime_budget_cap(nominal);
        }
    }

    fn start_worker(self: &Arc<Self>, worker: Arc<Worker>) {
        let task_worker = Arc::clone(&worker);
        let weak = Arc::downgrade(self);
        let handle = tokio::spawn(async move {
            task_worker.run_lifecycle().await;
            if let Some(runtime) = weak.upgrade() {
                runtime.on_worker_terminal(task_worker);
            }
        });
        worker.set_handle(handle);
    }

    fn on_worker_terminal(self: &Arc<Self>, worker: Arc<Worker>) {
        let Some(result) = worker.result() else {
            self.drain_pending_queue();
            return;
        };
        let shrink = {
            let mut budget = self
                .budget
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            budget.maybe_adapt(&result)
        };
        if let Some(nominal) = shrink {
            let targets: Vec<Arc<Worker>> = {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                state
                    .workers
                    .values()
                    .filter(|candidate| {
                        !candidate.budget_pinned()
                            && !candidate.is_persistent()
                            && matches!(
                                candidate.status(),
                                WorkerStatus::Pending | WorkerStatus::Running
                            )
                    })
                    .cloned()
                    .collect()
            };
            for target in targets {
                target.apply_lifetime_budget_cap(nominal);
            }
        }
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            state.results.insert(worker.id().to_string(), result);
            state
                .result_times
                .insert(worker.id().to_string(), crate::clock::epoch_seconds());
            prune_results(&mut state, &self.config);
        }
        self.drain_pending_queue();
    }

    fn drain_pending_queue(self: &Arc<Self>) -> usize {
        let _guard = self
            .scheduler_lock
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut promoted = 0;
        loop {
            let next = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                if state.pending.is_empty()
                    || Self::running_worker_count(&state, None) as i64
                        >= self.config.max_concurrent_workers
                {
                    break;
                }
                let Some(id) = state.pending.pop_front() else {
                    break;
                };
                let Some(worker) = state.workers.get(&id).cloned() else {
                    continue;
                };
                if worker.status() != WorkerStatus::Queued {
                    continue;
                }
                worker.set_status(WorkerStatus::Pending);
                worker
            };
            self.apply_adaptive_budget(&next);
            self.start_worker(Arc::clone(&next));
            promoted += 1;
        }
        promoted
    }

    /// Spawn one or more worker clones; returns their ids.
    pub async fn spawn(
        self: &Arc<Self>,
        task: &str,
        options: SpawnOptions,
    ) -> ColonyResult<Vec<String>> {
        if !self.is_running() {
            return Err(ColonyError::runtime("ColonyRuntime is not running"));
        }
        let loop_overrides = options.loop_config_overrides.clone().unwrap_or_default();
        let loop_config = build_worker_loop_config(&loop_overrides)
            .map_err(|error| ColonyError::value(error.to_string()))?;
        let (profile_name, integrations, browser_profile) =
            self.resolve_profile(options.profile_name.as_deref());
        let count = options.count.max(1);
        let mut worker_ids = Vec::with_capacity(count);
        for _ in 0..count {
            let worker_id = format!("w_{}", uuid::Uuid::new_v4().simple());
            let storage = self.worker_storage(&worker_id);
            std::fs::create_dir_all(&storage)?;
            self.write_worker_meta(
                &storage,
                &worker_id,
                task,
                options.batch_id.as_str(),
                options.batch_index,
                options.batch_size,
                options.worker_seq,
                options.goal.as_deref(),
                &profile_name,
            );
            if let Some(goal) = options.goal.as_deref() {
                self.seed_worker_goal(&worker_id, goal);
            }
            let mut input_data = options.input_data.clone().unwrap_or_else(|| {
                Map::from_iter([("task".to_string(), Value::String(task.to_string()))])
            });
            if let Some(binding) = self.binding() {
                input_data.insert("binding".to_string(), binding.to_value());
            }
            let spec = WorkerSpec {
                worker_id: worker_id.clone(),
                task: task.to_string(),
                storage_path: Some(storage),
                stream_id: options
                    .stream_id
                    .clone()
                    .unwrap_or_else(|| format!("worker:{worker_id}")),
                input_data,
                profile_name: profile_name.clone(),
                integrations: integrations.clone(),
                browser_profile: browser_profile.clone(),
                loop_config,
                batch_id: options.batch_id.clone(),
                batch_index: options.batch_index,
                batch_size: options.batch_size,
                worker_seq: options.worker_seq,
                goal: options.goal.clone(),
                resumed: false,
                report_schema: options.report_schema.clone(),
                preload_tools: options.preload_tools.clone(),
            };
            let run = self.factory.create(&spec);
            let worker = Arc::new(Worker::new(
                spec,
                run,
                self.stream_id.clone(),
                Some(Arc::clone(&self.event_bus)),
            ));
            if options.worker_seq != 0
                || options
                    .loop_config_overrides
                    .as_ref()
                    .is_some_and(|overrides| overrides.contains_key("tool_call_lifetime_budget"))
            {
                worker.set_budget_pinned(true);
            }
            {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                state.workers.insert(worker_id.clone(), Arc::clone(&worker));
            }
            let _admitted = self.admit(worker).await;
            worker_ids.push(worker_id);
        }
        Ok(worker_ids)
    }

    /// Spawn one worker per task spec, sharing a freshly-minted batch id.
    pub async fn spawn_batch(
        self: &Arc<Self>,
        tasks: &[BatchTask],
        options: SpawnBatchOptions,
    ) -> ColonyResult<Vec<String>> {
        if !self.is_running() {
            return Err(ColonyError::runtime("ColonyRuntime is not running"));
        }
        let batch_id = options
            .batch_id
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| mint_batch_id("rpw_"));
        let batch_size = tasks.len() as i64;
        let mut worker_ids = Vec::new();
        for (index, task) in tasks.iter().enumerate() {
            let batch_index = (index + 1) as i64;
            let overrides = task
                .loop_config_overrides
                .clone()
                .or_else(|| options.loop_config_overrides.clone());
            let profile_name = task
                .profile_name
                .clone()
                .or_else(|| options.profile_name.clone());
            let input_data = task.data.clone().unwrap_or_else(|| {
                Map::from_iter([("task".to_string(), Value::String(task.task.clone()))])
            });
            let ids = self
                .spawn(
                    &task.task,
                    SpawnOptions {
                        count: 1,
                        input_data: Some(input_data),
                        stream_id: None,
                        profile_name,
                        loop_config_overrides: overrides,
                        batch_id: batch_id.clone(),
                        batch_index,
                        batch_size,
                        worker_seq: task.worker_seq.unwrap_or(0),
                        report_schema: task.report_schema.clone(),
                        goal: task.goal.clone().filter(|goal| !goal.trim().is_empty()),
                        preload_tools: if task.preload_tools.is_empty() {
                            options.preload_tools.clone()
                        } else {
                            task.preload_tools.clone()
                        },
                    },
                )
                .await?;
            worker_ids.extend(ids);
        }
        Ok(worker_ids)
    }

    fn resolve_profile(
        &self,
        profile_name: Option<&str>,
    ) -> (String, BTreeMap<String, String>, String) {
        let Some(name) = profile_name.map(str::trim).filter(|name| !name.is_empty()) else {
            return (String::new(), BTreeMap::new(), "default".to_string());
        };
        let colony_id = self.colony_id().unwrap_or_else(|| self.stream_id.clone());
        match get_worker_profile(&self.home, &colony_id, name) {
            Some(profile) => {
                let mut integrations = BTreeMap::new();
                for (provider, alias) in &profile.integrations {
                    if let Value::String(alias) = alias
                        && !provider.trim().is_empty()
                        && !alias.trim().is_empty()
                    {
                        integrations.insert(provider.clone(), alias.clone());
                    }
                }
                let browser = if profile.browser_profile.trim().is_empty() {
                    "default".to_string()
                } else {
                    profile.browser_profile.clone()
                };
                (profile.name, integrations, browser)
            }
            None => (name.to_string(), BTreeMap::new(), "default".to_string()),
        }
    }

    fn worker_storage(&self, worker_id: &str) -> PathBuf {
        match self.binding() {
            Some(binding) => self.home.colony_workers_dir(&binding.name).join(worker_id),
            None => self.storage_path.join("workers").join(worker_id),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn write_worker_meta(
        &self,
        storage: &std::path::Path,
        worker_id: &str,
        task: &str,
        batch_id: &str,
        batch_index: i64,
        batch_size: i64,
        worker_seq: i64,
        goal: Option<&str>,
        profile_name: &str,
    ) {
        let mut meta = Map::new();
        meta.insert(
            "worker_id".to_string(),
            Value::String(worker_id.to_string()),
        );
        meta.insert(
            "queen_session_id".to_string(),
            Value::String(self.stream_id.clone()),
        );
        meta.insert(
            "queen_name".to_string(),
            self.queen_id
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        meta.insert(
            "colony_id".to_string(),
            self.colony_id().map(Value::String).unwrap_or(Value::Null),
        );
        meta.insert(
            "spawned_at".to_string(),
            Value::from(crate::clock::epoch_seconds()),
        );
        let task_excerpt: String = task.chars().take(500).collect();
        meta.insert("task".to_string(), Value::String(task_excerpt));
        meta.insert(
            "profile_name".to_string(),
            Value::String(profile_name.to_string()),
        );
        meta.insert(
            "batch_id".to_string(),
            if batch_id.is_empty() {
                Value::Null
            } else {
                Value::String(batch_id.to_string())
            },
        );
        meta.insert("batch_index".to_string(), Value::from(batch_index));
        meta.insert("batch_size".to_string(), Value::from(batch_size));
        meta.insert("worker_seq".to_string(), Value::from(worker_seq));
        meta.insert(
            "goal".to_string(),
            goal.map(|goal| Value::String(goal.to_string()))
                .unwrap_or(Value::Null),
        );
        let rendered = hive_tracker::pyjson::pretty(&Value::Object(meta));
        let _ = std::fs::write(storage.join("meta.json"), rendered);
    }

    fn seed_worker_goal(&self, worker_id: &str, goal: &str) {
        let store = TaskStore::new(self.home.root.clone());
        let _ = store.set_goal(worker_id, goal);
    }

    // ── Control ────────────────────────────────────────────────

    /// Stop the selected workers (all when `worker_ids` is `None`).
    pub async fn stop_workers(
        &self,
        worker_ids: Option<&[String]>,
        include_persistent: bool,
        block_dispatch: bool,
        per_worker_timeout: Duration,
    ) -> StopSummary {
        let was_blocked = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let was = state.dispatch_blocked;
            state.dispatch_blocked = true;
            was
        };
        let summary = self
            .stop_workers_inner(worker_ids, include_persistent, per_worker_timeout)
            .await;
        if !block_dispatch {
            self.state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .dispatch_blocked = was_blocked;
        }
        summary
    }

    async fn stop_workers_inner(
        &self,
        worker_ids: Option<&[String]>,
        include_persistent: bool,
        per_worker_timeout: Duration,
    ) -> StopSummary {
        let targeted = worker_ids.is_some();
        let wanted: BTreeSet<String> = worker_ids.unwrap_or(&[]).iter().cloned().collect();

        let mut summary = StopSummary::default();

        if !targeted {
            summary.queued_cancelled = self.cancel_queued_workers().await;
        } else {
            let queued: Vec<Arc<Worker>> = {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                state
                    .workers
                    .values()
                    .filter(|worker| {
                        worker.status() == WorkerStatus::Queued
                            && Self::selected(worker, include_persistent, true, &wanted)
                    })
                    .cloned()
                    .collect()
            };
            for worker in queued {
                worker.set_status(WorkerStatus::Stopped);
                worker
                    .publish_stopped_report("Worker was stopped before it started running.")
                    .await;
                summary.queued_cancelled += 1;
            }
            if summary.queued_cancelled > 0 {
                let _guard = self
                    .scheduler_lock
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner());
                let keep: VecDeque<String> = state
                    .pending
                    .iter()
                    .filter(|id| {
                        state
                            .workers
                            .get(*id)
                            .map(|worker| worker.status() == WorkerStatus::Queued)
                            .unwrap_or(false)
                    })
                    .cloned()
                    .collect();
                state.pending = keep;
            }
        }

        let live: Vec<Arc<Worker>> = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            state
                .workers
                .values()
                .filter(|worker| {
                    worker.status() != WorkerStatus::Queued
                        && Self::selected(worker, include_persistent, targeted, &wanted)
                })
                .cloned()
                .collect()
        };
        let results =
            futures::future::join_all(live.iter().map(|worker| worker.stop(per_worker_timeout)))
                .await;
        for (worker, clean) in live.iter().zip(results) {
            summary.stopped.push(worker.id().to_string());
            if !clean {
                summary.timed_out.push(worker.id().to_string());
            }
        }

        let reap_ids: Vec<String> = live.iter().map(|worker| worker.id().to_string()).collect();
        self.reap_browsers(&reap_ids).await;
        summary
    }

    async fn cancel_queued_workers(&self) -> usize {
        let queued: Vec<Arc<Worker>> = {
            let _guard = self
                .scheduler_lock
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let ids: Vec<String> = state.pending.drain(..).collect();
            ids.iter()
                .filter_map(|id| state.workers.get(id).cloned())
                .collect()
        };
        let mut cancelled = 0;
        for worker in queued {
            if worker.status() != WorkerStatus::Queued {
                continue;
            }
            worker.set_status(WorkerStatus::Stopped);
            worker
                .publish_stopped_report(
                    "Worker was queued behind the concurrency cap and never started — \
                     stopped before its slot opened.",
                )
                .await;
            cancelled += 1;
        }
        cancelled
    }

    /// Stop one worker; queued-aware.
    pub async fn stop_worker(&self, worker_id: &str) -> StopSummary {
        self.stop_workers(
            Some(&[worker_id.to_string()]),
            false,
            false,
            Duration::from_secs_f64(STOP_TIMEOUT_SEC),
        )
        .await
    }

    /// Colony shutdown: stop everything (overseer included) and drop the
    /// registry.
    pub async fn stop_all_workers(&self) -> StopSummary {
        let summary = self
            .stop_workers(None, true, false, Duration::from_secs_f64(STOP_TIMEOUT_SEC))
            .await;
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .workers
            .clear();
        summary
    }

    async fn reap_browsers(&self, worker_ids: &[String]) {
        let to_reap: Vec<String> = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            worker_ids
                .iter()
                .filter(|id| state.reaped.insert((*id).clone()))
                .cloned()
                .collect()
        };
        self.reaper.reap(&to_reap).await;
    }

    /// Send a message to a live worker.
    pub fn send_to_worker(&self, worker_id: &str, message: &str) -> bool {
        self.get_worker(worker_id)
            .map(|worker| worker.inject(message))
            .unwrap_or(false)
    }

    /// Inject client input into a live worker.
    pub async fn inject_input(&self, worker_id: &str, content: &str) -> bool {
        self.send_to_worker(worker_id, content)
    }

    // ── Collection / queries ───────────────────────────────────

    pub fn get_worker(&self, worker_id: &str) -> Option<Arc<Worker>> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .workers
            .get(worker_id)
            .cloned()
    }

    pub fn list_workers(&self) -> Vec<crate::worker::WorkerInfo> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .workers
            .values()
            .map(|worker| worker.info())
            .collect()
    }

    pub fn active_worker_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .workers
            .values()
            .filter(|worker| worker.is_active())
            .count()
    }

    pub fn total_worker_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .workers
            .len()
    }

    pub fn queue_depth(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .pending
            .len()
    }

    pub fn get_worker_result(&self, worker_id: &str) -> Option<WorkerResult> {
        if let Some(worker) = self.get_worker(worker_id)
            && let Some(result) = worker.result()
        {
            return Some(result);
        }
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .results
            .get(worker_id)
            .cloned()
    }

    /// Wait for one worker to reach a terminal state.
    pub async fn wait_for_worker(
        &self,
        worker_id: &str,
        timeout: Option<Duration>,
    ) -> Option<WorkerResult> {
        let Some(worker) = self.get_worker(worker_id) else {
            return self.get_worker_result(worker_id);
        };
        if let Some(result) = worker.finished_result() {
            return Some(result);
        }
        if !worker.is_active() {
            // Refused/cancelled before it started: terminal status with no
            // synthesised result (upstream leaves `_result` None).
            return worker.result();
        }
        match timeout {
            Some(duration) => {
                if tokio::time::timeout(duration, worker.wait_done())
                    .await
                    .is_err()
                {
                    return None;
                }
            }
            None => worker.wait_done().await,
        }
        worker.finished_result()
    }

    /// Block until every worker in `worker_ids` reports (or the deadline).
    ///
    /// Returns one report dict per id, in request order. Still-running workers
    /// are force-stopped on timeout and their terminal result is surfaced.
    pub async fn wait_for_worker_reports(
        &self,
        worker_ids: &[String],
        timeout: Duration,
    ) -> Vec<Value> {
        if worker_ids.is_empty() {
            return Vec::new();
        }
        let mut collected: BTreeMap<String, Value> = BTreeMap::new();
        let mut pending: Vec<String> = Vec::new();
        for worker_id in worker_ids {
            match self.get_worker(worker_id) {
                None => {
                    collected.insert(
                        worker_id.clone(),
                        synthetic_report(
                            worker_id,
                            "failed",
                            "Worker not found in registry.",
                            Some("no_such_worker"),
                            0.0,
                            0,
                        ),
                    );
                }
                Some(worker) => {
                    if let Some(result) = worker.finished_result() {
                        collected.insert(worker_id.clone(), report_from_result(worker_id, &result));
                    } else {
                        pending.push(worker_id.clone());
                    }
                }
            }
        }
        if pending.is_empty() {
            return ordered_reports(worker_ids, &collected);
        }

        let waits = pending
            .iter()
            .filter_map(|id| self.get_worker(id))
            .map(|worker| async move {
                worker.wait_done().await;
            });
        let _ = tokio::time::timeout(timeout, futures::future::join_all(waits)).await;

        for worker_id in &pending {
            let worker = self.get_worker(worker_id);
            let result = match &worker {
                Some(worker) => {
                    if !worker.is_active() {
                        worker.result()
                    } else {
                        // Timed out — force-stop, then surface the result.
                        let _ = worker.stop(Duration::from_secs_f64(STOP_TIMEOUT_SEC)).await;
                        worker.result()
                    }
                }
                None => None,
            };
            match result {
                Some(result) => {
                    collected.insert(worker_id.clone(), report_from_result(worker_id, &result));
                }
                None => {
                    collected.insert(
                        worker_id.clone(),
                        synthetic_report(
                            worker_id,
                            "timeout",
                            &format!(
                                "Worker did not report within {:.0}s.",
                                timeout.as_secs_f64()
                            ),
                            Some("timeout"),
                            0.0,
                            0,
                        ),
                    );
                }
            }
        }
        ordered_reports(worker_ids, &collected)
    }

    pub fn get_stats(&self) -> Value {
        let (running, total, triggers, active) = {
            let state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            (
                state.running,
                state.workers.len(),
                state.triggers.len(),
                state
                    .workers
                    .values()
                    .filter(|worker| worker.is_active())
                    .count(),
            )
        };
        let budget = self
            .budget
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut adaptive = Map::new();
        adaptive.insert("enabled".to_string(), Value::Bool(budget.enabled()));
        adaptive.insert(
            "nominal".to_string(),
            budget.nominal().map(Value::from).unwrap_or(Value::Null),
        );
        adaptive.insert(
            "samples".to_string(),
            Value::from(budget.sample_count() as u64),
        );
        drop(budget);

        let bus_stats = self.event_bus.get_stats();
        let mut bus_value = Map::new();
        bus_value.insert(
            "total_events".to_string(),
            Value::from(bus_stats.total_events as u64),
        );
        bus_value.insert(
            "subscriptions".to_string(),
            Value::from(bus_stats.subscriptions as u64),
        );
        let by_type: Map<String, Value> = bus_stats
            .events_by_type
            .iter()
            .map(|(name, count)| (name.clone(), Value::from(*count as u64)))
            .collect();
        bus_value.insert("events_by_type".to_string(), Value::Object(by_type));

        let mut stats = Map::new();
        stats.insert("running".to_string(), Value::Bool(running));
        stats.insert(
            "colony_id".to_string(),
            Value::String(self.stream_id.clone()),
        );
        stats.insert("active_workers".to_string(), Value::from(active as u64));
        stats.insert("total_workers".to_string(), Value::from(total as u64));
        stats.insert("triggers".to_string(), Value::from(triggers as u64));
        stats.insert("event_bus".to_string(), Value::Object(bus_value));
        stats.insert("adaptive_tool_budget".to_string(), Value::Object(adaptive));
        Value::Object(stats)
    }

    pub fn get_active_streams(&self) -> Vec<Value> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state
            .workers
            .values()
            .filter(|worker| worker.is_active())
            .map(|worker| {
                let mut map = Map::new();
                map.insert(
                    "colony_id".to_string(),
                    Value::String(self.stream_id.clone()),
                );
                map.insert(
                    "worker_id".to_string(),
                    Value::String(worker.id().to_string()),
                );
                map.insert(
                    "status".to_string(),
                    Value::String(worker.status().as_str().to_string()),
                );
                let task: String = worker.task().chars().take(100).collect();
                map.insert("task".to_string(), Value::String(task));
                map.insert(
                    "elapsed_seconds".to_string(),
                    Value::from(worker.elapsed_seconds()),
                );
                Value::Object(map)
            })
            .collect()
    }

    // ── Overseer ───────────────────────────────────────────────

    pub fn overseer(&self) -> Option<Arc<Worker>> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .overseer
            .clone()
    }

    /// Start the long-running client-facing overseer (idempotent).
    pub async fn start_overseer(
        self: &Arc<Self>,
        options: OverseerOptions,
    ) -> ColonyResult<Arc<Worker>> {
        if let Some(existing) = self.overseer() {
            return Ok(existing);
        }
        if !self.is_running() {
            return Err(ColonyError::runtime(
                "start_overseer requires the ColonyRuntime to be running (call start() first)",
            ));
        }
        let overseer_id = format!("overseer:{}", self.stream_id);
        let storage = self.storage_path.clone();
        std::fs::create_dir_all(&storage)?;
        let spec = WorkerSpec {
            worker_id: overseer_id.clone(),
            task: options.task.clone().unwrap_or_default(),
            storage_path: Some(storage),
            stream_id: "overseer".to_string(),
            input_data: Map::new(),
            profile_name: options.profile_name.clone().unwrap_or_default(),
            integrations: BTreeMap::new(),
            browser_profile: "default".to_string(),
            loop_config: WorkerLoopConfig::default(),
            ..WorkerSpec::default()
        };
        let run = self.factory.create(&spec);
        let mut worker = Worker::new(
            spec,
            run,
            self.stream_id.clone(),
            Some(Arc::clone(&self.event_bus)),
        );
        worker.set_persistent(true);
        let worker = Arc::new(worker);
        if let Some(messages) = options.seed_conversation.as_deref() {
            worker.seed_conversation(messages)?;
        }
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            state
                .workers
                .insert(overseer_id.clone(), Arc::clone(&worker));
            state.overseer = Some(Arc::clone(&worker));
        }
        self.start_worker(Arc::clone(&worker));
        if let Some(prompt) = options.initial_prompt.as_deref() {
            worker.inject(prompt);
        }
        Ok(worker)
    }

    // ── Triggers ───────────────────────────────────────────────

    pub fn register_trigger(&self, trigger: TriggerSpec) -> ColonyResult<()> {
        if self.is_running() {
            return Err(ColonyError::runtime(
                "Cannot register triggers while runtime is running",
            ));
        }
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if state.triggers.contains_key(&trigger.id) {
            return Err(ColonyError::value(format!(
                "Trigger '{}' already registered",
                trigger.id
            )));
        }
        state.triggers.insert(trigger.id.clone(), trigger);
        Ok(())
    }

    pub fn unregister_trigger(&self, trigger_id: &str) -> ColonyResult<bool> {
        if self.is_running() {
            return Err(ColonyError::runtime(
                "Cannot unregister triggers while runtime is running",
            ));
        }
        Ok(self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .triggers
            .remove(trigger_id)
            .is_some())
    }

    pub fn list_triggers(&self) -> Vec<TriggerSpec> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .triggers
            .values()
            .cloned()
            .collect()
    }

    pub fn get_entry_points(&self) -> Vec<TriggerSpec> {
        self.list_triggers()
    }

    pub fn get_timer_next_fire_in(&self, trigger_id: &str) -> Option<f64> {
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        state
            .timer_next_fire
            .get(trigger_id)
            .map(|next| next.saturating_duration_since(Instant::now()).as_secs_f64())
    }

    /// Trigger a worker spawn from a trigger definition (non-blocking).
    pub async fn trigger(
        self: &Arc<Self>,
        trigger_id: &str,
        input_data: Map<String, Value>,
        idempotency_key: Option<&str>,
    ) -> ColonyResult<String> {
        if !self.is_running() {
            return Err(ColonyError::runtime("ColonyRuntime is not running"));
        }
        if let Some(key) = idempotency_key {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            prune_idempotency(&mut state, &self.config);
            if let Some(cached) = state.idempotency.get(key) {
                return Ok(cached.clone());
            }
        }
        let task = input_data
            .get("task")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| {
                hive_tracker::pyjson::dumps(&Value::Object(input_data.clone()), false)
            });
        let ids = self
            .spawn(
                &task,
                SpawnOptions {
                    count: 1,
                    input_data: Some(input_data),
                    ..SpawnOptions::default()
                },
            )
            .await?;
        let worker_id = ids.first().cloned().unwrap_or_default();
        if let Some(key) = idempotency_key
            && !worker_id.is_empty()
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            state.idempotency.insert(key.to_string(), worker_id.clone());
            state
                .idempotency_times
                .insert(key.to_string(), crate::clock::epoch_seconds());
        }
        let _ = trigger_id;
        Ok(worker_id)
    }

    // ── Resume ─────────────────────────────────────────────────

    /// Resume a worker from its saved transcript.
    #[allow(clippy::too_many_arguments)]
    pub async fn resume_worker(
        self: &Arc<Self>,
        worker_id: &str,
        max_iterations: Option<i64>,
        tool_call_lifetime_budget: Option<i64>,
        guidance: Option<&str>,
        batch_id: &str,
        batch_index: i64,
        batch_size: i64,
    ) -> ColonyResult<String> {
        if !self.is_running() {
            return Err(ColonyError::runtime("ColonyRuntime is not running"));
        }
        let worker_id = worker_id.trim();
        if worker_id.is_empty() {
            return Err(ColonyError::value("worker_id must be a non-empty string"));
        }
        if let Some(existing) = self.get_worker(worker_id)
            && existing.is_active()
        {
            return Err(ColonyError::value(format!(
                "worker {worker_id} is still active ({}); cannot resume a running worker",
                existing.status()
            )));
        }
        let storage = self.worker_storage(worker_id);
        if !storage.exists() {
            return Err(ColonyError::value(format!(
                "worker {worker_id} has no saved state at {}",
                storage.display()
            )));
        }
        let result_path = storage.join("result.json");
        if result_path.exists() {
            let parsed = std::fs::read_to_string(&result_path)
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok());
            if parsed
                .as_ref()
                .and_then(Value::as_object)
                .is_some_and(|object| object.contains_key("_janitor"))
            {
                return Err(ColonyError::value(format!(
                    "worker {worker_id} was pruned by the retention janitor; \
                     its transcript is archived and cannot be resumed"
                )));
            }
        }
        let parts_dir = storage.join("conversations").join("parts");
        let has_parts = std::fs::read_dir(&parts_dir)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .any(|entry| entry.file_name().to_string_lossy().ends_with(".json"))
            })
            .unwrap_or(false);
        if !has_parts {
            return Err(ColonyError::value(format!(
                "worker {worker_id} has no saved conversation to resume"
            )));
        }

        let meta = std::fs::read_to_string(storage.join("meta.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<Map<String, Value>>(&text).ok())
            .unwrap_or_default();
        let this_colony = self.colony_id();
        let meta_colony = meta.get("colony_id").and_then(Value::as_str);
        if let (Some(meta_colony), Some(this_colony)) = (meta_colony, this_colony.as_deref())
            && meta_colony != this_colony
        {
            return Err(ColonyError::value(format!(
                "worker {worker_id} belongs to colony '{meta_colony}', not '{this_colony}'"
            )));
        }
        let task = meta
            .get("task")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let profile_name = meta
            .get("profile_name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .map(str::to_string);
        let goal = meta.get("goal").and_then(Value::as_str).map(str::to_string);
        let (profile_name, integrations, browser_profile) =
            self.resolve_profile(profile_name.as_deref());

        let mut overrides = Map::new();
        if let Some(value) = max_iterations {
            overrides.insert("max_iterations".to_string(), Value::from(value));
        }
        if let Some(value) = tool_call_lifetime_budget {
            overrides.insert("tool_call_lifetime_budget".to_string(), Value::from(value));
        }
        let loop_config = build_worker_loop_config(&overrides)
            .map_err(|error| ColonyError::value(error.to_string()))?;

        let mut input_data = Map::from_iter([("task".to_string(), Value::String(task.clone()))]);
        if let Some(binding) = self.binding() {
            input_data.insert("binding".to_string(), binding.to_value());
        }
        let spec = WorkerSpec {
            worker_id: worker_id.to_string(),
            task: task.clone(),
            storage_path: Some(storage),
            stream_id: format!("worker:{worker_id}"),
            input_data,
            profile_name,
            integrations,
            browser_profile,
            loop_config,
            batch_id: batch_id.to_string(),
            batch_index,
            batch_size,
            worker_seq: 0,
            goal,
            resumed: true,
            report_schema: None,
            preload_tools: Vec::new(),
        };
        let run = self.factory.create(&spec);
        let worker = Arc::new(Worker::new(
            spec,
            run,
            self.stream_id.clone(),
            Some(Arc::clone(&self.event_bus)),
        ));
        worker.set_budget_pinned(true);
        if let Some(guidance) = guidance.map(str::trim).filter(|text| !text.is_empty()) {
            worker.inject(&format!("[Resume guidance from the queen]: {guidance}"));
        }
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            state
                .workers
                .insert(worker_id.to_string(), Arc::clone(&worker));
        }
        let _ = self.admit(worker).await;
        Ok(worker_id.to_string())
    }

    /// Resume several workers as one batch (1-based index, shared id).
    pub async fn resume_workers(
        self: &Arc<Self>,
        worker_ids: &[String],
        guidance: Option<&str>,
        batch_id: Option<String>,
    ) -> (Vec<String>, Vec<(String, String)>) {
        let batch_id = batch_id
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| mint_batch_id("rsmw_"));
        let size = worker_ids.len() as i64;
        let mut resumed = Vec::new();
        let mut failures = Vec::new();
        for (index, worker_id) in worker_ids.iter().enumerate() {
            match self
                .resume_worker(
                    worker_id,
                    None,
                    None,
                    guidance,
                    &batch_id,
                    (index + 1) as i64,
                    size,
                )
                .await
            {
                Ok(id) => resumed.push(id),
                Err(error) => failures.push((worker_id.clone(), error.to_string())),
            }
        }
        (resumed, failures)
    }
}

fn install_task_event_bus(bus: Arc<EventBus>) {
    if tokio::runtime::Handle::try_current().is_ok() {
        let adapter: Arc<dyn hive_tasks::EventPublisher> = Arc::new(TaskBusAdapter { bus });
        hive_tasks::set_default_event_bus(Some(adapter));
    }
}

/// Forwards `hive-tasks` lifecycle events onto the colony event bus.
struct TaskBusAdapter {
    bus: Arc<EventBus>,
}

impl hive_tasks::EventPublisher for TaskBusAdapter {
    fn publish(&self, event: hive_tasks::TaskEvent) {
        let Some(event_type) = EventType::from_value(event.event_type.as_str()) else {
            return;
        };
        let mut agent_event = AgentEvent::new(event_type, event.stream_id);
        agent_event.data = event.data.as_object().cloned().unwrap_or_default();
        let bus = Arc::clone(&self.bus);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                bus.publish(agent_event).await;
            });
        }
    }
}

/// Mint a batch id: `<prefix><YYYYmmddTHHMMSSZ>_<8 hex>`.
pub fn mint_batch_id(prefix: &str) -> String {
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ");
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    format!("{prefix}{stamp}_{}", &suffix[..8])
}

fn prune_idempotency(state: &mut State, config: &ColonyConfig) {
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

fn prune_results(state: &mut State, config: &ColonyConfig) {
    if let Some(ttl) = config.result_retention_ttl_seconds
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
    if config.result_retention_max > 0 {
        while state.results.len() as i64 > config.result_retention_max {
            if let Some((key, _)) = state.results.shift_remove_index(0) {
                state.result_times.remove(&key);
            } else {
                break;
            }
        }
    }
}

fn report_from_result(worker_id: &str, result: &WorkerResult) -> Value {
    let mut map = Map::new();
    map.insert(
        "worker_id".to_string(),
        Value::String(worker_id.to_string()),
    );
    map.insert("status".to_string(), Value::String(result.status.clone()));
    map.insert("summary".to_string(), Value::String(result.summary.clone()));
    map.insert("data".to_string(), Value::Object(result.data.clone()));
    map.insert(
        "error".to_string(),
        result
            .error
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    map.insert(
        "duration_seconds".to_string(),
        Value::from(result.duration_seconds),
    );
    map.insert("tokens_used".to_string(), Value::from(result.tokens_used));
    Value::Object(map)
}

fn synthetic_report(
    worker_id: &str,
    status: &str,
    summary: &str,
    error: Option<&str>,
    duration: f64,
    tokens: i64,
) -> Value {
    let mut map = Map::new();
    map.insert(
        "worker_id".to_string(),
        Value::String(worker_id.to_string()),
    );
    map.insert("status".to_string(), Value::String(status.to_string()));
    map.insert("summary".to_string(), Value::String(summary.to_string()));
    map.insert("data".to_string(), Value::Object(Map::new()));
    map.insert(
        "error".to_string(),
        error
            .map(|error| Value::String(error.to_string()))
            .unwrap_or(Value::Null),
    );
    map.insert("duration_seconds".to_string(), Value::from(duration));
    map.insert("tokens_used".to_string(), Value::from(tokens));
    Value::Object(map)
}

fn ordered_reports(worker_ids: &[String], collected: &BTreeMap<String, Value>) -> Vec<Value> {
    worker_ids
        .iter()
        .filter_map(|id| collected.get(id).cloned())
        .collect()
}
