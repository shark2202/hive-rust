//! Retention policy engine: what the janitor may touch, and how.
//!
//! Trace: RT-15. Parity: `framework/maintenance/retention.py`; reference
//! `go_hive/go-hive/internal/maintenance/retention.go`.
//!
//! Three tiers, all manual-trigger:
//!
//! - Tier 1: age out debug stores (`event_logs/`, `llm_logs/`,
//!   `compaction_log/`, `tool-artifacts/`, rotated `logs/`). Plain delete.
//! - Tier 2: deep-clean finished colony workers — write a `result.json`
//!   tombstone, then delete `conversations/` + `data/` and stray files while
//!   keeping `meta.json`/`tasks.json` so the workers UI keeps rendering.
//! - Tier 3: cold queen session hygiene — delete spillover `data/*.txt` files
//!   referenced by no live message, then rewrite `events.jsonl` dropping
//!   `context_usage_updated` telemetry (and legacy `full_request` payloads).
//!
//! Safety: a session that is live in a `SessionManager` is hard-blocked and
//! every directory must pass an age gate computed from the newest on-disk
//! activity signal (never the bare directory mtime). Disposal targets are
//! resolved and must stay under `HIVE_HOME` outside the `KEEP_ALWAYS` set.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{Local, NaiveDateTime, TimeZone};
use serde_json::{Map, Value, json};
use walkdir::WalkDir;

use crate::{MaintenanceError, MaintenanceResult};

/// Top-level `HIVE_HOME` entries the janitor must never touch, ever.
pub const KEEP_ALWAYS: &[&str] = &[
    "memories",
    "charts",
    "credentials",
    "secrets",
    "mcp_registry",
    "configuration.json",
    "runtime_id",
    "sentinel_secret",
    "desktop",
    "skills",
    "workspace",
    "sessions",
    "archive",
    "maintenance",
];

/// Top-level entries the janitor knows about (junk = outside both sets).
pub const KNOWN_ENTRIES: &[&str] = &[
    "queens",
    "colonies",
    "agents",
    "event_logs",
    "llm_logs",
    "compaction_log",
    "tool-artifacts",
    "failed_requests",
    "logs",
    ".message_index",
    ".janitor",
];

pub const JANITOR_LOCK_NAME: &str = ".janitor.lock";
pub const SESSION_LOCK_TTL_S: f64 = 3600.0;
pub const COMPACTION_STALE_S: f64 = 1800.0;
pub const EVENTS_TMP_SUFFIX: &str = ".janitor-tmp";

/// Worker session-root files that survive a deep-clean.
pub const WORKER_KEEP_FILES: &[&str] = &["meta.json", "tasks.json", "result.json"];

pub const TOMBSTONE_SUMMARY_CAP: usize = 1000;

/// Wall-clock seconds as `f64` (Python `time.time()` shape).
pub fn wall_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn metadata_mtime_secs(meta: &fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// Python `Path.stat().st_mtime`, with an `OSError` reading as `0.0`.
pub fn safe_stat_mtime(path: &Path) -> f64 {
    fs::metadata(path)
        .map(|meta| metadata_mtime_secs(&meta))
        .unwrap_or(0.0)
}

fn all_digits(bytes: &[u8]) -> bool {
    !bytes.is_empty() && bytes.iter().all(u8::is_ascii_digit)
}

fn local_stamp_to_secs(date: &str, time: &str) -> Option<f64> {
    let naive = NaiveDateTime::parse_from_str(&format!("{date}{time}"), "%Y%m%d%H%M%S").ok()?;
    match Local.from_local_datetime(&naive) {
        chrono::LocalResult::Single(dt) | chrono::LocalResult::Ambiguous(dt, _) => {
            Some(dt.timestamp() as f64 + dt.timestamp_subsec_nanos() as f64 / 1e9)
        }
        chrono::LocalResult::None => None,
    }
}

/// Timestamp embedded in a `session_YYYYMMDD_HHMMSS_hex` directory name.
///
/// Parity: `retention.py::parse_session_dir_ts`.
pub fn parse_session_dir_ts(name: &str) -> Option<f64> {
    let bytes = name.as_bytes();
    if bytes.len() < 24
        || !bytes.starts_with(b"session_")
        || !all_digits(&bytes[8..16])
        || bytes[16] != b'_'
        || !all_digits(&bytes[17..23])
        || bytes[23] != b'_'
    {
        return None;
    }
    let date = std::str::from_utf8(&bytes[8..16]).ok()?;
    let time = std::str::from_utf8(&bytes[17..23]).ok()?;
    local_stamp_to_secs(date, time)
}

/// Timestamp from a tier-1 filename; `None` when unparseable.
///
/// Parity: `retention.py::_tier1_file_ts` (log `YYYYMMDD_HHMMSS.jsonl`,
/// compaction `YYYYMMDDTHHMMSS_<ms>`, tool-artifact epoch milliseconds).
pub fn tier1_file_ts(name: &str) -> Option<f64> {
    let bytes = name.as_bytes();
    // event_logs / llm_logs: 20260515_131452.jsonl
    if let Some(stem) = name.strip_suffix(".jsonl")
        && stem.len() == 15
        && stem.is_char_boundary(15)
    {
        let stem = stem.as_bytes();
        if all_digits(&stem[0..8])
            && stem[8] == b'_'
            && all_digits(&stem[9..15])
            && let (Ok(date), Ok(time)) = (
                std::str::from_utf8(&stem[0..8]),
                std::str::from_utf8(&stem[9..15]),
            )
        {
            return local_stamp_to_secs(date, time);
        }
    }
    // compaction_log: 20260429T002854_346307_queen.md
    if bytes.len() > 16
        && all_digits(&bytes[0..8])
        && bytes[8] == b'T'
        && all_digits(&bytes[9..15])
        && bytes[15] == b'_'
        && bytes[16..].first().is_some_and(u8::is_ascii_digit)
    {
        let date = std::str::from_utf8(&bytes[0..8]).ok()?;
        let time = std::str::from_utf8(&bytes[9..15]).ok()?;
        return local_stamp_to_secs(date, time);
    }
    // tool-artifacts: browser_snapshot_1783031564665_tab2.txt (epoch millis)
    if let Some(start) = epoch_ms_after_underscore(bytes)
        && let Ok(text) = std::str::from_utf8(&bytes[start..start + 13])
        && let Ok(ms) = text.parse::<i64>()
    {
        return Some(ms as f64 / 1000.0);
    }
    None
}

fn epoch_ms_after_underscore(bytes: &[u8]) -> Option<usize> {
    for (index, byte) in bytes.iter().enumerate() {
        if *byte != b'_' || index + 14 > bytes.len() {
            continue;
        }
        let digits = &bytes[index + 1..index + 14];
        let trailing = bytes.get(index + 14).copied();
        if all_digits(digits) && matches!(trailing, Some(b'_') | Some(b'.')) {
            return Some(index + 1);
        }
    }
    None
}

/// Read a JSON object; missing/corrupt/non-object reads as empty.
///
/// Parity: `retention.py::_read_json`.
pub fn read_json_object(path: &Path) -> Map<String, Value> {
    match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        },
        Err(_) => Map::new(),
    }
}

/// `(file_count, total_bytes)` for a tree; errors skip entries.
///
/// Parity: `retention.py::_dir_size`.
pub fn dir_size(path: &Path) -> (usize, i64) {
    let mut files = 0usize;
    let mut total = 0i64;
    for entry in WalkDir::new(path).follow_links(false).into_iter() {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_file() {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            files += 1;
            total += meta.len() as i64;
        }
    }
    (files, total)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Resolve symlinks on the longest existing prefix and rejoin the rest.
///
/// Parity: `retention.py::Path.resolve()` (strict=False); reference
/// `retention.go::resolveLongestExisting`.
pub fn resolve_longest_existing(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut existing = normalize_lexical(&absolute);
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if fs::symlink_metadata(&existing).is_ok() {
            break;
        }
        let Some(parent) = existing.parent() else {
            break;
        };
        if parent == existing {
            break;
        }
        if let Some(name) = existing.file_name() {
            tail.push(name.to_os_string());
        }
        existing = parent.to_path_buf();
    }
    let mut resolved = fs::canonicalize(&existing).unwrap_or(existing);
    for part in tail.into_iter().rev() {
        resolved.push(part);
    }
    resolved
}

/// Refuse to dispose anything outside `HIVE_HOME` or under `KEEP_ALWAYS`.
///
/// Parity: `retention.py::assert_safe_target` (the error strings are the
/// upstream text, R-011).
pub fn assert_safe_target(hive_home: &Path, path: &Path) -> MaintenanceResult<()> {
    let home_resolved = resolve_longest_existing(hive_home);
    let target = resolve_longest_existing(path);
    let Ok(relative) = target.strip_prefix(&home_resolved) else {
        return Err(MaintenanceError::Message(format!(
            "janitor target escapes HIVE_HOME: {}",
            path.display()
        )));
    };
    if let Some(Component::Normal(first)) = relative.components().next()
        && let Some(first) = first.to_str()
        && KEEP_ALWAYS.contains(&first)
    {
        return Err(MaintenanceError::Message(format!(
            "janitor refusing protected target: {}",
            path.display()
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Manifest / report
// ---------------------------------------------------------------------------

/// One manifest line: a candidate and what happened to it.
///
/// Parity: `retention.py::PruneItem`.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PruneItem {
    pub path: String,
    pub bytes: i64,
    pub tier: i32,
    pub target: String,
    pub action: String,
    pub reason: String,
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl PruneItem {
    pub fn new(
        path: impl Into<String>,
        bytes: i64,
        tier: i32,
        target: impl Into<String>,
        action: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            path: path.into(),
            bytes,
            tier,
            target: target.into(),
            action: action.into(),
            reason: reason.into(),
            outcome: "candidate".to_string(),
            error: None,
        }
    }

    /// Parity: `PruneItem.to_dict` (the `error` key appears only when set).
    pub fn to_dict(&self) -> Value {
        let mut map = Map::new();
        map.insert("path".to_string(), json!(self.path));
        map.insert("bytes".to_string(), json!(self.bytes));
        map.insert("tier".to_string(), json!(self.tier));
        map.insert("target".to_string(), json!(self.target));
        map.insert("action".to_string(), json!(self.action));
        map.insert("reason".to_string(), json!(self.reason));
        map.insert("outcome".to_string(), json!(self.outcome));
        if let Some(error) = &self.error
            && !error.is_empty()
        {
            map.insert("error".to_string(), json!(error));
        }
        Value::Object(map)
    }
}

/// Per-target counters.
///
/// Parity: `retention.py::TargetReport`.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TargetReport {
    pub name: String,
    pub tier: i32,
    pub files: usize,
    pub bytes_freed: i64,
    pub archived_files: usize,
    pub skipped: usize,
    pub errors: Vec<String>,
}

impl TargetReport {
    pub fn new(name: impl Into<String>, tier: i32) -> Self {
        Self {
            name: name.into(),
            tier,
            ..Self::default()
        }
    }

    /// Parity: `TargetReport.to_dict` (errors truncated to 20).
    pub fn to_dict(&self) -> Value {
        let errors: Vec<&String> = self.errors.iter().take(20).collect();
        json!({
            "name": self.name,
            "tier": self.tier,
            "files": self.files,
            "bytes_freed": self.bytes_freed,
            "archived_files": self.archived_files,
            "skipped": self.skipped,
            "errors": errors,
        })
    }
}

/// Collects `PruneItem`s across a run; `janitor` serializes them to JSONL.
///
/// Parity: `retention.py::Manifest`.
#[derive(Clone, Debug, Default)]
pub struct Manifest {
    pub items: Vec<PruneItem>,
}

impl Manifest {
    pub fn add(&mut self, item: PruneItem) {
        self.items.push(item);
    }
}

// ---------------------------------------------------------------------------
// Disposers
// ---------------------------------------------------------------------------

/// Remove or measure one file/tree.
///
/// Parity: `retention.py::Disposer` (plus optional `archives`/`close`).
pub trait Disposer {
    fn dry_run(&self) -> bool;
    fn archives(&self) -> bool {
        false
    }
    fn dispose_file(&self, path: &Path) -> MaintenanceResult<i64>;
    fn dispose_dir(&self, path: &Path) -> MaintenanceResult<(usize, i64)>;
    /// Archive-run directory, when this disposer archived anything.
    fn close(&self) -> Option<PathBuf> {
        None
    }
}

/// Measures what a real run would free without touching anything.
///
/// Parity: `retention.py::DryRunDisposer`.
#[derive(Clone, Copy, Debug, Default)]
pub struct DryRunDisposer;

impl Disposer for DryRunDisposer {
    fn dry_run(&self) -> bool {
        true
    }

    fn dispose_file(&self, path: &Path) -> MaintenanceResult<i64> {
        Ok(fs::metadata(path)
            .map(|meta| meta.len() as i64)
            .unwrap_or(0))
    }

    fn dispose_dir(&self, path: &Path) -> MaintenanceResult<(usize, i64)> {
        Ok(dir_size(path))
    }
}

/// Remove for real. Every target passes `assert_safe_target` first.
///
/// Parity: `retention.py::DeleteDisposer`.
#[derive(Clone, Debug)]
pub struct DeleteDisposer {
    pub hive_home: PathBuf,
}

impl DeleteDisposer {
    pub fn new(hive_home: impl Into<PathBuf>) -> Self {
        Self {
            hive_home: hive_home.into(),
        }
    }
}

impl Disposer for DeleteDisposer {
    fn dry_run(&self) -> bool {
        false
    }

    fn dispose_file(&self, path: &Path) -> MaintenanceResult<i64> {
        assert_safe_target(&self.hive_home, path)?;
        let size = fs::metadata(path)
            .map(|meta| meta.len() as i64)
            .unwrap_or(0);
        match fs::remove_file(path) {
            Ok(()) => Ok(size),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(size),
            Err(err) => Err(MaintenanceError::Io(err)),
        }
    }

    fn dispose_dir(&self, path: &Path) -> MaintenanceResult<(usize, i64)> {
        assert_safe_target(&self.hive_home, path)?;
        let (files, total) = dir_size(path);
        // Rename first so a crash mid-rmtree leaves an obviously-dead tree a
        // later run can sweep, instead of a half-valid session dir.
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let trash = path.with_file_name(format!("{name}.jtrash-{stamp}"));
        let trash = match fs::rename(path, &trash) {
            Ok(()) => trash,
            Err(_) => path.to_path_buf(), // cross-device or already gone
        };
        let _ = fs::remove_dir_all(&trash);
        Ok((files, total))
    }
}

// ---------------------------------------------------------------------------
// Safety context
// ---------------------------------------------------------------------------

type RefreshFn = Box<dyn Fn() -> (HashSet<String>, HashSet<PathBuf>) + Send + Sync>;

/// Everything needed to decide whether a session dir is touchable.
///
/// Parity: `retention.py::SafetyContext`.
pub struct SafetyContext {
    pub protected_session_ids: HashSet<String>,
    pub live_session_dirs: HashSet<PathBuf>,
    pub grace_seconds: f64,
    pub now: f64,
    /// CLI-offline runs cannot see in-process state.
    pub offline: bool,
    /// Fresh `(protected_ids, live_dirs)` snapshot used right before the
    /// destructive tier-3 step, so a session resumed mid-run is seen.
    pub refresher: Option<RefreshFn>,
}

impl SafetyContext {
    pub fn new(
        protected_session_ids: HashSet<String>,
        live_session_dirs: HashSet<PathBuf>,
        grace_seconds: f64,
        now: f64,
    ) -> Self {
        Self {
            protected_session_ids,
            live_session_dirs,
            grace_seconds,
            now,
            offline: false,
            refresher: None,
        }
    }

    /// Parity: `SafetyContext.for_offline`.
    pub fn for_offline(cfg: &crate::RetentionConfig, now: f64) -> Self {
        Self {
            protected_session_ids: HashSet::new(),
            live_session_dirs: HashSet::new(),
            grace_seconds: cfg.active_grace_hours as f64 * 3600.0,
            now,
            offline: true,
            refresher: None,
        }
    }

    pub fn now_seconds(&self) -> f64 {
        if self.now > 0.0 { self.now } else { wall_now() }
    }

    /// Parity: `SafetyContext.refresh` (a failed refresh keeps the snapshot).
    pub fn refresh(&mut self) {
        let Some(refresher) = &self.refresher else {
            return;
        };
        let (protected, live) = refresher();
        self.protected_session_ids = protected;
        self.live_session_dirs = live;
    }

    /// Newest activity signal for a session dir; can only err toward
    /// "more recent" (skipping), never toward premature pruning.
    ///
    /// Parity: `SafetyContext.last_activity`.
    pub fn last_activity(&self, session_dir: &Path) -> f64 {
        let mut candidates = Vec::with_capacity(5);
        let name = session_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        candidates.push(parse_session_dir_ts(&name).unwrap_or(0.0));
        let summary = read_json_object(&session_dir.join("summary.json"));
        if let Some(value) = summary.get("last_active_at").and_then(json_number) {
            candidates.push(value);
        }
        candidates.push(safe_stat_mtime(&session_dir.join("events.jsonl")));
        candidates.push(safe_stat_mtime(
            &session_dir.join("conversations").join("cursor.json"),
        ));
        candidates.push(safe_stat_mtime(
            &session_dir.join("conversations").join("parts"),
        ));
        candidates.into_iter().fold(0.0_f64, f64::max)
    }

    /// `(touchable, reason_if_not)` for one session dir.
    ///
    /// Parity: `SafetyContext.is_safe_to_prune`. `ignore_janitor_lock` is for
    /// the post-lock re-check, where our own lock must not mask liveness.
    pub fn is_safe_to_prune(
        &self,
        session_dir: &Path,
        min_age_days: f64,
        ignore_janitor_lock: bool,
    ) -> (bool, String) {
        let now = self.now_seconds();
        let sid = session_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if self.protected_session_ids.contains(&sid) {
            return (false, "live in SessionManager".to_string());
        }
        if self.live_session_dirs.contains(session_dir) {
            return (false, "dir belongs to a live session".to_string());
        }
        let status = read_json_object(&session_dir.join("compaction_status.json"));
        if status.get("status").and_then(Value::as_str) == Some("in_progress") {
            let started = status.get("started_at").and_then(parse_iso_ts);
            if started.is_none_or(|started| now - started < COMPACTION_STALE_S) {
                return (false, "fork-compaction in progress".to_string());
            }
            // A stale marker from a crashed compactor is not blocking.
        }
        if !ignore_janitor_lock
            && fresh_lock_exists(
                &session_dir.join(JANITOR_LOCK_NAME),
                now,
                SESSION_LOCK_TTL_S,
            )
        {
            return (false, "another janitor holds the session lock".to_string());
        }
        let age_gate = min_age_days * 86400.0;
        let idle = now - self.last_activity(session_dir);
        if idle < age_gate.max(self.grace_seconds) {
            return (false, format!("active {:.1}d ago (< gate)", idle / 86400.0));
        }
        let partials = session_dir.join("conversations").join("partials");
        let has_partials = fs::read_dir(&partials).is_ok_and(|mut iter| iter.next().is_some());
        if has_partials && idle < 2.0 * age_gate {
            // Crashed mid-turn: the in-flight checkpoint makes a resume
            // likelier, so demand double the idle window.
            return (false, "in-flight partials present (< 2x gate)".to_string());
        }
        (true, String::new())
    }
}

fn json_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// Python `datetime.fromisoformat(value).timestamp()`.
fn parse_iso_ts(value: &Value) -> Option<f64> {
    let text = value.as_str()?;
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(text) {
        return Some(dt.timestamp() as f64 + dt.timestamp_subsec_nanos() as f64 / 1e9);
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f%:z", "%Y-%m-%d %H:%M:%S%.f%:z"] {
        if let Ok(dt) = chrono::DateTime::parse_from_str(text, format) {
            return Some(dt.timestamp() as f64 + dt.timestamp_subsec_nanos() as f64 / 1e9);
        }
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(text, format) {
            return match Local.from_local_datetime(&naive) {
                chrono::LocalResult::Single(dt) | chrono::LocalResult::Ambiguous(dt, _) => {
                    Some(dt.timestamp() as f64 + dt.timestamp_subsec_nanos() as f64 / 1e9)
                }
                chrono::LocalResult::None => None,
            };
        }
    }
    None
}

/// Parity: `retention.py::_fresh_lock_exists`.
pub fn fresh_lock_exists(lock_path: &Path, now: f64, ttl: f64) -> bool {
    now - safe_stat_mtime(lock_path) < ttl
}

/// O_EXCL session lock; stale locks are broken.
///
/// Parity: `retention.py::acquire_session_lock`.
pub fn acquire_session_lock(session_dir: &Path, now: f64) -> bool {
    let lock_path = session_dir.join(JANITOR_LOCK_NAME);
    if fresh_lock_exists(&lock_path, now, SESSION_LOCK_TTL_S) {
        return false;
    }
    let _ = fs::remove_file(&lock_path);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o644);
    }
    let Ok(mut file) = options.open(&lock_path) else {
        return false;
    };
    let payload = json!({"pid": std::process::id(), "ts": now});
    if file.write_all(payload.to_string().as_bytes()).is_err() {
        return false;
    }
    true
}

/// Parity: `retention.py::release_session_lock`.
pub fn release_session_lock(session_dir: &Path) {
    let _ = fs::remove_file(session_dir.join(JANITOR_LOCK_NAME));
}

// ---------------------------------------------------------------------------
// Tier 1 — aged debug stores
// ---------------------------------------------------------------------------

/// Options for one flat debug-dir sweep.
pub struct PruneAgedDirOptions<'a> {
    pub dir: PathBuf,
    pub target: String,
    pub max_age_days: f64,
    pub disposer: &'a dyn Disposer,
    pub manifest: &'a mut Manifest,
    pub keep_newest: usize,
    pub process_start_ts: Option<f64>,
    pub now: Option<f64>,
    pub pace: Option<&'a dyn Fn()>,
}

/// Delete files in a flat debug dir older than the window.
///
/// Age comes from the filename timestamp with mtime fallback. Always keeps
/// the `keep_newest` most recent entries and anything modified since
/// `process_start_ts` (the runtime may hold one file per dir open).
///
/// Parity: `retention.py::prune_aged_dir`.
pub fn prune_aged_dir(options: PruneAgedDirOptions<'_>) -> TargetReport {
    let PruneAgedDirOptions {
        dir,
        target,
        max_age_days,
        disposer,
        manifest,
        keep_newest,
        process_start_ts,
        now,
        pace,
    } = options;
    let mut report = TargetReport::new(target.as_str(), 1);
    let now = now.unwrap_or_else(wall_now);
    if !dir.is_dir() {
        return report;
    }
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(_) => return report,
    };
    let mut items: Vec<(f64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        // Python `p.is_file()` follows symlinks; a symlink to a directory is
        // not a tier-1 file.
        if !fs::metadata(&path).is_ok_and(|meta| meta.is_file()) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let ts = tier1_file_ts(&name).unwrap_or_else(|| safe_stat_mtime(&path));
        items.push((ts, path));
    }
    // Python `entries.sort(reverse=True)` over `(ts, Path)`.
    items.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.1.cmp(&a.1))
    });
    let cutoff = now - max_age_days * 86400.0;
    for (index, (ts, path)) in items.into_iter().enumerate() {
        if index < keep_newest {
            continue;
        }
        let mtime = safe_stat_mtime(&path);
        if let Some(start) = process_start_ts
            && mtime >= start
        {
            continue; // possibly held open by the running server
        }
        if ts.max(mtime) >= cutoff {
            continue;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut item = PruneItem::new(
            path.display().to_string(),
            0,
            1,
            target.as_str(),
            "delete",
            format!("older than {}d", format_days(max_age_days)),
        );
        match disposer.dispose_file(&path) {
            Ok(bytes) => {
                item.bytes = bytes;
                item.outcome = if disposer.dry_run() {
                    "candidate"
                } else {
                    "done"
                }
                .to_string();
                report.files += 1;
                report.bytes_freed += bytes;
            }
            Err(err) if err.is_permission_denied() => {
                item.outcome = "skipped".to_string();
                item.error = Some("permission denied (open handle?)".to_string());
                report.skipped += 1;
            }
            Err(err) => {
                item.outcome = "error".to_string();
                item.error = Some(err.to_string());
                report.errors.push(format!("{name}: {err}"));
            }
        }
        manifest.add(item);
        if let Some(pace) = pace {
            pace();
        }
    }
    report
}

fn format_days(days: f64) -> String {
    // Python f"{days:g}" yields "7", "14", "1.5".
    format!("{days}")
}

// ---------------------------------------------------------------------------
// Tier 2 — finished-worker deep-clean
// ---------------------------------------------------------------------------

fn read_dir_sorted(path: &Path) -> Vec<fs::DirEntry> {
    let Ok(entries) = fs::read_dir(path) else {
        return Vec::new();
    };
    let mut entries: Vec<fs::DirEntry> = entries.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    entries
}

fn dir_names_sorted(path: &Path) -> Vec<String> {
    read_dir_sorted(path)
        .into_iter()
        .filter(|entry| entry.file_type().is_ok_and(|ft| ft.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect()
}

/// Yield `(colony_id, worker_id, worker_dir)` for every on-disk worker.
///
/// Parity: `retention.py::iter_worker_sessions` (sorted; skips `~` dirs and
/// `.jtrash-*` residue).
pub fn iter_worker_sessions(home_root: &Path) -> Vec<(String, String, PathBuf)> {
    let colonies_dir = home_root.join("colonies");
    if !colonies_dir.is_dir() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for colony in dir_names_sorted(&colonies_dir) {
        let workers_dir = colonies_dir.join(&colony).join("workers");
        if !workers_dir.is_dir() {
            continue;
        }
        for worker in dir_names_sorted(&workers_dir) {
            if worker.ends_with('~') || worker.contains(".jtrash-") {
                continue;
            }
            let wdir = workers_dir.join(&worker);
            out.push((colony.clone(), worker, wdir));
        }
    }
    out
}

/// `(status, summary)` from the worker's own parts — no queen-file scan.
///
/// Parity: `retention.py::_extract_worker_summary`.
pub fn extract_worker_summary(wdir: &Path) -> (String, String) {
    let parts_dir = wdir.join("conversations").join("parts");
    let mut files: Vec<String> = read_dir_sorted(&parts_dir)
        .into_iter()
        .filter(|entry| entry.file_type().is_ok_and(|ft| ft.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.ends_with(".json"))
        .collect();
    files.sort_by(|a, b| b.cmp(a));
    let mut last_role: Option<String> = None;
    for name in files {
        let data = read_json_object(&parts_dir.join(&name));
        if last_role.is_none()
            && let Some(role) = data.get("role").and_then(Value::as_str)
            && !role.is_empty()
        {
            last_role = Some(role.to_string());
        }
        if data.get("role").and_then(Value::as_str) == Some("assistant")
            && let Some(content) = data.get("content").and_then(Value::as_str)
        {
            let summary: String = content.trim().chars().take(TOMBSTONE_SUMMARY_CAP).collect();
            if !summary.is_empty() {
                let status = if last_role.as_deref() == Some("assistant") {
                    "completed"
                } else {
                    "unknown"
                };
                return (status.to_string(), summary);
            }
        }
    }
    ("unknown".to_string(), String::new())
}

fn glob_two_then(base: &Path, name: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for first in dir_names_sorted(base) {
        let first_dir = base.join(&first);
        for second in dir_names_sorted(&first_dir) {
            let candidate = first_dir.join(&second).join(name);
            if fs::symlink_metadata(&candidate).is_ok() {
                out.push(candidate);
            }
        }
    }
    out.sort();
    out
}

/// Remove `.message_index/{events,data,meta}/*/*/<session_id>` subtrees.
///
/// Parity: `retention.py::_delete_message_index_subtrees`.
pub fn delete_message_index_subtrees(
    home_root: &Path,
    session_id: &str,
    disposer: &dyn Disposer,
    manifest: &mut Manifest,
    tier: i32,
    target: &str,
) -> i64 {
    let index_root = home_root.join(".message_index");
    let mut freed = 0i64;
    for tree in ["events", "data", "meta"] {
        let base = index_root.join(tree);
        if !base.is_dir() {
            continue;
        }
        for sub in glob_two_then(&base, session_id) {
            let mut item = PruneItem::new(
                sub.display().to_string(),
                0,
                tier,
                target,
                "delete",
                "message index copy of pruned session",
            );
            match disposer.dispose_dir(&sub) {
                Ok((_, bytes)) => {
                    item.bytes = bytes;
                    item.outcome = if disposer.dry_run() {
                        "candidate"
                    } else {
                        "done"
                    }
                    .to_string();
                    freed += bytes;
                }
                Err(err) => {
                    item.outcome = "error".to_string();
                    item.error = Some(err.to_string());
                }
            }
            manifest.add(item);
        }
    }
    freed
}

fn local_iso_seconds() -> String {
    Local::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
}

/// Archive/delete a finished worker's transcript, leaving a tombstone.
///
/// The tombstone is written before any deletion so `resume_worker` refuses
/// the worker from that point on and a rerun after a crash simply finishes
/// the deletions.
///
/// Parity: `retention.py::deep_clean_worker`.
///
/// Parity-exempt: upstream lets a tombstone write error escape `run_once`;
/// this port records it in the target report (same as the Go reference) so
/// one unwritable worker cannot abort the whole pass.
pub fn deep_clean_worker(
    home_root: &Path,
    colony_id: &str,
    worker_id: &str,
    wdir: &Path,
    disposer: &dyn Disposer,
    manifest: &mut Manifest,
) -> TargetReport {
    let mut report = TargetReport::new("worker_deep_clean", 2);
    let result_path = wdir.join("result.json");

    let tombstone_exists = result_path.exists();
    let already_cleaned = tombstone_exists && !wdir.join("conversations").exists();
    if already_cleaned {
        return report;
    }

    if !tombstone_exists {
        let (status, summary) = extract_worker_summary(wdir);
        let source = if summary.is_empty() {
            "synthesized"
        } else {
            "worker_parts"
        };
        let tombstone = json!({
            "status": status,
            "summary": summary,
            "error": null,
            "tokens_used": 0,
            "duration_seconds": 0.0,
            "_janitor": {
                "pruned_at": local_iso_seconds(),
                "source": source,
            },
        });
        let outcome = if disposer.dry_run() {
            "candidate"
        } else {
            "done"
        };
        if !disposer.dry_run() {
            let data = match serde_json::to_vec(&tombstone) {
                Ok(data) => data,
                Err(err) => {
                    report
                        .errors
                        .push(format!("{worker_id}/result.json: {err}"));
                    Vec::new()
                }
            };
            if !data.is_empty()
                && let Err(err) =
                    hive_foundation::atomicfs::write_file(&result_path, &data, Some(0o600))
            {
                report
                    .errors
                    .push(format!("{worker_id}/result.json: {err}"));
            }
        }
        let mut item = PruneItem::new(
            result_path.display().to_string(),
            0,
            2,
            "worker_deep_clean",
            "tombstone",
            "preserve status/summary for workers UI",
        );
        item.outcome = outcome.to_string();
        manifest.add(item);
    }

    report.bytes_freed += delete_message_index_subtrees(
        home_root,
        worker_id,
        disposer,
        manifest,
        2,
        "worker_deep_clean",
    );

    let mut targets: Vec<PathBuf> = Vec::new();
    for sub in ["conversations", "data"] {
        let path = wdir.join(sub);
        if fs::symlink_metadata(&path).is_ok() {
            targets.push(path);
        }
    }
    for entry in read_dir_sorted(wdir) {
        let name = entry.file_name().to_string_lossy().into_owned();
        if fs::metadata(entry.path()).is_ok_and(|meta| meta.is_file())
            && !WORKER_KEEP_FILES.contains(&name.as_str())
        {
            targets.push(entry.path());
        }
    }

    let action = if disposer.archives() {
        "archive"
    } else {
        "delete"
    };
    for path in targets {
        let mut item = PruneItem::new(
            path.display().to_string(),
            0,
            2,
            "worker_deep_clean",
            action,
            format!("finished worker in colony {colony_id}"),
        );
        let outcome = if disposer.dry_run() {
            "candidate"
        } else {
            "done"
        };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if fs::metadata(&path).is_ok_and(|meta| meta.is_dir()) {
            match disposer.dispose_dir(&path) {
                Ok((files, bytes)) => {
                    item.bytes = bytes;
                    report.files += files;
                    report.bytes_freed += bytes;
                    item.outcome = outcome.to_string();
                }
                Err(err) => {
                    item.outcome = "error".to_string();
                    item.error = Some(err.to_string());
                    report.errors.push(format!("{worker_id}/{name}: {err}"));
                }
            }
        } else {
            match disposer.dispose_file(&path) {
                Ok(bytes) => {
                    item.bytes = bytes;
                    report.files += 1;
                    report.bytes_freed += bytes;
                    item.outcome = outcome.to_string();
                }
                Err(err) => {
                    item.outcome = "error".to_string();
                    item.error = Some(err.to_string());
                    report.errors.push(format!("{worker_id}/{name}: {err}"));
                }
            }
        }
        manifest.add(item);
    }
    report
}

// ---------------------------------------------------------------------------
// Tier 3 — cold queen session hygiene
// ---------------------------------------------------------------------------

fn session_dirs_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for owner in dir_names_sorted(dir) {
        let sessions_dir = dir.join(&owner).join("sessions");
        for name in dir_names_sorted(&sessions_dir) {
            if name.starts_with("session_") {
                out.push(sessions_dir.join(name));
            }
        }
    }
    out.sort();
    out
}

/// Every queen session dir: standalone queens and colony overseers.
///
/// Parity: `retention.py::iter_queen_sessions`.
pub fn iter_queen_sessions(home_root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let queens_dir = home_root.join("queens");
    if queens_dir.is_dir() {
        out.extend(session_dirs_under(&queens_dir));
    }
    let colonies_dir = home_root.join("colonies");
    if colonies_dir.is_dir() {
        for colony in dir_names_sorted(&colonies_dir) {
            let queens = colonies_dir.join(&colony).join("queens");
            out.extend(session_dirs_under(&queens));
        }
    }
    out
}

/// Queen session dirs under the pre-v3 `HIVE_HOME/agents/queens` tree.
///
/// Parity: `retention.py::iter_legacy_queen_sessions` (hygiene only; the
/// `agents/` tree itself is live and never deleted).
pub fn iter_legacy_queen_sessions(home_root: &Path) -> Vec<PathBuf> {
    let legacy = home_root.join("agents").join("queens");
    if !legacy.is_dir() {
        return Vec::new();
    }
    session_dirs_under(&legacy)
}

/// Concatenated text that may reference spillover files by path/name.
///
/// FAILS CLOSED: any read error returns `None`; a corpus missing one
/// unreadable part could misclassify a referenced spillover as an orphan.
///
/// Parity: `retention.py::_spillover_reference_corpus`.
pub fn spillover_reference_corpus(session_dir: &Path) -> Option<String> {
    let mut chunks: Vec<String> = Vec::new();
    let conv = session_dir.join("conversations");
    for sub in ["parts", "partials"] {
        let dir = conv.join(sub);
        if !dir.is_dir() {
            continue;
        }
        for entry in read_dir_sorted(&dir) {
            let name = entry.file_name().to_string_lossy().into_owned();
            // Python filters only by suffix; an unreadable `*.json` entry
            // (e.g. a directory) makes the whole corpus fail closed.
            if !name.ends_with(".json") {
                continue;
            }
            let bytes = fs::read(entry.path()).ok()?;
            chunks.push(String::from_utf8_lossy(&bytes).into_owned());
        }
    }
    let cursor = conv.join("cursor.json");
    if fs::symlink_metadata(&cursor).is_ok() {
        let bytes = fs::read(&cursor).ok()?;
        chunks.push(String::from_utf8_lossy(&bytes).into_owned());
    }
    Some(chunks.join("\n"))
}

/// Spillover files in `<session>/data/` referenced by no live message.
///
/// Parity: `retention.py::find_orphan_spillovers` (conservative: keeps any
/// file whose basename appears in the reference corpus).
pub fn find_orphan_spillovers(session_dir: &Path, min_age_days: f64, now: f64) -> Vec<PathBuf> {
    let data_dir = session_dir.join("data");
    if !data_dir.is_dir() {
        return Vec::new();
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    for entry in read_dir_sorted(&data_dir) {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !fs::metadata(entry.path()).is_ok_and(|meta| meta.is_file()) {
            continue;
        }
        if !(name.ends_with(".txt") || name.ends_with(".json")) {
            continue;
        }
        if name.starts_with("conversation_") {
            continue;
        }
        candidates.push(entry.path());
    }
    if candidates.is_empty() {
        return Vec::new();
    }
    let Some(corpus) = spillover_reference_corpus(session_dir) else {
        // Fail closed: unreadable corpus => treat everything as referenced.
        return Vec::new();
    };
    let cutoff = now - min_age_days * 86400.0;
    candidates
        .into_iter()
        .filter(|path| {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            !corpus.contains(&name) && safe_stat_mtime(path) < cutoff
        })
        .collect()
}

fn write_and_sync(path: &Path, body: &[u8]) -> std::io::Result<()> {
    let mut file = fs::File::create(path)?;
    file.write_all(body)?;
    file.sync_all()
}

fn replace_file(tmp: &Path, target: &Path) -> std::io::Result<()> {
    match fs::rename(tmp, target) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            // Windows cannot rename over an existing file.
            fs::remove_file(target)?;
            fs::rename(tmp, target)
        }
        Err(err) => Err(err),
    }
}

/// Strip telemetry events from a COLD session's `events.jsonl`.
///
/// Returns bytes saved (0 if skipped). Caller must hold the session lock.
///
/// Parity: `retention.py::rewrite_events_jsonl`.
pub fn rewrite_events_jsonl(
    events_path: &Path,
    min_bytes: i64,
    disposer: &dyn Disposer,
    manifest: &mut Manifest,
) -> i64 {
    rewrite_events_jsonl_with_types(
        events_path,
        min_bytes,
        disposer,
        manifest,
        &["context_usage_updated"],
    )
}

/// `rewrite_events_jsonl` with an explicit drop set.
pub fn rewrite_events_jsonl_with_types(
    events_path: &Path,
    min_bytes: i64,
    disposer: &dyn Disposer,
    manifest: &mut Manifest,
    drop_types: &[&str],
) -> i64 {
    let Ok(pre) = fs::metadata(events_path) else {
        return 0;
    };
    let pre_len = pre.len() as i64;
    if pre_len < min_bytes {
        return 0;
    }
    let pre_mtime = metadata_mtime_nanos(&pre);
    let Ok(data) = fs::read(events_path) else {
        return 0;
    };

    let mut kept: Vec<Vec<u8>> = Vec::new();
    let mut dropped_lines = 0usize;
    let mut stripped_fields = 0usize;
    for raw_line in data.split(|byte| *byte == b'\n') {
        let mut line = raw_line;
        if line.last() == Some(&b'\r') {
            line = &line[..line.len() - 1]; // Python text mode newline handling
        }
        if line.is_empty() {
            continue;
        }
        let Ok(text) = std::str::from_utf8(line) else {
            kept.push(line.to_vec());
            continue;
        };
        let Ok(mut value) = serde_json::from_str::<Value>(text) else {
            kept.push(line.to_vec());
            continue;
        };
        let Value::Object(ref mut object) = value else {
            kept.push(line.to_vec());
            continue;
        };
        if let Some(event_type) = object.get("type").and_then(Value::as_str)
            && drop_types.contains(&event_type)
        {
            dropped_lines += 1;
            continue;
        }
        let Some(Value::Object(data)) = object.get_mut("data") else {
            kept.push(line.to_vec());
            continue;
        };
        if data.remove("full_request").is_some() {
            stripped_fields += 1;
            match serde_json::to_vec(&value) {
                Ok(encoded) => kept.push(encoded),
                Err(_) => kept.push(line.to_vec()),
            }
        } else {
            kept.push(line.to_vec());
        }
    }

    if dropped_lines == 0 && stripped_fields == 0 {
        return 0;
    }

    let mut body: Vec<u8> = Vec::new();
    for (index, line) in kept.iter().enumerate() {
        if index > 0 {
            body.push(b'\n');
        }
        body.extend_from_slice(line);
    }
    if !kept.is_empty() {
        body.push(b'\n');
    }
    let saved = pre_len - body.len() as i64;
    if (saved as f64) < pre_len as f64 * 0.10 {
        return 0; // not worth an inode swap
    }

    let mut item = PruneItem::new(
        events_path.display().to_string(),
        saved,
        3,
        "events_rewrite",
        "rewrite",
        format!("drop {dropped_lines} telemetry events, strip {stripped_fields} full_request"),
    );
    if disposer.dry_run() {
        item.outcome = "candidate".to_string();
        manifest.add(item);
        return saved;
    }

    let mut tmp_name = events_path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    tmp_name.push(EVENTS_TMP_SUFFIX);
    let tmp = events_path.with_file_name(tmp_name);
    if let Err(err) = write_and_sync(&tmp, &body) {
        let _ = fs::remove_file(&tmp);
        item.outcome = "error".to_string();
        item.error = Some(err.to_string());
        manifest.add(item);
        return 0;
    }
    let Ok(post) = fs::metadata(events_path) else {
        let _ = fs::remove_file(&tmp);
        item.outcome = "skipped".to_string();
        item.error = Some("source changed during rewrite".to_string());
        manifest.add(item);
        return 0;
    };
    if post.len() as i64 != pre_len || metadata_mtime_nanos(&post) != pre_mtime {
        let _ = fs::remove_file(&tmp);
        item.outcome = "skipped".to_string();
        item.error = Some("source changed during rewrite".to_string());
        manifest.add(item);
        return 0;
    }
    if let Err(err) = replace_file(&tmp, events_path) {
        let _ = fs::remove_file(&tmp);
        item.outcome = "error".to_string();
        item.error = Some(err.to_string());
        manifest.add(item);
        return 0;
    }
    item.outcome = "done".to_string();
    manifest.add(item);
    saved
}

fn metadata_mtime_nanos(meta: &fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// Force the memory index to re-sync a rewritten session from scratch.
///
/// Parity: `retention.py::_reset_message_index_for_session`.
///
/// Parity-exempt: upstream takes the index's `flock` when `fcntl` exists and
/// resets lock-free otherwise (Windows); safe Rust has no flock without a
/// libc dependency, so this mirrors the Windows best-effort path.
pub fn reset_message_index_for_session(home_root: &Path, session_id: &str) {
    let index_root = home_root.join(".message_index");
    let meta_base = index_root.join("meta");
    if !meta_base.is_dir() {
        return;
    }
    for meta_dir in glob_two_then(&meta_base, session_id) {
        let Ok(relative) = meta_dir.strip_prefix(&meta_base) else {
            continue;
        };
        let parts: Vec<_> = relative.components().collect();
        if parts.len() < 2 {
            continue;
        }
        let scope = parts[0].as_os_str();
        let owner = parts[1].as_os_str();
        let lock_path = meta_dir.join(".lock");
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        if options.open(&lock_path).is_err() {
            continue;
        }
        for tree in ["events", "data"] {
            let sub = index_root
                .join(tree)
                .join(scope)
                .join(owner)
                .join(session_id);
            let _ = fs::remove_dir_all(&sub);
        }
        let _ = fs::remove_file(meta_dir.join("cursor.json"));
        let _ = fs::remove_file(meta_dir.join("data_map.json"));
    }
}

/// Tier-3 hygiene for one cold queen session (caller pre-checked age).
///
/// The orphan-spillover pass runs unlocked; the `events.jsonl` rewrite runs
/// under the session lock with a refreshed liveness re-check.
///
/// Parity: `retention.py::prune_queen_session`.
pub fn prune_queen_session(
    home_root: &Path,
    session_dir: &Path,
    cfg: &crate::RetentionConfig,
    safety: &mut SafetyContext,
    disposer: &dyn Disposer,
    manifest: &mut Manifest,
) -> TargetReport {
    let mut report = TargetReport::new("queen_hygiene", 3);
    let now = safety.now_seconds();
    let action = if disposer.archives() {
        "archive"
    } else {
        "delete"
    };

    for orphan in find_orphan_spillovers(session_dir, cfg.queen_hygiene_days as f64, now) {
        let mut item = PruneItem::new(
            orphan.display().to_string(),
            0,
            3,
            "orphan_spillover",
            action,
            "spillover unreferenced by any live message",
        );
        match disposer.dispose_file(&orphan) {
            Ok(bytes) => {
                item.bytes = bytes;
                item.outcome = if disposer.dry_run() {
                    "candidate"
                } else {
                    "done"
                }
                .to_string();
                report.files += 1;
                report.bytes_freed += bytes;
            }
            Err(err) => {
                item.outcome = "error".to_string();
                item.error = Some(err.to_string());
                let name = orphan
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                report.errors.push(format!("{name}: {err}"));
            }
        }
        manifest.add(item);
    }

    let events_path = session_dir.join("events.jsonl");
    if disposer.dry_run() {
        let saved = rewrite_events_jsonl(
            &events_path,
            cfg.events_rewrite_min_bytes,
            disposer,
            manifest,
        );
        if saved != 0 {
            report.bytes_freed += saved;
            report.files += 1;
        }
        return report;
    }

    if !acquire_session_lock(session_dir, now) {
        report.skipped += 1;
        return report;
    }
    // Re-check under the lock with a REFRESHED live set; our own lock is
    // excluded so the liveness/age clauses actually run.
    safety.refresh();
    let (ok, _reason) = safety.is_safe_to_prune(session_dir, cfg.queen_hygiene_days as f64, true);
    if !ok {
        report.skipped += 1;
        release_session_lock(session_dir);
        return report;
    }

    let saved = rewrite_events_jsonl(
        &events_path,
        cfg.events_rewrite_min_bytes,
        disposer,
        manifest,
    );
    if saved != 0 {
        report.bytes_freed += saved;
        report.files += 1;
        let session_id = session_dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        reset_message_index_for_session(home_root, &session_id);
    }

    if report.files != 0 || report.bytes_freed != 0 {
        let pruned = json!({
            "schema": 1,
            "pruned_at": now,
            "bytes_freed": report.bytes_freed,
        });
        if let Ok(data) = serde_json::to_vec(&pruned) {
            let _ = hive_foundation::atomicfs::write_file(
                &session_dir.join(".pruned.json"),
                &data,
                Some(0o600),
            );
        }
    }
    release_session_lock(session_dir);
    report
}

// ---------------------------------------------------------------------------
// One-time cleanups (CLI flags)
// ---------------------------------------------------------------------------

/// Remove crash residue from prior runs: `*.janitor-tmp`, `*.jtrash-*`.
///
/// Parity: `retention.py::sweep_janitor_leftovers` (only residue at least a
/// session-lock TTL old; fresh residue may belong to a live run).
pub fn sweep_janitor_leftovers(home_root: &Path, manifest: &mut Manifest) -> TargetReport {
    let mut report = TargetReport::new("leftover_sweep", 0);
    if !home_root.is_dir() {
        return report;
    }
    let now = wall_now();
    let mut matches: Vec<PathBuf> = WalkDir::new(home_root)
        .follow_links(false)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.path() != home_root)
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy();
            name.ends_with(EVENTS_TMP_SUFFIX) || name.contains(".jtrash-")
        })
        .map(|entry| entry.path().to_path_buf())
        .collect();
    matches.sort();
    for path in matches {
        if now - safe_stat_mtime(&path) < SESSION_LOCK_TTL_S {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let is_dir = meta.is_dir();
        let size = if is_dir {
            dir_size(&path).1
        } else {
            meta.len() as i64
        };
        if is_dir {
            let _ = fs::remove_dir_all(&path);
        } else {
            let _ = fs::remove_file(&path);
        }
        report.files += 1;
        report.bytes_freed += size;
        let mut item = PruneItem::new(
            path.display().to_string(),
            size,
            0,
            "leftover_sweep",
            "delete",
            "crash residue from prior janitor run",
        );
        item.outcome = "done".to_string();
        manifest.add(item);
    }
    report
}

/// Delete index subtrees whose source session no longer exists.
///
/// Parity: `retention.py::sweep_orphan_message_index`.
pub fn sweep_orphan_message_index(
    home_root: &Path,
    disposer: &dyn Disposer,
    manifest: &mut Manifest,
) -> TargetReport {
    let mut report = TargetReport::new("orphan_index_sweep", 0);
    let index_root = home_root.join(".message_index");
    let meta_base = index_root.join("meta");
    if !meta_base.is_dir() {
        return report;
    }
    let mut metas: Vec<PathBuf> = Vec::new();
    for scope in dir_names_sorted(&meta_base) {
        for owner in dir_names_sorted(&meta_base.join(&scope)) {
            for session in dir_names_sorted(&meta_base.join(&scope).join(&owner)) {
                metas.push(meta_base.join(&scope).join(&owner).join(&session));
            }
        }
    }
    metas.sort();
    for meta_dir in metas {
        let Ok(relative) = meta_dir.strip_prefix(&meta_base) else {
            continue;
        };
        let parts: Vec<_> = relative.components().collect();
        if parts.len() != 3 {
            continue;
        }
        let scope = parts[0].as_os_str().to_string_lossy().into_owned();
        let owner = parts[1].as_os_str().to_string_lossy().into_owned();
        let session = parts[2].as_os_str().to_string_lossy().into_owned();
        let source = match scope.as_str() {
            "queens" => home_root
                .join("agents")
                .join("queens")
                .join(&owner)
                .join("sessions")
                .join(&session)
                .join("events.jsonl"),
            "colonies" => home_root
                .join("colonies")
                .join(&owner)
                .join("sessions")
                .join(&session)
                .join("events.jsonl"),
            _ => continue,
        };
        if source.exists() {
            continue;
        }
        for tree in ["events", "data", "meta"] {
            let sub = index_root
                .join(tree)
                .join(&scope)
                .join(&owner)
                .join(&session);
            if !sub.exists() {
                continue;
            }
            let mut item = PruneItem::new(
                sub.display().to_string(),
                0,
                0,
                "orphan_index_sweep",
                "delete",
                format!("source session gone ({})", source.display()),
            );
            match disposer.dispose_dir(&sub) {
                Ok((_, bytes)) => {
                    item.bytes = bytes;
                    item.outcome = if disposer.dry_run() {
                        "candidate"
                    } else {
                        "done"
                    }
                    .to_string();
                    report.files += 1;
                    report.bytes_freed += bytes;
                }
                Err(err) => {
                    item.outcome = "error".to_string();
                    item.error = Some(err.to_string());
                    report.errors.push(format!("{}: {err}", sub.display()));
                }
            }
            manifest.add(item);
        }
    }
    report
}

/// Top-level `HIVE_HOME` entries outside the known layout, above a size floor.
///
/// Parity: `retention.py::find_junk_entries` (sorted by name).
pub fn find_junk_entries(home_root: &Path, min_bytes: i64) -> Vec<(PathBuf, i64)> {
    let mut out = Vec::new();
    if !home_root.is_dir() {
        return out;
    }
    for entry in read_dir_sorted(home_root) {
        let name = entry.file_name().to_string_lossy().into_owned();
        if KEEP_ALWAYS.contains(&name.as_str())
            || KNOWN_ENTRIES.contains(&name.as_str())
            || name.starts_with('.')
        {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        let size = if meta.is_file() {
            meta.len() as i64
        } else {
            dir_size(&path).1
        };
        if size >= min_bytes {
            out.push((path, size));
        }
    }
    out
}

/// Split a list into ordered batches. A non-positive size means "one batch".
///
/// Parity-exempt: `batch_size` is accepted by the upstream config but the
/// janitor never chunks; chunking preserves order and totals.
pub fn batch_chunks<T>(items: &[T], size: i64) -> Vec<&[T]> {
    if items.is_empty() {
        return Vec::new();
    }
    let size = if size <= 0 {
        items.len()
    } else {
        usize::try_from(size).unwrap_or(usize::MAX)
    };
    items.chunks(size.max(1)).collect()
}
