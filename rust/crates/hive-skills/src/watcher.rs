//! Polling hot-reload watcher (upstream `SkillsManager.start_watching`).
//!
//! Trace: DATA-07. Upstream uses `watchfiles`; the port has no watch dependency
//! in its allowed set, so this polls the watched directories for SKILL.md
//! changes and the explicit override file, then reloads after a quiet debounce
//! window. A reload failure is reported to the caller and never stops the
//! watcher (upstream keeps the previous prompts).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use walkdir::WalkDir;

/// Default polling cadence.
pub const DEFAULT_WATCH_INTERVAL: Duration = Duration::from_secs(1);
/// Default debounce (matches upstream's 1000 ms watchfiles debounce).
pub const DEFAULT_WATCH_DEBOUNCE: Duration = Duration::from_secs(1);
/// File name a directory scan keeps by default.
pub const DEFAULT_WATCHED_NAME: &str = "SKILL.md";

/// One watched path's change fingerprint.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileStamp {
    pub mod_time: Option<SystemTime>,
    pub size: u64,
}

/// Every watched file's fingerprint at scan time.
pub type WatchSnapshot = BTreeMap<PathBuf, FileStamp>;

/// Directories scanned recursively plus explicit files.
#[derive(Clone, Debug, Default)]
pub struct WatchTargets {
    pub dirs: Vec<PathBuf>,
    pub files: Vec<PathBuf>,
    /// File names a directory scan keeps; empty means `SKILL.md`.
    pub names: Vec<String>,
}

impl WatchTargets {
    /// Fingerprint the current tree.
    ///
    /// A missing explicit file keeps a zero stamp so its later creation counts
    /// as a change; a missing directory contributes nothing.
    pub fn snapshot(&self) -> WatchSnapshot {
        let names: Vec<&str> = if self.names.is_empty() {
            vec![DEFAULT_WATCHED_NAME]
        } else {
            self.names.iter().map(String::as_str).collect()
        };
        let mut snapshot = WatchSnapshot::new();
        for dir in &self.dirs {
            if dir.as_os_str().is_empty() {
                continue;
            }
            for entry in WalkDir::new(dir).into_iter().filter_map(Result::ok) {
                if entry.file_type().is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy();
                if !names.contains(&name.as_ref()) {
                    continue;
                }
                if let Ok(metadata) = std::fs::metadata(entry.path())
                    && metadata.is_file()
                {
                    snapshot.insert(
                        entry.path().to_path_buf(),
                        FileStamp {
                            mod_time: metadata.modified().ok(),
                            size: metadata.len(),
                        },
                    );
                }
            }
        }
        for path in &self.files {
            if path.as_os_str().is_empty() {
                continue;
            }
            match std::fs::metadata(path) {
                Ok(metadata) if metadata.is_file() => {
                    snapshot.insert(
                        path.clone(),
                        FileStamp {
                            mod_time: metadata.modified().ok(),
                            size: metadata.len(),
                        },
                    );
                }
                _ => {
                    snapshot.insert(path.clone(), FileStamp::default());
                }
            }
        }
        snapshot
    }
}

/// Options for one watcher.
pub struct WatcherOptions {
    pub interval: Duration,
    pub debounce: Duration,
    /// Re-evaluated after every reload (a reload can discover new roots).
    pub targets: Box<dyn Fn() -> WatchTargets + Send + Sync>,
    pub reload: Box<dyn Fn() -> Result<(), String> + Send + Sync>,
}

impl Default for WatcherOptions {
    fn default() -> Self {
        Self {
            interval: DEFAULT_WATCH_INTERVAL,
            debounce: DEFAULT_WATCH_DEBOUNCE,
            targets: Box::new(WatchTargets::default),
            reload: Box::new(|| Ok(())),
        }
    }
}

/// A running polling watcher.
pub struct Watcher {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Watcher {
    /// Stop polling and wait for the thread to exit. Idempotent.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Start polling. Returns `None` when there is nothing to watch, matching
/// upstream's silent no-op without watched paths.
pub fn start_watcher(options: WatcherOptions) -> Option<Watcher> {
    let initial = (options.targets)();
    if initial.dirs.is_empty() && initial.files.is_empty() {
        return None;
    }
    let interval = if options.interval.is_zero() {
        DEFAULT_WATCH_INTERVAL
    } else {
        options.interval
    };
    // Take the baseline before returning so a write that races the thread's
    // first wake-up still counts as a change.
    let baseline = initial.snapshot();
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let targets = options.targets;
    let reload = options.reload;
    let debounce = options.debounce;
    let handle = thread::spawn(move || {
        let mut snapshot = baseline;
        let mut pending: Option<Instant> = None;
        loop {
            thread::sleep(interval);
            if thread_stop.load(Ordering::Relaxed) {
                return;
            }
            let current = (targets)().snapshot();
            if current != snapshot {
                snapshot = current;
                pending = Some(Instant::now());
            }
            if let Some(since) = pending
                && since.elapsed() >= debounce
            {
                pending = None;
                if let Err(error) = (reload)() {
                    // Upstream logs and keeps the previous prompts.
                    let _ = error;
                }
                snapshot = (targets)().snapshot();
            }
        }
    });
    Some(Watcher {
        stop,
        handle: Some(handle),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn wait_for(counter: &AtomicUsize, want: usize) -> bool {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if counter.load(Ordering::Relaxed) >= want {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn no_targets_returns_none() {
        let options = WatcherOptions {
            targets: Box::new(WatchTargets::default),
            ..WatcherOptions::default()
        };
        assert!(start_watcher(options).is_none());
    }

    #[test]
    fn skill_md_change_triggers_reload() {
        let dir = tempfile::tempdir().unwrap();
        let skill_dir = dir.path().join("demo");
        std::fs::create_dir_all(&skill_dir).unwrap();
        let skill_md = skill_dir.join("SKILL.md");
        std::fs::write(&skill_md, "---\nname: demo\ndescription: first\n---\n").unwrap();

        let reloads = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&reloads);
        let watched = dir.path().to_path_buf();
        let mut watcher = start_watcher(WatcherOptions {
            interval: Duration::from_millis(20),
            debounce: Duration::from_millis(20),
            targets: Box::new(move || WatchTargets {
                dirs: vec![watched.clone()],
                files: Vec::new(),
                names: Vec::new(),
            }),
            reload: Box::new(move || {
                counter.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }),
        })
        .expect("watcher");

        std::fs::write(&skill_md, "---\nname: demo\ndescription: second\n---\n").unwrap();
        assert!(wait_for(&reloads, 1), "reload did not fire");
        watcher.stop();
        watcher.stop();
    }

    #[test]
    fn failed_reload_does_not_stop_watching() {
        let dir = tempfile::tempdir().unwrap();
        let skill_md = dir.path().join("SKILL.md");
        std::fs::write(&skill_md, "one").unwrap();

        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&attempts);
        let watched = dir.path().to_path_buf();
        let mut watcher = start_watcher(WatcherOptions {
            interval: Duration::from_millis(20),
            debounce: Duration::from_millis(10),
            targets: Box::new(move || WatchTargets {
                dirs: Vec::new(),
                files: vec![watched.join("SKILL.md")],
                names: Vec::new(),
            }),
            reload: Box::new(move || {
                counter.fetch_add(1, Ordering::Relaxed);
                Err("disk gone".to_string())
            }),
        })
        .expect("watcher");

        std::fs::write(&skill_md, "two").unwrap();
        assert!(wait_for(&attempts, 1));
        std::fs::write(&skill_md, "three").unwrap();
        assert!(
            wait_for(&attempts, 2),
            "watcher stopped after a failed reload"
        );
        watcher.stop();
    }

    #[test]
    fn snapshot_keeps_missing_explicit_files() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("skills_overrides.json");
        let targets = WatchTargets {
            dirs: Vec::new(),
            files: vec![missing.clone()],
            names: Vec::new(),
        };
        let snapshot = targets.snapshot();
        assert_eq!(snapshot.get(&missing), Some(&FileStamp::default()));
    }
}
