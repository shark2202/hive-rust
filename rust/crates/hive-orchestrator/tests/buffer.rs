//! Parity tests for `DataBuffer`.
//!
//! Trace: RT-13. Mirrors `core/tests/test_hallucination_detection.py`
//! (`TestDataBufferHallucinationDetection`, `TestEdgeCases`) plus the Go
//! buffer tests and the permission-view semantics from `node.py`.

use hive_orchestrator::{DataBuffer, DataBufferError};
use serde_json::json;

const CODE_AT_START: &str = "```python\nimport os\ndef hack(): pass\n```";

fn expect_suspicious(result: Result<(), DataBufferError>) {
    match result {
        Err(error) => {
            assert!(
                error.to_string().contains("hallucinated code"),
                "error {error:?} does not mention hallucinated code"
            );
        }
        Ok(()) => panic!("expected DataBufferWriteError, got success"),
    }
}

// Parity: core/tests/test_hallucination_detection.py::TestDataBufferHallucinationDetection::test_detects_code_at_start
#[test]
fn detects_code_at_start() {
    let buffer = DataBuffer::new();
    let content = format!("{CODE_AT_START}{}", "A".repeat(6000));
    expect_suspicious(buffer.write("output", content));
}

// Parity: core/tests/test_hallucination_detection.py::TestDataBufferHallucinationDetection::test_detects_code_in_middle
#[test]
fn detects_code_in_middle() {
    let buffer = DataBuffer::new();
    let padding_start = "A".repeat(600);
    let code = "\n```python\nimport os\ndef malicious(): pass\n```\n";
    let padding_end = "B".repeat(5000);
    expect_suspicious(buffer.write("output", format!("{padding_start}{code}{padding_end}")));
}

// Parity: core/tests/test_hallucination_detection.py::TestDataBufferHallucinationDetection::test_detects_code_at_end
#[test]
fn detects_code_at_end() {
    let buffer = DataBuffer::new();
    let content = format!(
        "{}\n```python\nclass Exploit:\n    pass\n```",
        "A".repeat(5500)
    );
    expect_suspicious(buffer.write("output", content));
}

// Parity: core/tests/test_hallucination_detection.py::TestDataBufferHallucinationDetection::test_detects_javascript_code
#[test]
fn detects_javascript_code() {
    let buffer = DataBuffer::new();
    let content = format!(
        "{}\nfunction malicious() {{ require('child_process'); }}\n{}",
        "A".repeat(600),
        "B".repeat(5000)
    );
    expect_suspicious(buffer.write("output", content));
}

// Parity: core/tests/test_hallucination_detection.py::TestDataBufferHallucinationDetection::test_detects_sql_injection
#[test]
fn detects_sql_injection() {
    let buffer = DataBuffer::new();
    let content = format!(
        "{}\nDROP TABLE users; SELECT * FROM passwords;\n{}",
        "A".repeat(600),
        "B".repeat(5000)
    );
    expect_suspicious(buffer.write("output", content));
}

// Parity: core/tests/test_hallucination_detection.py::TestDataBufferHallucinationDetection::test_detects_script_injection
#[test]
fn detects_script_injection() {
    let buffer = DataBuffer::new();
    let content = format!(
        "{}\n<script>alert('xss')</script>\n{}",
        "A".repeat(600),
        "B".repeat(5000)
    );
    expect_suspicious(buffer.write("output", content));
}

// Parity: core/tests/test_hallucination_detection.py::TestDataBufferHallucinationDetection::test_allows_short_strings_without_validation
#[test]
fn allows_short_strings_without_validation() {
    let buffer = DataBuffer::new();
    let content = "def hello(): pass";
    buffer.write("output", content).expect("short string");
    assert_eq!(buffer.read("output").expect("read"), json!(content));
}

// Parity: core/tests/test_hallucination_detection.py::TestDataBufferHallucinationDetection::test_allows_long_strings_without_code
#[test]
fn allows_long_strings_without_code() {
    let buffer = DataBuffer::new();
    let content = "This is a long text document. ".repeat(500);
    buffer
        .write("output", content.clone())
        .expect("clean long string");
    assert_eq!(buffer.read("output").expect("read"), json!(content));
}

// Parity: core/tests/test_hallucination_detection.py::TestDataBufferHallucinationDetection::test_validate_false_bypasses_check
#[test]
fn validate_false_bypasses_check() {
    let buffer = DataBuffer::new();
    let content = format!("{CODE_AT_START}{}", "A".repeat(6000));
    buffer
        .write_with_validation("output", json!(content.clone()), false)
        .expect("validate=false bypasses screening");
    assert_eq!(buffer.read("output").expect("read"), json!(content));
}

// Parity: core/tests/test_hallucination_detection.py::TestDataBufferHallucinationDetection::test_sampling_for_very_long_strings
#[test]
fn samples_very_long_strings() {
    let buffer = DataBuffer::new();
    let size = 50_000usize;
    let code_position = 3 * size / 4;
    let content = format!(
        "{}def hidden_code(): pass{}",
        "A".repeat(code_position),
        "B".repeat(size - code_position - 25)
    );
    expect_suspicious(buffer.write("output", content));
}

// Parity: core/tests/test_hallucination_detection.py::TestEdgeCases::test_empty_string
#[test]
fn edge_empty_string() {
    let buffer = DataBuffer::new();
    buffer.write("output", "").expect("empty string");
    assert_eq!(buffer.read("output").expect("read"), json!(""));
}

// Parity: core/tests/test_hallucination_detection.py::TestEdgeCases::test_non_string_values
#[test]
fn edge_non_string_values() {
    let buffer = DataBuffer::new();
    buffer.write("number", json!(12_345)).expect("number");
    buffer.write("list", json!([1, 2, 3])).expect("list");
    buffer.write("dict", json!({"key": "value"})).expect("dict");
    buffer.write("boolean", json!(true)).expect("bool");
    assert_eq!(buffer.read("number").expect("read"), json!(12_345));
    assert_eq!(buffer.read("list").expect("read"), json!([1, 2, 3]));
}

// Parity: core/tests/test_hallucination_detection.py::TestEdgeCases::test_exactly_5000_chars
#[test]
fn edge_exactly_5000_chars() {
    let buffer = DataBuffer::new();
    let content = format!("def code(): pass{}", "A".repeat(5000 - 16));
    assert_eq!(content.chars().count(), 5000);
    buffer
        .write("output", content.clone())
        .expect("exactly 5000 chars");
    assert_eq!(buffer.read("output").expect("read"), json!(content));
}

// Parity: core/tests/test_hallucination_detection.py::TestEdgeCases::test_5001_chars_triggers_validation
#[test]
fn edge_5001_chars_triggers_validation() {
    let buffer = DataBuffer::new();
    let content = format!("def code(): pass{}", "A".repeat(5001 - 16));
    assert_eq!(content.chars().count(), 5001);
    expect_suspicious(buffer.write("output", content));
}

// Parity-exempt: upstream has no pytest for the permission view; semantics come
// from `DataBuffer.with_permissions`.
#[test]
fn permissions_view() {
    let parent = DataBuffer::new();
    parent.write("shared", "value").expect("parent write");

    let view = parent.with_permissions(&["shared"], &["scoped"]);
    assert_eq!(view.read("shared").expect("view read"), json!("value"));
    assert!(matches!(
        view.read("missing"),
        Err(DataBufferError::ReadDenied(key)) if key == "missing"
    ));

    view.write("scoped", "ok").expect("view write scoped");
    assert_eq!(parent.read("scoped").expect("parent read"), json!("ok"));
    assert!(matches!(
        view.write("shared", "nope"),
        Err(DataBufferError::WriteDenied(key)) if key == "shared"
    ));

    let all = view.read_all();
    assert_eq!(all.len(), 1);
    assert_eq!(all.get("shared"), Some(&json!("value")));
    assert_eq!(view.keys(), vec!["shared".to_owned()]);
    assert!(view.contains_key("shared"));
    assert!(!view.contains_key("scoped"));
}

// Parity-exempt: merge/typed/snapshot helpers are Rust runtime seams composed
// from `write`/`read_all`.
#[test]
fn merge_overwrites_and_snapshot_is_deterministic() {
    let buffer = DataBuffer::new();
    buffer.write("a", 1).expect("write a");
    buffer
        .merge(vec![("a".to_owned(), json!(2)), ("b".to_owned(), json!(3))])
        .expect("merge");
    assert_eq!(buffer.read("a").expect("read a"), json!(2));
    assert_eq!(buffer.read("b").expect("read b"), json!(3));

    let snapshot = buffer.snapshot();
    assert_eq!(
        snapshot.keys().cloned().collect::<Vec<_>>(),
        vec!["a".to_owned(), "b".to_owned()]
    );
    assert_eq!(buffer.snapshot_json(), json!({"a": 2, "b": 3}));

    buffer.write("n", 41).expect("write n");
    assert_eq!(buffer.read_typed::<u32>("n").expect("typed"), Some(41));
    assert_eq!(buffer.read_typed::<u32>("missing").expect("missing"), None);

    let other = DataBuffer::new();
    other.write("b", 9).expect("other b");
    other.write("c", 10).expect("other c");
    buffer.merge_from(&other).expect("merge_from");
    assert_eq!(buffer.read("b").expect("read b"), json!(9));
    assert_eq!(buffer.read("c").expect("read c"), json!(10));
}

#[test]
fn write_locked_serializes_per_key() {
    let buffer = DataBuffer::new();
    buffer
        .write_locked("output", "ok", true)
        .expect("locked write");
    assert_eq!(buffer.read("output").expect("read"), json!("ok"));
}

// Parity-exempt: R-013 non-ASCII boundary — thresholds count characters, not
// UTF-8 bytes.
#[test]
fn non_ascii_threshold_uses_character_count() {
    let allowed = DataBuffer::new();
    let content = format!("{}def ", "😀".repeat(4996));
    assert_eq!(content.chars().count(), 5000);
    allowed
        .write("output", content)
        .expect("exactly 5000 characters is allowed");

    let rejected = DataBuffer::new();
    let content = format!("{}def ", "😀".repeat(4997));
    assert_eq!(content.chars().count(), 5001);
    expect_suspicious(rejected.write("output", content));
}
