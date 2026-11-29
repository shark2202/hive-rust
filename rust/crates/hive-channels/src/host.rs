//! The channel host: plugin discovery, the `hive-channel/1` method
//! dispatch, session routing, subscriptions and the `/api/channels` state
//! rows.
//!
//! Parity: `framework/server/channels.py::ChannelHost`, `start_channels`,
//! `stop_channels`, `handle_list_channels` and `_Subscription`; reference
//! `go_hive/go-hive/internal/channels/{host,backend,subscription,config}.go`.
//!
//! Starting the plugin process is a caller concern: [`PluginTransport`] is
//! the seam (tests use a fake), so this crate never spawns a process
//! (R-020). Session work goes through [`SessionBackend`], which the server
//! adapter implements over its live session manager.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::error::ChannelError;
use crate::output::QueenOutput;
use crate::protocol::{
    DEFAULT_MAX_FRAME_BYTES, DEFAULT_QUEUE_SIZE, HelloParams, JudgeParams, JudgeResult,
    OpenSessionParams, OutputParams, PROTOCOL_VERSION, SendParams, SetTitleParams, SubscribeParams,
    UnsubscribeParams, WelcomeResult, decode_send_images,
};

/// Default start budget (`channels.py::_START_TIMEOUT_S`).
pub const DEFAULT_START_TIMEOUT: Duration = Duration::from_secs(30);
/// Default stop budget.
pub const DEFAULT_STOP_TIMEOUT: Duration = Duration::from_secs(30);
/// Default `hello` handshake budget.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Default per-call budget.
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(60);

/// A subscription's callback: called once per output, in order.
pub type OutputHandler = Arc<dyn Fn(QueenOutput) + Send + Sync>;

/// Builds the session backend for one channel (the channel name lets the
/// adapter record which channel claimed a session).
pub type BackendFactory = Arc<dyn Fn(&str) -> Option<Arc<dyn SessionBackend>> + Send + Sync>;

/// Stops a backend subscription when the host closes it.
pub trait SubscriptionGuard: Send + Sync {
    /// Stop hearing the session.
    fn unsubscribe(&self);
}

/// What the host needs from the server's queen-session runtime.
///
/// Parity: `channels.py::ChannelHost.open_session` / `send` / `subscribe` /
/// `set_title` / `judge`.
#[async_trait]
pub trait SessionBackend: Send + Sync {
    /// Open (or resume) the conversation's session; `title` names a new one.
    async fn open_session(
        &self,
        queen_id: &str,
        session_id: Option<&str>,
        title: Option<&str>,
    ) -> Result<String, ChannelError>;

    /// Send a user message into `session_id`, resuming it if stopped.
    async fn send(
        &self,
        session_id: &str,
        text: &str,
        images: &[Vec<u8>],
        display_text: Option<&str>,
        correlation_id: Option<&str>,
    ) -> Result<String, ChannelError>;

    /// Call `handler` with what the queen says from now on. Subscribing again
    /// for the same session replaces the previous subscription.
    fn subscribe(
        &self,
        session_id: &str,
        handler: OutputHandler,
    ) -> Result<Box<dyn SubscriptionGuard>, ChannelError>;

    /// Name a session in the dashboard; an empty title clears it.
    async fn set_title(&self, session_id: &str, title: &str) -> Result<(), ChannelError>;

    /// The judge's probability, or `None` when it cannot answer.
    async fn judge(
        &self,
        question: &str,
        state: &Map<String, Value>,
        criteria: Option<&BTreeMap<String, String>>,
    ) -> Result<Option<f64>, ChannelError>;
}

/// The raw plugin-process seam: calls and notifications over the wire.
///
/// A real implementation owns the child process's stdin/stdout; tests use a
/// fake. The host drives `hello`/`start` through it and pushes outputs with
/// [`Self::notify`].
// Parity-exempt: the child-process transport seam; upstream is in-process.
#[async_trait]
pub trait PluginTransport: Send + Sync {
    /// Send a request and wait for its response result.
    async fn call(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, ChannelError>;

    /// Send a notification (no response).
    async fn notify(&self, method: &str, params: Value) -> Result<(), ChannelError>;

    /// Ask the plugin to stop and tear down its process; bounded by
    /// `timeout`.
    async fn stop(&self, timeout: Duration);

    /// Whether the process is already gone/closed.
    fn is_closed(&self) -> bool;
}

/// Where output notifications go for one channel (the plugin's stdout).
pub trait OutputSink: Send + Sync {
    /// Deliver one `output` notification.
    fn deliver(&self, output: OutputParams);
}

/// A sink that drops everything (no transport attached yet).
#[derive(Clone, Copy, Debug, Default)]
pub struct NullSink;

impl OutputSink for NullSink {
    fn deliver(&self, _output: OutputParams) {}
}

struct SubscriptionState {
    queue: VecDeque<QueenOutput>,
    seq: i64,
    drops: i64,
    closed: bool,
    capacity: usize,
    guard: Option<Box<dyn SubscriptionGuard>>,
}

/// One subscription's ordered stream: a bounded queue with a drop-oldest
/// policy, and a `seq` that starts at 1 per subscription.
///
/// Parity: `channels.py::_Subscription`; the bounded queue/`seq` gap is the
/// stdio host's backpressure policy (`Parity-exempt`: upstream's asyncio queue
/// is unbounded).
// Parity-exempt: bounded queue with seq gaps; upstream's asyncio queue is unbounded.
pub struct OutputSubscription {
    channel: String,
    subscription_id: String,
    session_id: String,
    sink: Arc<dyn OutputSink>,
    state: Mutex<SubscriptionState>,
}

impl OutputSubscription {
    /// Build a subscription that delivers to `sink`.
    pub fn new(
        channel: impl Into<String>,
        subscription_id: impl Into<String>,
        session_id: impl Into<String>,
        sink: Arc<dyn OutputSink>,
        capacity: usize,
    ) -> Self {
        let capacity = capacity.max(1);
        Self {
            channel: channel.into(),
            subscription_id: subscription_id.into(),
            session_id: session_id.into(),
            sink,
            state: Mutex::new(SubscriptionState {
                queue: VecDeque::with_capacity(capacity),
                seq: 0,
                drops: 0,
                closed: false,
                capacity,
                guard: None,
            }),
        }
    }

    /// The channel this subscription belongs to.
    pub fn channel(&self) -> &str {
        &self.channel
    }

    /// The subscription id (`sub_<n>`).
    pub fn subscription_id(&self) -> &str {
        &self.subscription_id
    }

    /// The session being watched.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Queue one output; when full, drop the oldest and count the loss.
    pub fn enqueue(&self, output: QueenOutput) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if state.closed {
            return;
        }
        if state.queue.len() >= state.capacity
            && let Some(_dropped) = state.queue.pop_front()
        {
            state.drops += 1;
        }
        state.queue.push_back(output);
    }

    /// Deliver one queued output; `false` when the queue is empty.
    pub fn pump(&self) -> bool {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let Some(output) = state.queue.pop_front() else {
            return false;
        };
        state.seq += 1;
        let params = OutputParams::from_output(
            self.subscription_id.clone(),
            &self.session_id,
            &output,
            state.seq,
        );
        drop(state);
        self.sink.deliver(params);
        true
    }

    /// The last delivered sequence number.
    pub fn seq(&self) -> i64 {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .seq
    }

    /// Dropped-frame count (the `seq` gap's cause).
    pub fn drops(&self) -> i64 {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .drops
    }

    /// Record the backend subscription's guard; if close raced ahead, run it
    /// immediately instead of leaking it.
    pub fn set_guard(&self, guard: Box<dyn SubscriptionGuard>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if state.closed {
            drop(state);
            guard.unsubscribe();
            return;
        }
        state.guard = Some(guard);
    }

    /// Whether the subscription is closed.
    pub fn is_closed(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .closed
    }

    /// Stop the subscription and its backend hook (idempotent).
    pub fn close(&self) {
        let guard = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if state.closed {
                return;
            }
            state.closed = true;
            state.queue.clear();
            state.guard.take()
        };
        if let Some(guard) = guard {
            guard.unsubscribe();
        }
    }
}

/// One channel's API-visible state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelState {
    /// Installed/configured but disabled.
    Off,
    /// Started and serving.
    Running,
    /// Failed to start, or its process exited.
    Failed,
}

impl ChannelState {
    /// The `/api/channels` spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            ChannelState::Off => "off",
            ChannelState::Running => "running",
            ChannelState::Failed => "failed",
        }
    }
}

/// One row of `GET /api/channels`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ChannelStatus {
    /// Channel name.
    pub name: String,
    /// `off` / `running` / `failed`.
    pub state: String,
    /// The failure text, on `failed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ChannelStatus {
    fn new(name: &str, state: ChannelState) -> Self {
        Self {
            name: name.to_string(),
            state: state.as_str().to_string(),
            error: None,
        }
    }

    fn failed(name: &str, error: impl Into<String>) -> Self {
        Self {
            name: name.to_string(),
            state: ChannelState::Failed.as_str().to_string(),
            error: Some(error.into()),
        }
    }
}

/// One configured channel section, resolved to what the host needs.
///
/// Parity: `channels.py::start_channels` (the section shape and enabled gate)
/// plus the Go extension's `command`/`entry_point`/`cwd`/`env` fields.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChannelPluginConfig {
    /// `channels.<name>` key.
    pub name: String,
    /// The section's truthy `enabled`.
    pub enabled: bool,
    /// The stdio plugin's executable and configured arguments.
    pub command: Vec<String>,
    /// Extra arguments for `command`.
    pub args: Vec<String>,
    /// Working directory (trimmed), when given.
    pub cwd: Option<String>,
    /// Extra environment entries (`KEY=VALUE`), when given.
    pub env: Vec<String>,
    /// Installed `hive.channels` entry point (Python bridge).
    pub entry_point: Option<String>,
    /// Python interpreter argv for the bridge.
    pub interpreter: Vec<String>,
    /// `PYTHONPATH` entries for the bridge.
    pub python_path: Vec<String>,
    /// The untouched section handed to the plugin in `hello`.
    pub section: Map<String, Value>,
    /// Set when the section is malformed; reported as a failed state.
    pub config_error: Option<String>,
}

impl ChannelPluginConfig {
    /// The executable followed by its configured arguments.
    pub fn argv(&self) -> Vec<String> {
        if self.command.is_empty() {
            return Vec::new();
        }
        let mut argv = self.command.clone();
        argv.extend(self.args.iter().cloned());
        argv
    }
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Number(number)) => number.as_f64().is_none_or(|value| value != 0.0),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(object)) => !object.is_empty(),
    }
}

fn string_field(section: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    match section.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Err(format!("{key} is empty"))
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }
        Some(_) => Err(format!("{key} must be a string")),
    }
}

fn string_list_field(
    section: &Map<String, Value>,
    key: &str,
    required: bool,
) -> Result<Vec<String>, String> {
    match section.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                if required {
                    Err("command is empty".to_string())
                } else {
                    Ok(Vec::new())
                }
            } else {
                Ok(vec![trimmed.to_string()])
            }
        }
        Some(Value::Array(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                match item {
                    Value::String(text) => out.push(text.clone()),
                    _ => return Err(format!("{key}[{index}] must be a string")),
                }
            }
            Ok(out)
        }
        Some(_) => Err(format!("{key} must be a string or an array of strings")),
    }
}

/// Read the `channels` map into sorted plugin configs. A missing or
/// non-object section reads as none; a non-object entry is skipped.
///
/// Parity: `channels.py::start_channels` and `channels/config.go::Plugins`.
pub fn parse_channel_plugins(root: &Value) -> Vec<ChannelPluginConfig> {
    let Some(sections) = root.get("channels").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut names: Vec<&String> = sections.keys().collect();
    names.sort();
    let mut plugins = Vec::with_capacity(names.len());
    for name in names {
        let Some(section) = sections.get(name).and_then(Value::as_object) else {
            continue;
        };
        let mut plugin = ChannelPluginConfig {
            name: name.clone(),
            enabled: truthy(section.get("enabled")),
            section: section.clone(),
            ..ChannelPluginConfig::default()
        };
        macro_rules! set_list {
            ($key:literal, $required:expr, $slot:ident) => {
                if plugin.config_error.is_none() {
                    match string_list_field(section, $key, $required) {
                        Ok(values) => plugin.$slot = values,
                        Err(error) => plugin.config_error = Some(error),
                    }
                }
            };
        }
        set_list!("command", true, command);
        set_list!("args", false, args);
        set_list!("env", false, env);
        if plugin.config_error.is_none() {
            match string_field(section, "entry_point") {
                Ok(value) => plugin.entry_point = value,
                Err(error) => plugin.config_error = Some(error),
            }
        }
        set_list!("interpreter", false, interpreter);
        set_list!("python_path", false, python_path);
        if let Some(Value::String(cwd)) = section.get("cwd") {
            plugin.cwd = Some(cwd.trim().to_string());
        }
        if plugin.config_error.is_none() && plugin.entry_point.is_some() {
            if !plugin.command.is_empty() {
                plugin.config_error = Some("command and entry_point are mutually exclusive".into());
            } else if !plugin.args.is_empty() {
                plugin.config_error = Some("args is only valid with command".into());
            }
        }
        if plugin.config_error.is_none() && plugin.entry_point.is_none() {
            if !plugin.interpreter.is_empty() {
                plugin.config_error = Some("interpreter is only valid with entry_point".into());
            } else if !plugin.python_path.is_empty() {
                plugin.config_error = Some("python_path is only valid with entry_point".into());
            }
        }
        if plugin.config_error.is_none()
            && plugin.enabled
            && plugin.entry_point.is_none()
            && plugin.command.is_empty()
            && !plugin.args.is_empty()
        {
            plugin.config_error = Some("args given without command".into());
        }
        if plugin.config_error.is_none() && plugin.enabled && plugin.entry_point.is_none() {
            let argv = plugin.argv();
            if !argv.is_empty() && argv[0].trim().is_empty() {
                plugin.config_error = Some("command[0] is empty".into());
            }
        }
        if let Some(error) = plugin.config_error.as_mut() {
            *error = format!("channels.{name}: {error}");
        }
        plugins.push(plugin);
    }
    plugins
}

fn valid_channel_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains(['/', '\\', '\0'])
}

/// Host construction options.
pub struct HostOptions {
    /// `$HIVE_HOME/channels`.
    pub state_root: PathBuf,
    /// Builds the session backend for one channel.
    pub backend_factory: BackendFactory,
    /// Bounded budget for the plugin's `start`.
    pub start_timeout: Duration,
    /// Bounded budget for the plugin's `stop`.
    pub stop_timeout: Duration,
    /// Budget for `hello`.
    pub handshake_timeout: Duration,
    /// Budget for one plugin request.
    pub call_timeout: Duration,
    /// Frame limit.
    pub max_frame_bytes: usize,
    /// Per-subscription output queue capacity.
    pub queue_size: usize,
}

impl HostOptions {
    /// Build options with upstream's default budgets.
    pub fn new(state_root: impl Into<PathBuf>, backend_factory: BackendFactory) -> Self {
        Self {
            state_root: state_root.into(),
            backend_factory,
            start_timeout: DEFAULT_START_TIMEOUT,
            stop_timeout: DEFAULT_STOP_TIMEOUT,
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            call_timeout: DEFAULT_CALL_TIMEOUT,
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
            queue_size: DEFAULT_QUEUE_SIZE,
        }
    }
}

/// The channel host: one per server.
pub struct ChannelHost {
    options: HostOptions,
    statuses: Mutex<BTreeMap<String, ChannelStatus>>,
    backends: Mutex<BTreeMap<String, Arc<dyn SessionBackend>>>,
    transports: Mutex<BTreeMap<String, Arc<dyn PluginTransport>>>,
    sinks: Mutex<BTreeMap<String, Arc<dyn OutputSink>>>,
    subscriptions: Mutex<BTreeMap<String, Arc<OutputSubscription>>>,
    next_subscription: AtomicU64,
    stopped: AtomicBool,
}

impl std::fmt::Debug for ChannelHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelHost")
            .field("state_root", &self.options.state_root)
            .field("stopped", &self.stopped.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

impl ChannelHost {
    /// Build a host; [`Self::start_plugin`] does the work.
    pub fn new(options: HostOptions) -> Self {
        Self {
            options,
            statuses: Mutex::new(BTreeMap::new()),
            backends: Mutex::new(BTreeMap::new()),
            transports: Mutex::new(BTreeMap::new()),
            sinks: Mutex::new(BTreeMap::new()),
            subscriptions: Mutex::new(BTreeMap::new()),
            next_subscription: AtomicU64::new(0),
            stopped: AtomicBool::new(false),
        }
    }

    fn lock_statuses(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, ChannelStatus>> {
        self.statuses
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Start one configured channel over an already-built transport.
    ///
    /// A channel that fails to load or start is recorded `failed` and never
    /// takes the host down (`channels.py::start_channels`).
    pub async fn start_plugin(
        &self,
        plugin: &ChannelPluginConfig,
        transport: Arc<dyn PluginTransport>,
        sink: Arc<dyn OutputSink>,
    ) -> ChannelStatus {
        if !plugin.enabled {
            let status = ChannelStatus::new(&plugin.name, ChannelState::Off);
            self.lock_statuses()
                .insert(plugin.name.clone(), status.clone());
            return status;
        }
        if !valid_channel_name(&plugin.name) {
            return self.fail_start(
                &plugin.name,
                format!(
                    "invalid channel name {:?}: a channel name becomes a directory under the state root",
                    plugin.name
                ),
            );
        }
        if let Some(error) = plugin.config_error.as_ref() {
            return self.fail_start(&plugin.name, error.clone());
        }
        if plugin.argv().is_empty() && plugin.entry_point.is_none() {
            return self.fail_start(
                &plugin.name,
                format!(
                    "no command or entry_point configured (set channels.{}.command for a stdio plugin, \
or channels.{}.entry_point for a Python hive.channels plugin)",
                    plugin.name, plugin.name
                ),
            );
        }
        let Some(backend) = (self.options.backend_factory)(&plugin.name) else {
            return self.fail_start(&plugin.name, "no session backend configured");
        };
        let state_dir = self.options.state_root.join(&plugin.name);
        if let Err(error) = std::fs::create_dir_all(&state_dir) {
            return self.fail_start(
                &plugin.name,
                format!("state_dir {}: {error}", state_dir.display()),
            );
        }
        self.backends
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(plugin.name.clone(), backend);
        self.sinks
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(plugin.name.clone(), sink);
        self.transports
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(plugin.name.clone(), transport.clone());

        let hello = HelloParams {
            protocol: PROTOCOL_VERSION.to_string(),
            name: plugin.name.clone(),
            config: plugin.section.clone(),
            state_dir: state_dir.display().to_string(),
        };
        let hello_params = match serde_json::to_value(&hello) {
            Ok(value) => value,
            Err(error) => {
                return self
                    .abort_start(
                        &plugin.name,
                        transport,
                        format!("handshake failed: {error}"),
                    )
                    .await;
            }
        };
        let result = match transport
            .call("hello", hello_params, self.options.handshake_timeout)
            .await
        {
            Ok(result) => result,
            Err(error) => {
                return self
                    .abort_start(
                        &plugin.name,
                        transport,
                        format!("handshake failed: {error}"),
                    )
                    .await;
            }
        };
        match serde_json::from_value::<WelcomeResult>(result) {
            Ok(welcome) if !welcome.plugin_version.trim().is_empty() => {}
            _ => {
                return self
                    .abort_start(
                        &plugin.name,
                        transport,
                        "handshake failed: welcome must name plugin_version".to_string(),
                    )
                    .await;
            }
        }
        if let Err(error) = transport
            .call("start", json!({}), self.options.start_timeout)
            .await
        {
            return self
                .abort_start(&plugin.name, transport, format!("start failed: {error}"))
                .await;
        }

        if self.stopped.load(Ordering::SeqCst) || transport.is_closed() {
            return self
                .abort_start(
                    &plugin.name,
                    transport,
                    "start failed: channel plugin exited during startup".to_string(),
                )
                .await;
        }
        let status = ChannelStatus::new(&plugin.name, ChannelState::Running);
        self.lock_statuses()
            .insert(plugin.name.clone(), status.clone());
        status
    }

    fn fail_start(&self, name: &str, message: impl Into<String>) -> ChannelStatus {
        let status = ChannelStatus::failed(name, message);
        self.lock_statuses()
            .insert(name.to_string(), status.clone());
        status
    }

    async fn abort_start(
        &self,
        name: &str,
        transport: Arc<dyn PluginTransport>,
        message: String,
    ) -> ChannelStatus {
        transport.stop(Duration::from_millis(500)).await;
        self.backends
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(name);
        self.transports
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(name);
        self.fail_start(name, message)
    }

    /// Serve one plugin request. Returns the response result, or the error to
    /// put in an error frame.
    ///
    /// Parity: `channels.py::ChannelHost` (the public method surface) and
    /// `channels/host.go::handlePluginRequest`.
    pub async fn handle_request(
        &self,
        channel: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, ChannelError> {
        if self.stopped.load(Ordering::SeqCst) {
            return Err(ChannelError::internal("channel host is stopping"));
        }
        let backend = self
            .backends
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(channel)
            .cloned()
            .ok_or_else(|| ChannelError::internal("channel has no session backend"))?;
        match method {
            "open_session" => {
                let request: OpenSessionParams = decode_params(method, params)?;
                if request.queen_id.trim().is_empty() {
                    return Err(ChannelError::invalid_params(
                        "open_session: queen_id is required",
                    ));
                }
                let session_id = backend
                    .open_session(
                        &request.queen_id,
                        request.session_id.as_deref(),
                        request.title.as_deref(),
                    )
                    .await?;
                Ok(json!({ "session_id": session_id }))
            }
            "send" => {
                let request: SendParams = decode_params(method, params)?;
                if request.session_id.trim().is_empty() {
                    return Err(ChannelError::invalid_params("send: session_id is required"));
                }
                let images = decode_send_images(&request.images)?;
                let session_id = backend
                    .send(
                        &request.session_id,
                        &request.text,
                        &images,
                        request.display_text.as_deref(),
                        request.correlation_id.as_deref(),
                    )
                    .await?;
                Ok(json!({ "session_id": session_id }))
            }
            "subscribe" => {
                let request: SubscribeParams = decode_params(method, params)?;
                if request.session_id.trim().is_empty() {
                    return Err(ChannelError::invalid_params(
                        "subscribe: session_id is required",
                    ));
                }
                let subscription_id = self.subscribe(channel, backend, &request.session_id)?;
                Ok(json!({ "subscription_id": subscription_id }))
            }
            "unsubscribe" => {
                let request: UnsubscribeParams = decode_params(method, params)?;
                self.unsubscribe(&request.subscription_id);
                Ok(json!({}))
            }
            "set_title" => {
                let request: SetTitleParams = decode_params(method, params)?;
                if request.session_id.trim().is_empty() {
                    return Err(ChannelError::invalid_params(
                        "set_title: session_id is required",
                    ));
                }
                backend
                    .set_title(&request.session_id, &request.title)
                    .await?;
                Ok(json!({}))
            }
            "judge" => {
                let request: JudgeParams = decode_params(method, params)?;
                if request.question.trim().is_empty() {
                    return Err(ChannelError::invalid_params("judge: question is required"));
                }
                let probability = backend
                    .judge(&request.question, &request.state, request.criteria.as_ref())
                    .await?;
                serde_json::to_value(JudgeResult { probability }).map_err(ChannelError::from)
            }
            other => Err(ChannelError::method_not_found(other)),
        }
    }

    fn subscribe(
        &self,
        channel: &str,
        backend: Arc<dyn SessionBackend>,
        session_id: &str,
    ) -> Result<String, ChannelError> {
        // Upstream replaces the previous handler for the same session, so do
        // the same across subscription ids.
        self.close_subscriptions(|subscription| {
            subscription.channel() == channel && subscription.session_id() == session_id
        });
        if self.stopped.load(Ordering::SeqCst) {
            return Err(ChannelError::internal("channel host is stopping"));
        }
        let number = self.next_subscription.fetch_add(1, Ordering::SeqCst) + 1;
        let subscription_id = format!("sub_{number}");
        let sink = self
            .sinks
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(channel)
            .cloned()
            .unwrap_or_else(|| Arc::new(NullSink));
        let subscription = Arc::new(OutputSubscription::new(
            channel,
            subscription_id.clone(),
            session_id,
            sink,
            self.options.queue_size,
        ));
        let enqueue_target = subscription.clone();
        let handler: OutputHandler = Arc::new(move |output| enqueue_target.enqueue(output));
        let guard = backend.subscribe(session_id, handler)?;
        subscription.set_guard(guard);
        self.subscriptions
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .insert(subscription_id.clone(), subscription);
        Ok(subscription_id)
    }

    /// Close one subscription by id (unknown ids are a no-op).
    pub fn unsubscribe(&self, subscription_id: &str) {
        let subscription = self
            .subscriptions
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(subscription_id);
        if let Some(subscription) = subscription {
            subscription.close();
        }
    }

    fn close_subscriptions(&self, predicate: impl Fn(&OutputSubscription) -> bool) {
        let to_close: Vec<Arc<OutputSubscription>> = {
            let mut subscriptions = self
                .subscriptions
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            let ids: Vec<String> = subscriptions
                .iter()
                .filter(|(_, subscription)| predicate(subscription))
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| subscriptions.remove(&id))
                .collect()
        };
        for subscription in to_close {
            subscription.close();
        }
    }

    /// Drain every subscription's queue to its sink; returns how many outputs
    /// were delivered.
    pub fn pump_outputs(&self) -> usize {
        let subscriptions: Vec<Arc<OutputSubscription>> = self
            .subscriptions
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .values()
            .cloned()
            .collect();
        let mut delivered = 0;
        for subscription in subscriptions {
            while subscription.pump() {
                delivered += 1;
            }
        }
        delivered
    }

    /// A running channel's process exited: record `failed` and close its
    /// subscriptions. There is no automatic restart (contract `lifecycle`).
    pub fn process_exited(&self, channel: &str, error: Option<&str>) {
        if self.stopped.load(Ordering::SeqCst) {
            return;
        }
        self.backends
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(channel);
        self.transports
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(channel);
        let message = error
            .map(str::to_string)
            .unwrap_or_else(|| "channel plugin process exited".to_string());
        self.fail_start(channel, message);
        self.close_channel_subscriptions(channel);
    }

    fn close_channel_subscriptions(&self, channel: &str) {
        self.close_subscriptions(|subscription| subscription.channel() == channel);
    }

    /// Stop every channel: ask each plugin to stop, close subscriptions and
    /// record `off`. Idempotent.
    pub async fn stop(&self) {
        if self.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        let transports: Vec<(String, Arc<dyn PluginTransport>)> = self
            .transports
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .iter()
            .map(|(name, transport)| (name.clone(), transport.clone()))
            .collect();
        for (_, transport) in transports {
            transport.stop(self.options.stop_timeout).await;
        }
        self.close_subscriptions(|_| true);
        self.backends
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clear();
        self.transports
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clear();
        let mut statuses = self.lock_statuses();
        for status in statuses.values_mut() {
            if status.state == ChannelState::Running.as_str() {
                status.state = ChannelState::Off.as_str().to_string();
            }
        }
    }

    /// The `/api/channels` rows, sorted by name.
    ///
    /// Parity: `channels.py::handle_list_channels`.
    pub fn states(&self) -> Vec<ChannelStatus> {
        self.lock_statuses().values().cloned().collect()
    }

    /// The `GET /api/channels` JSON body.
    pub fn channels_json(&self) -> Value {
        json!({ "channels": self.states() })
    }

    /// Whether the host is stopping/stopped.
    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// The state root (`$HIVE_HOME/channels`).
    pub fn state_root(&self) -> &Path {
        &self.options.state_root
    }
}

fn decode_params<T: serde::de::DeserializeOwned>(
    method: &str,
    params: Value,
) -> Result<T, ChannelError> {
    serde_json::from_value(params)
        .map_err(|error| ChannelError::invalid_params(format!("{method}: {error}")))
}

/// The output kinds this crate emits, re-exported for host users.
pub use crate::output::OutputKind;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    use crate::error::{CODE_CHANNEL_ERROR, CODE_METHOD_NOT_FOUND, ErrorKind};

    type SendRecord = (String, String, usize, Option<String>, Option<String>);

    #[derive(Default)]
    struct FakeBackend {
        sessions: Mutex<Vec<String>>,
        sends: Mutex<Vec<SendRecord>>,
        titles: Mutex<Vec<(String, String)>>,
        open_error: Mutex<Option<ChannelError>>,
        send_error: Mutex<Option<ChannelError>>,
        judge_value: Mutex<Option<f64>>,
        handler: Mutex<Option<OutputHandler>>,
    }

    struct FakeGuard;

    impl SubscriptionGuard for FakeGuard {
        fn unsubscribe(&self) {}
    }

    #[async_trait]
    impl SessionBackend for FakeBackend {
        async fn open_session(
            &self,
            queen_id: &str,
            session_id: Option<&str>,
            title: Option<&str>,
        ) -> Result<String, ChannelError> {
            if let Some(error) = self.open_error.lock().unwrap().clone() {
                return Err(error);
            }
            let opened = format!(
                "{queen_id}:{}:{}",
                session_id.unwrap_or("-"),
                title.unwrap_or("-")
            );
            self.sessions.lock().unwrap().push(opened.clone());
            Ok(opened)
        }

        async fn send(
            &self,
            session_id: &str,
            text: &str,
            images: &[Vec<u8>],
            display_text: Option<&str>,
            correlation_id: Option<&str>,
        ) -> Result<String, ChannelError> {
            if let Some(error) = self.send_error.lock().unwrap().clone() {
                return Err(error);
            }
            self.sends.lock().unwrap().push((
                session_id.to_string(),
                text.to_string(),
                images.len(),
                display_text.map(str::to_string),
                correlation_id.map(str::to_string),
            ));
            Ok(session_id.to_string())
        }

        fn subscribe(
            &self,
            _session_id: &str,
            handler: OutputHandler,
        ) -> Result<Box<dyn SubscriptionGuard>, ChannelError> {
            *self.handler.lock().unwrap() = Some(handler);
            Ok(Box::new(FakeGuard))
        }

        async fn set_title(&self, session_id: &str, title: &str) -> Result<(), ChannelError> {
            self.titles
                .lock()
                .unwrap()
                .push((session_id.to_string(), title.to_string()));
            Ok(())
        }

        async fn judge(
            &self,
            _question: &str,
            _state: &Map<String, Value>,
            _criteria: Option<&BTreeMap<String, String>>,
        ) -> Result<Option<f64>, ChannelError> {
            Ok(*self.judge_value.lock().unwrap())
        }
    }

    #[derive(Default)]
    struct FakeTransport {
        calls: Mutex<Vec<(String, Value)>>,
        hello_result: Mutex<Option<Value>>,
        start_error: Mutex<Option<ChannelError>>,
        stopped: AtomicBool,
        closed: AtomicBool,
    }

    #[async_trait]
    impl PluginTransport for FakeTransport {
        async fn call(
            &self,
            method: &str,
            params: Value,
            _timeout: Duration,
        ) -> Result<Value, ChannelError> {
            self.calls
                .lock()
                .unwrap()
                .push((method.to_string(), params));
            match method {
                "hello" => Ok(self
                    .hello_result
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| json!({"plugin_version": "1.2.3"}))),
                "start" => match self.start_error.lock().unwrap().clone() {
                    Some(error) => Err(error),
                    None => Ok(json!({})),
                },
                _ => Ok(json!({})),
            }
        }

        async fn notify(&self, _method: &str, _params: Value) -> Result<(), ChannelError> {
            Ok(())
        }

        async fn stop(&self, _timeout: Duration) {
            self.stopped.store(true, Ordering::SeqCst);
        }

        fn is_closed(&self) -> bool {
            self.closed.load(Ordering::SeqCst)
        }
    }

    #[derive(Default)]
    struct RecordingSink {
        outputs: Mutex<Vec<OutputParams>>,
    }

    impl OutputSink for RecordingSink {
        fn deliver(&self, output: OutputParams) {
            self.outputs.lock().unwrap().push(output);
        }
    }

    fn backend_factory(backend: Arc<FakeBackend>) -> BackendFactory {
        Arc::new(move |_channel| Some(backend.clone() as Arc<dyn SessionBackend>))
    }

    fn plugin(name: &str) -> ChannelPluginConfig {
        parse_channel_plugins(&json!({
            "channels": {name: {"enabled": true, "command": ["python3", "-m", "plugin"]}}
        }))
        .pop()
        .unwrap()
    }

    fn make_host(backend: Arc<FakeBackend>) -> ChannelHost {
        let dir = std::env::temp_dir().join(format!("hive-channels-test-{}", uuid::Uuid::new_v4()));
        ChannelHost::new(HostOptions::new(dir, backend_factory(backend)))
    }

    #[tokio::test]
    async fn disabled_and_broken_plugins_become_off_or_failed() {
        let backend = Arc::new(FakeBackend::default());
        let host = make_host(backend);
        let transport = Arc::new(FakeTransport::default());
        let sink = Arc::new(RecordingSink::default());

        let disabled =
            parse_channel_plugins(&json!({"channels": {"off_chat": {"enabled": false}}}))
                .pop()
                .unwrap();
        let status = host
            .start_plugin(&disabled, transport.clone(), sink.clone())
            .await;
        assert_eq!(status.state, "off");
        assert!(transport.calls.lock().unwrap().is_empty());

        let mut no_command = plugin("no_cmd");
        no_command.command.clear();
        no_command.config_error = None;
        let status = host
            .start_plugin(&no_command, transport.clone(), sink.clone())
            .await;
        assert_eq!(status.state, "failed");
        assert!(
            status
                .error
                .unwrap()
                .contains("no command or entry_point configured")
        );

        let mut bad_hello = plugin("bad_hello");
        bad_hello.command = vec!["plugin".into()];
        let transport = Arc::new(FakeTransport::default());
        *transport.hello_result.lock().unwrap() = Some(json!({"plugin_version": "  "}));
        let status = host.start_plugin(&bad_hello, transport.clone(), sink).await;
        assert_eq!(status.state, "failed");
        assert!(
            status
                .error
                .unwrap()
                .contains("welcome must name plugin_version")
        );
        assert!(transport.stopped.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn successful_start_records_running_and_hello_config() {
        let backend = Arc::new(FakeBackend::default());
        let host = make_host(backend);
        let transport = Arc::new(FakeTransport::default());
        let status = host
            .start_plugin(
                &plugin("mychat"),
                transport.clone(),
                Arc::new(RecordingSink::default()),
            )
            .await;
        assert_eq!(status.state, "running");
        let calls = transport.calls.lock().unwrap();
        assert_eq!(calls[0].0, "hello");
        assert_eq!(calls[0].1["protocol"], "hive-channel/1");
        assert_eq!(calls[0].1["name"], "mychat");
        assert_eq!(calls[0].1["config"]["enabled"], true);
        assert!(
            calls[0].1["state_dir"]
                .as_str()
                .unwrap()
                .ends_with("mychat")
        );
        assert_eq!(calls[1].0, "start");
        drop(calls);

        let json = host.channels_json();
        assert_eq!(json["channels"][0]["name"], "mychat");
        assert_eq!(json["channels"][0]["state"], "running");
        assert!(json["channels"][0].get("error").is_none());
    }

    #[tokio::test]
    async fn requests_route_to_the_backend_and_preserve_errors() {
        let backend = Arc::new(FakeBackend::default());
        *backend.send_error.lock().unwrap() = None;
        let host = make_host(backend.clone());
        host.start_plugin(
            &plugin("mychat"),
            Arc::new(FakeTransport::default()),
            Arc::new(RecordingSink::default()),
        )
        .await;

        let result = host
            .handle_request(
                "mychat",
                "open_session",
                json!({"queen_id": "queen_growth", "title": "QQ 群"}),
            )
            .await
            .unwrap();
        assert_eq!(result["session_id"], "queen_growth:-:QQ 群");

        let result = host
            .handle_request(
                "mychat",
                "send",
                json!({"session_id": "s-1", "text": "你好", "display_text": "hi",
                       "images": ["iVBORw0KGgo="]}),
            )
            .await
            .unwrap();
        assert_eq!(result["session_id"], "s-1");
        {
            let sends = backend.sends.lock().unwrap();
            assert_eq!(sends[0].1, "你好");
            assert_eq!(sends[0].2, 1);
            assert_eq!(sends[0].3.as_deref(), Some("hi"));
        }

        host.handle_request(
            "mychat",
            "set_title",
            json!({"session_id": "s-1", "title": ""}),
        )
        .await
        .unwrap();
        assert_eq!(backend.titles.lock().unwrap()[0], ("s-1".into(), "".into()));

        let result = host
            .handle_request(
                "mychat",
                "judge",
                json!({"question": "yes?", "state": {"a": 1}}),
            )
            .await
            .unwrap();
        assert_eq!(result, json!({"probability": null}));

        // Parameter and method errors.
        let error = host
            .handle_request("mychat", "send", json!({"session_id": " "}))
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::InvalidParams);
        assert!(error.message.contains("session_id is required"));
        let error = host
            .handle_request("mychat", "nope", json!({}))
            .await
            .unwrap_err();
        assert_eq!(error.code(), CODE_METHOD_NOT_FOUND);
        let error = host
            .handle_request(
                "mychat",
                "send",
                json!({"session_id": "s", "images": ["!!!"]}),
            )
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::InvalidParams);

        // Backend refusals keep their kind and unified code.
        let backend = Arc::new(FakeBackend::default());
        *backend.open_error.lock().unwrap() = Some(ChannelError::no_queen("queen_nope", "mychat"));
        let host = make_host(backend);
        host.start_plugin(
            &plugin("mychat"),
            Arc::new(FakeTransport::default()),
            Arc::new(RecordingSink::default()),
        )
        .await;
        let error = host
            .handle_request("mychat", "open_session", json!({"queen_id": "queen_nope"}))
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::NoQueen);
        assert_eq!(error.code(), CODE_CHANNEL_ERROR);

        let error = host
            .handle_request(
                "unknown_channel",
                "judge",
                json!({"question": "q", "state": {}}),
            )
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Internal);
    }

    #[tokio::test]
    async fn subscriptions_sequence_outputs_and_drop_oldest() {
        let backend = Arc::new(FakeBackend::default());
        // A small queue for the drop-oldest test.
        let dir = std::env::temp_dir().join(format!("hive-channels-test-{}", uuid::Uuid::new_v4()));
        let mut options = HostOptions::new(dir, backend_factory(backend.clone()));
        options.queue_size = 2;
        let host = ChannelHost::new(options);
        let sink = Arc::new(RecordingSink::default());
        host.start_plugin(
            &plugin("mychat"),
            Arc::new(FakeTransport::default()),
            sink.clone(),
        )
        .await;
        let result = host
            .handle_request("mychat", "subscribe", json!({"session_id": "s-1"}))
            .await
            .unwrap();
        assert_eq!(result["subscription_id"], "sub_1");
        let handler = backend.handler.lock().unwrap().clone().unwrap();
        handler(QueenOutput::message("s-1", "一"));
        handler(QueenOutput::message("s-1", "二"));
        handler(QueenOutput::message("s-1", "三")); // queue full: drops "一"
        assert_eq!(host.pump_outputs(), 2);
        {
            let outputs = sink.outputs.lock().unwrap();
            assert_eq!(outputs.len(), 2);
            assert_eq!(outputs[0].text, "二");
            assert_eq!(outputs[0].seq, 1);
            assert_eq!(outputs[1].text, "三");
            assert_eq!(outputs[1].seq, 2);
            assert_eq!(outputs[1].kind, OutputKind::Message);
        }

        // Unsubscribe is idempotent and unknown ids are a no-op.
        host.handle_request("mychat", "unsubscribe", json!({"subscription_id": "sub_1"}))
            .await
            .unwrap();
        host.handle_request("mychat", "unsubscribe", json!({"subscription_id": "sub_x"}))
            .await
            .unwrap();
        handler(QueenOutput::message("s-1", "late"));
        assert_eq!(host.pump_outputs(), 0);
    }

    #[tokio::test]
    async fn subscribing_again_replaces_the_previous_subscription() {
        let backend = Arc::new(FakeBackend::default());
        let host = make_host(backend.clone());
        host.start_plugin(
            &plugin("mychat"),
            Arc::new(FakeTransport::default()),
            Arc::new(RecordingSink::default()),
        )
        .await;
        let first = host
            .handle_request("mychat", "subscribe", json!({"session_id": "s-1"}))
            .await
            .unwrap();
        let second = host
            .handle_request("mychat", "subscribe", json!({"session_id": "s-1"}))
            .await
            .unwrap();
        assert_eq!(first["subscription_id"], "sub_1");
        assert_eq!(second["subscription_id"], "sub_2");
        let handler = backend.handler.lock().unwrap().clone().unwrap();
        handler(QueenOutput::message("s-1", "only new"));
        assert_eq!(host.pump_outputs(), 1);
        assert_eq!(host.states().len(), 1);
    }

    #[tokio::test]
    async fn process_exit_marks_failed_and_closes_subscriptions() {
        let backend = Arc::new(FakeBackend::default());
        let host = make_host(backend.clone());
        host.start_plugin(
            &plugin("mychat"),
            Arc::new(FakeTransport::default()),
            Arc::new(RecordingSink::default()),
        )
        .await;
        host.handle_request("mychat", "subscribe", json!({"session_id": "s-1"}))
            .await
            .unwrap();
        host.process_exited("mychat", Some("channel plugin process exited: status 1"));
        let status = host.states().pop().unwrap();
        assert_eq!(status.state, "failed");
        assert!(status.error.unwrap().contains("status 1"));
        let error = host
            .handle_request("mychat", "send", json!({"session_id": "s-1"}))
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Internal);
    }

    #[tokio::test]
    async fn stop_marks_running_channels_off_and_refuses_requests() {
        let backend = Arc::new(FakeBackend::default());
        let host = make_host(backend);
        let transport = Arc::new(FakeTransport::default());
        host.start_plugin(
            &plugin("mychat"),
            transport.clone(),
            Arc::new(RecordingSink::default()),
        )
        .await;
        host.stop().await;
        assert!(transport.stopped.load(Ordering::SeqCst));
        assert_eq!(host.states()[0].state, "off");
        let error = host
            .handle_request("mychat", "judge", json!({"question": "q", "state": {}}))
            .await
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Internal);
        // stop is idempotent
        host.stop().await;
    }

    #[test]
    fn plugin_config_parsing_matches_the_contract() {
        let plugins = parse_channel_plugins(&json!({
            "channels": {
                "z_chat": {"enabled": 1, "command": "plugin-z"},
                "a_chat": {"enabled": true, "command": ["plugin-a", "--flag"], "args": ["x"],
                           "cwd": " /tmp/w ", "env": ["A=B"]},
                "bad": {"enabled": true, "entry_point": "mychat:Factory", "command": ["p"]},
                "not_object": 3
            }
        }));
        assert_eq!(
            plugins
                .iter()
                .map(|plugin| plugin.name.as_str())
                .collect::<Vec<_>>(),
            vec!["a_chat", "bad", "z_chat"]
        );
        assert_eq!(plugins[0].argv(), vec!["plugin-a", "--flag", "x"]);
        assert_eq!(plugins[0].cwd.as_deref(), Some("/tmp/w"));
        assert_eq!(plugins[0].env, vec!["A=B"]);
        assert!(
            plugins[1]
                .config_error
                .as_ref()
                .unwrap()
                .contains("mutually exclusive")
        );
        assert!(plugins[2].enabled); // truthy number
        assert_eq!(plugins[2].argv(), vec!["plugin-z"]);
    }

    #[test]
    fn output_subscription_seq_starts_at_one_and_close_is_idempotent() {
        let sink = Arc::new(RecordingSink::default());
        let subscription = OutputSubscription::new("mychat", "sub_9", "s-1", sink.clone(), 4);
        subscription.enqueue(QueenOutput::message("s-1", "hi"));
        assert!(subscription.pump());
        assert!(!subscription.pump());
        assert_eq!(subscription.seq(), 1);
        assert_eq!(
            sink.outputs.lock().unwrap()[0].subscription_id,
            "sub_9".to_string()
        );
        subscription.close();
        subscription.close();
        assert!(subscription.is_closed());
        subscription.enqueue(QueenOutput::message("s-1", "late"));
        assert!(!subscription.pump());
    }
}
