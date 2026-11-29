//! Parity tests for `OutputValidator`.
//!
//! Trace: RT-13. Mirrors `core/tests/test_hallucination_detection.py`
//! (`TestOutputValidatorHallucinationDetection`) and the Go validator tests
//! (key validation, max length, schema subset, combined validation).

use hive_orchestrator::OutputValidator;
use serde_json::json;

const VALIDATOR_SCHEMA: fn() -> serde_json::Value = || {
    json!({
        "type": "object",
        "required": ["name", "tags"],
        "properties": {
            "name": {"type": "string", "minLength": 2, "pattern": "^[a-z]+$"},
            "tags": {"type": "array", "items": {"type": "string"}},
            "score": {"type": "number", "minimum": 0, "maximum": 100}
        },
        "additionalProperties": false
    })
};

// Parity: core/tests/test_hallucination_detection.py::TestOutputValidatorHallucinationDetection::test_detects_code_anywhere_in_output
#[test]
fn detects_code_anywhere_in_output() {
    let validator = OutputValidator::new();
    let padding = "Normal text content. ".repeat(50);
    let code = "\ndef suspicious_function():\n    pass\n";
    let result =
        validator.validate_no_hallucination(&json!({ "result": format!("{padding}{code}") }));
    assert!(result.success);
    assert_eq!(result.error(), "");
}

// Parity: core/tests/test_hallucination_detection.py::TestOutputValidatorHallucinationDetection::test_contains_code_indicators_full_check
#[test]
fn contains_code_indicators_full_check() {
    let validator = OutputValidator::new();
    let content = format!("{}import os", "A".repeat(600));
    assert!(validator.contains_code_indicators(&content));
}

// Parity: core/tests/test_hallucination_detection.py::TestOutputValidatorHallucinationDetection::test_contains_code_indicators_sampling
#[test]
fn contains_code_indicators_sampling() {
    let validator = OutputValidator::new();
    let size = 50_000usize;
    let code_position = 3 * size / 4;
    let content = format!(
        "{}class HiddenClass:{}",
        "A".repeat(code_position),
        "B".repeat(size - code_position - 18)
    );
    assert!(validator.contains_code_indicators(&content));
}

// Parity: core/tests/test_hallucination_detection.py::TestOutputValidatorHallucinationDetection::test_no_false_positive_for_clean_text
#[test]
fn no_false_positive_for_clean_text() {
    let validator = OutputValidator::new();
    let content = "This is a perfectly normal document. ".repeat(300);
    assert!(!validator.contains_code_indicators(&content));
}

// Parity: core/tests/test_hallucination_detection.py::TestOutputValidatorHallucinationDetection::test_detects_multiple_languages
#[test]
fn detects_multiple_languages() {
    let validator = OutputValidator::new();
    for code in [
        "function test() {}",
        "const x = 5;",
        "SELECT * FROM users",
        "DROP TABLE data",
        "<script>",
        "<?php",
    ] {
        assert!(validator.contains_code_indicators(code), "missed {code:?}");
    }
}

// Parity-exempt: upstream has no pytest for `validate_output_keys`; semantics
// come from `validator.py`.
#[test]
fn validate_output_keys() {
    let validator = OutputValidator::new();

    let result =
        validator.validate_output_keys(&json!({"name": "ok"}), &["name", "missing"], false, &[]);
    assert!(!result.success);
    assert_eq!(result.error(), "Missing required output key: 'missing'");

    let result = validator.validate_output_keys(
        &json!({"none": null, "blank": "   "}),
        &["none", "blank"],
        false,
        &[],
    );
    assert!(!result.success);
    assert_eq!(
        result.error(),
        "Output key 'none' is None; Output key 'blank' is empty string"
    );

    let result = validator.validate_output_keys(
        &json!({"none": null, "blank": "   ", "text": ""}),
        &["none", "blank"],
        false,
        &["none", "blank"],
    );
    assert!(result.success, "{:?}", result.errors);

    let result = validator.validate_output_keys(&json!({"text": ""}), &["text"], true, &[]);
    assert!(result.success, "{:?}", result.errors);

    let result = validator.validate_output_keys(&json!(null), &["anything"], false, &[]);
    assert_eq!(result.error(), "Output is not a dict, got NoneType");
}

// Parity-exempt: upstream has no pytest for the length cap.
#[test]
fn validate_no_hallucination_max_length() {
    let validator = OutputValidator::new();

    let allowed = json!({"text": "x".repeat(50_000)});
    assert!(validator.validate_no_hallucination(&allowed).success);

    let too_long = json!({"text": "x".repeat(50_001), "other": 1});
    let result = validator.validate_no_hallucination(&too_long);
    assert!(!result.success);
    assert_eq!(
        result.error(),
        "Output key 'text' exceeds max length (50001 > 50000)"
    );

    let result = validator.validate_no_hallucination_with_max(&too_long, 10);
    assert!(result.error().contains("50001 > 10"));
}

// Parity-exempt: upstream `validate_schema` depends on the optional
// `jsonschema` package; this pins the supported subset and its messages.
#[test]
fn validate_schema_subset() {
    let validator = OutputValidator::new();
    let schema = VALIDATOR_SCHEMA();

    let valid = json!({"name": "hive", "tags": ["a", "b"], "score": 42});
    assert!(
        validator.validate_schema(&valid, &schema).success,
        "{:?}",
        validator.validate_schema(&valid, &schema).errors
    );

    let invalid = json!({
        "name": "H",
        "tags": ["a", 7],
        "score": 101,
        "extra": true
    });
    let result = validator.validate_schema(&invalid, &schema);
    assert!(!result.success);
    let errors = result.error();
    for fragment in [
        "name: \"H\" is too short",
        "name: \"H\" does not match \"^[a-z]+$\"",
        "tags.1: 7 is not of type 'string'",
        "score: 101 is greater than the maximum of 100",
        "root: Additional properties are not allowed ('extra' was unexpected)",
    ] {
        assert!(
            errors.contains(fragment),
            "errors {errors:?} missing {fragment:?}"
        );
    }

    let missing = validator.validate_schema(&json!({}), &schema);
    assert!(
        missing
            .error()
            .contains("root: 'name' is a required property"),
        "{:?}",
        missing.errors
    );
}

// Parity-exempt: upstream has no pytest for `validate_all` ordering.
#[test]
fn validate_all() {
    let validator = OutputValidator::new();
    let output = json!({"text": "x".repeat(50_001)});

    let result = validator.validate_all(
        &output,
        &["text", "missing"],
        Some(&json!({
            "type": "object",
            "properties": {"text": {"type": "string"}}
        })),
        true,
        &[],
    );
    assert!(!result.success);
    assert_eq!(
        result.error(),
        "Missing required output key: 'missing'; Output key 'text' exceeds max length (50001 > 50000)"
    );

    let ok = validator.validate_all(&json!({"text": "hello"}), &[], None, true, &[]);
    assert!(ok.success);
    assert_eq!(ok.error(), "");
}

// Parity-exempt: R-013 non-ASCII boundaries for minLength/maxLength.
#[test]
fn schema_lengths_use_characters() {
    let validator = OutputValidator::new();
    let schema = json!({
        "type": "object",
        "properties": {"text": {"type": "string", "minLength": 2, "maxLength": 3}}
    });

    assert!(
        validator
            .validate_schema(&json!({"text": "éé"}), &schema)
            .success
    );
    assert!(
        !validator
            .validate_schema(&json!({"text": "é"}), &schema)
            .success
    );
    assert!(
        !validator
            .validate_schema(&json!({"text": "😀😀😀😀"}), &schema)
            .success
    );
}

// Parity: core/tests/test_hallucination_detection.py::TestOutputValidatorHallucinationDetection
// (schema enum/const/boolean/integer type coverage).
#[test]
fn schema_enum_const_and_types() {
    let validator = OutputValidator::new();
    let schema = json!({
        "type": "object",
        "properties": {
            "mode": {"enum": ["a", "b"]},
            "kind": {"const": "fixed"},
            "count": {"type": "integer"},
            "flag": {"type": "boolean"},
            "maybe": {"type": ["string", "null"]}
        }
    });

    let valid = json!({
        "mode": "a",
        "kind": "fixed",
        "count": 1.0,
        "flag": true,
        "maybe": null
    });
    assert!(
        validator.validate_schema(&valid, &schema).success,
        "{:?}",
        validator.validate_schema(&valid, &schema).errors
    );

    let invalid = json!({
        "mode": "c",
        "kind": "other",
        "count": 1.5,
        "flag": 1,
        "maybe": 3
    });
    let errors = validator.validate_schema(&invalid, &schema).error();
    assert!(errors.contains("is not one of"), "{errors}");
    assert!(errors.contains("is not const"), "{errors}");
    assert!(errors.contains("is not of type 'integer'"), "{errors}");
    assert!(errors.contains("is not of type 'boolean'"), "{errors}");
}
