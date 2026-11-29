//! `events.jsonl` tail reads, backward paging cursors and field truncation.
//!
//! Parity: `tests/test_events_history_tail.py` and
//! `tests/test_events_history_page.py`; implementation
//! `framework/server/routes_sessions.py`.

use std::fs;
use std::path::Path;

use hive_eventbus::history::{
    EVENTS_HISTORY_MAX_FIELD_BYTES, EVENTS_HISTORY_REVERSE_TAIL_THRESHOLD_BYTES,
    count_events_total, read_events_page, read_events_tail, truncate_large_event,
};
use serde_json::{Value, json};
use tempfile::TempDir;

fn write_jsonl(path: &Path, count: usize, line_padding: usize, trailing_newline: bool) {
    let pad = "x".repeat(line_padding);
    let mut lines = Vec::with_capacity(count);
    for index in 0..count {
        let value = if line_padding == 0 {
            json!({"i": index})
        } else {
            json!({"i": index, "pad": pad})
        };
        lines.push(serde_json::to_string(&value).expect("serialize fixture"));
    }
    let mut text = lines.join("\n");
    if trailing_newline && count > 0 {
        text.push('\n');
    }
    fs::write(path, text).expect("write fixture");
}

fn index_of(value: &Value) -> i64 {
    value["i"].as_i64().expect("fixture i")
}

fn page_all(path: &Path, limit: usize) -> (i64, Vec<Vec<i64>>, Vec<i64>) {
    let mut pages: Vec<Vec<i64>> = Vec::new();
    let mut seqs_by_page: Vec<Vec<i64>> = Vec::new();

    let first = read_events_page(path, limit, None).expect("first page");
    let returned = first.events.len();
    let start_index = if returned == 0 {
        1
    } else {
        (first.total - returned as i64 + 1).max(1)
    };
    pages.push(first.events.iter().map(index_of).collect());
    seqs_by_page.push((0..returned).map(|k| start_index + k as i64).collect());

    let mut before_offset = first.start_offset;
    let mut before_index = start_index;
    while before_offset > 0 {
        let page = read_events_page(path, limit, Some(before_offset)).expect("cursor page");
        let returned = page.events.len();
        let page_start = (before_index - returned as i64).max(1);
        pages.push(page.events.iter().map(index_of).collect());
        seqs_by_page.push((0..returned).map(|k| page_start + k as i64).collect());
        before_offset = page.start_offset;
        before_index = page_start;
    }

    let flat_seqs: Vec<i64> = seqs_by_page.iter().rev().flatten().copied().collect();
    (first.total, pages, flat_seqs)
}

#[test]
fn small_file_paging_stitches_without_gaps_or_overlaps() {
    // Parity: tests/test_events_history_page.py::test_small_file_paging
    let dir = TempDir::new().expect("tempdir");
    for (count, limit) in [
        (0_usize, 5_usize),
        (1, 5),
        (5, 5),
        (10, 5),
        (12, 5),
        (50, 10),
        (3, 500),
    ] {
        for trailing in [true, false] {
            let path = dir
                .path()
                .join(format!("page_{count}_{limit}_{trailing}.jsonl"));
            write_jsonl(&path, count, 0, trailing);
            let (total, pages, seqs) = page_all(&path, limit);

            let mut stitched: Vec<i64> = Vec::new();
            for page in &pages {
                let mut combined = page.clone();
                combined.extend_from_slice(&stitched);
                stitched = combined;
            }
            assert_eq!(
                stitched,
                (0..count as i64).collect::<Vec<_>>(),
                "count={count} limit={limit}"
            );
            assert_eq!(total, count as i64);
            assert_eq!(seqs, (1..=count as i64).collect::<Vec<_>>());
            if count > 0 {
                assert_eq!(seqs.last().copied(), Some(count as i64));
            }
            assert!(pages.iter().all(|page| page.len() <= limit));
        }
    }
}

#[test]
fn large_file_paging_crosses_threshold_in_six_pages() {
    // Parity: tests/test_events_history_page.py::test_large_file_paging_crosses_threshold
    let dir = TempDir::new().expect("tempdir");
    for trailing in [true, false] {
        let path = dir.path().join(format!("large_{trailing}.jsonl"));
        write_jsonl(&path, 300, 8192, trailing);
        assert!(
            fs::metadata(&path).expect("metadata").len()
                > EVENTS_HISTORY_REVERSE_TAIL_THRESHOLD_BYTES
        );

        let (total, pages, seqs) = page_all(&path, 50);
        let mut stitched: Vec<i64> = Vec::new();
        for page in &pages {
            let mut combined = page.clone();
            combined.extend_from_slice(&stitched);
            stitched = combined;
        }
        assert_eq!(stitched, (0..300).collect::<Vec<_>>());
        assert_eq!(total, 300);
        assert_eq!(seqs, (1..=300).collect::<Vec<_>>());
        assert_eq!(pages.len(), 6);
        assert_eq!(pages.iter().map(Vec::len).sum::<usize>(), 300);
    }
}

#[test]
fn first_page_is_the_tail_and_cursor_pages_report_minus_one() {
    // Parity: tests/test_events_history_page.py::test_first_page_is_the_tail /
    // test_total_not_recomputed_on_cursor_pages
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("events.jsonl");
    write_jsonl(&path, 100, 0, true);
    let first = read_events_page(&path, 10, None).expect("tail page");
    assert_eq!(
        first.events.iter().map(index_of).collect::<Vec<_>>(),
        (90..100).collect::<Vec<_>>()
    );
    assert_eq!(first.total, 100);
    assert!(first.start_offset > 0);

    let cursor = read_events_page(&path, 10, Some(first.start_offset)).expect("cursor page");
    assert_eq!(cursor.total, -1);
    assert_eq!(
        cursor.events.iter().map(index_of).collect::<Vec<_>>(),
        (80..90).collect::<Vec<_>>()
    );
}

#[test]
fn final_page_offset_is_zero_and_offset_zero_is_empty() {
    // Parity: tests/test_events_history_page.py::test_final_page_signals_no_more /
    // test_missing_offset_zero_is_empty
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("events.jsonl");
    write_jsonl(&path, 12, 0, true);

    let (_, start_offset, _) = {
        let page = read_events_page(&path, 5, None).expect("tail");
        (page.events, page.start_offset, page.total)
    };
    let mut offset = start_offset;
    while offset > 0 {
        let page = read_events_page(&path, 5, Some(offset)).expect("page");
        offset = page.start_offset;
    }
    assert_eq!(offset, 0);

    let empty = read_events_page(&path, 5, Some(0)).expect("offset zero");
    assert!(empty.events.is_empty());
    assert_eq!(empty.start_offset, 0);
    assert_eq!(empty.total, -1);
}

#[test]
fn tail_empty_under_over_limit_and_blank_lines() {
    // Parity: tests/test_events_history_tail.py::test_empty_file /
    // test_small_file_under_limit / test_small_file_over_limit_returns_tail /
    // test_blank_lines_ignored
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("events.jsonl");
    fs::write(&path, "").expect("empty");
    let tail = read_events_tail(&path, 2000).expect("empty tail");
    assert!(tail.events.is_empty());
    assert_eq!(tail.total, 0);
    assert!(!tail.truncated);

    write_jsonl(&path, 5, 0, true);
    let tail = read_events_tail(&path, 2000).expect("under limit");
    assert_eq!(
        tail.events.iter().map(index_of).collect::<Vec<_>>(),
        vec![0, 1, 2, 3, 4]
    );
    assert_eq!(tail.total, 5);
    assert!(!tail.truncated);

    write_jsonl(&path, 100, 0, true);
    let tail = read_events_tail(&path, 10).expect("over limit");
    assert_eq!(
        tail.events.iter().map(index_of).collect::<Vec<_>>(),
        (90..100).collect::<Vec<_>>()
    );
    assert_eq!(tail.total, 100);
    assert!(tail.truncated);

    fs::write(&path, "{\"i\":0}\n\n{\"i\":1}\n   \n{\"i\":2}\n").expect("blank lines");
    let tail = read_events_tail(&path, 2000).expect("blank lines");
    assert_eq!(
        tail.events.iter().map(index_of).collect::<Vec<_>>(),
        vec![0, 1, 2]
    );
    assert_eq!(tail.total, 3);
}

#[test]
fn tail_handles_missing_trailing_newline_small_and_large() {
    // Parity: tests/test_events_history_tail.py::test_no_trailing_newline_small
    // and test_large_file_no_trailing_newline
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("small.jsonl");
    fs::write(&path, "{\"i\":0}\n{\"i\":1}").expect("small");
    let tail = read_events_tail(&path, 2000).expect("small tail");
    assert_eq!(
        tail.events.iter().map(index_of).collect::<Vec<_>>(),
        vec![0, 1]
    );
    assert_eq!(tail.total, 2);

    let large = dir.path().join("large.jsonl");
    let line_count = (EVENTS_HISTORY_REVERSE_TAIL_THRESHOLD_BYTES / 4096) as usize + 5;
    let pad = "x".repeat(4096 - 64);
    let mut text = String::new();
    for index in 0..line_count {
        if index + 1 == line_count {
            text.push_str(&serde_json::to_string(&json!({"i": index, "pad": pad})).expect("line"));
        } else {
            text.push_str(&serde_json::to_string(&json!({"i": index, "pad": pad})).expect("line"));
            text.push('\n');
        }
    }
    fs::write(&large, text).expect("large fixture");
    assert!(
        fs::metadata(&large).expect("metadata").len() > EVENTS_HISTORY_REVERSE_TAIL_THRESHOLD_BYTES
    );
    let tail = read_events_tail(&large, 3).expect("large tail");
    assert_eq!(
        tail.events.iter().map(index_of).collect::<Vec<_>>(),
        vec![
            line_count as i64 - 3,
            line_count as i64 - 2,
            line_count as i64 - 1
        ]
    );
    assert_eq!(tail.total, line_count as u64);
}

#[test]
fn large_tail_limit_larger_than_file_and_small_limits() {
    // Parity: tests/test_events_history_tail.py::test_large_file_limit_larger_than_file
    // and test_small_path_various_limits
    let dir = TempDir::new().expect("tempdir");
    let large = dir.path().join("large.jsonl");
    let line_count = (EVENTS_HISTORY_REVERSE_TAIL_THRESHOLD_BYTES / 4096) as usize + 3;
    write_jsonl(&large, line_count, 4096 - 64, true);
    assert!(
        fs::metadata(&large).expect("metadata").len() > EVENTS_HISTORY_REVERSE_TAIL_THRESHOLD_BYTES
    );
    let tail = read_events_tail(&large, line_count + 100).expect("large tail");
    assert_eq!(tail.events.len(), line_count);
    assert_eq!(tail.total, line_count as u64);
    assert!(!tail.truncated);

    let small = dir.path().join("small.jsonl");
    write_jsonl(&small, 20, 0, true);
    for limit in [1_usize, 2, 7] {
        let tail = read_events_tail(&small, limit).expect("small tail");
        assert_eq!(
            tail.events.iter().map(index_of).collect::<Vec<_>>(),
            ((20 - limit)..20)
                .map(|value| value as i64)
                .collect::<Vec<_>>()
        );
        assert_eq!(tail.total, 20);
        assert!(tail.truncated);
    }
}

#[test]
fn corrupted_log_lines_are_skipped() {
    // Parity-exempt: corrupted-log robustness (bad JSON lines are skipped by
    // both upstream readers; no dedicated Python fixture).
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("events.jsonl");
    fs::write(&path, "{\"i\":0}\nnot-json\n{\"i\":2}\n{\"i\":\n").expect("corrupt log");

    let tail = read_events_tail(&path, 10).expect("tail");
    assert_eq!(
        tail.events.iter().map(index_of).collect::<Vec<_>>(),
        vec![0, 2]
    );
    assert_eq!(tail.total, 4);
    assert!(tail.truncated);

    let page = read_events_page(&path, 10, None).expect("page");
    assert_eq!(
        page.events.iter().map(index_of).collect::<Vec<_>>(),
        vec![0, 2]
    );
    assert_eq!(page.total, 4);
    assert_eq!(
        count_events_total(&path, fs::metadata(&path).expect("meta").len()).expect("count"),
        4
    );
}

#[test]
fn truncate_large_event_parity() {
    // Parity: tests/test_events_history_tail.py::test_truncate_*
    let event = json!({
        "type": "context_usage_updated",
        "data": {"usage_pct": 42, "full_request": {"messages": ["small"]}},
    });
    let output = truncate_large_event(&event);
    assert_eq!(output["data"]["usage_pct"], Value::from(42));
    assert_eq!(
        output["data"]["full_request"],
        json!({"_truncated": true, "_reason": "diagnostic_field"})
    );
    // The input is not mutated.
    assert_eq!(
        event["data"]["full_request"],
        json!({"messages": ["small"]})
    );

    let big = "x".repeat(EVENTS_HISTORY_MAX_FIELD_BYTES + 1000);
    let event = json!({
        "type": "tool_call_completed",
        "data": {"tool_name": "t", "result": {"blob": big}},
    });
    let output = truncate_large_event(&event);
    assert_eq!(output["data"]["tool_name"], Value::from("t"));
    assert_eq!(output["data"]["result"]["_truncated"], Value::from(true));
    assert!(
        output["data"]["result"]["_original_bytes"]
            .as_u64()
            .expect("size")
            > EVENTS_HISTORY_MAX_FIELD_BYTES as u64
    );

    let small = json!({"type": "client_input_received", "data": {"content": "hello"}});
    assert_eq!(truncate_large_event(&small), small);
    assert_eq!(
        truncate_large_event(&json!({"type": "x"})),
        json!({"type": "x"})
    );
    assert_eq!(
        truncate_large_event(&json!({"type": "x", "data": null})),
        json!({"type": "x", "data": null})
    );
}
