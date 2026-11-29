//! `$HIVE_HOME/mcp_registry` state: installed servers, config, cached index.
//!
//! Trace: RT-08. Parity: `framework/loader/mcp_registry.py` (`MCPRegistry`).
//! File shapes, entry fields, error envelopes and resolve ordering follow the
//! Python implementation; JSON is written pretty with a trailing newline via
//! the workspace atomic-write helper.
//!
//! Damaged JSON surfaces as [`McpError::Json`] (Python raises); it is never
//! silently replaced with defaults (R-021) — except `is_index_stale`, whose
//! contract is "assume stale when unreadable", matching upstream.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Map, Value, json};

use hive_foundation::atomicfs;
use hive_foundation::version::VERSION;
use hive_home::Home;

use crate::client::{ClientOptions, McpClient, probe_http_health};
use crate::config::{McpServerConfig, McpTransport, merge_maps, string_map_from};
use crate::error::{McpError, McpErrorCode};
use crate::pool::{ConnectionManager, global_manager};

/// Default remote registry index.
pub const DEFAULT_INDEX_URL: &str =
    "https://raw.githubusercontent.com/aden-hive/hive-mcp-registry/main/registry_index.json";

/// Default refresh interval in hours.
pub const DEFAULT_REFRESH_INTERVAL_HOURS: u64 = 24;

const LAST_FETCHED: &str = "last_fetched";
const LEGACY_LAST_FETCHED: &str = "last_fetched.json";

/// In-process harness groups, name → Tool Library description.
///
/// Parity: `framework/tools/harness_tools.py::HARNESS_GROUPS`. These names
/// never appear in `installed.json`; the resolver synthesizes them.
pub const HARNESS_GROUPS: &[(&str, &str)] = &[
    (
        "terminal-tools",
        "Terminal: command execution, background jobs, PTY sessions, ripgrep/glob search",
    ),
    (
        "files-tools",
        "File system: read, write, edit and search files",
    ),
    (
        "chart-tools",
        "BI/financial chart + diagram rendering: ECharts, Mermaid",
    ),
    (
        "memory-tools",
        "System memory: regex search across a queen/colony's messages",
    ),
    (
        "hive_tools",
        "Core Hive tools: attachments, PDFs, web scraping, spreadsheets, image generation",
    ),
];

/// The stdio entries older Hive versions seeded for its own tools.
///
/// Parity: `_RETIRED_BUNDLED_SERVERS`. Only entries still pointing at the
/// bundled script are removed.
const RETIRED_BUNDLED_SERVERS: &[(&str, &str)] = &[
    ("hive_tools", "mcp_server.py"),
    ("hive-tools", "mcp_server.py"),
    ("terminal-tools", "terminal_tools_server.py"),
    ("shell-tools", "shell_tools_server.py"),
    ("chart-tools", "chart_tools_server.py"),
    ("memory-tools", "memory_tools_server.py"),
    ("files-tools", "files_server.py"),
    ("gcu-tools", "gcu.server"),
];

/// How agents reach a server.
///
/// Parity: `McpMode` — `tools` loads the schemas into the agent's tool list,
/// `cli` keeps them out of context and runs them through `hive mcp run`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum McpMode {
    /// Tools are registered in the agent's tool list.
    #[default]
    Tools,
    /// Tools are reached through the terminal CLI.
    Cli,
}

impl McpMode {
    /// Wire value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tools => "tools",
            Self::Cli => "cli",
        }
    }

    /// Parse a stored mode.
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "tools" => Some(Self::Tools),
            "cli" => Some(Self::Cli),
            _ => None,
        }
    }
}

/// Fetch the remote registry index. Injectable so tests stay offline.
#[async_trait]
pub trait IndexFetcher: Send + Sync {
    /// Fetch `url`, returning the raw body.
    async fn fetch(&self, url: &str, timeout: Duration) -> Result<Vec<u8>, McpError>;
}

/// The production fetcher.
#[derive(Debug, Default, Clone, Copy)]
pub struct ReqwestFetcher;

#[async_trait]
impl IndexFetcher for ReqwestFetcher {
    async fn fetch(&self, url: &str, timeout: Duration) -> Result<Vec<u8>, McpError> {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .map_err(|err| McpError::message(format!("registry index fetch failed: {err}")))?;
        let response = client
            .get(url)
            .send()
            .await
            .map_err(|err| McpError::message(format!("registry index fetch failed: {err}")))?;
        let response = response.error_for_status().map_err(|err| {
            McpError::message(format!("registry index fetch failed: {url} -> {err}"))
        })?;
        Ok(response
            .bytes()
            .await
            .map_err(|err| McpError::message(format!("registry index fetch failed: {err}")))?
            .to_vec())
    }
}

/// Options for [`McpRegistry::add_local`].
#[derive(Clone, Debug, Default)]
pub struct AddLocalOptions {
    /// Transport name (`stdio`/`http`/`unix`/`sse`).
    pub transport: Option<String>,
    /// A full manifest object that replaces the individual fields.
    pub manifest: Option<Value>,
    /// URL for http/sse (or the base URL for unix).
    pub url: Option<String>,
    /// Executable for stdio.
    pub command: Option<String>,
    /// Arguments for stdio.
    pub args: Option<Vec<String>>,
    /// Environment for stdio.
    pub env: Option<BTreeMap<String, String>>,
    /// Headers for http.
    pub headers: Option<BTreeMap<String, String>>,
    /// Working directory for stdio.
    pub cwd: Option<String>,
    /// Socket path for unix.
    pub socket_path: Option<String>,
    /// Description.
    pub description: String,
    /// Access mode; defaults to `tools`.
    pub mode: Option<String>,
}

/// Options for [`McpRegistry::install`].
#[derive(Clone, Debug, Default)]
pub struct InstallOptions {
    /// Restrict/select a transport from the index manifest.
    pub transport: Option<String>,
    /// Pin the indexed package version.
    pub version: Option<String>,
}

/// One server's health result.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HealthReport {
    /// Server name.
    pub name: String,
    /// `healthy` / `unhealthy` / `unknown`.
    pub status: String,
    /// Tool count discovered by the check (0 when it failed).
    pub tools: usize,
    /// Failure text, when unhealthy.
    pub error: Option<String>,
}

type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// Manages local MCP server state under a base directory.
#[derive(Clone)]
pub struct McpRegistry {
    base: PathBuf,
    clock: Clock,
    fetcher: Arc<dyn IndexFetcher>,
    manager: Arc<ConnectionManager>,
}

impl std::fmt::Debug for McpRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpRegistry")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl McpRegistry {
    /// A registry rooted at `base` (`$HIVE_HOME/mcp_registry` in production).
    pub fn new(base: impl Into<PathBuf>) -> Self {
        Self {
            base: base.into(),
            clock: Arc::new(Utc::now),
            fetcher: Arc::new(ReqwestFetcher),
            manager: global_manager(),
        }
    }

    /// A registry rooted at a resolved home's `mcp_registry` directory.
    pub fn at_home(home: &Home) -> Self {
        Self::new(home.mcp_registry_dir())
    }

    /// Replace the wall clock (tests pin timestamps).
    pub fn with_clock(mut self, clock: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self
    }

    /// Replace the index fetcher (tests stay offline).
    pub fn with_fetcher(mut self, fetcher: Arc<dyn IndexFetcher>) -> Self {
        self.fetcher = fetcher;
        self
    }

    /// Replace the connection manager (tests isolate pools).
    pub fn with_manager(mut self, manager: Arc<ConnectionManager>) -> Self {
        self.manager = manager;
        self
    }

    /// Base directory.
    pub fn base(&self) -> &Path {
        &self.base
    }

    /// `installed.json`.
    pub fn installed_path(&self) -> PathBuf {
        self.base.join("installed.json")
    }

    /// `config.json`.
    pub fn config_path(&self) -> PathBuf {
        self.base.join("config.json")
    }

    /// `cache/`.
    pub fn cache_dir(&self) -> PathBuf {
        self.base.join("cache")
    }

    fn index_path(&self) -> PathBuf {
        self.cache_dir().join("registry_index.json")
    }

    fn last_fetched_path(&self) -> PathBuf {
        self.cache_dir().join(LAST_FETCHED)
    }

    fn legacy_last_fetched_path(&self) -> PathBuf {
        self.cache_dir().join(LEGACY_LAST_FETCHED)
    }

    fn now(&self) -> DateTime<Utc> {
        (self.clock)()
    }

    fn now_text(&self) -> String {
        self.now().to_rfc3339_opts(SecondsFormat::Micros, false)
    }

    // ── initialization ──────────────────────────────────────────────

    /// Create the directory tree and default files, then retire bundled
    /// entries. Idempotent.
    pub fn initialize(&self) -> Result<(), McpError> {
        self.bootstrap_io()?;
        self.retire_bundled_servers()?;
        Ok(())
    }

    /// Public `hive mcp init` alias. Returns the retired names (Hive's own
    /// tools are harness groups now, so no server is seeded).
    pub fn ensure_defaults(&self) -> Result<Vec<String>, McpError> {
        self.bootstrap_io()?;
        self.retire_bundled_servers()
    }

    fn bootstrap_io(&self) -> Result<(), McpError> {
        fs::create_dir_all(&self.base)?;
        fs::create_dir_all(self.cache_dir())?;
        if !self.config_path().exists() {
            self.write_json(&self.config_path(), &default_config())?;
        }
        if !self.installed_path().exists() {
            self.write_json(&self.installed_path(), &json!({"servers": {}}))?;
        }
        Ok(())
    }

    fn retire_bundled_servers(&self) -> Result<Vec<String>, McpError> {
        let mut data = self.read_installed()?;
        let mut retired = Vec::new();
        {
            let servers = servers_object(&mut data)?;
            for (name, script) in RETIRED_BUNDLED_SERVERS {
                let Some(entry) = servers.get(*name) else {
                    continue;
                };
                let args = entry
                    .get("manifest")
                    .and_then(|manifest| manifest.get("stdio"))
                    .and_then(|stdio| stdio.get("args"))
                    .and_then(Value::as_array);
                let matches = args
                    .map(|args| args.iter().any(|arg| arg.as_str() == Some(*script)))
                    .unwrap_or(false);
                if matches {
                    retired.push((*name).to_string());
                }
            }
            for name in &retired {
                servers.remove(name);
            }
        }
        if !retired.is_empty() {
            self.write_installed(&data)?;
        }
        Ok(retired)
    }

    // ── I/O ─────────────────────────────────────────────────────────

    pub(crate) fn read_installed(&self) -> Result<Value, McpError> {
        if !self.installed_path().exists() {
            self.initialize()?;
        }
        let mut data = read_json_file(&self.installed_path())?;
        servers_object(&mut data)?;
        Ok(data)
    }

    fn write_installed(&self, data: &Value) -> Result<(), McpError> {
        self.write_json(&self.installed_path(), data)
    }

    pub(crate) fn read_config(&self) -> Result<Value, McpError> {
        if !self.config_path().exists() {
            self.initialize()?;
        }
        let data = read_json_file(&self.config_path())?;
        if !data.is_object() {
            return Err(McpError::message(format!(
                "invalid JSON in {}: expected an object",
                self.config_path().display()
            )));
        }
        Ok(data)
    }

    pub(crate) fn read_cached_index(&self) -> Result<Value, McpError> {
        if !self.index_path().exists() {
            return Ok(json!({"servers": {}}));
        }
        let mut data = read_json_file(&self.index_path())?;
        servers_object(&mut data)?;
        Ok(data)
    }

    fn write_json(&self, path: &Path, data: &Value) -> Result<(), McpError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        atomicfs::write_json(path, data, Some(0o600))?;
        Ok(())
    }

    // ── effective manifest ──────────────────────────────────────────

    pub(crate) fn effective_manifest(
        &self,
        name: &str,
        entry: &Value,
        cached_index: Option<&Value>,
    ) -> Value {
        let manifest = entry
            .get("manifest")
            .filter(|value| value.is_object())
            .cloned()
            .unwrap_or_else(|| json!({}));
        if entry.get("source").and_then(Value::as_str) != Some("registry") {
            return manifest;
        }
        let cached = match cached_index {
            Some(index) => Some(index.clone()),
            None => self.read_cached_index().ok(),
        };
        if let Some(index) = cached
            && let Some(indexed) = index.get("servers").and_then(|servers| servers.get(name))
            && !indexed.is_null()
        {
            return indexed.clone();
        }
        if manifest
            .as_object()
            .map(|map| !map.is_empty())
            .unwrap_or(false)
        {
            return manifest;
        }
        json!({})
    }

    // ── add_local ───────────────────────────────────────────────────

    /// Register a local/running server.
    ///
    /// Parity: `add_local` — either an inline manifest or individual
    /// transport parameters that build one.
    pub fn add_local(&self, name: &str, options: AddLocalOptions) -> Result<Value, McpError> {
        let mut data = self.read_installed()?;
        if servers_object(&mut data)?.contains_key(name) {
            return Err(McpError::structured(
                McpErrorCode::InstallFailed,
                format!("Server '{name}' already exists"),
                "A server with this name is already registered locally.",
                format!("Run: hive mcp remove {name}  — then add it again."),
            ));
        }
        let mode = options
            .mode
            .clone()
            .unwrap_or_else(|| McpMode::Tools.as_str().to_string());

        let (manifest, transport) = if let Some(manifest) = options.manifest.clone() {
            let mut manifest = manifest;
            if !manifest.is_object() {
                return Err(McpError::message("manifest must be a JSON object"));
            }
            manifest["name"] = Value::String(name.to_string());
            let default_transport = manifest
                .get("transport")
                .and_then(|transport| transport.get("default"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let transport = options
                .transport
                .clone()
                .or(default_transport)
                .unwrap_or_else(|| "stdio".to_string());
            if !manifest
                .as_object()
                .map(|map| map.contains_key("transport"))
                .unwrap_or(false)
            {
                manifest["transport"] = json!({
                    "supported": [transport.clone()],
                    "default": transport.clone(),
                });
            }
            (manifest, transport)
        } else {
            let Some(transport) = options.transport.clone().filter(|text| !text.is_empty()) else {
                return Err(McpError::structured(
                    McpErrorCode::InstallFailed,
                    format!("Cannot register server '{name}'"),
                    "transport is required when manifest is not provided.",
                    "Pass --transport stdio|http|unix|sse when using hive mcp add.",
                ));
            };
            (build_manifest(name, &transport, &options)?, transport)
        };

        let entry = make_entry(EntryOptions {
            source: "local",
            manifest: &manifest,
            transport: &transport,
            installed_by: "hive mcp add",
            pinned: false,
            auto_update: false,
            resolved_package_version: None,
            mode: &mode,
            now: &self.now_text(),
        });
        servers_object(&mut data)?.insert(name.to_string(), entry.clone());
        self.write_installed(&data)?;
        Ok(entry)
    }

    // ── install ─────────────────────────────────────────────────────

    /// Install a server from the cached remote registry index.
    pub fn install(&self, name: &str, options: InstallOptions) -> Result<Value, McpError> {
        let mut data = self.read_installed()?;
        if servers_object(&mut data)?.contains_key(name) {
            return Err(McpError::install_error(
                name,
                format!("Server '{name}' already exists in the registry."),
                format!("Run: hive mcp remove {name}  — then install again."),
            ));
        }
        let index = self.read_cached_index()?;
        let Some(manifest) = index
            .get("servers")
            .and_then(|servers| servers.get(name))
            .filter(|value| value.is_object())
            .cloned()
        else {
            return Err(McpError::install_error(
                name,
                format!("Server '{name}' not found in registry index."),
                "Run: hive mcp update  — then try again.",
            ));
        };

        let index_version = manifest.get("version").and_then(Value::as_str);
        if let Some(version) = options.version.as_deref() {
            match index_version {
                None => {
                    return Err(McpError::structured(
                        McpErrorCode::VersionConflict,
                        format!("Cannot pin version for '{name}'"),
                        "The registry manifest has no version field.",
                        "Run: hive mcp update  — then omit --version to use latest.",
                    ));
                }
                Some(indexed) if indexed != version => {
                    return Err(McpError::structured(
                        McpErrorCode::VersionConflict,
                        format!("Version mismatch for '{name}'"),
                        format!("Requested {version} but index has {indexed}."),
                        "Run: hive mcp update  — or omit --version to use latest.",
                    ));
                }
                Some(_) => {}
            }
        }

        let supported = manifest
            .get("transport")
            .and_then(|transport| transport.get("supported"))
            .and_then(Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if let Some(transport) = options.transport.as_deref()
            && !supported.is_empty()
            && !supported.iter().any(|item| item == transport)
        {
            return Err(McpError::structured(
                McpErrorCode::InstallFailed,
                format!("Transport '{transport}' not supported by '{name}'"),
                format!("Server supports: {}.", py_list_repr(&supported)),
                format!(
                    "Use one of the supported transports: {}.",
                    py_list_repr(&supported)
                ),
            ));
        }
        let resolved = options
            .transport
            .clone()
            .filter(|text| !text.is_empty())
            .or_else(|| {
                manifest
                    .get("transport")
                    .and_then(|transport| transport.get("default"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "stdio".to_string());

        let mut snapshot = manifest.clone();
        snapshot["name"] = Value::String(name.to_string());
        let entry = make_entry(EntryOptions {
            source: "registry",
            manifest: &snapshot,
            transport: &resolved,
            installed_by: "hive mcp install",
            pinned: options.version.is_some(),
            auto_update: options.version.is_none(),
            resolved_package_version: index_version.map(str::to_string),
            mode: McpMode::Tools.as_str(),
            now: &self.now_text(),
        });
        servers_object(&mut data)?.insert(name.to_string(), entry.clone());
        self.write_installed(&data)?;
        Ok(entry)
    }

    // ── remove / enable / disable / mode ────────────────────────────

    /// Remove a server from the registry.
    pub fn remove(&self, name: &str) -> Result<(), McpError> {
        let mut data = self.read_installed()?;
        if !servers_object(&mut data)?.contains_key(name) {
            return Err(McpError::structured(
                McpErrorCode::InstallFailed,
                format!("Cannot remove server '{name}'"),
                "Server is not installed.",
                "Run: hive mcp list  — to see installed servers.",
            ));
        }
        servers_object(&mut data)?.remove(name);
        self.write_installed(&data)
    }

    /// Enable a disabled server.
    pub fn enable(&self, name: &str) -> Result<(), McpError> {
        self.set_enabled(name, true)
    }

    /// Disable a server without removing it.
    pub fn disable(&self, name: &str) -> Result<(), McpError> {
        self.set_enabled(name, false)
    }

    fn set_enabled(&self, name: &str, enabled: bool) -> Result<(), McpError> {
        let mut data = self.read_installed()?;
        let verb = if enabled { "enable" } else { "disable" };
        let Some(entry) = servers_object(&mut data)?.get_mut(name) else {
            return Err(McpError::structured(
                McpErrorCode::InstallFailed,
                format!("Cannot {verb} server '{name}'"),
                "Server is not installed.",
                "Run: hive mcp list  — to see installed servers.",
            ));
        };
        let Some(entry) = entry.as_object_mut() else {
            return Err(McpError::message(format!(
                "invalid entry for server '{name}': expected an object"
            )));
        };
        entry.insert("enabled".to_string(), Value::Bool(enabled));
        self.write_installed(&data)
    }

    /// Choose how agents reach a server.
    pub fn set_mode(&self, name: &str, mode: &str) -> Result<(), McpError> {
        if McpMode::parse(mode).is_none() {
            return Err(McpError::structured(
                McpErrorCode::InstallFailed,
                format!("Invalid mode '{mode}' for server '{name}'"),
                "Mode must be 'tools' or 'cli'.",
                format!("Run: hive mcp mode {name} cli  — or: hive mcp mode {name} tools"),
            ));
        }
        let mut data = self.read_installed()?;
        let Some(entry) = servers_object(&mut data)?.get_mut(name) else {
            return Err(McpError::structured(
                McpErrorCode::InstallFailed,
                format!("Cannot set the mode of server '{name}'"),
                "Server is not installed.",
                "Run: hive mcp list  — to see installed servers.",
            ));
        };
        let Some(entry) = entry.as_object_mut() else {
            return Err(McpError::message(format!(
                "invalid entry for server '{name}': expected an object"
            )));
        };
        entry.insert("mode".to_string(), Value::String(mode.to_string()));
        self.write_installed(&data)
    }

    /// Set an env or header override for a server.
    pub fn set_override(
        &self,
        name: &str,
        override_type: &str,
        key: &str,
        value: &str,
    ) -> Result<(), McpError> {
        let mut data = self.read_installed()?;
        let Some(entry) = servers_object(&mut data)?.get_mut(name) else {
            return Err(McpError::structured(
                McpErrorCode::InstallFailed,
                format!("Cannot set override for server '{name}'"),
                "Server is not installed.",
                "Run: hive mcp list  — to see installed servers.",
            ));
        };
        if override_type != "env" && override_type != "headers" {
            return Err(McpError::structured(
                McpErrorCode::InstallFailed,
                format!("Invalid override type '{override_type}' for server '{name}'"),
                "Override type must be 'env' or 'headers'.",
                "Use --type env or --type headers.",
            ));
        }
        let entry = entry.as_object_mut().ok_or_else(|| {
            McpError::message(format!(
                "invalid entry for server '{name}': expected an object"
            ))
        })?;
        let overrides = entry
            .entry("overrides")
            .or_insert_with(|| json!({"env": {}, "headers": {}}));
        if !overrides.is_object() {
            *overrides = json!({"env": {}, "headers": {}});
        }
        let overrides = overrides.as_object_mut().expect("object");
        let bucket = overrides
            .entry(override_type.to_string())
            .or_insert_with(|| json!({}));
        if !bucket.is_object() {
            *bucket = json!({});
        }
        bucket
            .as_object_mut()
            .expect("object")
            .insert(key.to_string(), Value::String(value.to_string()));
        self.write_installed(&data)
    }

    // ── list / get ──────────────────────────────────────────────────

    /// All installed servers, in file order, each with `name` first.
    pub fn list_installed(&self) -> Result<Vec<Value>, McpError> {
        let data = self.read_installed()?;
        let servers = data.get("servers").and_then(Value::as_object);
        let mut out = Vec::new();
        if let Some(servers) = servers {
            for (name, entry) in servers {
                out.push(name_first(name, entry));
            }
        }
        Ok(out)
    }

    /// One installed server entry (name first), when present.
    pub fn get_server(&self, name: &str) -> Result<Option<Value>, McpError> {
        let data = self.read_installed()?;
        Ok(data
            .get("servers")
            .and_then(|servers| servers.get(name))
            .map(|entry| name_first(name, entry)))
    }

    /// Enabled CLI-mode servers with name/description/tool_count.
    pub fn cli_servers(&self) -> Result<Vec<Value>, McpError> {
        let mut out = Vec::new();
        for entry in self.list_installed()? {
            if entry.get("mode").and_then(Value::as_str) != Some(McpMode::Cli.as_str()) {
                continue;
            }
            if !truthy(entry.get("enabled"), true) {
                continue;
            }
            let name = entry
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let manifest = self.effective_manifest(name, &entry, None);
            let tool_count = manifest
                .get("tools")
                .and_then(Value::as_array)
                .filter(|tools| !tools.is_empty())
                .map(|tools| Value::from(tools.len()))
                .unwrap_or_else(|| entry.get("last_tool_count").cloned().unwrap_or(Value::Null));
            let mut row = Map::new();
            row.insert("name".into(), Value::String(name.to_string()));
            row.insert(
                "description".into(),
                Value::String(
                    manifest
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                ),
            );
            row.insert("tool_count".into(), tool_count);
            out.push(Value::Object(row));
        }
        Ok(out)
    }

    /// How to connect to an installed server, overrides applied.
    pub fn server_config(&self, name: &str) -> Result<Option<McpServerConfig>, McpError> {
        let Some(entry) = self.get_server(name)? else {
            return Ok(None);
        };
        let manifest = self.effective_manifest(name, &entry, None);
        let overrides = entry.get("overrides").cloned().unwrap_or_else(|| json!({}));
        let transport_override = entry.get("transport").and_then(Value::as_str);
        Ok(manifest_to_server_config(
            name,
            &manifest,
            &overrides,
            transport_override,
        ))
    }

    /// Servers available in the cached remote index.
    pub fn list_available(&self) -> Result<Vec<Value>, McpError> {
        let index = self.read_cached_index()?;
        let mut out = Vec::new();
        if let Some(servers) = index.get("servers").and_then(Value::as_object) {
            for (name, manifest) in servers {
                out.push(name_first(name, manifest));
            }
        }
        Ok(out)
    }

    /// Search the cached index by name, description, tag or tool name.
    pub fn search(&self, query: &str) -> Result<Vec<Value>, McpError> {
        let query = query.to_lowercase();
        let index = self.read_cached_index()?;
        let mut out = Vec::new();
        if let Some(servers) = index.get("servers").and_then(Value::as_object) {
            for (name, manifest) in servers {
                if matches_query(name, manifest, &query) {
                    out.push(name_first(name, manifest));
                }
            }
        }
        Ok(out)
    }

    // ── index freshness ─────────────────────────────────────────────

    /// Whether the cached index needs refreshing.
    pub fn is_index_stale(&self) -> bool {
        let last = self.last_fetched_path();
        let legacy = self.legacy_last_fetched_path();
        let path = if last.exists() {
            last
        } else if legacy.exists() {
            legacy
        } else {
            return true;
        };
        let Ok(data) = read_json_file(&path) else {
            return true;
        };
        let Some(timestamp) = data.get("timestamp").and_then(Value::as_str) else {
            return true;
        };
        let (parsed, naive) = match DateTime::parse_from_rfc3339(timestamp) {
            Ok(parsed) => (parsed.with_timezone(&Utc), false),
            Err(_) => {
                match chrono::NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%dT%H:%M:%S%.f") {
                    Ok(naive) => (naive.and_utc(), true),
                    Err(_) => return true,
                }
            }
        };
        if naive {
            // Parity: upstream Python's `datetime.fromisoformat` yields a
            // naive value and `now(UTC) - naive` raises TypeError. Go repairs
            // the marker in place; we do the same so shared homes keep
            // working without a refresh.
            let repaired = json!({
                "timestamp": parsed.to_rfc3339_opts(SecondsFormat::Micros, false),
            });
            let _ = self.write_json(&path, &repaired);
        }
        let Ok(config) = self.read_config() else {
            return true;
        };
        let interval = config
            .get("refresh_interval_hours")
            .and_then(Value::as_f64)
            .unwrap_or(DEFAULT_REFRESH_INTERVAL_HOURS as f64);
        let age_hours = (self.now() - parsed).num_milliseconds() as f64 / 3_600_000.0;
        age_hours >= interval
    }

    /// Fetch and cache the remote registry index; returns the server count.
    pub async fn update_index(&self) -> Result<usize, McpError> {
        let config = self.read_config()?;
        let url = config
            .get("index_url")
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty())
            .unwrap_or(DEFAULT_INDEX_URL)
            .to_string();
        let body = self.fetcher.fetch(&url, Duration::from_secs(10)).await?;
        let index: Value = serde_json::from_slice(&body)?;
        self.write_json(&self.index_path(), &index)?;
        self.write_json(
            &self.last_fetched_path(),
            &json!({"timestamp": self.now_text()}),
        )?;
        Ok(index
            .get("servers")
            .and_then(Value::as_object)
            .map(Map::len)
            .unwrap_or(0))
    }

    // ── health ──────────────────────────────────────────────────────

    /// Check one server, updating its telemetry fields.
    pub async fn health_check(&self, name: &str) -> Result<HealthReport, McpError> {
        let data = self.read_installed()?;
        let Some(entry) = data
            .get("servers")
            .and_then(|servers| servers.get(name))
            .filter(|entry| entry.is_object())
            .cloned()
        else {
            return Err(McpError::structured(
                McpErrorCode::HealthFailed,
                format!("Cannot health-check server '{name}'"),
                "Server is not installed.",
                "Run: hive mcp list  — to see installed servers.",
            ));
        };
        let manifest = self.effective_manifest(name, &entry, None);
        let overrides = entry.get("overrides").cloned().unwrap_or_else(|| json!({}));
        let transport_override = entry.get("transport").and_then(Value::as_str);
        let config = manifest_to_server_config(name, &manifest, &overrides, transport_override);
        let now = self.now_text();

        let Some(config) = config else {
            let transport = entry
                .get("transport")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            let error = format!("Unsupported transport '{transport}'");
            self.update_health_entry(
                name,
                json!({
                    "last_health_status": "unhealthy",
                    "last_error": error,
                    "last_health_check_at": now,
                }),
            )?;
            return Ok(HealthReport {
                name: name.to_string(),
                status: "unhealthy".to_string(),
                tools: 0,
                error: Some(error),
            });
        };

        let outcome: Result<usize, McpError> = async {
            if self.manager.has_connection(name).await {
                if !self.manager.health_check(name).await {
                    return Err(McpError::health_failed(
                        name,
                        "Shared MCP connection reported unhealthy.",
                    ));
                }
                let client = self.manager.acquire(&config).await?;
                let tools = client.list_tools().await;
                self.manager.release(name).await;
                Ok(tools?.len())
            } else {
                let client = McpClient::new(config.clone(), ClientOptions::default());
                let tools = match client.connect().await {
                    Ok(()) => client.list_tools().await,
                    Err(error) => Err(error),
                };
                client.disconnect().await;
                Ok(tools?.len())
            }
        }
        .await;

        match outcome {
            Ok(count) => {
                self.update_health_entry(
                    name,
                    json!({
                        "last_tool_count": count,
                        "last_health_status": "healthy",
                        "last_error": Value::Null,
                        "last_validated_with_hive_version": VERSION,
                        "last_health_check_at": now,
                    }),
                )?;
                Ok(HealthReport {
                    name: name.to_string(),
                    status: "healthy".to_string(),
                    tools: count,
                    error: None,
                })
            }
            Err(error) => {
                let text = error.to_string();
                self.update_health_entry(
                    name,
                    json!({
                        "last_health_status": "unhealthy",
                        "last_error": text,
                        "last_health_check_at": now,
                    }),
                )?;
                Ok(HealthReport {
                    name: name.to_string(),
                    status: "unhealthy".to_string(),
                    tools: 0,
                    error: Some(text),
                })
            }
        }
    }

    /// Check every installed server.
    pub async fn health_check_all(&self) -> Result<BTreeMap<String, HealthReport>, McpError> {
        let names: Vec<String> = self
            .list_installed()?
            .iter()
            .filter_map(|entry| {
                entry
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect();
        let mut out = BTreeMap::new();
        for name in names {
            let report = self.health_check(&name).await?;
            out.insert(name, report);
        }
        Ok(out)
    }

    fn update_health_entry(&self, name: &str, fields: Value) -> Result<(), McpError> {
        let mut data = self.read_installed()?;
        let Some(entry) = data
            .get_mut("servers")
            .and_then(|servers| servers.get_mut(name))
        else {
            return Ok(());
        };
        let Some(entry) = entry.as_object_mut() else {
            return Ok(());
        };
        if let Some(fields) = fields.as_object() {
            for (key, value) in fields {
                entry.insert(key.clone(), value.clone());
            }
        }
        self.write_installed(&data)
    }
}

// ── helpers ─────────────────────────────────────────────────────────

fn default_config() -> Value {
    json!({
        "index_url": DEFAULT_INDEX_URL,
        "refresh_interval_hours": DEFAULT_REFRESH_INTERVAL_HOURS,
    })
}

fn read_json_file(path: &Path) -> Result<Value, McpError> {
    let bytes = fs::read(path)?;
    serde_json::from_slice(&bytes).map_err(McpError::from)
}

fn servers_object(data: &mut Value) -> Result<&mut Map<String, Value>, McpError> {
    let object = data
        .as_object_mut()
        .ok_or_else(|| McpError::message("installed.json: expected an object"))?;
    let servers = object
        .entry("servers")
        .or_insert_with(|| Value::Object(Map::new()));
    servers
        .as_object_mut()
        .ok_or_else(|| McpError::message("installed.json: 'servers' must be an object"))
}

fn name_first(name: &str, entry: &Value) -> Value {
    let mut row = Map::new();
    row.insert("name".into(), Value::String(name.to_string()));
    if let Some(entry) = entry.as_object() {
        for (key, value) in entry {
            row.insert(key.clone(), value.clone());
        }
    }
    Value::Object(row)
}

fn truthy(value: Option<&Value>, default: bool) -> bool {
    match value {
        None => default,
        Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Number(number)) => number.as_f64().map(|n| n != 0.0).unwrap_or(true),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

fn py_list_repr(values: &[String]) -> String {
    let quoted: Vec<String> = values
        .iter()
        .map(|value| format!("'{}'", value.replace('\'', "\\'")))
        .collect();
    format!("[{}]", quoted.join(", "))
}

fn string_option(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::to_string)
}

fn string_vec(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn matches_query(name: &str, manifest: &Value, query: &str) -> bool {
    if name.to_lowercase().contains(query) {
        return true;
    }
    if manifest
        .get("description")
        .and_then(Value::as_str)
        .map(|text| text.to_lowercase().contains(query))
        .unwrap_or(false)
    {
        return true;
    }
    if let Some(tags) = manifest.get("tags").and_then(Value::as_array)
        && tags.iter().any(|tag| {
            tag.as_str()
                .map(|text| text.to_lowercase().contains(query))
                .unwrap_or(false)
        })
    {
        return true;
    }
    if let Some(tools) = manifest.get("tools").and_then(Value::as_array)
        && tools.iter().any(|tool| {
            let tool_name = match tool {
                Value::Object(map) => map.get("name").and_then(Value::as_str).unwrap_or(""),
                Value::String(text) => text.as_str(),
                _ => "",
            };
            tool_name.to_lowercase().contains(query)
        })
    {
        return true;
    }
    false
}

fn build_manifest(
    name: &str,
    transport: &str,
    options: &AddLocalOptions,
) -> Result<Value, McpError> {
    let mut manifest = json!({
        "name": name,
        "description": options.description,
        "transport": {"supported": [transport], "default": transport},
    });
    let install_failed = |what: String, why: &str, fix: &str| {
        McpError::structured(McpErrorCode::InstallFailed, what, why, fix)
    };
    match transport {
        "http" => {
            let Some(url) = options.url.as_deref().filter(|url| !url.is_empty()) else {
                return Err(install_failed(
                    format!("Cannot register server '{name}' with http transport"),
                    "url is required for http transport.",
                    "Pass --url https://your-server to hive mcp add.",
                ));
            };
            manifest["http"] = json!({
                "url": url,
                "headers": string_map_value(options.headers.as_ref()),
            });
        }
        "stdio" => {
            let Some(command) = options
                .command
                .as_deref()
                .filter(|command| !command.is_empty())
            else {
                return Err(install_failed(
                    format!("Cannot register server '{name}' with stdio transport"),
                    "command is required for stdio transport.",
                    "Pass --command <executable> to hive mcp add.",
                ));
            };
            manifest["stdio"] = json!({
                "command": command,
                "args": options.args.clone().unwrap_or_default(),
                "env": string_map_value(options.env.as_ref()),
                "cwd": options.cwd.clone().map(Value::String).unwrap_or(Value::Null),
            });
        }
        "unix" => {
            let Some(socket_path) = options
                .socket_path
                .as_deref()
                .filter(|path| !path.is_empty())
            else {
                return Err(install_failed(
                    format!("Cannot register server '{name}' with unix transport"),
                    "socket_path is required for unix transport.",
                    "Pass --socket-path /path/to/socket to hive mcp add.",
                ));
            };
            manifest["unix"] = json!({"socket_path": socket_path});
            manifest["http"] = json!({
                "url": options.url.clone().unwrap_or_else(|| "http://localhost".to_string()),
            });
        }
        "sse" => {
            let Some(url) = options.url.as_deref().filter(|url| !url.is_empty()) else {
                return Err(install_failed(
                    format!("Cannot register server '{name}' with sse transport"),
                    "url is required for sse transport.",
                    "Pass --url https://your-server to hive mcp add.",
                ));
            };
            manifest["sse"] = json!({"url": url});
        }
        other => {
            return Err(install_failed(
                format!("Cannot register server '{name}'"),
                &format!("Unsupported transport: '{other}'."),
                "Use one of: stdio, http, unix, sse.",
            ));
        }
    }
    Ok(manifest)
}

fn string_map_value(map: Option<&BTreeMap<String, String>>) -> Value {
    let mut out = Map::new();
    if let Some(map) = map {
        for (key, value) in map {
            out.insert(key.clone(), Value::String(value.clone()));
        }
    }
    Value::Object(out)
}

struct EntryOptions<'a> {
    source: &'a str,
    manifest: &'a Value,
    transport: &'a str,
    installed_by: &'a str,
    pinned: bool,
    auto_update: bool,
    resolved_package_version: Option<String>,
    mode: &'a str,
    now: &'a str,
}

fn make_entry(options: EntryOptions<'_>) -> Value {
    let manifest_version = options
        .manifest
        .get("version")
        .and_then(Value::as_str)
        .unwrap_or("0.0.0")
        .to_string();
    json!({
        "source": options.source,
        "manifest_version": manifest_version,
        "manifest": options.manifest,
        "installed_at": options.now,
        "installed_by": options.installed_by,
        "transport": options.transport,
        "mode": options.mode,
        "enabled": true,
        "pinned": options.pinned,
        "auto_update": options.auto_update,
        "resolved_package_version": options.resolved_package_version,
        "overrides": {"env": {}, "headers": {}},
        "last_health_check_at": Value::Null,
        "last_health_status": Value::Null,
        "last_error": Value::Null,
        "last_used_at": Value::Null,
        "last_validated_with_hive_version": Value::Null,
    })
}

pub(crate) fn manifest_to_server_config(
    name: &str,
    manifest: &Value,
    overrides: &Value,
    transport_override: Option<&str>,
) -> Option<McpServerConfig> {
    let transport_text = transport_override
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .or_else(|| {
            manifest
                .get("transport")
                .and_then(|transport| transport.get("default"))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| "stdio".to_string());
    let transport = McpTransport::parse(&transport_text)?;
    let description = manifest
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let override_env = string_map_from(overrides.get("env"));
    let override_headers = string_map_from(overrides.get("headers"));
    let mut config = McpServerConfig {
        name: name.to_string(),
        transport,
        description,
        ..McpServerConfig::default()
    };
    match transport {
        McpTransport::Stdio => {
            let stdio = manifest.get("stdio").unwrap_or(&Value::Null);
            config.env = merge_maps(&string_map_from(stdio.get("env")), &override_env);
            config.command = string_option(stdio.get("command"));
            config.args = string_vec(stdio.get("args"));
            config.cwd = string_option(stdio.get("cwd"));
        }
        McpTransport::Http => {
            let http = manifest.get("http").unwrap_or(&Value::Null);
            config.url = Some(
                http.get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            );
            config.headers = merge_maps(&string_map_from(http.get("headers")), &override_headers);
        }
        McpTransport::Unix => {
            let unix = manifest.get("unix").unwrap_or(&Value::Null);
            let http = manifest.get("http").unwrap_or(&Value::Null);
            config.socket_path = string_option(unix.get("socket_path"));
            let url = http
                .get("url")
                .and_then(Value::as_str)
                .filter(|url| !url.is_empty())
                .unwrap_or("http://localhost");
            config.url = Some(url.to_string());
            config.headers = merge_maps(&string_map_from(http.get("headers")), &override_headers);
        }
        McpTransport::Sse => {
            let sse = manifest.get("sse").unwrap_or(&Value::Null);
            config.url = Some(
                sse.get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            );
            config.headers = merge_maps(&string_map_from(sse.get("headers")), &override_headers);
        }
        McpTransport::Harness => {}
    }
    Some(config)
}

/// Pre-built HTTP health probe helper for callers holding a config.
pub async fn http_health(config: &McpServerConfig) -> bool {
    probe_http_health(config).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harness_groups_match_upstream_names() {
        let names: Vec<&str> = HARNESS_GROUPS.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            names,
            [
                "terminal-tools",
                "files-tools",
                "chart-tools",
                "memory-tools",
                "hive_tools",
            ]
        );
    }

    #[test]
    fn python_list_repr_quotes_values() {
        assert_eq!(
            py_list_repr(&["stdio".into(), "http".into()]),
            "['stdio', 'http']"
        );
    }

    #[test]
    fn truthiness_matches_python() {
        assert!(truthy(None, true));
        assert!(!truthy(Some(&Value::Null), true));
        assert!(!truthy(Some(&json!([])), true));
        assert!(truthy(Some(&json!({"a": 1})), false));
    }

    #[test]
    fn manifest_conversion_covers_transports() {
        let stdio = json!({
            "description": "d",
            "stdio": {"command": "run", "args": ["a"], "env": {"A": "1"}},
        });
        let overrides = json!({"env": {"A": "2", "B": "3"}, "headers": {}});
        let config =
            manifest_to_server_config("s", &stdio, &overrides, None).expect("stdio config");
        assert_eq!(config.transport, McpTransport::Stdio);
        assert_eq!(config.command.as_deref(), Some("run"));
        assert_eq!(config.args, vec!["a"]);
        assert_eq!(config.env["A"], "2");
        assert_eq!(config.env["B"], "3");

        let sse = json!({"sse": {"url": "https://x"}, "transport": {"default": "sse"}});
        let config = manifest_to_server_config("s", &sse, &json!({}), None).expect("sse");
        assert_eq!(config.transport, McpTransport::Sse);
        assert_eq!(config.url.as_deref(), Some("https://x"));

        let unix = json!({"unix": {"socket_path": "/tmp/s"}, "transport": {"default": "unix"}});
        let config = manifest_to_server_config("s", &unix, &json!({}), None).expect("unix");
        assert_eq!(config.url.as_deref(), Some("http://localhost"));

        let bogus = json!({"transport": {"default": "carrier-pigeon"}});
        assert!(manifest_to_server_config("s", &bogus, &json!({}), None).is_none());
    }
}
