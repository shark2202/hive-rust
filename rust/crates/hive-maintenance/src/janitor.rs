//! Janitor run orchestration: global lock, tier sequencing, report + manifest.
//!
//! Trace: RT-15. Parity: `framework/maintenance/janitor.py`; reference
//! `go_hive/go-hive/internal/maintenance/janitor.go`.
//!
//! `run_once` is synchronous (pure filesystem work). The API route snapshots
//! the live-session [`SafetyContext`] on the event loop and dispatches here;
//! the CLI runs it directly. Dry-run is the default everywhere — callers pass
//! `execute = true` to delete anything.

use std::collections::{BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use chrono::{Local, TimeZone};
use serde_json::{Value, json};

use crate::archive::ArchiveDisposer;
use crate::retention::{
    DeleteDisposer, Disposer, DryRunDisposer, Manifest, PruneAgedDirOptions, PruneItem,
    SafetyContext, TargetReport, batch_chunks, deep_clean_worker, find_junk_entries,
    iter_legacy_queen_sessions, iter_queen_sessions, iter_worker_sessions, prune_aged_dir,
    prune_queen_session, read_json_object, resolve_longest_existing, sweep_janitor_leftovers,
    sweep_orphan_message_index, wall_now,
};
use crate::{MaintenanceResult, RetentionConfig};

/// A crashed run's global lock expires after two hours.
pub const GLOBAL_LOCK_TTL_S: f64 = 2.0 * 3600.0;
pub const REPORT_FILENAME: &str = "last_janitor_report.json";
pub const SERVER_MARKER_FILENAME: &str = "server.lock";

/// One janitor pass report.
///
/// Parity: `janitor.py::JanitorReport`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JanitorReport {
    pub started_at: f64,
    pub finished_at: f64,
    pub dry_run: bool,
    pub mode: String,
    pub tiers: Vec<i32>,
    pub targets: Vec<TargetReport>,
    pub manifest_path: String,
    pub archive_path: String,
    pub error: String,
}

impl JanitorReport {
    pub fn total_bytes(&self) -> i64 {
        self.targets.iter().map(|target| target.bytes_freed).sum()
    }

    pub fn total_files(&self) -> usize {
        self.targets.iter().map(|target| target.files).sum()
    }

    /// Parity: `JanitorReport.to_dict` (field order/values).
    pub fn to_dict(&self) -> Value {
        json!({
            "started_at": self.started_at,
            "finished_at": self.finished_at,
            "dry_run": self.dry_run,
            "mode": self.mode,
            "tiers": self.tiers,
            "total_bytes": self.total_bytes(),
            "total_files": self.total_files(),
            "targets": self.targets.iter().map(TargetReport::to_dict).collect::<Vec<_>>(),
            "manifest_path": self.manifest_path,
            "archive_path": self.archive_path,
            "error": self.error,
        })
    }
}

/// Which tiers/flags one pass should run.
///
/// Parity: `janitor.py::run_once` KEYWORD arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunOptions {
    pub tiers: BTreeSet<i32>,
    pub execute: bool,
    pub include_legacy: bool,
    pub include_junk: bool,
    pub process_start_ts: Option<u64>,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            tiers: BTreeSet::from([1, 2, 3]),
            execute: false,
            include_legacy: false,
            include_junk: false,
            process_start_ts: None,
        }
    }
}

/// `$HIVE_HOME/maintenance`.
pub fn maintenance_dir(home_root: &Path) -> PathBuf {
    home_root.join("maintenance")
}

/// `$HIVE_HOME/maintenance/server.lock`.
pub fn server_marker_path(home_root: &Path) -> PathBuf {
    maintenance_dir(home_root).join(SERVER_MARKER_FILENAME)
}

fn global_lock_path(home_root: &Path) -> PathBuf {
    maintenance_dir(home_root).join("janitor.lock")
}

fn report_path(home_root: &Path) -> PathBuf {
    maintenance_dir(home_root).join(REPORT_FILENAME)
}

/// Cross-platform liveness probe (no libc/unsafe needed).
///
/// Parity: `janitor.py::_pid_alive` (PermissionError counts as alive).
pub fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        // `ps -p <pid>` exits 0 only when the process exists; unlike `kill`
        // it does not need signal permission and does not care about auth.
        let output = Command::new("ps")
            .args(["-p", &pid.to_string(), "-o", "pid="])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        match output {
            Ok(output) => output.status.success() && !output.stdout.is_empty(),
            Err(_) => false,
        }
    }
    #[cfg(not(unix))]
    {
        let output = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        match output {
            Ok(output) => {
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains(&pid.to_string())
            }
            Err(_) => false,
        }
    }
}

/// Record that a live runtime owns this `HIVE_HOME` (written at startup).
///
/// Parity: `janitor.py::write_server_marker` (fail-soft caller).
pub fn write_server_marker(home_root: &Path, port: Option<u16>) -> MaintenanceResult<()> {
    let path = server_marker_path(home_root);
    let payload = json!({
        "pid": std::process::id(),
        "port": port,
        "started_at": wall_now(),
    });
    let data = serde_json::to_vec(&payload)?;
    hive_foundation::atomicfs::write_file(&path, &data, Some(0o600))?;
    Ok(())
}

/// Remove the marker only when this process wrote it.
///
/// Parity: `janitor.py::clear_server_marker`.
pub fn clear_server_marker(home_root: &Path) {
    let Ok(bytes) = fs::read(server_marker_path(home_root)) else {
        return;
    };
    let Ok(Value::Object(marker)) = serde_json::from_slice::<Value>(&bytes) else {
        return;
    };
    if marker.get("pid").and_then(Value::as_i64) == Some(i64::from(std::process::id())) {
        let _ = fs::remove_file(server_marker_path(home_root));
    }
}

/// True when the server marker names a still-running *other* process.
///
/// Parity: `janitor.py::live_server_owns_hive_home`.
pub fn live_server_owns_hive_home(home_root: &Path) -> bool {
    let Ok(bytes) = fs::read(server_marker_path(home_root)) else {
        return false;
    };
    let Ok(Value::Object(marker)) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    let Some(pid) = marker.get("pid").and_then(Value::as_i64) else {
        return false;
    };
    let Ok(pid) = u32::try_from(pid) else {
        return false;
    };
    pid != std::process::id() && pid_alive(pid)
}

/// Acquire the run-wide lock (stale locks are taken over).
///
/// Parity: `janitor.py::_acquire_global_lock`.
pub fn acquire_global_lock(home_root: &Path, now: f64) -> bool {
    let lock = global_lock_path(home_root);
    if let Some(parent) = lock.parent()
        && fs::create_dir_all(parent).is_err()
    {
        return false;
    }
    if now - crate::retention::safe_stat_mtime(&lock) < GLOBAL_LOCK_TTL_S {
        return false;
    }
    let _ = fs::remove_file(&lock);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o644);
    }
    let Ok(mut file) = options.open(&lock) else {
        return false;
    };
    let payload = json!({"pid": std::process::id(), "started_at": now});
    if file.write_all(payload.to_string().as_bytes()).is_err() {
        return false;
    }
    true
}

/// Parity: `janitor.py::_release_global_lock`.
pub fn release_global_lock(home_root: &Path) {
    let _ = fs::remove_file(global_lock_path(home_root));
}

/// Read the last saved report (`None` when absent or corrupt).
///
/// Parity: `janitor.py::load_last_report`.
pub fn load_last_report(home_root: &Path) -> Option<Value> {
    let bytes = fs::read(report_path(home_root)).ok()?;
    serde_json::from_slice::<Value>(&bytes).ok()
}

/// Write `last_janitor_report.json` atomically (0600).
///
/// Parity: `janitor.py::_save_report`.
pub fn save_report(home_root: &Path, report: &JanitorReport) -> MaintenanceResult<()> {
    let data = serde_json::to_vec_pretty(&report.to_dict())?;
    hive_foundation::atomicfs::write_file(&report_path(home_root), &data, Some(0o600))?;
    Ok(())
}

/// Serialize the run manifest to `maintenance/prune_manifest-<stamp>.jsonl`.
///
/// Parity: `janitor.py::_write_manifest` (a write failure yields `""`).
pub fn write_manifest(home_root: &Path, manifest: &Manifest, started_at: f64) -> String {
    let stamp = Local
        .timestamp_opt(started_at.trunc() as i64, 0)
        .single()
        .map(|dt| dt.format("%Y%m%d_%H%M%S").to_string())
        .unwrap_or_else(|| "19700101_000000".to_string());
    let path = maintenance_dir(home_root).join(format!("prune_manifest-{stamp}.jsonl"));
    let mut body: Vec<u8> = Vec::new();
    for item in &manifest.items {
        match serde_json::to_vec(&item.to_dict()) {
            Ok(line) => {
                body.extend_from_slice(&line);
                body.push(b'\n');
            }
            Err(_) => continue,
        }
    }
    match hive_foundation::atomicfs::write_file(&path, &body, Some(0o644)) {
        Ok(()) => path.display().to_string(),
        Err(_) => String::new(),
    }
}

/// Disposer for tiers 2/3 + one-time targets (tier 1 always plain-deletes).
///
/// Parity: `janitor.py::_build_disposer`.
pub fn build_disposer(
    home_root: &Path,
    cfg: &RetentionConfig,
    execute: bool,
) -> MaintenanceResult<Box<dyn Disposer>> {
    if !execute {
        return Ok(Box::new(DryRunDisposer));
    }
    if cfg.mode == "archive" {
        let archive_dir = if cfg.archive_dir.is_empty() {
            None
        } else {
            Some(cfg.archive_dir.as_str())
        };
        Ok(Box::new(ArchiveDisposer::new(home_root, archive_dir)?))
    } else {
        Ok(Box::new(DeleteDisposer::new(home_root)))
    }
}

fn sorted_tiers(tiers: &BTreeSet<i32>) -> Vec<i32> {
    tiers.iter().copied().collect()
}

/// One full janitor pass. Synchronous; safe to run in an executor.
///
/// `execute = false` (the default) is a pure measurement pass: nothing is
/// modified, and the manifest lists every candidate with the bytes a real run
/// would free.
///
/// Parity: `janitor.py::run_once`.
pub fn run_once(
    home_root: &Path,
    safety: &mut SafetyContext,
    cfg: &RetentionConfig,
    options: &RunOptions,
) -> JanitorReport {
    let mut report = JanitorReport {
        started_at: safety.now_seconds(),
        dry_run: !options.execute,
        mode: cfg.mode.clone(),
        tiers: sorted_tiers(&options.tiers),
        ..JanitorReport::default()
    };

    if !cfg.enabled {
        report.error = "retention disabled (kill switch)".to_string();
        report.finished_at = wall_now();
        return report;
    }

    // An offline SafetyContext has an empty protected set, so destructive
    // tiers must never run while a live server owns this HIVE_HOME.
    let destructive = options.tiers.contains(&2)
        || options.tiers.contains(&3)
        || options.include_legacy
        || options.include_junk;
    if options.execute && destructive && safety.offline && live_server_owns_hive_home(home_root) {
        report.error = "a live runtime owns this HIVE_HOME (maintenance/server.lock); run tiers 2/3 through POST /api/maintenance/janitor/run or stop the server".to_string();
        report.finished_at = wall_now();
        return report;
    }

    let mut manifest = Manifest::default();
    let tier1_disposer: Box<dyn Disposer> = if options.execute {
        Box::new(DeleteDisposer::new(home_root))
    } else {
        Box::new(DryRunDisposer)
    };

    // Built BEFORE the global lock: a failing archive-dir setup must not
    // leave a 2h lockout behind.
    let disposer = match build_disposer(home_root, cfg, options.execute) {
        Ok(disposer) => disposer,
        Err(err) => {
            report.error = format!("disposer setup failed: {err}");
            report.finished_at = wall_now();
            report.manifest_path = write_manifest(home_root, &manifest, report.started_at);
            let _ = save_report(home_root, &report);
            return report;
        }
    };

    if options.execute && !acquire_global_lock(home_root, report.started_at) {
        let _ = disposer.close();
        report.error = "another janitor run is in progress".to_string();
        report.finished_at = wall_now();
        return report;
    }

    let pace = || {
        if cfg.io_sleep_ms > 0 {
            std::thread::sleep(Duration::from_millis(cfg.io_sleep_ms as u64));
        }
    };

    if options.execute {
        report
            .targets
            .push(sweep_janitor_leftovers(home_root, &mut manifest));
    }

    if options.tiers.contains(&1) {
        let specs: [(&str, i64, usize); 5] = [
            ("event_logs", cfg.event_logs_days, 1),
            // keep_newest 1: an offline CLI run has no process_start_ts, so
            // this is the only protection for a dev's live opt-in logger.
            ("llm_logs", cfg.llm_logs_days, 1),
            ("compaction_log", cfg.compaction_log_days, 0),
            ("tool-artifacts", cfg.tool_artifacts_days, 0),
            ("logs", cfg.rotated_logs_days, 2),
        ];
        for (name, days, keep) in specs {
            report.targets.push(prune_aged_dir(PruneAgedDirOptions {
                dir: home_root.join(name),
                target: name.to_string(),
                max_age_days: days as f64,
                disposer: tier1_disposer.as_ref(),
                manifest: &mut manifest,
                keep_newest: keep,
                process_start_ts: options.process_start_ts.map(|secs| secs as f64),
                now: Some(report.started_at),
                pace: Some(&pace),
            }));
        }
    }

    if options.tiers.contains(&2) {
        let mut tier2 = TargetReport::new("worker_deep_clean", 2);
        let workers = iter_worker_sessions(home_root);
        for batch in batch_chunks(&workers, cfg.batch_size) {
            for (colony_id, worker_id, wdir) in batch {
                let (ok, _reason) =
                    safety.is_safe_to_prune(wdir, cfg.worker_deep_clean_days as f64, false);
                if !ok {
                    tier2.skipped += 1;
                    continue;
                }
                // A live spawning queen may still resume this worker.
                let meta = read_json_object(&wdir.join("meta.json"));
                if let Some(queen_session_id) = meta.get("queen_session_id").and_then(Value::as_str)
                    && safety.protected_session_ids.contains(queen_session_id)
                {
                    tier2.skipped += 1;
                    continue;
                }
                let sub = deep_clean_worker(
                    home_root,
                    colony_id,
                    worker_id,
                    wdir,
                    disposer.as_ref(),
                    &mut manifest,
                );
                tier2.files += sub.files;
                tier2.bytes_freed += sub.bytes_freed;
                tier2.errors.extend(sub.errors);
                pace();
            }
        }
        report.targets.push(tier2);
    }

    if options.tiers.contains(&3) || options.include_legacy {
        let mut tier3 = TargetReport::new("queen_hygiene", 3);
        // Dedupe by resolved path: in layouts where the queens dir is the
        // legacy tree the two iterators overlap.
        let mut session_dirs: Vec<PathBuf> = Vec::new();
        let mut seen: HashMap<PathBuf, usize> = HashMap::new();
        if options.tiers.contains(&3) {
            for dir in iter_queen_sessions(home_root) {
                let key = resolve_longest_existing(&dir);
                if let Some(&index) = seen.get(&key) {
                    session_dirs[index] = dir;
                } else {
                    seen.insert(key, session_dirs.len());
                    session_dirs.push(dir);
                }
            }
        }
        if options.include_legacy {
            for dir in iter_legacy_queen_sessions(home_root) {
                let key = resolve_longest_existing(&dir);
                if seen.contains_key(&key) {
                    continue;
                }
                seen.insert(key, session_dirs.len());
                session_dirs.push(dir);
            }
        }
        for batch in batch_chunks(&session_dirs, cfg.batch_size) {
            for session_dir in batch {
                let (ok, _reason) =
                    safety.is_safe_to_prune(session_dir, cfg.queen_hygiene_days as f64, false);
                if !ok {
                    tier3.skipped += 1;
                    continue;
                }
                let sub = prune_queen_session(
                    home_root,
                    session_dir,
                    cfg,
                    safety,
                    disposer.as_ref(),
                    &mut manifest,
                );
                tier3.files += sub.files;
                tier3.bytes_freed += sub.bytes_freed;
                tier3.skipped += sub.skipped;
                tier3.errors.extend(sub.errors);
                pace();
            }
        }
        report.targets.push(tier3);
    }

    if options.include_legacy {
        let legacy_disposer: Box<dyn Disposer> = if options.execute {
            Box::new(DeleteDisposer::new(home_root))
        } else {
            Box::new(DryRunDisposer)
        };
        report.targets.push(sweep_orphan_message_index(
            home_root,
            legacy_disposer.as_ref(),
            &mut manifest,
        ));
    }

    let mut junk_report = TargetReport::new("junk", 0);
    let junk_action = if disposer.archives() {
        "archive"
    } else {
        "delete"
    };
    for (path, size) in find_junk_entries(home_root, cfg.junk_min_bytes) {
        let mut item = PruneItem::new(
            path.display().to_string(),
            size,
            0,
            "junk",
            junk_action,
            "top-level entry outside known layout",
        );
        if options.include_junk && options.execute {
            let outcome: MaintenanceResult<i64> =
                if fs::metadata(&path).is_ok_and(|meta| meta.is_dir()) {
                    match disposer.dispose_dir(&path) {
                        Ok((files, freed)) => {
                            junk_report.files += files;
                            Ok(freed)
                        }
                        Err(err) => Err(err),
                    }
                } else {
                    match disposer.dispose_file(&path) {
                        Ok(freed) => {
                            junk_report.files += 1;
                            Ok(freed)
                        }
                        Err(err) => Err(err),
                    }
                };
            match outcome {
                Ok(freed) => {
                    junk_report.bytes_freed += freed;
                    item.outcome = "done".to_string();
                }
                Err(err) => {
                    item.outcome = "error".to_string();
                    item.error = Some(err.to_string());
                    junk_report
                        .errors
                        .push(format!("{}: {err}", path.display()));
                }
            }
        } else {
            item.outcome = "candidate".to_string();
            junk_report.skipped += 1;
        }
        manifest.add(item);
    }
    report.targets.push(junk_report);

    let archive_path = disposer.close();
    if let Some(path) = archive_path {
        report.archive_path = path.display().to_string();
    }
    if options.execute {
        release_global_lock(home_root);
    }

    report.finished_at = wall_now();
    report.manifest_path = write_manifest(home_root, &manifest, report.started_at);
    // Parity-exempt: upstream lets a report-write failure escape `run_once`;
    // this port returns the report with the failure recorded.
    if let Err(err) = save_report(home_root, &report)
        && report.error.is_empty()
    {
        report.error = err.to_string();
    }
    report
}
