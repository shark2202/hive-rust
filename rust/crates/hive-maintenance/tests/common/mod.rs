//! Shared fixtures for the hive-maintenance integration tests.

#![allow(dead_code)]

use std::fs::{self, File, FileTimes, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::TimeZone;
use hive_conf::retention::RetentionConfig;
use hive_home::Home;
use serde_json::{Value, json};

pub const DAY: f64 = 86_400.0;

pub fn test_home() -> (tempfile::TempDir, Home) {
    let dir = tempfile::tempdir().unwrap();
    let home = hive_home::resolve_at(dir.path().join("home")).unwrap();
    fs::create_dir_all(&home.root).unwrap();
    (dir, home)
}

pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

/// Config with the test-unfriendly knobs turned off.
pub fn test_cfg() -> RetentionConfig {
    RetentionConfig {
        active_grace_hours: 0,
        io_sleep_ms: 0,
        mode: "delete".to_string(),
        ..RetentionConfig::default()
    }
}

pub fn wall(age_days: f64) -> SystemTime {
    SystemTime::now() - Duration::from_secs_f64(age_days * DAY)
}

pub fn set_modified(path: &Path, when: SystemTime) {
    let times = FileTimes::new().set_modified(when);
    if let Ok(file) = OpenOptions::new().write(true).open(path)
        && file.set_times(times).is_ok()
    {
        return;
    }
    let file = File::open(path).unwrap();
    file.set_times(times).unwrap();
}

pub fn write_file(path: &Path, body: impl AsRef<[u8]>) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
    path.to_path_buf()
}

pub fn write_json(path: &Path, value: &Value) -> PathBuf {
    write_file(path, value.to_string())
}

pub fn write_aged(path: &Path, body: impl AsRef<[u8]>, age_days: f64) -> PathBuf {
    let path = write_file(path, body);
    set_modified(&path, wall(age_days));
    path
}

fn collect_paths(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        if path.is_dir()
            && let Ok(entries) = fs::read_dir(&path)
        {
            for entry in entries.flatten() {
                stack.push(entry.path());
            }
        }
        out.push(path);
    }
    out
}

/// Set every entry under `root` (inclusive) to `age_days` old.
pub fn age_tree(root: &Path, age_days: f64) {
    let when = wall(age_days);
    let paths = collect_paths(root);
    // Children first so a directory is not touched again after its mtime is set.
    for path in paths.into_iter().rev() {
        set_modified(&path, when);
    }
}

pub fn log_name(age_days: f64) -> String {
    let secs = wall(age_days).duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let local = chrono::Local.timestamp_opt(secs, 0).unwrap();
    format!("{}.jsonl", local.format("%Y%m%d_%H%M%S"))
}

pub fn event_line(event_type: &str, data: Value) -> String {
    json!({
        "type": event_type,
        "stream_id": "queen",
        "data": data,
    })
    .to_string()
}

pub fn snapshot_tree(root: &Path) -> Vec<(PathBuf, Option<u64>)> {
    let mut out: Vec<(PathBuf, Option<u64>)> = collect_paths(root)
        .into_iter()
        .map(|path| {
            let size = if path.is_file() {
                fs::metadata(&path).ok().map(|meta| meta.len())
            } else {
                None
            };
            (path, size)
        })
        .collect();
    out.sort();
    out
}

/// Build a finished colony worker with parts, data, stray file and index copies.
pub fn build_worker(home: &Home, colony: &str, wid: &str, age_days: f64) -> PathBuf {
    let wdir = home
        .root
        .join("colonies")
        .join(colony)
        .join("workers")
        .join(wid);
    fs::create_dir_all(wdir.join("conversations").join("parts")).unwrap();
    fs::create_dir_all(wdir.join("data")).unwrap();
    write_json(
        &wdir.join("meta.json"),
        &json!({
            "worker_id": wid,
            "queen_session_id": "session_20250101_110000_beefbeef",
            "colony_id": colony,
            "task": "do the thing",
            "profile_name": "researcher",
        }),
    );
    write_file(&wdir.join("tasks.json"), "{\"tasks\": []}");
    write_file(&wdir.join("reminder_state.json"), "{\"turns_total\": 3}");
    write_file(&wdir.join("os"), "%!PS-Adobe-3.0 stray junk");
    let parts = wdir.join("conversations").join("parts");
    write_json(
        &parts.join("0000000001.json"),
        &json!({"seq": 1, "role": "user", "content": "task"}),
    );
    write_json(
        &parts.join("0000000002.json"),
        &json!({"seq": 2, "role": "assistant", "content": "working on it"}),
    );
    write_json(
        &parts.join("0000000003.json"),
        &json!({"seq": 3, "role": "tool", "content": "result", "tool_use_id": "call_1"}),
    );
    write_json(
        &parts.join("0000000004.json"),
        &json!({"seq": 4, "role": "assistant", "content": "final summary of the work"}),
    );
    write_file(
        &wdir.join("conversations").join("cursor.json"),
        "{\"next_seq\": 5}",
    );
    write_file(&wdir.join("data").join("web_scrape_1.txt"), "x".repeat(500));
    for tree in ["events", "data", "meta"] {
        write_file(
            &home
                .root
                .join(".message_index")
                .join(tree)
                .join("colonies")
                .join(colony)
                .join(wid)
                .join("stub.txt"),
            "copy",
        );
    }
    age_tree(&wdir, age_days);
    wdir
}

/// Build a cold queen session exercising every spillover reference format.
pub fn build_queen_session(home: &Home, queen: &str, sid: &str, age_days: f64) -> PathBuf {
    let sdir = home
        .root
        .join("queens")
        .join(queen)
        .join("sessions")
        .join(sid);
    let parts = sdir.join("conversations").join("parts");
    fs::create_dir_all(&parts).unwrap();
    let data_dir = sdir.join("data");
    fs::create_dir_all(data_dir.join("attachments")).unwrap();

    write_json(
        &parts.join("0000000001.json"),
        &json!({
            "seq": 1,
            "role": "tool",
            "content": format!("Full result at: {} (grep it)", data_dir.join("terminal_exec_15.txt").display()),
        }),
    );
    write_json(
        &parts.join("0000000002.json"),
        &json!({"seq": 2, "role": "tool", "content": "Old result [Saved to 'web_scrape_3.txt']"}),
    );
    write_json(
        &parts.join("0000000003.json"),
        &json!({"seq": 3, "role": "user", "content": "Previous conversation saved at conversation_1.md"}),
    );
    write_json(
        &sdir.join("conversations").join("cursor.json"),
        &json!({
            "next_seq": 4,
            "outputs": {
                "report": format!("Output saved at: {}", data_dir.join("output_report.json").display())
            },
        }),
    );

    write_file(&data_dir.join("terminal_exec_15.txt"), "kept-abs-path");
    write_file(&data_dir.join("web_scrape_3.txt"), "kept-legacy-format");
    write_file(&data_dir.join("output_report.json"), "kept-cursor-ref");
    write_file(&data_dir.join("browser_snapshot_7.txt"), "o".repeat(400));
    write_file(&data_dir.join("conversation_1.md"), "handoff transcript");
    write_file(
        &data_dir.join("attachments").join("upload.pdf"),
        "user upload",
    );

    let lines = [
        event_line("tool_call_started", json!({"tool_name": "web_scrape"})),
        event_line(
            "context_usage_updated",
            json!({
                "usage_pct": 10,
                "full_request": {"messages": ["m".repeat(2000)]},
            }),
        ),
        event_line(
            "tool_call_completed",
            json!({"tool_name": "web_scrape", "result": "r".repeat(50)}),
        ),
        "THIS IS NOT JSON {".to_string(),
        event_line(
            "context_usage_updated",
            json!({
                "usage_pct": 55,
                "full_request": {"messages": ["m".repeat(2000)]},
            }),
        ),
        event_line("client_output_delta", json!({"text": "hello"})),
    ];
    write_file(&sdir.join("events.jsonl"), lines.join("\n") + "\n");

    for tree in ["events", "data"] {
        write_file(
            &home
                .root
                .join(".message_index")
                .join(tree)
                .join("queens")
                .join(queen)
                .join(sid)
                .join("000001.tool.txt"),
            "indexed copy",
        );
    }
    let meta = home
        .root
        .join(".message_index")
        .join("meta")
        .join("queens")
        .join(queen)
        .join(sid);
    write_file(
        &meta.join("cursor.json"),
        "{\"events_byte_offset\": 10, \"next_ordinal\": 2}",
    );
    write_file(&meta.join("data_map.json"), "{}");

    age_tree(&sdir, age_days);
    sdir
}

// ---------------------------------------------------------------------------
// Independent tar.gz reader (verifies the archive writer without trusting it)
// ---------------------------------------------------------------------------

pub struct TarEntry {
    pub name: String,
    pub body: Vec<u8>,
    pub kind: u8,
}

fn field_str(bytes: &[u8]) -> String {
    let end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn parse_octal(bytes: &[u8]) -> usize {
    let text = field_str(bytes);
    usize::from_str_radix(text.trim(), 8).unwrap_or(0)
}

fn gunzip_stored(bytes: &[u8]) -> Vec<u8> {
    assert_eq!(&bytes[0..2], &[0x1f, 0x8b], "gzip magic");
    assert_eq!(bytes[2], 8, "deflate method");
    let mut pos = 10usize; // FLG=0 header is 10 bytes
    let mut out = Vec::new();
    loop {
        let header = bytes[pos];
        pos += 1;
        let final_block = header & 1 == 1;
        assert_eq!((header >> 1) & 3, 0, "stored block");
        let len = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        pos += 2;
        let nlen = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]);
        pos += 2;
        assert_eq!(len as u16, !nlen);
        out.extend_from_slice(&bytes[pos..pos + len]);
        pos += len;
        if final_block {
            break;
        }
    }
    out
}

pub fn read_tar_gz(path: &Path) -> Vec<TarEntry> {
    let bytes = fs::read(path).unwrap();
    let tar = gunzip_stored(&bytes);
    let mut pos = 0usize;
    let mut entries: Vec<TarEntry> = Vec::new();
    while pos + 512 <= tar.len() {
        let header = &tar[pos..pos + 512];
        if header.iter().all(|byte| *byte == 0) {
            break;
        }
        let name = field_str(&header[0..100]);
        let prefix = field_str(&header[345..500]);
        let name = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let size = parse_octal(&header[124..136]);
        let kind = header[156];
        pos += 512;
        let body = tar[pos..pos + size].to_vec();
        pos += size.div_ceil(512) * 512;
        entries.push(TarEntry { name, body, kind });
    }
    entries
}

#[cfg(unix)]
pub fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}
