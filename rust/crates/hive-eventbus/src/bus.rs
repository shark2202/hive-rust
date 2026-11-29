//! `EventBus` — subscriptions, bounded history, concurrent handlers, and
//! per-session / per-worker JSONL persistence.
//!
//! Parity: `framework/host/event_bus.py::EventBus` and
//! `go_hive/go-hive/internal/eventbus/bus.go` (structure only). Python's
//! single-threaded asyncio bus is reproduced as a `Send + Sync` bus guarded by
//! short-lived mutexes; handlers never run under those locks.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use indexmap::IndexMap;
use serde_json::Value;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::clock::{Clock, SystemClock};
use crate::debug::{DebugEventsSetting, DebugLog};
use crate::event::AgentEvent;
use crate::event_log::EventLogFile;
use crate::event_type::EventType;
use crate::policy::{is_worker_local, is_worker_stream};
use crate::snapshot::LoopStateCell;

/// Default bounded history size.
pub const DEFAULT_MAX_HISTORY: usize = 1000;
/// Default concurrent-handler cap.
pub const DEFAULT_MAX_CONCURRENT_HANDLERS: usize = 10;
/// Default per-handler wall-clock budget.
pub const DEFAULT_HANDLER_TIMEOUT: Duration = Duration::from_secs(15);

/// Boxed async handler body.
pub type HandlerFuture = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;
/// An async event handler.
pub type EventHandler = Arc<dyn Fn(AgentEvent) -> HandlerFuture + Send + Sync + 'static>;
/// Resolves a worker stream id to its own log path.
pub type WorkerLogResolver = Arc<dyn Fn(&str) -> Option<PathBuf> + Send + Sync>;

/// Adapt an async closure to an [`EventHandler`].
pub fn handler<F, Fut>(function: F) -> EventHandler
where
    F: Fn(AgentEvent) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    Arc::new(move |event| Box::pin(function(event)))
}

/// Subscription filters. Empty strings are treated as "no filter", matching
/// Python's truthiness checks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubscriptionFilters {
    /// Only events from this stream.
    pub stream: Option<String>,
    /// Only events from this node.
    pub node: Option<String>,
    /// Only events from this execution.
    pub execution: Option<String>,
    /// Only events from this colony.
    pub colony: Option<String>,
}

impl SubscriptionFilters {
    /// Only events from `stream`.
    pub fn stream(mut self, stream: impl Into<String>) -> Self {
        self.stream = Some(stream.into());
        self
    }

    /// Only events from `node`.
    pub fn node(mut self, node: impl Into<String>) -> Self {
        self.node = Some(node.into());
        self
    }

    /// Only events from `execution`.
    pub fn execution(mut self, execution: impl Into<String>) -> Self {
        self.execution = Some(execution.into());
        self
    }

    /// Only events from `colony`.
    pub fn colony(mut self, colony: impl Into<String>) -> Self {
        self.colony = Some(colony.into());
        self
    }
}

/// Bus construction options.
#[derive(Clone)]
pub struct EventBusConfig {
    /// Bounded history length. `0` keeps everything (Python's `[-0:]` quirk).
    pub max_history: usize,
    /// Concurrent handler cap (clamped to at least 1).
    pub max_concurrent_handlers: usize,
    /// Per-handler timeout.
    pub handler_timeout: Duration,
    /// Timestamp / staleness clock.
    pub clock: Arc<dyn Clock>,
    /// `HIVE_DEBUG_EVENTS` sink configuration.
    pub debug_events: DebugEventsSetting,
}

impl Default for EventBusConfig {
    fn default() -> Self {
        Self {
            max_history: DEFAULT_MAX_HISTORY,
            max_concurrent_handlers: DEFAULT_MAX_CONCURRENT_HANDLERS,
            handler_timeout: DEFAULT_HANDLER_TIMEOUT,
            clock: Arc::new(SystemClock),
            debug_events: DebugEventsSetting::FromEnv,
        }
    }
}

/// Query for [`EventBus::get_history`].
#[derive(Clone, Debug)]
pub struct HistoryQuery {
    /// Filter by event type.
    pub event_type: Option<EventType>,
    /// Filter by stream (`""` = no filter).
    pub stream_id: Option<String>,
    /// Filter by execution (`""` = no filter).
    pub execution_id: Option<String>,
    /// Maximum events to return, most recent first.
    pub limit: usize,
}

impl Default for HistoryQuery {
    fn default() -> Self {
        Self {
            event_type: None,
            stream_id: None,
            execution_id: None,
            limit: 100,
        }
    }
}

/// Snapshot of [`EventBus::get_stats`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EventBusStats {
    /// Events currently retained in history.
    pub total_events: usize,
    /// Live subscription count.
    pub subscriptions: usize,
    /// Event counts keyed by wire value (sorted for determinism).
    pub events_by_type: BTreeMap<String, usize>,
}

#[derive(Clone)]
struct Subscription {
    event_types: HashSet<EventType>,
    handler: EventHandler,
    filters: SubscriptionFilters,
}

pub(crate) struct CoreState {
    subscriptions: IndexMap<String, Subscription>,
    pub(crate) history: Vec<AgentEvent>,
    pub(crate) seq_counter: i64,
    subscription_counter: usize,
    pub(crate) latest_loop_state: Option<LoopStateCell>,
    tool_index_by_execution: HashMap<String, i64>,
    tool_index_by_use_id: HashMap<String, i64>,
}

impl CoreState {
    fn new() -> Self {
        Self {
            subscriptions: IndexMap::new(),
            history: Vec::new(),
            seq_counter: 0,
            subscription_counter: 0,
            latest_loop_state: None,
            tool_index_by_execution: HashMap::new(),
            tool_index_by_use_id: HashMap::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct SnapshotKey {
    stream_id: String,
    node_id: Option<String>,
    execution_id: Option<String>,
    iteration: Option<String>,
    inner_turn: String,
    event_type: EventType,
}

impl SnapshotKey {
    fn new(event: &AgentEvent) -> Self {
        Self {
            stream_id: event.stream_id.clone(),
            node_id: event.node_id.clone(),
            execution_id: event.execution_id.clone(),
            iteration: canonical_json(event.data.get("iteration")),
            inner_turn: canonical_json(event.data.get("inner_turn"))
                .unwrap_or_else(|| "0".to_string()),
            event_type: event.event_type,
        }
    }
}

fn canonical_json(value: Option<&Value>) -> Option<String> {
    value.and_then(|value| serde_json::to_string(value).ok())
}

struct FlushFilter<'a> {
    stream_id: &'a str,
    node_id: Option<&'a str>,
    execution_id: Option<&'a str>,
}

impl FlushFilter<'_> {
    fn matches(&self, key: &SnapshotKey) -> bool {
        key.stream_id == self.stream_id
            && key.node_id.as_deref() == self.node_id
            && key.execution_id.as_deref() == self.execution_id
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SinkId {
    Queen,
    Worker(String),
}

#[derive(Default)]
struct SessionLogState {
    queen_log: Option<EventLogFile>,
    worker_logs: HashMap<String, EventLogFile>,
    resolver: Option<WorkerLogResolver>,
    iteration_offset: i64,
    write_broken: bool,
    pending: IndexMap<SnapshotKey, AgentEvent>,
}

impl SessionLogState {
    fn worker_log_for(&mut self, stream_id: &str) -> Option<&EventLogFile> {
        if self.worker_logs.contains_key(stream_id) {
            return self.worker_logs.get(stream_id);
        }
        let resolver = self.resolver.clone()?;
        // Parity: events_policy.py catches resolver exceptions; go's
        // callResolver recovers panics. A broken resolver must never drop the
        // event — the caller falls back to the queen's log.
        let path =
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| resolver(stream_id))) {
                Ok(path) => path?,
                Err(_) => {
                    eprintln!("worker log resolver raised for {stream_id}");
                    return None;
                }
            };
        match EventLogFile::new(&path) {
            Ok(log) => {
                self.worker_logs.insert(stream_id.to_string(), log);
                self.worker_logs.get(stream_id)
            }
            Err(err) => {
                eprintln!("could not open worker event log {}: {err}", path.display());
                None
            }
        }
    }

    fn close_worker_log(&mut self, stream_id: &str) {
        if let Some(log) = self.worker_logs.remove(stream_id) {
            log.close();
        }
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Pub/sub event bus.
pub struct EventBus {
    pub(crate) core: Mutex<CoreState>,
    max_history: usize,
    semaphore: Arc<Semaphore>,
    handler_timeout: Duration,
    pub(crate) clock: Arc<dyn Clock>,
    log: Mutex<SessionLogState>,
    debug: DebugLog,
}

impl EventBus {
    /// Build a bus from explicit options.
    pub fn new(config: EventBusConfig) -> Self {
        let max_concurrent = config.max_concurrent_handlers.max(1);
        Self {
            core: Mutex::new(CoreState::new()),
            max_history: config.max_history,
            semaphore: Arc::new(Semaphore::new(max_concurrent)),
            handler_timeout: config.handler_timeout,
            clock: config.clock,
            log: Mutex::new(SessionLogState::default()),
            debug: DebugLog::new(config.debug_events),
        }
    }

    /// Build a default bus with a custom history bound.
    pub fn with_max_history(max_history: usize) -> Self {
        Self::new(EventBusConfig {
            max_history,
            ..EventBusConfig::default()
        })
    }

    /// Register a handler and return its subscription id (`sub_N`).
    pub fn subscribe(
        &self,
        event_types: impl IntoIterator<Item = EventType>,
        handler: EventHandler,
        filters: SubscriptionFilters,
    ) -> String {
        let mut core = lock(&self.core);
        core.subscription_counter += 1;
        let id = format!("sub_{}", core.subscription_counter);
        core.subscriptions.insert(
            id.clone(),
            Subscription {
                event_types: event_types.into_iter().collect(),
                handler,
                filters,
            },
        );
        id
    }

    /// Remove a subscription; returns whether it existed.
    pub fn unsubscribe(&self, subscription_id: &str) -> bool {
        lock(&self.core)
            .subscriptions
            .shift_remove(subscription_id)
            .is_some()
    }

    /// Number of live subscriptions.
    pub fn subscription_count(&self) -> usize {
        lock(&self.core).subscriptions.len()
    }

    /// Publish an event: assign `seq`, retain it in history, stamp derived
    /// fields, persist it, then run matching handlers to completion.
    pub async fn publish(&self, mut event: AgentEvent) {
        let offset = lock(&self.log).iteration_offset;
        if offset != 0 {
            let shifted = event
                .data
                .get("iteration")
                .and_then(Value::as_i64)
                .map(|iteration| iteration + offset);
            if let Some(iteration) = shifted {
                event
                    .data
                    .insert("iteration".to_string(), Value::from(iteration));
            }
        }

        let handlers: Vec<EventHandler> = {
            let mut core = lock(&self.core);
            core.seq_counter += 1;
            event.seq = core.seq_counter;

            if event.event_type == EventType::LoopStateChanged {
                let stream = if event.stream_id.is_empty() {
                    "queen"
                } else {
                    event.stream_id.as_str()
                };
                if !stream.starts_with("worker") {
                    core.latest_loop_state = Some(LoopStateCell {
                        activity: event.data.get("activity").cloned(),
                        park_reason: event.data.get("park_reason").cloned(),
                        interrupt_cause: event.data.get("interrupt_cause").cloned(),
                        questions: event.data.get("questions").cloned(),
                        stream_id: event.stream_id.clone(),
                        node_id: event.node_id.clone(),
                        execution_id: event.execution_id.clone(),
                        at: event.timestamp,
                        seq: event.seq,
                    });
                }
            }

            let tool_use_id = event
                .data
                .get("tool_use_id")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            match event.event_type {
                EventType::ToolCallStarted => {
                    if let Some(execution_id) = event
                        .execution_id
                        .as_deref()
                        .filter(|value| !value.is_empty())
                    {
                        let index = core
                            .tool_index_by_execution
                            .get(execution_id)
                            .copied()
                            .unwrap_or(0)
                            + 1;
                        core.tool_index_by_execution
                            .insert(execution_id.to_string(), index);
                        event
                            .data
                            .insert("tool_index".to_string(), Value::from(index));
                        if let Some(tool_use_id) = tool_use_id {
                            core.tool_index_by_use_id.insert(tool_use_id, index);
                        }
                    }
                }
                EventType::ToolCallCompleted => {
                    if let Some(tool_use_id) = tool_use_id
                        && let Some(index) = core.tool_index_by_use_id.get(&tool_use_id).copied()
                    {
                        event
                            .data
                            .insert("tool_index".to_string(), Value::from(index));
                    }
                }
                _ => {}
            }

            core.history.push(event.clone());
            if self.max_history > 0 && core.history.len() > self.max_history {
                let excess = core.history.len() - self.max_history;
                core.history.drain(0..excess);
            }

            core.subscriptions
                .values()
                .filter(|subscription| matches_subscription(subscription, &event))
                .map(|subscription| Arc::clone(&subscription.handler))
                .collect()
        };

        self.debug.write(&event, self.clock.as_ref());
        self.write_session_log(&event);

        if !handlers.is_empty() {
            self.execute_handlers(&event, handlers).await;
        }
    }

    async fn execute_handlers(&self, event: &AgentEvent, handlers: Vec<EventHandler>) {
        let event_type = event.event_type;
        let timeout = self.handler_timeout;
        let mut tasks: JoinSet<()> = JoinSet::new();

        for handler in handlers {
            let semaphore = Arc::clone(&self.semaphore);
            let event = event.clone();
            tasks.spawn(async move {
                let Ok(_permit) = semaphore.acquire().await else {
                    return;
                };
                if tokio::time::timeout(timeout, handler(event)).await.is_err() {
                    eprintln!(
                        "EventBus handler exceeded {:.0}s on event {event_type} — dropping; fix the handler or the publisher will stall",
                        timeout.as_secs_f64()
                    );
                }
            });
        }

        while let Some(joined) = tasks.join_next().await {
            if let Err(err) = joined {
                eprintln!("Handler error for {event_type}: {err}");
            }
        }
    }

    /// Retained history, newest first, with optional filters.
    pub fn get_history(&self, query: &HistoryQuery) -> Vec<AgentEvent> {
        let core = lock(&self.core);
        let mut events: Vec<AgentEvent> = core
            .history
            .iter()
            .rev()
            .filter(|event| {
                query
                    .event_type
                    .is_none_or(|event_type| event.event_type == event_type)
            })
            .filter(|event| {
                query
                    .stream_id
                    .as_deref()
                    .is_none_or(|stream| stream.is_empty() || event.stream_id == stream)
            })
            .filter(|event| {
                query.execution_id.as_deref().is_none_or(|execution| {
                    execution.is_empty() || event.execution_id.as_deref() == Some(execution)
                })
            })
            .cloned()
            .collect();
        events.truncate(query.limit);
        events
    }

    /// Counts over retained history and live subscriptions.
    pub fn get_stats(&self) -> EventBusStats {
        let core = lock(&self.core);
        let mut events_by_type = BTreeMap::new();
        for event in &core.history {
            *events_by_type
                .entry(event.event_type.as_str().to_string())
                .or_insert(0_usize) += 1;
        }
        EventBusStats {
            total_events: core.history.len(),
            subscriptions: core.subscriptions.len(),
            events_by_type,
        }
    }

    /// Wait for the next matching event, or `None` on timeout.
    pub async fn wait_for(
        &self,
        event_type: EventType,
        filters: SubscriptionFilters,
        timeout: Option<Duration>,
    ) -> Option<AgentEvent> {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let slot = Arc::new(Mutex::new(Some(sender)));
        let subscription = self.subscribe(
            [event_type],
            handler(move |event| {
                let slot = Arc::clone(&slot);
                Box::pin(async move {
                    let sender = lock(&slot).take();
                    if let Some(sender) = sender {
                        let _ = sender.send(event);
                    }
                })
            }),
            filters,
        );

        let result = match timeout {
            Some(duration) if !duration.is_zero() => {
                match tokio::time::timeout(duration, receiver).await {
                    Ok(Ok(event)) => Some(event),
                    _ => None,
                }
            }
            _ => receiver.await.ok(),
        };
        self.unsubscribe(&subscription);
        result
    }

    /// Timestamp helper for the convenience publishers.
    pub(crate) fn make_event(
        &self,
        event_type: EventType,
        stream_id: impl Into<String>,
    ) -> AgentEvent {
        AgentEvent::with_clock(event_type, stream_id, self.clock.as_ref())
    }

    /// Enable per-session persistence to a JSONL file.
    // Parity: framework/host/event_bus.py::set_session_log
    pub fn set_session_log(
        &self,
        path: impl Into<PathBuf>,
        iteration_offset: i64,
    ) -> io::Result<()> {
        let mut state = lock(&self.log);
        if let Some(log) = state.queen_log.take() {
            log.close();
        }
        let log = EventLogFile::new(path)?;
        state.queen_log = Some(log);
        state.iteration_offset = iteration_offset;
        state.write_broken = false;
        Ok(())
    }

    /// Route worker-local events to per-worker logs.
    // Parity: framework/host/event_bus.py::set_worker_log_resolver
    pub fn set_worker_log_resolver(&self, resolver: Option<WorkerLogResolver>) {
        lock(&self.log).resolver = resolver;
    }

    /// Whether a worker log handle is currently cached (introspection/tests).
    pub fn worker_log_is_open(&self, stream_id: &str) -> bool {
        lock(&self.log).worker_logs.contains_key(stream_id)
    }

    /// Flush pending snapshots and close every log handle.
    // Parity: framework/host/event_bus.py::close_session_log
    pub fn close_session_log(&self) {
        let mut state = lock(&self.log);
        flush_pending(&mut state, None);
        if let Some(log) = state.queen_log.take() {
            log.close();
        }
        for (_, log) in state.worker_logs.drain() {
            log.close();
        }
        state.pending.clear();
        state.write_broken = false;
    }

    fn write_session_log(&self, event: &AgentEvent) {
        let mut state = lock(&self.log);
        if state.queen_log.is_none() && state.resolver.is_none() {
            return;
        }
        if let Err(err) = write_session_log_event(&mut state, event)
            && !state.write_broken
        {
            state.write_broken = true;
            eprintln!("Session event log write raised (subsequent drops silent): {err}");
        }
    }
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new(EventBusConfig::default())
    }
}

fn matches_subscription(subscription: &Subscription, event: &AgentEvent) -> bool {
    if !subscription.event_types.contains(&event.event_type) {
        return false;
    }
    if non_empty(&subscription.filters.stream).is_some_and(|filter| filter != event.stream_id) {
        return false;
    }
    if let Some(filter) = non_empty(&subscription.filters.node)
        && event.node_id.as_deref() != Some(filter)
    {
        return false;
    }
    if let Some(filter) = non_empty(&subscription.filters.execution)
        && event.execution_id.as_deref() != Some(filter)
    {
        return false;
    }
    if let Some(filter) = non_empty(&subscription.filters.colony)
        && event.colony_id.as_deref() != Some(filter)
    {
        return false;
    }
    true
}

fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|text| !text.is_empty())
}

const STREAMING_DELTA_TYPES: &[EventType] = &[
    EventType::ClientOutputDelta,
    EventType::LlmTextDelta,
    EventType::LlmReasoningDelta,
];

// Parity: framework/host/event_bus.py::_write_session_log_event
fn write_session_log_event(
    state: &mut SessionLogState,
    event: &AgentEvent,
) -> Result<(), serde_json::Error> {
    // Parity-exempt: Go-side extension. Python's `_write_session_log_event`
    // returns when `_queen_log is None`; go_hive lets a worker log be a sink of
    // its own so a colony bus (no queen session log) still persists worker
    // chatter. The Rust port follows go_hive here.
    if state.queen_log.is_none() && state.resolver.is_none() {
        return Ok(());
    }

    if STREAMING_DELTA_TYPES.contains(&event.event_type) {
        let key = SnapshotKey::new(event);
        let stored = match state.pending.get(&key) {
            Some(existing) => event.clone_with_timestamp(existing.timestamp),
            None => event.clone(),
        };
        state.pending.insert(key, stored);
        return Ok(());
    }

    // The consolidated reasoning block supersedes the rolling reasoning
    // snapshot for the same turn.
    if event.event_type == EventType::ClientReasoning {
        let mut key = SnapshotKey::new(event);
        key.event_type = EventType::LlmReasoningDelta;
        state.pending.shift_remove(&key);
    }

    if event.event_type == EventType::LlmTurnComplete {
        let filter = FlushFilter {
            stream_id: &event.stream_id,
            node_id: event.node_id.as_deref(),
            execution_id: event.execution_id.as_deref(),
        };
        flush_pending(state, Some(&filter));
    }

    let line = serialize_disk(event)?;
    for sink in sink_ids(state, event) {
        write_sink(state, &line, &sink);
    }

    if event.event_type == EventType::SubagentReport
        && is_worker_stream(Some(event.stream_id.as_str()))
    {
        state.close_worker_log(&event.stream_id);
    }
    Ok(())
}

// Parity: framework/host/event_bus.py::_flush_pending_snapshots
fn flush_pending(state: &mut SessionLogState, filter: Option<&FlushFilter<'_>>) {
    if state.queen_log.is_none() || state.pending.is_empty() {
        return;
    }
    let keys: Vec<SnapshotKey> = state
        .pending
        .keys()
        .filter(|key| filter.is_none_or(|filter| filter.matches(key)))
        .cloned()
        .collect();

    for key in keys {
        let Some(event) = state.pending.shift_remove(&key) else {
            continue;
        };
        let Ok(line) = serialize_disk(&event) else {
            continue;
        };
        for sink in sink_ids(state, &event) {
            write_sink(state, &line, &sink);
        }
    }
    if let Some(log) = state.queen_log.as_ref() {
        log.flush();
    }
    for log in state.worker_logs.values() {
        log.flush();
    }
}

fn serialize_disk(event: &AgentEvent) -> Result<String, serde_json::Error> {
    serde_json::to_string(&Value::Object(event.to_disk_dict()))
}

// Parity: framework/host/event_bus.py::_sinks_for
fn sink_ids(state: &mut SessionLogState, event: &AgentEvent) -> Vec<SinkId> {
    let mut sinks = Vec::new();
    let has_queen = state.queen_log.is_some();
    if state.resolver.is_none() {
        if has_queen {
            sinks.push(SinkId::Queen);
        }
        return sinks;
    }
    if !is_worker_stream(Some(event.stream_id.as_str())) {
        if has_queen {
            sinks.push(SinkId::Queen);
        }
        return sinks;
    }
    let stream_id = event.stream_id.clone();
    if state.worker_log_for(&stream_id).is_none() {
        if has_queen {
            sinks.push(SinkId::Queen);
        }
        return sinks;
    }
    if is_worker_local(Some(&stream_id), event.event_type.as_str()) {
        sinks.push(SinkId::Worker(stream_id));
    } else {
        sinks.push(SinkId::Worker(stream_id));
        if has_queen {
            sinks.push(SinkId::Queen);
        }
    }
    sinks
}

fn write_sink(state: &SessionLogState, line: &str, sink: &SinkId) {
    match sink {
        SinkId::Queen => {
            if let Some(log) = state.queen_log.as_ref() {
                log.write(line);
            }
        }
        SinkId::Worker(stream_id) => {
            if let Some(log) = state.worker_logs.get(stream_id) {
                log.write(line);
            }
        }
    }
}
