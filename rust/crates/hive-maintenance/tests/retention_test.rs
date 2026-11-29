//! Retention-engine parity tests (tier 1 boundaries, safety gates, tier 2,
//! tier 3, junk detection, batching and CLI pure logic).

mod common;

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::Path;

use common::*;
use hive_maintenance::retention::{
    DeleteDisposer, DryRunDisposer, Manifest, PruneAgedDirOptions, SafetyContext,
    acquire_session_lock, assert_safe_target, batch_chunks, deep_clean_worker,
    extract_worker_summary, find_junk_entries, find_orphan_spillovers, iter_legacy_queen_sessions,
    iter_worker_sessions, parse_session_dir_ts, prune_aged_dir, prune_queen_session,
    release_session_lock, rewrite_events_jsonl, tier1_file_ts,
};
use hive_maintenance::{RetentionConfig, cli};
use serde_json::json;

// ---------------------------------------------------------------------------
// Tier 1
// ---------------------------------------------------------------------------

#[test]
fn tier1_filename_timestamp_parsers() {
    // Parity: core/tests/test_janitor_tier1.py::test_tier1_filename_ts_parsers
    assert!(tier1_file_ts("20260515_131452.jsonl").is_some());
    assert!(tier1_file_ts("20260429T002854_346307_queen.md").is_some());
    let epoch = tier1_file_ts("browser_snapshot_1783031564665_tab2.txt").unwrap();
    assert!((epoch - 1_783_031_564.665).abs() < 1.0);
    assert!(tier1_file_ts("random-name.log").is_none());
    assert!(tier1_file_ts("20261340_000000.jsonl").is_none());
}

#[test]
fn parse_session_dir_ts_reads_only_session_names() {
    // Parity: core/tests/test_janitor_safety.py::test_parse_session_dir_ts
    let ts = parse_session_dir_ts("session_20260101_120000_deadbeef").unwrap();
    assert!(ts > 0.0);
    assert!(parse_session_dir_ts("not_a_session").is_none());
    assert!(parse_session_dir_ts("session_20260101_120000").is_none());
}

#[test]
fn prune_aged_dir_deletes_old_keeps_new_and_newest() {
    // Parity: core/tests/test_janitor_tier1.py::test_prune_aged_dir_deletes_old_keeps_new_and_newest
    let (_dir, home) = test_home();
    let dir = home.root.join("event_logs");
    let old_a = write_aged(&dir.join(log_name(30.0)), "x".repeat(100), 30.0);
    let old_b = write_aged(&dir.join(log_name(20.0)), "y".repeat(50), 20.0);
    let fresh = write_aged(&dir.join(log_name(1.0)), "z", 1.0);

    let mut manifest = Manifest::default();
    let report = prune_aged_dir(PruneAgedDirOptions {
        dir: dir.clone(),
        target: "event_logs".to_string(),
        max_age_days: 7.0,
        disposer: &DeleteDisposer::new(home.root.clone()),
        manifest: &mut manifest,
        keep_newest: 1,
        process_start_ts: None,
        now: Some(now()),
        pace: None,
    });
    assert!(!old_a.exists(), "old_a should be deleted");
    assert!(!old_b.exists(), "old_b should be deleted");
    assert!(fresh.exists(), "fresh should survive");
    assert_eq!(report.files, 2);
    assert_eq!(report.bytes_freed, 150);
    assert_eq!(manifest.items.len(), 2);
    assert!(manifest.items.iter().all(|item| item.outcome == "done"));
}

#[test]
fn prune_aged_dir_keep_newest_survives_even_if_old() {
    // Parity: core/tests/test_janitor_tier1.py::test_prune_aged_dir_keep_newest_survives_even_if_old
    let (_dir, home) = test_home();
    let only = write_aged(
        &home.root.join("event_logs").join(log_name(90.0)),
        "x",
        90.0,
    );
    let mut manifest = Manifest::default();
    prune_aged_dir(PruneAgedDirOptions {
        dir: home.root.join("event_logs"),
        target: "event_logs".to_string(),
        max_age_days: 7.0,
        disposer: &DeleteDisposer::new(home.root.clone()),
        manifest: &mut manifest,
        keep_newest: 1,
        process_start_ts: None,
        now: Some(now()),
        pace: None,
    });
    assert!(only.exists(), "the newest file per dir is never deleted");
}

#[test]
fn prune_aged_dir_skips_files_written_since_process_start() {
    // Parity: core/tests/test_janitor_tier1.py::test_prune_aged_dir_skips_files_written_since_process_start
    let (_dir, home) = test_home();
    let dir = home.root.join("event_logs");
    // Held-open file: old *name* but freshly written mtime.
    let held_open = write_file(&dir.join(log_name(60.0)), "live");
    let decoy = write_aged(&dir.join(log_name(59.0)), "old", 59.0);

    let mut manifest = Manifest::default();
    prune_aged_dir(PruneAgedDirOptions {
        dir,
        target: "event_logs".to_string(),
        max_age_days: 7.0,
        disposer: &DeleteDisposer::new(home.root.clone()),
        manifest: &mut manifest,
        keep_newest: 0,
        process_start_ts: Some(now() - 3600.0),
        now: Some(now()),
        pace: None,
    });
    assert!(held_open.exists(), "held-open file should survive");
    assert!(!decoy.exists(), "decoy should be deleted");
}

#[test]
fn prune_aged_dir_mtime_fallback_and_non_ascii_names() {
    // Parity: core/tests/test_janitor_tier1.py::test_prune_aged_dir_mtime_fallback_for_unparseable_names
    let (_dir, home) = test_home();
    let dir = home.root.join("logs");
    let rotated_old = write_aged(&dir.join("sentinel.log.3"), "aaa", 45.0);
    let rotated_new = write_aged(&dir.join("sentinel.log.1"), "bbb", 2.0);
    let live = write_aged(&dir.join("sentinel.log"), "ccc", 0.0);
    let non_ascii_old = write_aged(&dir.join("日志_旧.log"), "ddd", 45.0);
    let non_ascii_new = write_aged(&dir.join("日志_新.log"), "eee", 0.0);

    let mut manifest = Manifest::default();
    prune_aged_dir(PruneAgedDirOptions {
        dir,
        target: "logs".to_string(),
        max_age_days: 30.0,
        disposer: &DeleteDisposer::new(home.root.clone()),
        manifest: &mut manifest,
        keep_newest: 2,
        process_start_ts: None,
        now: Some(now()),
        pace: None,
    });
    assert!(!rotated_old.exists(), "rotated_old should be deleted");
    assert!(
        !non_ascii_old.exists(),
        "non-ASCII old file should be deleted"
    );
    assert!(rotated_new.exists());
    assert!(live.exists());
    assert!(non_ascii_new.exists());
}

#[test]
fn prune_aged_dir_honours_retention_days_boundary() {
    let (_dir, home) = test_home();
    let dir = home.root.join("tool-artifacts");
    let older = write_aged(&dir.join("artifact_old_1783031564665.txt"), "old", 8.0);
    let younger = write_aged(&dir.join("artifact_new_1783031564666.txt"), "new", 6.0);
    let mut manifest = Manifest::default();
    let report = prune_aged_dir(PruneAgedDirOptions {
        dir,
        target: "tool-artifacts".to_string(),
        max_age_days: 7.0,
        disposer: &DeleteDisposer::new(home.root.clone()),
        manifest: &mut manifest,
        keep_newest: 0,
        process_start_ts: None,
        now: Some(now()),
        pace: None,
    });
    assert!(!older.exists());
    assert!(younger.exists());
    assert_eq!(report.files, 1);
}

#[test]
fn prune_aged_dir_dry_run_reports_without_deleting() {
    // Parity: core/tests/test_janitor_tier1.py::test_prune_aged_dir_dry_run_reports_without_deleting
    let (_dir, home) = test_home();
    let dir = home.root.join("compaction_log");
    let old = write_aged(
        &dir.join("20250101T000000_000001_queen.md"),
        "m".repeat(64),
        200.0,
    );
    let mut manifest = Manifest::default();
    let report = prune_aged_dir(PruneAgedDirOptions {
        dir,
        target: "compaction_log".to_string(),
        max_age_days: 7.0,
        disposer: &DryRunDisposer,
        manifest: &mut manifest,
        keep_newest: 0,
        process_start_ts: None,
        now: Some(now()),
        pace: None,
    });
    assert!(old.exists(), "dry run must not delete");
    assert_eq!(report.bytes_freed, 64);
    assert_eq!(manifest.items.len(), 1);
    assert_eq!(manifest.items[0].outcome, "candidate");
    assert_eq!(manifest.items[0].bytes, 64);
}

#[test]
fn prune_aged_dir_missing_dir_is_noop() {
    // Parity: core/tests/test_janitor_tier1.py::test_prune_aged_dir_missing_dir_is_noop
    let (_dir, home) = test_home();
    let mut manifest = Manifest::default();
    let report = prune_aged_dir(PruneAgedDirOptions {
        dir: home.root.join("does_not_exist"),
        target: "event_logs".to_string(),
        max_age_days: 7.0,
        disposer: &DeleteDisposer::new(home.root.clone()),
        manifest: &mut manifest,
        keep_newest: 0,
        process_start_ts: None,
        now: None,
        pace: None,
    });
    assert_eq!(report.files, 0);
    assert_eq!(report.bytes_freed, 0);
}

// ---------------------------------------------------------------------------
// Safety
// ---------------------------------------------------------------------------

#[test]
fn assert_safe_target_refuses_protected_and_escaping_paths() {
    // Parity: core/tests/test_janitor_safety.py::test_assert_safe_target_refuses_protected_and_escaping_paths
    let (_dir, home) = test_home();
    for name in ["memories", "credentials", "secrets", "charts"] {
        assert!(
            assert_safe_target(&home.root, &home.root.join(name).join("x.md")).is_err(),
            "{name} must be refused"
        );
    }
    assert!(assert_safe_target(&home.root, Path::new("/etc/passwd")).is_err());
    assert!(assert_safe_target(&home.root, &home.root.join("..").join("elsewhere")).is_err());
    assert!(assert_safe_target(&home.root, &home.root.join("event_logs").join("x.jsonl")).is_ok());
}

#[cfg(unix)]
#[test]
fn assert_safe_target_refuses_symlink_escape_but_allows_inside() {
    let (_dir, home) = test_home();
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), home.root.join("escape")).unwrap();
    assert!(
        assert_safe_target(&home.root, &home.root.join("escape").join("x.txt")).is_err(),
        "a symlink that resolves outside HIVE_HOME is refused"
    );
    fs::create_dir_all(home.root.join("event_logs")).unwrap();
    std::os::unix::fs::symlink(home.root.join("event_logs"), home.root.join("inside_link"))
        .unwrap();
    assert!(
        assert_safe_target(&home.root, &home.root.join("inside_link").join("x.jsonl")).is_ok(),
        "a symlink that stays inside HIVE_HOME is allowed"
    );
}

#[test]
fn active_grace_blocks_a_young_session_even_with_zero_day_retention() {
    let (_dir, home) = test_home();
    let sdir = home
        .root
        .join("queens")
        .join("q")
        .join("sessions")
        .join("session_20250101_000000_deadbeef");
    fs::create_dir_all(&sdir).unwrap();
    write_aged(&sdir.join("events.jsonl"), "{}", 1.0);
    age_tree(&sdir, 1.0);

    let cfg = test_cfg();
    let grace = SafetyContext::new(HashSet::new(), HashSet::new(), 48.0 * 3600.0, now());
    let (ok, reason) = grace.is_safe_to_prune(&sdir, 0.0, false);
    assert!(!ok, "48h active grace must block a 1-day-old session");
    assert!(reason.contains("active"));

    let no_grace = SafetyContext::new(
        HashSet::new(),
        HashSet::new(),
        cfg.active_grace_hours as f64 * 3600.0,
        now(),
    );
    let (ok, _) = no_grace.is_safe_to_prune(&sdir, 0.0, false);
    assert!(ok, "without grace the same session is old enough");
}

#[test]
fn partials_require_double_the_idle_window() {
    let (_dir, home) = test_home();
    let sdir = home
        .root
        .join("queens")
        .join("q")
        .join("sessions")
        .join("session_20250101_000000_deadbeef");
    fs::create_dir_all(sdir.join("conversations").join("partials")).unwrap();
    write_aged(&sdir.join("events.jsonl"), "{}", 15.0);
    write_aged(
        &sdir
            .join("conversations")
            .join("partials")
            .join("turn.json"),
        "{}",
        15.0,
    );
    age_tree(&sdir, 15.0);
    let safety = SafetyContext::new(HashSet::new(), HashSet::new(), 0.0, now());

    let (ok, reason) = safety.is_safe_to_prune(&sdir, 10.0, false);
    assert!(!ok, "in-flight partials demand 2x the gate");
    assert!(reason.contains("partials"));

    let (ok, _) = safety.is_safe_to_prune(&sdir, 7.0, false);
    assert!(ok, "past 2x the gate the partials no longer block");
}

#[test]
fn fresh_janitor_lock_blocks_but_ignored_lock_does_not_mask_liveness() {
    let (_dir, home) = test_home();
    let sid = "session_20250101_070000_beadbead";
    let sdir = home
        .root
        .join("queens")
        .join("qx")
        .join("sessions")
        .join(sid);
    fs::create_dir_all(&sdir).unwrap();
    write_aged(&sdir.join("events.jsonl"), "{}", 60.0);
    age_tree(&sdir, 60.0);
    write_file(&sdir.join(".janitor.lock"), "{\"pid\": 1}");

    let mut protected = HashSet::new();
    protected.insert(sid.to_string());
    // Parity: core/tests/test_janitor_review_fixes.py::test_own_lock_does_not_mask_liveness_recheck
    let safety = SafetyContext::new(protected, HashSet::new(), 0.0, now());
    let (ok, reason) = safety.is_safe_to_prune(&sdir, 30.0, true);
    assert!(!ok);
    assert!(
        reason.contains("live"),
        "liveness evaluated under our own lock"
    );

    let unlocked = SafetyContext::new(HashSet::new(), HashSet::new(), 0.0, now());
    let (ok, reason) = unlocked.is_safe_to_prune(&sdir, 30.0, false);
    assert!(!ok);
    assert!(reason.contains("janitor holds"));
}

#[test]
fn session_lock_is_exclusive_and_released() {
    let (_dir, home) = test_home();
    let sdir = home
        .root
        .join("queens")
        .join("q")
        .join("sessions")
        .join("s");
    fs::create_dir_all(&sdir).unwrap();
    assert!(acquire_session_lock(&sdir, now()));
    assert!(!acquire_session_lock(&sdir, now()), "O_EXCL must refuse");
    release_session_lock(&sdir);
    assert!(!sdir.join(".janitor.lock").exists());
    assert!(acquire_session_lock(&sdir, now()));
}

// ---------------------------------------------------------------------------
// Tier 2
// ---------------------------------------------------------------------------

#[test]
fn deep_clean_writes_tombstone_then_removes_transcript() {
    let (_dir, home) = test_home();
    let wid = "session_20250101_120000_deadbeef";
    let wdir = build_worker(&home, "c1", wid, 30.0);
    let (status, summary) = extract_worker_summary(&wdir);
    assert_eq!(status, "completed");
    assert_eq!(summary, "final summary of the work");

    let mut manifest = Manifest::default();
    let report = deep_clean_worker(
        &home.root,
        "c1",
        wid,
        &wdir,
        &DeleteDisposer::new(home.root.clone()),
        &mut manifest,
    );
    assert!(!wdir.join("conversations").exists());
    assert!(!wdir.join("data").exists());
    assert!(!wdir.join("os").exists());
    assert!(wdir.join("meta.json").exists());
    assert!(wdir.join("tasks.json").exists());
    let tombstone: serde_json::Value =
        serde_json::from_slice(&fs::read(wdir.join("result.json")).unwrap()).unwrap();
    assert_eq!(tombstone["status"], "completed");
    assert_eq!(tombstone["summary"], "final summary of the work");
    assert_eq!(tombstone["_janitor"]["source"], "worker_parts");
    assert!(report.bytes_freed > 0);
    assert!(report.files >= 3);
}

#[test]
fn crash_resume_keeps_existing_tombstone() {
    // Parity: core/tests/test_janitor_worker_deepclean.py::test_crash_resume_converges
    let (_dir, home) = test_home();
    let wid = "session_20250101_120000_deadbeef";
    let wdir = build_worker(&home, "c1", wid, 30.0);
    let tombstone = json!({"status": "completed", "summary": "s", "_janitor": {"pruned_at": "x"}});
    write_json(&wdir.join("result.json"), &tombstone);
    age_tree(&wdir, 30.0);
    let before = fs::read(wdir.join("result.json")).unwrap();

    let mut manifest = Manifest::default();
    let report = deep_clean_worker(
        &home.root,
        "c1",
        wid,
        &wdir,
        &DeleteDisposer::new(home.root.clone()),
        &mut manifest,
    );
    assert!(!wdir.join("conversations").exists());
    assert!(!wdir.join("data").exists());
    assert_eq!(fs::read(wdir.join("result.json")).unwrap(), before);
    assert!(report.bytes_freed > 0);
}

#[test]
fn deep_clean_already_cleaned_is_a_noop() {
    let (_dir, home) = test_home();
    let wid = "session_20250101_120000_deadbeef";
    let wdir = build_worker(&home, "c1", wid, 30.0);
    let mut manifest = Manifest::default();
    deep_clean_worker(
        &home.root,
        "c1",
        wid,
        &wdir,
        &DeleteDisposer::new(home.root.clone()),
        &mut manifest,
    );
    let mut second = Manifest::default();
    let report = deep_clean_worker(
        &home.root,
        "c1",
        wid,
        &wdir,
        &DeleteDisposer::new(home.root.clone()),
        &mut second,
    );
    assert_eq!(report.files, 0);
    assert_eq!(report.bytes_freed, 0);
    assert!(second.items.is_empty());
}

#[test]
fn iter_worker_sessions_skips_trash_and_tilde_dirs() {
    let (_dir, home) = test_home();
    let wid = "session_20250101_120000_deadbeef";
    build_worker(&home, "c1", wid, 30.0);
    fs::create_dir_all(home.root.join("colonies/c1/workers/old~")).unwrap();
    fs::create_dir_all(home.root.join("colonies/c1/workers/w.jtrash-123")).unwrap();
    let sessions = iter_worker_sessions(&home.root);
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].0, "c1");
    assert_eq!(sessions[0].1, wid);
}

// ---------------------------------------------------------------------------
// Tier 3
// ---------------------------------------------------------------------------

#[test]
fn orphan_detection_protects_all_reference_formats() {
    // Parity: core/tests/test_janitor_queen_hygiene.py::test_orphan_detection_protects_all_reference_formats
    let (_dir, home) = test_home();
    let sid = "session_20250101_090000_cafecafe";
    let sdir = build_queen_session(&home, "q1", sid, 60.0);
    let orphans = find_orphan_spillovers(&sdir, 30.0, now());
    let names: Vec<String> = orphans
        .iter()
        .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["browser_snapshot_7.txt".to_string()]);
}

#[test]
fn orphan_detection_handles_non_ascii_spillovers() {
    let (_dir, home) = test_home();
    let sid = "session_20250101_090000_cafecafe";
    let sdir = build_queen_session(&home, "q1", sid, 60.0);
    let non_ascii = write_aged(&sdir.join("data").join("中文_旧.txt"), "orphan", 60.0);
    let orphans = find_orphan_spillovers(&sdir, 30.0, now());
    assert!(orphans.contains(&non_ascii));
    // A referenced non-ASCII name is protected too.
    write_json(
        &sdir
            .join("conversations")
            .join("parts")
            .join("0000000009.json"),
        &json!({"seq": 9, "role": "tool", "content": "see 中文_旧.txt"}),
    );
    let orphans = find_orphan_spillovers(&sdir, 30.0, now());
    assert!(!orphans.contains(&non_ascii));
}

#[test]
fn orphan_scan_protects_tool_call_arguments() {
    // Parity: core/tests/test_janitor_review_fixes.py::test_orphan_scan_protects_current_header_after_prune_placeholder
    let (_dir, home) = test_home();
    let sid = "session_20250101_070000_beadbead";
    let sdir = build_queen_session(&home, "qx", sid, 60.0);
    let data_dir = sdir.join("data");
    let greppable = write_aged(&data_dir.join("greppable_7.txt"), "big", 60.0);
    write_json(
        &sdir
            .join("conversations")
            .join("parts")
            .join("0000000004.json"),
        &json!({
            "seq": 4,
            "role": "assistant",
            "content": "",
            "tool_calls": [{
                "id": "call_1",
                "function": {
                    "name": "terminal_exec",
                    "arguments": format!("{{\"command\": \"grep -n foo {}\"}}", greppable.display()),
                },
            }],
        }),
    );
    let orphans = find_orphan_spillovers(&sdir, 30.0, now());
    assert!(
        !orphans.contains(&greppable),
        "tool arguments count as references"
    );
}

#[test]
fn orphan_scan_fails_closed_when_a_part_is_unreadable() {
    // Parity: core/tests/test_janitor_review_fixes.py::test_orphan_scan_fails_closed_on_read_error
    let (_dir, home) = test_home();
    let sid = "session_20250101_070000_beadbead";
    let sdir = build_queen_session(&home, "qx", sid, 60.0);
    let part = sdir
        .join("conversations")
        .join("parts")
        .join("0000000001.json");
    fs::remove_file(&part).unwrap();
    fs::create_dir_all(&part).unwrap(); // read fails (IsADirectory)
    assert!(
        find_orphan_spillovers(&sdir, 30.0, now()).is_empty(),
        "unreadable corpus must treat everything as referenced"
    );
}

#[test]
fn rewrite_events_strips_telemetry_and_legacy_full_request() {
    // Parity: core/tests/test_janitor_queen_hygiene.py::test_rewrite_strips_legacy_full_request_from_kept_lines
    let (_dir, home) = test_home();
    let sid = "session_20250101_090000_cafecafe";
    let sdir = build_queen_session(&home, "q1", sid, 60.0);
    let events = sdir.join("events.jsonl");
    let mut lines = fs::read_to_string(&events).unwrap();
    lines.push_str(&event_line(
        "llm_turn_complete",
        json!({"iteration": 1, "full_request": {"messages": ["x".repeat(3000)]}}),
    ));
    lines.push('\n');
    fs::write(&events, lines).unwrap();
    age_tree(&sdir, 60.0);

    let mut manifest = Manifest::default();
    let saved = rewrite_events_jsonl(
        &events,
        10,
        &DeleteDisposer::new(home.root.clone()),
        &mut manifest,
    );
    assert!(saved > 0);
    let kept = fs::read_to_string(&events).unwrap();
    assert!(!kept.contains("full_request"));
    assert!(!kept.contains("context_usage_updated"));
    assert!(kept.contains("llm_turn_complete"));
    assert!(
        kept.contains("THIS IS NOT JSON {"),
        "corrupt lines preserved"
    );
    assert_eq!(manifest.items[0].outcome, "done");
}

#[test]
fn rewrite_skips_small_files_and_low_savings() {
    // Parity: core/tests/test_janitor_queen_hygiene.py::test_rewrite_skips_small_files_and_low_savings
    let (_dir, home) = test_home();
    let sid = "session_20250101_090000_cafecafe";
    let sdir = build_queen_session(&home, "q1", sid, 60.0);
    let events = sdir.join("events.jsonl");
    let original = fs::read(&events).unwrap();
    let mut manifest = Manifest::default();
    assert_eq!(
        rewrite_events_jsonl(
            &events,
            1_000_000_000,
            &DeleteDisposer::new(home.root.clone()),
            &mut manifest
        ),
        0
    );
    assert_eq!(
        fs::read(&events).unwrap(),
        original,
        "below min_bytes untouched"
    );

    let mut big: Vec<String> = (0..10)
        .map(|_| event_line("tool_call_completed", json!({"result": "k".repeat(5000)})))
        .collect();
    big.push(event_line("context_usage_updated", json!({"usage_pct": 1})));
    fs::write(&events, big.join("\n") + "\n").unwrap();
    let before = fs::read(&events).unwrap();
    assert_eq!(
        rewrite_events_jsonl(
            &events,
            10,
            &DeleteDisposer::new(home.root.clone()),
            &mut manifest
        ),
        0
    );
    assert_eq!(
        fs::read(&events).unwrap(),
        before,
        "low-savings rewrite is skipped"
    );
}

#[test]
fn rewrite_dry_run_reports_without_touching() {
    let (_dir, home) = test_home();
    let sid = "session_20250101_090000_cafecafe";
    let sdir = build_queen_session(&home, "q1", sid, 60.0);
    let events = sdir.join("events.jsonl");
    let before = fs::read(&events).unwrap();
    let mut manifest = Manifest::default();
    let saved = rewrite_events_jsonl(&events, 10, &DryRunDisposer, &mut manifest);
    assert!(saved > 0);
    assert_eq!(fs::read(&events).unwrap(), before);
    assert_eq!(manifest.items[0].outcome, "candidate");
}

#[test]
fn refresher_blocks_mid_run_resume_and_releases_lock() {
    // Parity: core/tests/test_janitor_review_fixes.py::test_refresher_blocks_mid_run_resume
    let (_dir, home) = test_home();
    let sid = "session_20250101_070000_beadbead";
    let sdir = build_queen_session(&home, "qx", sid, 60.0);
    let events = sdir.join("events.jsonl");
    let before = fs::read(&events).unwrap();
    let cfg = test_cfg();
    let protected_sid = sid.to_string();
    let mut safety = SafetyContext::new(HashSet::new(), HashSet::new(), 0.0, now());
    safety.refresher = Some(Box::new(move || {
        let mut protected = HashSet::new();
        protected.insert(protected_sid.clone());
        (protected, HashSet::new())
    }));
    let mut manifest = Manifest::default();
    let report = prune_queen_session(
        &home.root,
        &sdir,
        &cfg,
        &mut safety,
        &DeleteDisposer::new(home.root.clone()),
        &mut manifest,
    );
    assert_eq!(
        fs::read(&events).unwrap(),
        before,
        "resumed session not rewritten"
    );
    assert_eq!(report.skipped, 1);
    assert!(!sdir.join(".janitor.lock").exists());
}

#[test]
fn prune_queen_session_end_to_end_hygiene() {
    // Parity: core/tests/test_janitor_queen_hygiene.py::test_queen_hygiene_end_to_end
    let (_dir, home) = test_home();
    let sid = "session_20250101_090000_cafecafe";
    let sdir = build_queen_session(&home, "q1", sid, 60.0);
    let mut cfg = test_cfg();
    cfg.queen_hygiene_days = 30;
    cfg.events_rewrite_min_bytes = 10;
    let mut safety = SafetyContext::for_offline(&cfg, now());
    let mut manifest = Manifest::default();
    let report = prune_queen_session(
        &home.root,
        &sdir,
        &cfg,
        &mut safety,
        &DeleteDisposer::new(home.root.clone()),
        &mut manifest,
    );
    let data_dir = sdir.join("data");
    assert!(!data_dir.join("browser_snapshot_7.txt").exists());
    for keep in [
        "terminal_exec_15.txt",
        "web_scrape_3.txt",
        "output_report.json",
        "conversation_1.md",
    ] {
        assert!(data_dir.join(keep).exists(), "{keep} must survive");
    }
    assert!(data_dir.join("attachments").join("upload.pdf").exists());

    let types: Vec<String> = fs::read_to_string(sdir.join("events.jsonl"))
        .unwrap()
        .lines()
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line)
                .ok()
                .and_then(|value| {
                    value
                        .get("type")
                        .and_then(|t| t.as_str())
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "<corrupt>".to_string())
        })
        .collect();
    assert_eq!(
        types,
        vec![
            "tool_call_started",
            "tool_call_completed",
            "<corrupt>",
            "client_output_delta"
        ]
    );
    assert!(!sdir.join(".janitor.lock").exists());
    assert!(sdir.join(".pruned.json").exists());
    assert!(report.bytes_freed > 0);
    let index = home.root.join(".message_index");
    for tree in ["events", "data"] {
        assert!(
            !index
                .join(tree)
                .join("queens")
                .join("q1")
                .join(sid)
                .exists()
        );
    }
    assert!(
        !index
            .join("meta")
            .join("queens")
            .join("q1")
            .join(sid)
            .join("cursor.json")
            .exists()
    );
}

// ---------------------------------------------------------------------------
// Junk / batching / CLI
// ---------------------------------------------------------------------------

#[test]
fn junk_threshold_is_inclusive_and_protected_entries_are_skipped() {
    let (_dir, home) = test_home();
    let below = write_file(&home.root.join("tiny.bin"), vec![b'x'; 9]);
    let at_floor = write_file(&home.root.join("floor.bin"), vec![b'x'; 10]);
    write_file(&home.root.join("memories").join("fact.md"), vec![b'x'; 100]);
    let junk = find_junk_entries(&home.root, 10);
    let names: Vec<String> = junk
        .iter()
        .map(|(path, _)| path.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["floor.bin".to_string()]);
    assert!(below.exists());
    assert!(at_floor.exists());
    assert!(junk[0].1 >= 10);
}

#[test]
fn batch_chunks_preserve_order_and_cover_everything() {
    let items: Vec<i32> = (0..5).collect();
    let batches = batch_chunks(&items, 2);
    assert_eq!(batches.len(), 3);
    assert_eq!(batches[0], &[0, 1]);
    assert_eq!(batches[1], &[2, 3]);
    assert_eq!(batches[2], &[4]);
    assert_eq!(batch_chunks(&items, 0).len(), 1);
    assert_eq!(batch_chunks(&items, -1).len(), 1);
    assert!(batch_chunks::<i32>(&[], 2).is_empty());
    let flat: Vec<i32> = batches.into_iter().flatten().copied().collect();
    assert_eq!(flat, items);
}

#[test]
fn legacy_session_iterator_reads_only_transcript_dirs() {
    let (_dir, home) = test_home();
    let session = home
        .root
        .join("agents/queens/q1/sessions/session_20250101_000000_deadbeef");
    fs::create_dir_all(session.join("conversations").join("parts")).unwrap();
    fs::create_dir_all(home.root.join("agents/x_rapid_replier")).unwrap();
    let found = iter_legacy_queen_sessions(&home.root);
    assert_eq!(found, vec![session]);
}

#[test]
fn cli_tiers_and_human_bytes_match_upstream() {
    assert_eq!(
        cli::parse_tiers("1,2,3").unwrap(),
        BTreeSet::from([1, 2, 3])
    );
    assert_eq!(cli::parse_tiers(" 2, 3 ").unwrap(), BTreeSet::from([2, 3]));
    assert!(cli::parse_tiers("").unwrap().is_empty());
    assert_eq!(
        cli::parse_tiers("x").unwrap_err(),
        "invalid --tiers value: \"x\""
    );
    assert_eq!(
        cli::parse_tiers("4").unwrap_err(),
        "invalid --tiers value: \"4\" (allowed: 1,2,3)"
    );
    assert!(cli::parse_tiers("1__0").is_err());
    assert!(cli::parse_tiers("1_0").is_err(), "10 is out of range");

    assert_eq!(cli::human_bytes(0), "0B");
    assert_eq!(cli::human_bytes(150), "150B");
    assert_eq!(cli::human_bytes(1536), "1.5KB");
    assert_eq!(cli::human_bytes(1024 * 1024), "1.0MB");
    assert_eq!(cli::human_bytes(1024_i64.pow(4)), "1.0TB");
}

#[test]
fn default_config_windows_match_upstream() {
    // Parity: framework/config.py::RetentionConfig defaults.
    let cfg = RetentionConfig::default();
    assert!(cfg.enabled);
    assert_eq!(cfg.mode, "archive");
    assert_eq!(cfg.event_logs_days, 7);
    assert_eq!(cfg.llm_logs_days, 7);
    assert_eq!(cfg.compaction_log_days, 7);
    assert_eq!(cfg.tool_artifacts_days, 14);
    assert_eq!(cfg.rotated_logs_days, 30);
    assert_eq!(cfg.worker_deep_clean_days, 14);
    assert_eq!(cfg.queen_hygiene_days, 30);
    assert_eq!(cfg.events_rewrite_min_bytes, 1_000_000);
    assert_eq!(cfg.active_grace_hours, 48);
    assert_eq!(cfg.batch_size, 200);
    assert_eq!(cfg.junk_min_bytes, 50_000_000);
}
