//! Janitor orchestration, archive and one-time cleanup parity tests.

mod common;

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::Path;

use common::*;
use hive_maintenance::janitor::{
    JanitorReport, RunOptions, acquire_global_lock, clear_server_marker,
    live_server_owns_hive_home, load_last_report, pid_alive, release_global_lock, run_once,
    save_report, server_marker_path, write_server_marker,
};
use hive_maintenance::retention::{
    DeleteDisposer, Manifest, SafetyContext, deep_clean_worker, iter_legacy_queen_sessions,
    sweep_janitor_leftovers, sweep_orphan_message_index,
};
use hive_maintenance::{ArchiveDisposer, Disposer, RetentionConfig};
use serde_json::json;

fn opts(tiers: &[i32], execute: bool) -> RunOptions {
    RunOptions {
        tiers: tiers.iter().copied().collect::<BTreeSet<_>>(),
        execute,
        ..RunOptions::default()
    }
}

fn offline_mut(cfg: &RetentionConfig) -> SafetyContext {
    SafetyContext::for_offline(cfg, now())
}

#[test]
fn kill_switch_blocks_run() {
    // Parity: core/tests/test_janitor_safety.py::test_kill_switch_blocks_run
    let (_dir, home) = test_home();
    let mut cfg = test_cfg();
    cfg.enabled = false;
    let mut safety = offline_mut(&cfg);
    let report = run_once(&home.root, &mut safety, &cfg, &opts(&[1], true));
    assert!(report.error.contains("disabled"));
    assert!(report.targets.is_empty());
}

#[test]
fn global_lock_single_flight_and_stale_takeover() {
    // Parity: core/tests/test_janitor_safety.py::test_global_lock_single_flight_and_stale_takeover
    let (_dir, home) = test_home();
    let cfg = test_cfg();
    let lock = home.root.join("maintenance").join("janitor.lock");
    write_file(&lock, "{\"pid\": 1}");

    let mut safety = offline_mut(&cfg);
    let report = run_once(&home.root, &mut safety, &cfg, &opts(&[1], true));
    assert!(report.error.contains("in progress"));

    set_modified(&lock, wall(3.0 / 24.0)); // 3 hours
    let mut safety = offline_mut(&cfg);
    let report = run_once(&home.root, &mut safety, &cfg, &opts(&[1], true));
    assert_eq!(report.error, "");
    assert!(!lock.exists(), "lock released after the run");

    write_file(&lock, "{\"pid\": 1}");
    let mut safety = offline_mut(&cfg);
    let report = run_once(&home.root, &mut safety, &cfg, &opts(&[1], false));
    assert_eq!(report.error, "", "dry run does not contend for the lock");
}

#[test]
fn leftover_sweep_removes_stale_residue_only() {
    // Parity: core/tests/test_janitor_safety.py::test_leftover_sweep_removes_stale_residue_only
    let (_dir, home) = test_home();
    let stale_tmp = home
        .root
        .join("queens/q/sessions/s/events.jsonl.janitor-tmp");
    write_file(&stale_tmp, "partial");
    let stale_trash = home.root.join("colonies/c/workers/w.jtrash-123");
    write_file(&stale_trash.join("f"), "x");
    set_modified(&stale_tmp, wall(2.0 / 24.0));
    set_modified(&stale_trash, wall(2.0 / 24.0));
    set_modified(&stale_trash.join("f"), wall(2.0 / 24.0));

    let fresh_tmp = home.root.join("queens/q/sessions/s/other.janitor-tmp");
    write_file(&fresh_tmp, "in flight");

    let mut manifest = Manifest::default();
    let report = sweep_janitor_leftovers(&home.root, &mut manifest);
    assert!(!stale_tmp.exists());
    assert!(!stale_trash.exists());
    assert!(fresh_tmp.exists(), "fresh residue may belong to a live run");
    assert_eq!(report.files, 2);
}

#[test]
fn legacy_pass_never_deletes_the_agents_tree() {
    // Parity: core/tests/test_janitor_safety.py::test_legacy_pass_never_deletes_the_agents_tree
    let (_dir, home) = test_home();
    let agents = home.root.join("agents");
    let session = agents.join("queens/q1/sessions/session_20250101_000000_deadbeef");
    fs::create_dir_all(session.join("conversations/parts")).unwrap();
    write_file(&agents.join("x_rapid_replier/profile.yaml"), "name: x");
    age_tree(&session, 90.0);

    let mut cfg = test_cfg();
    cfg.queen_hygiene_days = 30;
    let mut safety = offline_mut(&cfg);
    let mut options = opts(&[], true);
    options.include_legacy = true;
    let _ = run_once(&home.root, &mut safety, &cfg, &options);

    assert!(agents.exists(), "agents tree must survive");
    assert!(agents.join("x_rapid_replier/profile.yaml").exists());
    assert!(session.exists(), "legacy pass is hygiene-only");
    assert_eq!(iter_legacy_queen_sessions(&home.root), vec![session]);
}

#[test]
fn legacy_sessions_get_tier3_hygiene() {
    // Parity: core/tests/test_janitor_safety.py::test_legacy_sessions_get_tier3_hygiene
    let (_dir, home) = test_home();
    let session = home
        .root
        .join("agents/queens/q1/sessions/session_20250101_000000_deadbeef");
    fs::create_dir_all(session.join("conversations/parts")).unwrap();
    fs::create_dir_all(session.join("data")).unwrap();
    write_file(&session.join("data/orphan_9.txt"), "x".repeat(300));
    let mut lines = Vec::new();
    for _ in 0..3 {
        lines.push(event_line(
            "context_usage_updated",
            json!({"full_request": {"m": "y".repeat(400)}}),
        ));
    }
    lines.push(event_line("tool_call_completed", json!({"result": "keep"})));
    write_file(&session.join("events.jsonl"), lines.join("\n") + "\n");
    age_tree(&session, 90.0);

    let mut cfg = test_cfg();
    cfg.queen_hygiene_days = 30;
    cfg.events_rewrite_min_bytes = 10;
    let mut safety = offline_mut(&cfg);
    let mut options = opts(&[], true);
    options.include_legacy = true;
    let _ = run_once(&home.root, &mut safety, &cfg, &options);

    assert!(!session.join("data/orphan_9.txt").exists());
    let kept = fs::read_to_string(session.join("events.jsonl")).unwrap();
    assert!(!kept.contains("context_usage_updated"));
    assert!(kept.contains("tool_call_completed"));
    assert!(session.join("conversations").exists());
}

#[test]
fn orphan_message_index_sweep() {
    // Parity: core/tests/test_janitor_safety.py::test_orphan_message_index_sweep
    let (_dir, home) = test_home();
    let index = home.root.join(".message_index");
    let live_src = home.root.join("agents/queens/qa/sessions/s1");
    write_file(&live_src.join("events.jsonl"), "{}");
    for (scope, owner, session) in [
        ("queens", "qa", "s1"),
        ("queens", "qa", "s2"),
        ("colonies", "cb", "s3"),
    ] {
        for tree in ["events", "data", "meta"] {
            write_file(
                &index
                    .join(tree)
                    .join(scope)
                    .join(owner)
                    .join(session)
                    .join("stub"),
                "x",
            );
        }
    }
    let mut manifest = Manifest::default();
    let report = sweep_orphan_message_index(
        &home.root,
        &DeleteDisposer::new(home.root.clone()),
        &mut manifest,
    );
    assert!(
        index.join("meta/queens/qa/s1").exists(),
        "live session kept"
    );
    assert!(!index.join("meta/queens/qa/s2").exists());
    assert!(!index.join("events/queens/qa/s2").exists());
    assert!(!index.join("meta/colonies/cb/s3").exists());
    assert_eq!(report.files, 6);

    for tree in ["events", "data", "meta"] {
        write_file(&index.join(tree).join("queens/qa/s4/stub"), "x");
    }
    let mut manifest = Manifest::default();
    let report = sweep_orphan_message_index(
        &home.root,
        &hive_maintenance::retention::DryRunDisposer,
        &mut manifest,
    );
    assert!(
        index.join("meta/queens/qa/s4").exists(),
        "dry run must not delete"
    );
    assert_eq!(report.files, 3);
}

#[test]
fn junk_detection_reports_but_never_deletes_without_flag() {
    // Parity: core/tests/test_janitor_safety.py::test_junk_detection_reports_but_never_deletes_without_flag
    let (_dir, home) = test_home();
    let junk = write_file(&home.root.join("os"), format!("%!PS{}", "x".repeat(100)));
    let mut cfg = test_cfg();
    cfg.junk_min_bytes = 10;

    let mut safety = offline_mut(&cfg);
    let report = run_once(&home.root, &mut safety, &cfg, &opts(&[], true));
    assert!(junk.exists(), "junk needs the explicit include_junk flag");
    let junk_report = report
        .targets
        .iter()
        .find(|target| target.name == "junk")
        .unwrap();
    assert_eq!(junk_report.skipped, 1);

    let mut safety = offline_mut(&cfg);
    let mut options = opts(&[], true);
    options.include_junk = true;
    let _ = run_once(&home.root, &mut safety, &cfg, &options);
    assert!(!junk.exists());
}

#[test]
fn protected_toplevel_entries_never_appear_as_junk() {
    // Parity: core/tests/test_janitor_safety.py::test_protected_toplevel_entries_never_appear_as_junk
    let (_dir, home) = test_home();
    write_file(&home.root.join("memories/fact.md"), "x".repeat(200));
    write_file(&home.root.join("charts/c.png"), "x".repeat(200));
    let mut cfg = test_cfg();
    cfg.junk_min_bytes = 1;
    let mut safety = offline_mut(&cfg);
    let mut options = opts(&[], true);
    options.include_junk = true;
    let report = run_once(&home.root, &mut safety, &cfg, &options);
    assert!(home.root.join("memories/fact.md").exists());
    assert!(home.root.join("charts/c.png").exists());
    let junk = report
        .targets
        .iter()
        .find(|target| target.name == "junk")
        .unwrap();
    assert_eq!(junk.files, 0);
}

#[test]
fn report_and_manifest_written_every_run() {
    // Parity: core/tests/test_janitor_safety.py::test_report_and_manifest_written_every_run
    let (_dir, home) = test_home();
    let cfg = test_cfg();
    let mut safety = offline_mut(&cfg);
    let report = run_once(&home.root, &mut safety, &cfg, &opts(&[1], false));
    if !report.manifest_path.is_empty() {
        assert!(Path::new(&report.manifest_path).exists());
    }
    let saved = load_last_report(&home.root).expect("saved report");
    assert_eq!(saved["dry_run"], true);
    assert_eq!(saved["tiers"], json!([1]));
}

#[test]
fn run_once_wires_tier1_event_logs() {
    let (_dir, home) = test_home();
    let dir = home.root.join("event_logs");
    let old = write_aged(&dir.join(log_name(30.0)), "old", 30.0);
    let fresh = write_aged(&dir.join(log_name(1.0)), "new", 1.0);
    let cfg = test_cfg();
    let mut safety = offline_mut(&cfg);
    let report = run_once(&home.root, &mut safety, &cfg, &opts(&[1], true));
    assert!(!old.exists());
    assert!(fresh.exists(), "keep_newest 1 protects the newest");
    let tier1 = report
        .targets
        .iter()
        .find(|target| target.name == "event_logs")
        .unwrap();
    assert_eq!(tier1.files, 1);
}

#[test]
fn deep_clean_end_to_end_via_run_once() {
    // Parity: core/tests/test_janitor_worker_deepclean.py::test_deep_clean_end_to_end
    let (_dir, home) = test_home();
    let wid = "session_20250101_120000_deadbeef";
    let wdir = build_worker(&home, "c1", wid, 30.0);
    let mut cfg = test_cfg();
    cfg.worker_deep_clean_days = 14;
    let mut safety = offline_mut(&cfg);
    let report = run_once(&home.root, &mut safety, &cfg, &opts(&[2], true));

    assert!(!wdir.join("conversations").exists());
    assert!(!wdir.join("data").exists());
    assert!(wdir.join("meta.json").exists());
    assert!(wdir.join("tasks.json").exists());
    let tombstone: serde_json::Value =
        serde_json::from_slice(&fs::read(wdir.join("result.json")).unwrap()).unwrap();
    assert_eq!(tombstone["status"], "completed");
    assert_eq!(tombstone["summary"], "final summary of the work");
    for tree in ["events", "data", "meta"] {
        assert!(
            !home
                .root
                .join(".message_index")
                .join(tree)
                .join("colonies/c1")
                .join(wid)
                .exists()
        );
    }
    let tier2 = report
        .targets
        .iter()
        .find(|target| target.name == "worker_deep_clean")
        .unwrap();
    assert!(tier2.bytes_freed > 0);
}

#[test]
fn recent_worker_is_skipped() {
    // Parity: core/tests/test_janitor_worker_deepclean.py::test_recent_worker_is_skipped
    let (_dir, home) = test_home();
    let wid = "session_20250101_120000_deadbeef";
    let wdir = build_worker(&home, "c1", wid, 1.0);
    let mut cfg = test_cfg();
    cfg.worker_deep_clean_days = 14;
    let mut safety = offline_mut(&cfg);
    let report = run_once(&home.root, &mut safety, &cfg, &opts(&[2], true));
    assert!(wdir.join("conversations").exists());
    let tier2 = report
        .targets
        .iter()
        .find(|target| target.name == "worker_deep_clean")
        .unwrap();
    assert_eq!(tier2.skipped, 1);
}

#[test]
fn worker_of_live_queen_is_skipped() {
    // Parity: core/tests/test_janitor_worker_deepclean.py::test_worker_of_live_queen_is_skipped
    let (_dir, home) = test_home();
    let wid = "session_20250101_120000_deadbeef";
    let wdir = build_worker(&home, "c1", wid, 30.0);
    let mut cfg = test_cfg();
    cfg.worker_deep_clean_days = 14;
    let mut protected = HashSet::new();
    protected.insert("session_20250101_110000_beefbeef".to_string());
    let mut safety = SafetyContext::new(protected, HashSet::new(), 0.0, now());
    let _ = run_once(&home.root, &mut safety, &cfg, &opts(&[2], true));
    assert!(wdir.join("conversations").exists());
}

#[test]
fn worker_dry_run_changes_nothing_and_lists_candidates() {
    // Parity: core/tests/test_janitor_worker_deepclean.py::test_dry_run_changes_nothing_and_lists_candidates
    let (_dir, home) = test_home();
    let wid = "session_20250101_120000_deadbeef";
    let wdir = build_worker(&home, "c1", wid, 30.0);
    let before = snapshot_tree(&wdir);
    let mut cfg = test_cfg();
    cfg.worker_deep_clean_days = 14;
    let mut safety = offline_mut(&cfg);
    let report = run_once(&home.root, &mut safety, &cfg, &opts(&[2], false));
    assert_eq!(snapshot_tree(&wdir), before, "dry run must not change disk");
    assert!(!wdir.join("result.json").exists());
    let tier2 = report
        .targets
        .iter()
        .find(|target| target.name == "worker_deep_clean")
        .unwrap();
    assert!(tier2.bytes_freed > 0);
    let manifest = fs::read_to_string(&report.manifest_path).unwrap();
    assert!(manifest.contains("\"candidate\""));
}

#[test]
fn archive_mode_round_trip() {
    // Parity: core/tests/test_janitor_worker_deepclean.py::test_archive_mode_round_trip
    let (_dir, home) = test_home();
    let wid = "session_20250101_120000_deadbeef";
    let wdir = build_worker(&home, "c1", wid, 30.0);
    let original = fs::read(wdir.join("conversations/parts/0000000004.json")).unwrap();
    let mut cfg = test_cfg();
    cfg.worker_deep_clean_days = 14;
    cfg.mode = "archive".to_string();
    let mut safety = offline_mut(&cfg);
    let report = run_once(&home.root, &mut safety, &cfg, &opts(&[2], true));

    assert!(!wdir.join("conversations").exists());
    assert!(!report.archive_path.is_empty());
    let archive_dir = Path::new(&report.archive_path);
    assert!(archive_dir.is_dir());
    let tarballs: Vec<_> = fs::read_dir(archive_dir)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "gz"))
        .collect();
    assert!(!tarballs.is_empty());
    assert!(
        fs::read_dir(archive_dir)
            .unwrap()
            .flatten()
            .all(|entry| !entry.file_name().to_string_lossy().ends_with(".tmp")),
        "no torn archives"
    );
    let suffix = format!("colonies/c1/workers/{wid}/conversations/parts/0000000004.json");
    let restored = tarballs
        .iter()
        .flat_map(|path| read_tar_gz(path))
        .find(|entry| entry.name.ends_with(&suffix))
        .expect("archived part member");
    assert_eq!(restored.body, original);
}

#[test]
fn archive_mode_preserves_non_ascii_member_names() {
    let (_dir, home) = test_home();
    let wid = "session_20250101_120000_deadbeef";
    let wdir = build_worker(&home, "c1", wid, 30.0);
    let non_ascii = wdir.join("data").join("中文数据.txt");
    write_file(&non_ascii, "content-中文");
    age_tree(&wdir, 30.0);
    let mut cfg = test_cfg();
    cfg.worker_deep_clean_days = 14;
    cfg.mode = "archive".to_string();
    let mut safety = offline_mut(&cfg);
    let report = run_once(&home.root, &mut safety, &cfg, &opts(&[2], true));
    let restored = fs::read_dir(&report.archive_path)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "gz"))
        .flat_map(|path| read_tar_gz(&path))
        .find(|entry| entry.name.ends_with("data/中文数据.txt"))
        .expect("non-ASCII member");
    assert_eq!(restored.body, "content-中文".as_bytes());
}

#[test]
fn archive_failure_keeps_source() {
    // Parity: core/tests/test_janitor_worker_deepclean.py::test_archive_failure_keeps_source
    let (_dir, home) = test_home();
    let wid = "session_20250101_120000_deadbeef";
    let wdir = build_worker(&home, "c1", wid, 30.0);
    let disposer = ArchiveDisposer::new(&home.root, None).unwrap();
    let run_dir = disposer.archive_path().to_path_buf();
    fs::remove_dir_all(&run_dir).unwrap();
    fs::write(&run_dir, "not a directory").unwrap(); // force os errors

    let result = disposer.dispose_dir(&wdir.join("conversations"));
    assert!(result.is_err(), "archive failure surfaces");
    assert!(
        wdir.join("conversations/parts/0000000004.json").exists(),
        "a failed archive must never let the source be deleted"
    );
}

#[test]
fn colony_overseer_sessions_are_covered() {
    // Parity: core/tests/test_janitor_queen_hygiene.py::test_colony_overseer_sessions_are_covered
    let (_dir, home) = test_home();
    let sid = "session_20250101_080000_feedfeed";
    let sdir = home.root.join("colonies/c9/queens/qz/sessions").join(sid);
    fs::create_dir_all(sdir.join("conversations/parts")).unwrap();
    fs::create_dir_all(sdir.join("data")).unwrap();
    write_file(&sdir.join("data/orphan_1.txt"), "x".repeat(200));
    let mut lines = Vec::new();
    for _ in 0..3 {
        lines.push(event_line(
            "context_usage_updated",
            json!({"full_request": {"m": "y".repeat(500)}}),
        ));
    }
    lines.push(event_line("tool_call_completed", json!({"result": "keep"})));
    write_file(&sdir.join("events.jsonl"), lines.join("\n") + "\n");
    age_tree(&sdir, 90.0);

    let mut cfg = test_cfg();
    cfg.queen_hygiene_days = 30;
    cfg.events_rewrite_min_bytes = 10;
    let mut safety = offline_mut(&cfg);
    let _ = run_once(&home.root, &mut safety, &cfg, &opts(&[3], true));

    assert!(!sdir.join("data/orphan_1.txt").exists());
    let kept = fs::read_to_string(sdir.join("events.jsonl")).unwrap();
    assert!(!kept.contains("context_usage_updated"));
    assert!(kept.contains("tool_call_completed"));
}

#[test]
fn queen_active_session_is_untouched() {
    // Parity: core/tests/test_janitor_queen_hygiene.py::test_active_session_untouched
    let (_dir, home) = test_home();
    let sid = "session_20250101_090000_cafecafe";
    let sdir = build_queen_session(&home, "q1", sid, 60.0);
    let mut cfg = test_cfg();
    cfg.queen_hygiene_days = 30;
    cfg.events_rewrite_min_bytes = 10;
    let mut protected = HashSet::new();
    protected.insert(sid.to_string());
    let mut safety = SafetyContext::new(protected, HashSet::new(), 0.0, now());
    let report = run_once(&home.root, &mut safety, &cfg, &opts(&[3], true));
    assert!(sdir.join("data/browser_snapshot_7.txt").exists());
    assert!(!sdir.join(".pruned.json").exists());
    let tier3 = report
        .targets
        .iter()
        .find(|target| target.name == "queen_hygiene")
        .unwrap();
    assert!(tier3.skipped >= 1);
}

#[test]
fn queen_recently_active_session_is_untouched() {
    // Parity: core/tests/test_janitor_queen_hygiene.py::test_recently_active_session_untouched
    let (_dir, home) = test_home();
    let sid = "session_20250101_090000_cafecafe";
    let sdir = build_queen_session(&home, "q1", sid, 60.0);
    set_modified(
        &sdir.join("conversations/cursor.json"),
        std::time::SystemTime::now(),
    );
    let mut cfg = test_cfg();
    cfg.queen_hygiene_days = 30;
    cfg.events_rewrite_min_bytes = 10;
    let mut safety = offline_mut(&cfg);
    let _ = run_once(&home.root, &mut safety, &cfg, &opts(&[3], true));
    assert!(sdir.join("data/browser_snapshot_7.txt").exists());
}

#[test]
fn queen_dry_run_changes_nothing() {
    // Parity: core/tests/test_janitor_queen_hygiene.py::test_dry_run_changes_nothing
    let (_dir, home) = test_home();
    let sid = "session_20250101_090000_cafecafe";
    let sdir = build_queen_session(&home, "q1", sid, 60.0);
    let before = snapshot_tree(&sdir);
    let mut cfg = test_cfg();
    cfg.queen_hygiene_days = 30;
    cfg.events_rewrite_min_bytes = 10;
    let mut safety = offline_mut(&cfg);
    let report = run_once(&home.root, &mut safety, &cfg, &opts(&[3], false));
    assert_eq!(snapshot_tree(&sdir), before, "dry run must not change disk");
    let tier3 = report
        .targets
        .iter()
        .find(|target| target.name == "queen_hygiene")
        .unwrap();
    assert!(tier3.bytes_freed > 0);
}

#[test]
fn batch_size_one_still_processes_every_worker() {
    let (_dir, home) = test_home();
    let mut cfg = test_cfg();
    cfg.worker_deep_clean_days = 14;
    cfg.batch_size = 1;
    let ids = [
        "session_20250101_120000_00000001",
        "session_20250101_120000_00000002",
        "session_20250101_120000_00000003",
    ];
    let mut dirs = Vec::new();
    for wid in ids {
        dirs.push(build_worker(&home, "c1", wid, 30.0));
    }
    let mut safety = offline_mut(&cfg);
    let report = run_once(&home.root, &mut safety, &cfg, &opts(&[2], true));
    for wdir in dirs {
        assert!(
            !wdir.join("conversations").exists(),
            "every batch processed"
        );
    }
    let tier2 = report
        .targets
        .iter()
        .find(|target| target.name == "worker_deep_clean")
        .unwrap();
    assert!(tier2.files >= 3);
}

#[test]
fn offline_execute_refused_when_server_marker_live() {
    // Parity: core/tests/test_janitor_review_fixes.py::test_offline_execute_refused_when_server_marker_live
    #[cfg(unix)]
    {
        let (_dir, home) = test_home();
        let parent = std::os::unix::process::parent_id();
        write_json(
            &server_marker_path(&home.root),
            &json!({"pid": parent, "started_at": now()}),
        );
        let cfg = test_cfg();

        let mut safety = offline_mut(&cfg);
        let report = run_once(&home.root, &mut safety, &cfg, &opts(&[2, 3], true));
        assert!(report.error.contains("live runtime owns this HIVE_HOME"));

        let mut safety = offline_mut(&cfg);
        let report = run_once(&home.root, &mut safety, &cfg, &opts(&[1], true));
        assert_eq!(report.error, "");

        let mut safety = offline_mut(&cfg);
        let report = run_once(&home.root, &mut safety, &cfg, &opts(&[2, 3], false));
        assert_eq!(report.error, "");

        write_json(
            &server_marker_path(&home.root),
            &json!({"pid": 2_000_000_001u32, "started_at": now()}),
        );
        let mut safety = offline_mut(&cfg);
        let report = run_once(&home.root, &mut safety, &cfg, &opts(&[2, 3], true));
        assert_eq!(report.error, "");
    }
}

#[test]
fn server_marker_lifecycle() {
    // Parity: core/tests/test_janitor_review_fixes.py::test_server_marker_lifecycle
    let (_dir, home) = test_home();
    write_server_marker(&home.root, Some(8787)).unwrap();
    let marker: serde_json::Value =
        serde_json::from_slice(&fs::read(server_marker_path(&home.root)).unwrap()).unwrap();
    assert_eq!(marker["pid"], json!(std::process::id()));
    assert_eq!(marker["port"], json!(8787));
    assert!(
        !live_server_owns_hive_home(&home.root),
        "own pid is not a foreign server"
    );
    clear_server_marker(&home.root);
    assert!(!server_marker_path(&home.root).exists());
    assert!(pid_alive(std::process::id()));
}

#[test]
fn global_lock_not_leaked_on_disposer_setup_failure() {
    // Parity: core/tests/test_janitor_review_fixes.py::test_global_lock_not_leaked_on_disposer_setup_failure
    let (_dir, home) = test_home();
    let mut cfg = test_cfg();
    cfg.mode = "archive".to_string();
    write_file(&home.root.join("archive"), "not a directory");
    let mut safety = offline_mut(&cfg);
    let report = run_once(&home.root, &mut safety, &cfg, &opts(&[2], true));
    assert!(report.error.contains("disposer setup failed"));
    assert!(
        !home.root.join("maintenance/janitor.lock").exists(),
        "no 2h lockout"
    );
    assert!(
        load_last_report(&home.root).is_some(),
        "failure still reports"
    );

    fs::remove_file(home.root.join("archive")).unwrap();
    let mut safety = offline_mut(&cfg);
    let report = run_once(&home.root, &mut safety, &cfg, &opts(&[2], true));
    assert_eq!(report.error, "");
}

#[test]
fn global_lock_acquire_and_release_helpers() {
    let (_dir, home) = test_home();
    assert!(acquire_global_lock(&home.root, now()));
    assert!(!acquire_global_lock(&home.root, now()), "single flight");
    release_global_lock(&home.root);
    assert!(!home.root.join("maintenance/janitor.lock").exists());
}

#[test]
fn deep_clean_direct_uses_delete_disposer() {
    let (_dir, home) = test_home();
    let wid = "session_20250101_120000_deadbeef";
    let wdir = build_worker(&home, "c1", wid, 30.0);
    let mut manifest = Manifest::default();
    let report = deep_clean_worker(
        &home.root,
        "c1",
        wid,
        &wdir,
        &DeleteDisposer::new(home.root.clone()),
        &mut manifest,
    );
    assert!(report.bytes_freed > 0);
    assert!(manifest.items.iter().any(|item| item.action == "tombstone"));
}

#[cfg(unix)]
#[test]
fn maintenance_artifacts_are_owner_only() {
    // Parity: core/tests/test_janitor_permissions.py::test_maintenance_artifacts_are_owner_only
    let (_dir, home) = test_home();
    write_server_marker(&home.root, None).unwrap();
    assert_eq!(mode_of(&server_marker_path(&home.root)), 0o600);

    let report = JanitorReport {
        started_at: now(),
        mode: "delete".to_string(),
        ..JanitorReport::default()
    };
    save_report(&home.root, &report).unwrap();
    assert_eq!(
        mode_of(&home.root.join("maintenance/last_janitor_report.json")),
        0o600
    );

    let wid = "session_20250101_120000_deadbeef";
    let wdir = build_worker(&home, "c1", wid, 30.0);
    let mut manifest = Manifest::default();
    let _ = deep_clean_worker(
        &home.root,
        "c1",
        wid,
        &wdir,
        &DeleteDisposer::new(home.root.clone()),
        &mut manifest,
    );
    assert_eq!(mode_of(&wdir.join("result.json")), 0o600);

    let sid = "session_20250101_090000_cafecafe";
    let sdir = build_queen_session(&home, "q1", sid, 60.0);
    let mut cfg = test_cfg();
    cfg.queen_hygiene_days = 30;
    cfg.events_rewrite_min_bytes = 10;
    let mut safety = offline_mut(&cfg);
    let _ = run_once(&home.root, &mut safety, &cfg, &opts(&[3], true));
    assert_eq!(mode_of(&sdir.join(".pruned.json")), 0o600);
}

#[test]
fn report_json_shape_matches_upstream() {
    let report = JanitorReport {
        started_at: 1.5,
        finished_at: 2.5,
        dry_run: true,
        mode: "archive".to_string(),
        tiers: vec![1, 2, 3],
        targets: vec![hive_maintenance::TargetReport {
            name: "junk".to_string(),
            tier: 0,
            files: 2,
            bytes_freed: 30,
            archived_files: 0,
            skipped: 1,
            errors: vec!["e".to_string()],
        }],
        manifest_path: "/m".to_string(),
        archive_path: "/a".to_string(),
        error: String::new(),
    };
    let value = report.to_dict();
    assert_eq!(value["total_bytes"], 30);
    assert_eq!(value["total_files"], 2);
    for key in [
        "started_at",
        "finished_at",
        "dry_run",
        "mode",
        "tiers",
        "total_bytes",
        "total_files",
        "targets",
        "manifest_path",
        "archive_path",
        "error",
    ] {
        assert!(value.get(key).is_some(), "missing report key {key}");
    }
    assert_eq!(value["targets"][0]["bytes_freed"], 30);
    assert_eq!(value["targets"][0]["errors"], json!(["e"]));
}

#[test]
fn prune_item_dict_omits_absent_error() {
    let candidate = hive_maintenance::PruneItem::new("/x", 1, 1, "t", "delete", "r");
    let value = candidate.to_dict();
    assert!(value.get("error").is_none());
    assert_eq!(value["outcome"], "candidate");
}
