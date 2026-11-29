//! On-disk config and records for Sentinel.
//!
//! Two concerns:
//!
//! 1. **Config** — a global `sentinel` block in `<hive home>/configuration.json`
//!    (tuning only) merged with a per-colony
//!    `<hive home>/colonies/<id>/notifications.json` (per-colony opt-in and
//!    channel routing). A colony with no config resolves to `channel = "hive"`
//!    + `sentinel_enabled = true`.
//! 2. **Escalation records** — one JSON file per open escalation under
//!    `<hive home>/colonies/<id>/escalations/<escalation_id>.json`. Disk is the
//!    source of truth so a reply that arrives after a restart still resolves.
//!
//! Parity: `framework/sentinel/store.py`.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Map, Value};
use thiserror::Error;

use hive_foundation::atomicfs;
use hive_home::Home;

use crate::clock::{Clock, python_isoformat};
use crate::pycompat::{py_float, py_int, py_str, py_truthy};

/// Default idle budget before Sentinel evaluates (5 minutes).
pub const DEFAULT_CLASSIFY_AFTER_SECONDS: f64 = 300.0;
/// Default auto-continue budget before a heartbeat escalation.
pub const DEFAULT_MAX_NUDGES_BEFORE_ESCALATE: i64 = 5;
/// Default `escalate_when_ui_attached`.
pub const DEFAULT_ESCALATE_WHEN_UI_ATTACHED: bool = false;
/// The built-in always-connected channel (Hive Inbox).
pub const DEFAULT_CHANNEL: &str = "hive";
/// An escalation awaiting a reply.
pub const STATUS_OPEN: &str = "open";
/// An escalation answered or superseded.
pub const STATUS_RESOLVED: &str = "resolved";

const NOTIFICATIONS_FILENAME: &str = "notifications.json";
const ESCALATIONS_DIRNAME: &str = "escalations";
const INVALID_COLONY_DIR: &str = "__invalid__";

/// Errors from the Sentinel store.
#[derive(Debug, Error)]
pub enum StoreError {
    /// The colony directory does not exist (Python `FileNotFoundError`).
    #[error("Colony directory not found: {0}")]
    ColonyNotFound(String),
    /// A colony id is not a safe single path segment (R-016).
    #[error("invalid colony id: {0:?}")]
    InvalidColonyId(String),
    /// Filesystem failure.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// JSON failure.
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

/// Resolve the active Hive home; falls back to `~/.hive`-style resolution and
/// finally a relative `.hive` so a broken environment cannot panic.
pub(crate) fn global_home() -> Home {
    match hive_home::resolve() {
        Ok(home) => home,
        Err(_error) => {
            let root = hive_home::default_root().unwrap_or_else(|_fallback| PathBuf::from(".hive"));
            Home::new(root)
        }
    }
}

/// Emit a Python-`logging.warning`-shaped line to stderr. Sentinel never logs
/// tokens or message bodies.
pub(crate) fn warn(message: &str) {
    eprintln!("{message}");
}

/// The `sentinel` block from the global configuration (or `{}`).
pub fn global_sentinel_config(home: &Home) -> Map<String, Value> {
    match hive_conf::load(home).remove("sentinel") {
        Some(Value::Object(block)) => block,
        _ => Map::new(),
    }
}

/// Validate a colony id before it becomes a directory name. Upstream uses the
/// raw value; this hardening only rejects traversal/separators (R-016).
///
/// Parity-exempt: upstream `store.py` has no colony-id validation; Go adds an
/// ASCII-only guard. Hyphens/uppercase are accepted here because colony ids
/// are user-authored while separators must never escape `colonies/`.
pub fn valid_colony_store_id(id: &str) -> bool {
    if id.is_empty() || id == "." || id == ".." {
        return false;
    }
    if id.len() > 128 {
        return false;
    }
    !id.chars()
        .any(|ch| ch == '/' || ch == '\\' || ch == '\0' || ch == ':' || ch.is_control())
}

fn safe_colony_dir(colonies_dir: &Path, colony_id: &str) -> PathBuf {
    if valid_colony_store_id(colony_id) {
        colonies_dir.join(colony_id)
    } else {
        colonies_dir.join(INVALID_COLONY_DIR)
    }
}

/// Resolved per-colony notification settings.
#[derive(Clone, Debug, PartialEq)]
pub struct NotificationsConfig {
    /// Whether Sentinel may act for this colony.
    pub sentinel_enabled: bool,
    /// `"hive"`, `"telegram"` or `"slack"`.
    pub channel: String,
    /// Channel destination (`chat_id` / `channel`).
    pub target: Map<String, Value>,
    /// Senders allowed to answer.
    pub allowlist: Vec<String>,
    /// Channel thread anchor (parent message id/ts).
    pub thread: Map<String, Value>,
    /// Optional per-colony idle budget; `None` inherits the global default.
    pub classify_after_seconds: Option<f64>,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        Self {
            sentinel_enabled: true,
            channel: DEFAULT_CHANNEL.to_string(),
            target: Map::new(),
            allowlist: Vec::new(),
            thread: Map::new(),
            classify_after_seconds: None,
        }
    }
}

/// Fields `update_notifications_config` writes. `channel = None` persists JSON
/// `null`; `classify_after_seconds = None` clears the per-colony override.
#[derive(Clone, Debug, PartialEq)]
pub struct NotificationsUpdate {
    /// Resolved enabled flag.
    pub sentinel_enabled: bool,
    /// Channel name (or `None`, persisted as `null`).
    pub channel: Option<String>,
    /// Channel destination.
    pub target: Map<String, Value>,
    /// Senders allowed to answer.
    pub allowlist: Vec<String>,
    /// Per-colony idle budget.
    pub classify_after_seconds: Option<f64>,
}

/// One escalation. The serialized shape is the persisted wire contract
/// (Python `EscalationRecord.to_dict`).
#[derive(Clone, Debug, PartialEq)]
pub struct EscalationRecord {
    /// Stable id (`esc_<32 hex>`).
    pub escalation_id: String,
    /// Owning colony.
    pub colony_id: String,
    /// Parked session.
    pub session_id: String,
    /// Routing token (HMAC of the id).
    pub correlation_token: String,
    /// Why the queen parked.
    pub park_reason: String,
    /// The question/message shown to the human.
    pub question_text: String,
    /// Delivering channel.
    pub channel: String,
    /// Reply anchor.
    pub thread_ref: Map<String, Value>,
    /// `open` or `resolved`.
    pub status: String,
    /// Python `datetime.now(UTC).isoformat()`.
    pub created_at: String,
    /// Resolution stamp.
    pub resolved_at: Option<String>,
    /// Who resolved it (`local`, sender id, `superseded`).
    pub resolved_by: Option<String>,
}

impl EscalationRecord {
    /// A record with the dataclass defaults (`open`, empty anchor).
    pub fn new(
        escalation_id: impl Into<String>,
        colony_id: impl Into<String>,
        session_id: impl Into<String>,
        correlation_token: impl Into<String>,
        park_reason: impl Into<String>,
        question_text: impl Into<String>,
        channel: impl Into<String>,
    ) -> Self {
        Self {
            escalation_id: escalation_id.into(),
            colony_id: colony_id.into(),
            session_id: session_id.into(),
            correlation_token: correlation_token.into(),
            park_reason: park_reason.into(),
            question_text: question_text.into(),
            channel: channel.into(),
            thread_ref: Map::new(),
            status: STATUS_OPEN.to_string(),
            created_at: String::new(),
            resolved_at: None,
            resolved_by: None,
        }
    }

    /// Python `to_dict()` — every field, in declaration order.
    pub fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert(
            "escalation_id".to_string(),
            Value::String(self.escalation_id.clone()),
        );
        map.insert(
            "colony_id".to_string(),
            Value::String(self.colony_id.clone()),
        );
        map.insert(
            "session_id".to_string(),
            Value::String(self.session_id.clone()),
        );
        map.insert(
            "correlation_token".to_string(),
            Value::String(self.correlation_token.clone()),
        );
        map.insert(
            "park_reason".to_string(),
            Value::String(self.park_reason.clone()),
        );
        map.insert(
            "question_text".to_string(),
            Value::String(self.question_text.clone()),
        );
        map.insert("channel".to_string(), Value::String(self.channel.clone()));
        map.insert(
            "thread_ref".to_string(),
            Value::Object(self.thread_ref.clone()),
        );
        map.insert("status".to_string(), Value::String(self.status.clone()));
        map.insert(
            "created_at".to_string(),
            Value::String(self.created_at.clone()),
        );
        map.insert(
            "resolved_at".to_string(),
            self.resolved_at.clone().map_or(Value::Null, Value::String),
        );
        map.insert(
            "resolved_by".to_string(),
            self.resolved_by.clone().map_or(Value::Null, Value::String),
        );
        Value::Object(map)
    }

    /// Python `from_dict`: `escalation_id`, `colony_id` and `session_id` are
    /// required; everything else falls back to its default.
    pub fn from_value(value: &Value) -> Result<Self, StoreError> {
        let Value::Object(data) = value else {
            return Err(StoreError::Json(serde_json::Error::io(
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "escalation record is not a JSON object",
                ),
            )));
        };
        let required = |key: &str| -> Result<String, StoreError> {
            match data.get(key) {
                Some(Value::String(text)) => Ok(text.clone()),
                _ => Err(StoreError::Json(serde_json::Error::io(
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("missing or non-string {key}"),
                    ),
                ))),
            }
        };
        let mut record = Self::new(
            required("escalation_id")?,
            required("colony_id")?,
            required("session_id")?,
            "",
            "",
            "",
            "",
        );
        record.correlation_token = optional_string(data, "correlation_token");
        record.park_reason = optional_string(data, "park_reason");
        record.question_text = optional_string(data, "question_text");
        record.channel = optional_string(data, "channel");
        record.thread_ref = optional_object(data, "thread_ref", Map::new());
        record.status = match data.get("status") {
            Some(Value::String(text)) => text.clone(),
            _ => STATUS_OPEN.to_string(),
        };
        record.created_at = optional_string(data, "created_at");
        record.resolved_at = data
            .get("resolved_at")
            .and_then(Value::as_str)
            .map(str::to_string);
        record.resolved_by = data
            .get("resolved_by")
            .and_then(Value::as_str)
            .map(str::to_string);
        Ok(record)
    }
}

fn optional_string(data: &Map<String, Value>, key: &str) -> String {
    data.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn optional_object(
    data: &Map<String, Value>,
    key: &str,
    fallback: Map<String, Value>,
) -> Map<String, Value> {
    match data.get(key) {
        Some(Value::Object(map)) => map.clone(),
        _ => fallback,
    }
}

/// The Sentinel store, rooted at a resolved [`Home`].
pub struct Store {
    home: Home,
    clock: Arc<dyn Clock>,
    global_override: Mutex<Option<Map<String, Value>>>,
}

impl fmt::Debug for Store {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Store")
            .field("home", &self.home.root)
            .finish_non_exhaustive()
    }
}

impl Store {
    /// A store rooted at `home`, stamping records with `clock`.
    pub fn new(home: Home, clock: Arc<dyn Clock>) -> Self {
        Self {
            home,
            clock,
            global_override: Mutex::new(None),
        }
    }

    /// The process-wide store under the resolved `HIVE_HOME`.
    pub fn global() -> &'static Store {
        static GLOBAL: OnceLock<Store> = OnceLock::new();
        GLOBAL.get_or_init(|| Store::new(global_home(), Arc::new(crate::clock::SystemClock)))
    }

    /// The resolved home.
    pub fn home(&self) -> &Home {
        &self.home
    }

    /// Override the global `sentinel` block (tests / hosts holding config in
    /// memory). `None` restores reading `configuration.json`.
    pub fn set_global_sentinel_block(&self, block: Option<Map<String, Value>>) {
        let mut current = self
            .global_override
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *current = block;
    }

    /// The `sentinel` block from the global hive config, or `{}`.
    pub fn global_sentinel_config(&self) -> Map<String, Value> {
        let overridden = self
            .global_override
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(block) = overridden.as_ref() {
            return block.clone();
        }
        drop(overridden);
        global_sentinel_config(&self.home)
    }

    /// The global idle budget, clamped to `>= 1s`.
    pub fn classify_after_seconds(&self) -> f64 {
        let block = self.global_sentinel_config();
        match block.get("classify_after_seconds").and_then(py_float) {
            Some(value) => value.max(1.0),
            None => DEFAULT_CLASSIFY_AFTER_SECONDS,
        }
    }

    /// The auto-continue budget, clamped to `>= 1`.
    pub fn max_nudges_before_escalate(&self) -> i64 {
        let block = self.global_sentinel_config();
        match block.get("max_nudges_before_escalate").and_then(py_int) {
            Some(value) => value.max(1),
            None => DEFAULT_MAX_NUDGES_BEFORE_ESCALATE,
        }
    }

    /// Whether remote channels stay enabled while a desktop UI is attached.
    pub fn escalate_when_ui_attached(&self) -> bool {
        let block = self.global_sentinel_config();
        match block.get("escalate_when_ui_attached") {
            Some(value) => py_truthy(value),
            None => DEFAULT_ESCALATE_WHEN_UI_ATTACHED,
        }
    }

    /// `llm.aux_max_tokens` for the classifier call.
    pub fn aux_max_tokens(&self) -> i64 {
        hive_conf::aux_max_tokens(&self.home)
    }

    /// Current instant in Python `isoformat()` shape.
    pub fn now_iso(&self) -> String {
        python_isoformat(self.clock.now())
    }

    fn colonies_dir(&self) -> PathBuf {
        self.home.colonies_dir()
    }

    /// The colony's `notifications.json` path.
    pub fn notifications_config_path(&self, colony_id: &str) -> PathBuf {
        safe_colony_dir(&self.colonies_dir(), colony_id).join(NOTIFICATIONS_FILENAME)
    }

    /// Load and resolve a colony's notification config (best effort). An
    /// unreadable/invalid file resolves to defaults, exactly like upstream.
    pub fn load_notifications_config(&self, colony_id: &str) -> NotificationsConfig {
        let path = self.notifications_config_path(colony_id);
        let raw = match read_json_object(&path) {
            Ok(Some(data)) => data,
            Ok(None) => Map::new(),
            Err(error) => {
                warn(&format!(
                    "sentinel: invalid notifications.json for {colony_id}; treating as disabled ({error})"
                ));
                Map::new()
            }
        };

        let allowlist = match raw.get("allowlist") {
            Some(Value::Array(items)) => items.iter().map(py_str).collect(),
            _ => Vec::new(),
        };
        let channel = match raw.get("channel") {
            Some(Value::String(text)) if !text.is_empty() => text.clone(),
            _ => DEFAULT_CHANNEL.to_string(),
        };
        let per_colony_budget = match raw.get("classify_after_seconds") {
            Some(Value::Null) | None => None,
            Some(value) => py_float(value).map(|budget| budget.max(1.0)),
        };
        let target = optional_object(&raw, "target", Map::new());
        let thread = optional_object(&raw, "thread", Map::new());

        NotificationsConfig {
            sentinel_enabled: match raw.get("sentinel_enabled") {
                Some(value) => py_truthy(value),
                None => true,
            },
            channel,
            target,
            allowlist,
            thread,
            classify_after_seconds: per_colony_budget,
        }
    }

    /// Persist a colony's notification settings, merging with an existing file
    /// and preserving `thread`.
    pub fn update_notifications_config(
        &self,
        colony_id: &str,
        update: NotificationsUpdate,
    ) -> Result<(), StoreError> {
        let colony_path = safe_colony_dir(&self.colonies_dir(), colony_id);
        if !valid_colony_store_id(colony_id) {
            return Err(StoreError::InvalidColonyId(colony_id.to_string()));
        }
        if !colony_path.is_dir() {
            return Err(StoreError::ColonyNotFound(colony_id.to_string()));
        }
        let path = self.notifications_config_path(colony_id);
        let mut data = read_json_object(&path).ok().flatten().unwrap_or_default();
        data.insert(
            "sentinel_enabled".to_string(),
            Value::Bool(update.sentinel_enabled),
        );
        data.insert(
            "channel".to_string(),
            update.channel.map_or(Value::Null, Value::String),
        );
        data.insert("target".to_string(), Value::Object(update.target));
        data.insert(
            "allowlist".to_string(),
            Value::Array(update.allowlist.into_iter().map(Value::String).collect()),
        );
        match update.classify_after_seconds {
            Some(budget) => {
                data.insert("classify_after_seconds".to_string(), Value::from(budget));
            }
            None => {
                data.remove("classify_after_seconds");
            }
        }
        data.insert("updated_at".to_string(), Value::String(self.now_iso()));
        atomic_write_json(&path, &Value::Object(data), 0o600)
    }

    /// Persist the channel thread anchor, merging rather than overwriting.
    pub fn update_notifications_thread(
        &self,
        colony_id: &str,
        thread: Map<String, Value>,
    ) -> Result<(), StoreError> {
        if !valid_colony_store_id(colony_id) {
            return Err(StoreError::InvalidColonyId(colony_id.to_string()));
        }
        let path = self.notifications_config_path(colony_id);
        let mut data = read_json_object(&path).ok().flatten().unwrap_or_default();
        data.insert("thread".to_string(), Value::Object(thread));
        data.insert("updated_at".to_string(), Value::String(self.now_iso()));
        atomic_write_json(&path, &Value::Object(data), 0o600)
    }

    /// The colony's escalation-record directory.
    pub fn escalations_dir(&self, colony_id: &str) -> PathBuf {
        safe_colony_dir(&self.colonies_dir(), colony_id).join(ESCALATIONS_DIRNAME)
    }

    fn record_path(&self, colony_id: &str, escalation_id: &str) -> PathBuf {
        self.escalations_dir(colony_id)
            .join(format!("{escalation_id}.json"))
    }

    /// Persist a record atomically, filling the dataclass defaults (open
    /// status, creation stamp, empty thread anchor) when unset.
    pub fn write_escalation(&self, record: &mut EscalationRecord) -> Result<(), StoreError> {
        if record.status.is_empty() {
            record.status = STATUS_OPEN.to_string();
        }
        if record.created_at.is_empty() {
            record.created_at = self.now_iso();
        }
        let path = self.record_path(&record.colony_id, &record.escalation_id);
        atomic_write_json(&path, &record.to_value(), 0o600)
    }

    /// Read one record; missing/invalid records return `None`.
    pub fn load_escalation(
        &self,
        colony_id: &str,
        escalation_id: &str,
    ) -> Option<EscalationRecord> {
        let path = self.record_path(colony_id, escalation_id);
        match read_json_object(&path) {
            Ok(Some(data)) => match EscalationRecord::from_value(&Value::Object(data)) {
                Ok(record) => Some(record),
                Err(error) => {
                    warn(&format!(
                        "sentinel: invalid escalation record {}: {error}",
                        path.display()
                    ));
                    None
                }
            },
            Ok(None) => None,
            Err(error) => {
                warn(&format!(
                    "sentinel: invalid escalation record {}: {error}",
                    path.display()
                ));
                None
            }
        }
    }

    /// Open escalations for one colony, sorted by id (R-012).
    pub fn list_open(&self, colony_id: &str) -> Vec<EscalationRecord> {
        let dir = self.escalations_dir(colony_id);
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => return Vec::new(),
        };
        let mut records = Vec::new();
        for entry in entries.flatten() {
            if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(true) {
                continue;
            }
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !name.ends_with(".json") {
                continue;
            }
            let Ok(data) = read_json_object(&entry.path()) else {
                continue;
            };
            let Some(data) = data else {
                continue;
            };
            let Ok(record) = EscalationRecord::from_value(&Value::Object(data)) else {
                continue;
            };
            if record.status == STATUS_OPEN {
                records.push(record);
            }
        }
        records.sort_by(|left, right| left.escalation_id.cmp(&right.escalation_id));
        records
    }

    /// Every open escalation across all colonies (manager startup rebuild),
    /// sorted by colony then escalation id.
    pub fn list_all_open(&self) -> Vec<EscalationRecord> {
        let entries = match std::fs::read_dir(self.colonies_dir()) {
            Ok(entries) => entries,
            Err(_) => return Vec::new(),
        };
        let mut colonies: Vec<String> = entries
            .flatten()
            .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
            .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
            .collect();
        colonies.sort();
        let mut records = Vec::new();
        for colony in colonies {
            records.extend(self.list_open(&colony));
        }
        records
    }

    /// Mark an escalation resolved. Returns `false` when it was missing or
    /// already resolved.
    pub fn resolve_escalation(
        &self,
        colony_id: &str,
        escalation_id: &str,
        resolved_by: Option<&str>,
    ) -> bool {
        let Some(mut record) = self.load_escalation(colony_id, escalation_id) else {
            return false;
        };
        if record.status == STATUS_RESOLVED {
            return false;
        }
        record.status = STATUS_RESOLVED.to_string();
        record.resolved_at = Some(self.now_iso());
        record.resolved_by = resolved_by.map(str::to_string);
        match self.write_escalation(&mut record) {
            Ok(()) => true,
            Err(error) => {
                warn(&format!(
                    "sentinel: could not resolve escalation {escalation_id}: {error}"
                ));
                false
            }
        }
    }
}

fn read_json_object(path: &Path) -> Result<Option<Map<String, Value>>, StoreError> {
    let data = match std::fs::read(path) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(StoreError::Io(error)),
    };
    let value: Value = serde_json::from_slice(&data)?;
    match value {
        Value::Object(map) => Ok(Some(map)),
        _ => Err(StoreError::Json(serde_json::Error::io(
            std::io::Error::new(std::io::ErrorKind::InvalidData, "expected a JSON object"),
        ))),
    }
}

fn atomic_write_json(path: &Path, value: &Value, perm: u32) -> Result<(), StoreError> {
    // Python `json.dump(..., indent=2)` writes no trailing newline; match it.
    let data = serde_json::to_vec_pretty(value)?;
    atomicfs::write_file(path, &data, Some(perm))?;
    Ok(())
}

/// Test-support helpers shared by the crate's unit tests.
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use chrono::{TimeZone, Utc};

    pub fn manual_store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().expect("tempdir");
        let clock = Arc::new(crate::clock::ManualClock::new(
            Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5)
                .single()
                .expect("valid"),
        ));
        let store = Store::new(Home::new(dir.path().join("hive")), clock);
        std::fs::create_dir_all(store.home().colonies_dir()).expect("colonies");
        (dir, store)
    }

    pub fn write_colony_config(store: &Store, colony: &str, config: Value) {
        let dir = store.home().colonies_dir().join(colony);
        std::fs::create_dir_all(&dir).expect("colony dir");
        std::fs::write(
            dir.join(NOTIFICATIONS_FILENAME),
            serde_json::to_vec_pretty(&config).expect("json"),
        )
        .expect("write config");
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{manual_store, write_colony_config};
    use super::*;
    use serde_json::json;

    fn set_global(store: &Store, config: Value) {
        store.set_global_sentinel_block(config.get("sentinel").and_then(Value::as_object).cloned());
    }

    fn sample_record(colony: &str, escalation: &str) -> EscalationRecord {
        let mut record = EscalationRecord::new(
            escalation,
            colony,
            "s1",
            "tok",
            "ask_user",
            "shall I continue?",
            "telegram",
        );
        record.thread_ref.insert("message_id".to_string(), json!(5));
        record.created_at = "2026-01-02T03:04:05+00:00".to_string();
        record
    }

    // Parity: test_sentinel_store.py::test_classify_after_seconds_default_and_override
    #[test]
    fn classify_after_seconds_default_and_override() {
        let (_dir, store) = manual_store();
        assert_eq!(store.classify_after_seconds(), 300.0);
        set_global(&store, json!({"sentinel": {"classify_after_seconds": 60}}));
        assert_eq!(store.classify_after_seconds(), 60.0);
        // Below the floor clamps to 1; junk falls back to default.
        set_global(&store, json!({"sentinel": {"classify_after_seconds": 0.1}}));
        assert_eq!(store.classify_after_seconds(), 1.0);
        set_global(
            &store,
            json!({"sentinel": {"classify_after_seconds": "nope"}}),
        );
        assert_eq!(store.classify_after_seconds(), 300.0);
        set_global(
            &store,
            json!({"sentinel": {"classify_after_seconds": "60"}}),
        );
        assert_eq!(store.classify_after_seconds(), 60.0);
    }

    // Parity: test_sentinel_store.py::test_notifications_enabled_by_default_via_hive
    #[test]
    fn notifications_enabled_by_default_via_hive() {
        let (_dir, store) = manual_store();
        let config = store.load_notifications_config("c1");
        assert!(config.sentinel_enabled);
        assert_eq!(config.channel, "hive");
        write_colony_config(&store, "c2", json!({}));
        let empty = store.load_notifications_config("c2");
        assert!(empty.sentinel_enabled);
        assert_eq!(empty.channel, "hive");
    }

    // Parity: test_sentinel_store.py::test_notifications_enabled_reads_per_colony_opt_in
    #[test]
    fn notifications_enabled_reads_per_colony_opt_in() {
        let (_dir, store) = manual_store();
        write_colony_config(
            &store,
            "c1",
            json!({
                "sentinel_enabled": true,
                "channel": "telegram",
                "target": {"chat_id": 9},
                "allowlist": ["42"],
            }),
        );
        let config = store.load_notifications_config("c1");
        assert!(config.sentinel_enabled);
        assert_eq!(config.channel, "telegram");
        assert_eq!(config.target.get("chat_id"), Some(&json!(9)));
        assert_eq!(config.allowlist, vec!["42".to_string()]);
    }

    #[test]
    fn sentinel_disabled_and_empty_channel_falls_back() {
        let (_dir, store) = manual_store();
        write_colony_config(
            &store,
            "c1",
            json!({"sentinel_enabled": false, "channel": ""}),
        );
        let config = store.load_notifications_config("c1");
        assert!(!config.sentinel_enabled);
        assert_eq!(config.channel, "hive");
    }

    #[test]
    fn corrupt_notifications_file_resolves_to_defaults() {
        let (_dir, store) = manual_store();
        let dir = store.home().colonies_dir().join("c1");
        std::fs::create_dir_all(&dir).expect("colony");
        std::fs::write(dir.join(NOTIFICATIONS_FILENAME), b"{not json").expect("write");
        let config = store.load_notifications_config("c1");
        assert!(config.sentinel_enabled);
        assert_eq!(config.channel, "hive");
    }

    // Parity: test_sentinel_store.py::test_update_notifications_config_writes_and_merges
    #[test]
    fn update_config_writes_and_thread_preserves_settings() {
        let (_dir, store) = manual_store();
        std::fs::create_dir_all(store.home().colonies_dir().join("c1")).expect("colony");
        store
            .update_notifications_config(
                "c1",
                NotificationsUpdate {
                    sentinel_enabled: true,
                    channel: Some("telegram".to_string()),
                    target: json!({"chat_id": "9"})
                        .as_object()
                        .cloned()
                        .unwrap_or_default(),
                    allowlist: vec!["42".to_string(), "7".to_string()],
                    classify_after_seconds: None,
                },
            )
            .expect("update");
        let config = store.load_notifications_config("c1");
        assert!(config.sentinel_enabled);
        assert_eq!(config.channel, "telegram");
        assert_eq!(config.allowlist, vec!["42", "7"]);

        store
            .update_notifications_thread(
                "c1",
                json!({"message_id": 5})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
            )
            .expect("thread");
        let config = store.load_notifications_config("c1");
        assert_eq!(config.thread.get("message_id"), Some(&json!(5)));
        assert!(config.sentinel_enabled);
        assert_eq!(config.channel, "telegram");
    }

    // Parity: test_sentinel_store.py::test_per_colony_classify_after_seconds_round_trip
    #[test]
    fn per_colony_budget_round_trips() {
        let (_dir, store) = manual_store();
        std::fs::create_dir_all(store.home().colonies_dir().join("c1")).expect("colony");
        let update = |budget: Option<f64>| NotificationsUpdate {
            sentinel_enabled: true,
            channel: Some("slack".to_string()),
            target: Map::new(),
            allowlist: Vec::new(),
            classify_after_seconds: budget,
        };
        store
            .update_notifications_config("c1", update(None))
            .expect("unset");
        assert_eq!(
            store.load_notifications_config("c1").classify_after_seconds,
            None
        );
        store
            .update_notifications_config("c1", update(Some(300.0)))
            .expect("set");
        assert_eq!(
            store.load_notifications_config("c1").classify_after_seconds,
            Some(300.0)
        );
        store
            .update_notifications_config("c1", update(None))
            .expect("clear");
        assert_eq!(
            store.load_notifications_config("c1").classify_after_seconds,
            None
        );
    }

    // Parity: test_sentinel_store.py::test_update_notifications_config_missing_colony
    #[test]
    fn update_config_missing_colony_is_an_error() {
        let (_dir, store) = manual_store();
        let error = store
            .update_notifications_config(
                "ghost",
                NotificationsUpdate {
                    sentinel_enabled: true,
                    channel: Some("telegram".to_string()),
                    target: Map::new(),
                    allowlist: Vec::new(),
                    classify_after_seconds: None,
                },
            )
            .expect_err("missing colony");
        assert!(matches!(error, StoreError::ColonyNotFound(_)));
    }

    // Parity: test_sentinel_store.py::test_write_load_round_trip
    #[test]
    fn write_load_round_trip() {
        let (_dir, store) = manual_store();
        let mut record = sample_record("c1", "esc_1");
        store.write_escalation(&mut record).expect("write");
        let loaded = store.load_escalation("c1", "esc_1").expect("load");
        assert_eq!(loaded.escalation_id, "esc_1");
        assert_eq!(loaded.question_text, "shall I continue?");
        assert_eq!(loaded.thread_ref.get("message_id"), Some(&json!(5)));
        assert_eq!(loaded.status, STATUS_OPEN);
        assert_eq!(loaded.created_at, "2026-01-02T03:04:05+00:00");
    }

    // Parity: store.py::EscalationRecord (exact persisted field set)
    #[test]
    fn persisted_record_has_exactly_the_contract_fields() {
        let (_dir, store) = manual_store();
        let mut record = sample_record("c1", "esc_1");
        store.write_escalation(&mut record).expect("write");
        let raw = std::fs::read(store.escalations_dir("c1").join("esc_1.json")).expect("read");
        let decoded: Value = serde_json::from_slice(&raw).expect("decode");
        let object = decoded.as_object().expect("object");
        let expected = [
            "escalation_id",
            "colony_id",
            "session_id",
            "correlation_token",
            "park_reason",
            "question_text",
            "channel",
            "thread_ref",
            "status",
            "created_at",
            "resolved_at",
            "resolved_by",
        ];
        assert_eq!(object.len(), expected.len());
        for key in expected {
            assert!(object.contains_key(key), "missing {key}");
        }
    }

    #[test]
    fn corrupt_record_is_skipped_without_losing_neighbours() {
        let (_dir, store) = manual_store();
        let mut good = sample_record("c1", "esc_good");
        store.write_escalation(&mut good).expect("write");
        let dir = store.escalations_dir("c1");
        std::fs::write(dir.join("esc_bad.json"), b"{broken").expect("bad json");
        std::fs::write(dir.join("esc_missing.json"), b"{\"escalation_id\": \"x\"}")
            .expect("missing fields");
        let open = store.list_open("c1");
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].escalation_id, "esc_good");
        assert!(store.load_escalation("c1", "esc_bad").is_none());
        assert!(store.load_escalation("c1", "esc_missing").is_none());
    }

    // Parity: test_sentinel_store.py::test_list_open_only_returns_open
    #[test]
    fn list_open_only_returns_open() {
        let (_dir, store) = manual_store();
        let mut first = sample_record("c1", "esc_1");
        let mut second = sample_record("c1", "esc_2");
        store.write_escalation(&mut first).expect("write");
        store.write_escalation(&mut second).expect("write");
        assert!(store.resolve_escalation("c1", "esc_2", None));
        let open = store.list_open("c1");
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].escalation_id, "esc_1");
    }

    // Parity: test_sentinel_store.py::test_list_all_open_across_colonies
    #[test]
    fn list_all_open_across_colonies() {
        let (_dir, store) = manual_store();
        let mut first = sample_record("c1", "esc_1");
        let mut second = sample_record("c2", "esc_2");
        store.write_escalation(&mut first).expect("write");
        store.write_escalation(&mut second).expect("write");
        let ids: Vec<String> = store
            .list_all_open()
            .into_iter()
            .map(|record| record.escalation_id)
            .collect();
        assert_eq!(ids, vec!["esc_1", "esc_2"]);
    }

    // Parity: test_sentinel_store.py::test_resolve_is_idempotent
    #[test]
    fn resolve_is_idempotent() {
        let (_dir, store) = manual_store();
        let mut record = sample_record("c1", "esc_1");
        store.write_escalation(&mut record).expect("write");
        assert!(store.resolve_escalation("c1", "esc_1", Some("42")));
        assert!(!store.resolve_escalation("c1", "esc_1", None));
        let loaded = store.load_escalation("c1", "esc_1").expect("load");
        assert_eq!(loaded.status, STATUS_RESOLVED);
        assert_eq!(loaded.resolved_by.as_deref(), Some("42"));
        assert!(loaded.resolved_at.is_some());
    }

    // Parity: test_sentinel_store.py::test_resolve_missing_returns_false
    #[test]
    fn resolve_missing_returns_false() {
        let (_dir, store) = manual_store();
        assert!(!store.resolve_escalation("c1", "nope", None));
    }

    // Parity-exempt: Go-only filesystem hardening (R-016); a colony id that
    // becomes a path must not step out of the colonies root.
    #[test]
    fn rejects_traversal_colony_ids() {
        let (_dir, store) = manual_store();
        for bad in ["../escape", "..", ".", "a/b", "a\\b", "C:evil", "a\0b"] {
            assert!(!valid_colony_store_id(bad), "{bad:?} should be rejected");
            let path = store.notifications_config_path(bad);
            assert!(path.starts_with(store.home().colonies_dir()));
            assert!(!path.to_string_lossy().contains("escape"));
        }
        for good in ["c1", "BadName", "tools-index", "colony-猫"] {
            assert!(valid_colony_store_id(good), "{good:?} should be accepted");
        }
        assert_eq!(
            store.notifications_config_path("c1"),
            store
                .home()
                .colonies_dir()
                .join("c1")
                .join(NOTIFICATIONS_FILENAME)
        );
        assert!(matches!(
            store.update_notifications_config(
                "../escape",
                NotificationsUpdate {
                    sentinel_enabled: true,
                    channel: None,
                    target: Map::new(),
                    allowlist: Vec::new(),
                    classify_after_seconds: None,
                },
            ),
            Err(StoreError::InvalidColonyId(_))
        ));
    }

    // R-013: non-ASCII content survives the JSON round-trip unchanged.
    #[test]
    fn non_ascii_round_trip() {
        let (_dir, store) = manual_store();
        let mut record = sample_record("colony-猫", "esc_😺");
        record.question_text = "需要继续吗？🙂".to_string();
        store.write_escalation(&mut record).expect("write");
        let loaded = store.load_escalation("colony-猫", "esc_😺").expect("load");
        assert_eq!(loaded.question_text, "需要继续吗？🙂");
        write_colony_config(&store, "colony-猫", json!({"allowlist": ["用户"]}));
        assert_eq!(
            store.load_notifications_config("colony-猫").allowlist,
            vec!["用户".to_string()]
        );
    }

    // Concurrency: atomic writes from many threads must all be readable.
    #[test]
    fn concurrent_writes_are_all_visible() {
        use std::thread;

        let (_dir, store) = manual_store();
        let store = Arc::new(store);
        let mut handles = Vec::new();
        for worker in 0..8 {
            let store = Arc::clone(&store);
            handles.push(thread::spawn(move || {
                for index in 0..10 {
                    let mut record = sample_record("c1", &format!("esc_{worker}_{index}"));
                    store.write_escalation(&mut record).expect("write");
                }
            }));
        }
        for handle in handles {
            handle.join().expect("thread");
        }
        let open = store.list_open("c1");
        assert_eq!(open.len(), 80);
        let mut ids: Vec<&str> = open
            .iter()
            .map(|record| record.escalation_id.as_str())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 80);
    }

    #[test]
    fn global_block_reads_configuration_file_when_not_overridden() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = Home::new(dir.path());
        std::fs::write(
            home.configuration_file(),
            serde_json::to_vec(&json!({"sentinel": {"classify_after_seconds": 42}})).expect("json"),
        )
        .expect("write config");
        let store = Store::new(home, Arc::new(crate::clock::SystemClock));
        assert_eq!(store.classify_after_seconds(), 42.0);
    }

    #[test]
    fn max_nudges_and_ui_attached_defaults_and_overrides() {
        let (_dir, store) = manual_store();
        assert_eq!(store.max_nudges_before_escalate(), 5);
        assert!(!store.escalate_when_ui_attached());
        set_global(
            &store,
            json!({"sentinel": {"max_nudges_before_escalate": 0, "escalate_when_ui_attached": 1}}),
        );
        assert_eq!(store.max_nudges_before_escalate(), 1);
        assert!(store.escalate_when_ui_attached());
    }

    #[test]
    fn unresolved_helpers_cover_parsing_defaults() {
        let value = json!({"escalation_id": "e", "colony_id": "c", "session_id": "s"});
        let record = EscalationRecord::from_value(&value).expect("minimal record");
        assert_eq!(record.status, STATUS_OPEN);
        assert!(record.thread_ref.is_empty());
        assert!(EscalationRecord::from_value(&json!([])).is_err());
        assert!(EscalationRecord::from_value(&json!({"colony_id": "c"})).is_err());
    }

    #[test]
    fn home_resolution_fallback_never_panics() {
        let home = global_home();
        assert!(!home.root.as_os_str().is_empty());
        let _ = std::fs::metadata(global_home().configuration_file());
    }
}
