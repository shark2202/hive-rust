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
        "name: 'H' is too short",
        "name: 'H' does not match '^[a-z]+$'",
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
    assert!(errors.contains("was expected"), "{errors}");
    assert!(errors.contains("is not of type 'integer'"), "{errors}");
    assert!(errors.contains("is not of type 'boolean'"), "{errors}");
}

// Parity-exempt: non-object input to `validate_no_hallucination` raises
// AttributeError upstream; the Rust API returns a failed ValidationResult with
// the same message.
#[test]
fn validate_no_hallucination_non_object() {
    let validator = OutputValidator::new();
    for (value, type_name) in [
        (json!(null), "NoneType"),
        (json!(1), "int"),
        (json!(1.5), "float"),
        (json!("x"), "str"),
        (json!([1, 2]), "list"),
        (json!(true), "bool"),
    ] {
        let result = validator.validate_no_hallucination(&value);
        assert!(!result.success, "value {value:?} should fail");
        assert_eq!(
            result.error(),
            format!("'{type_name}' object has no attribute 'items'")
        );
    }
}

// Parity-exempt: error text is pinned to Python `jsonschema` 4.x `repr`.
#[test]
fn schema_error_text_matches_python_repr() {
    let validator = OutputValidator::new();
    assert_eq!(
        validator
            .validate_schema(&json!("x"), &json!({"minLength": 2}))
            .error(),
        "root: 'x' is too short"
    );
    assert_eq!(
        validator
            .validate_schema(&json!(true), &json!({"type": "string"}))
            .error(),
        "root: True is not of type 'string'"
    );
    assert_eq!(
        validator
            .validate_schema(&json!(null), &json!({"type": "string"}))
            .error(),
        "root: None is not of type 'string'"
    );
    assert_eq!(
        validator
            .validate_schema(&json!(null), &json!({"enum": ["a", "b"]}))
            .error(),
        "root: None is not one of ['a', 'b']"
    );
    assert_eq!(
        validator
            .validate_schema(&json!(2), &json!({"const": 1}))
            .error(),
        "root: 1 was expected"
    );
}

// Parity-exempt: pins the full Draft 7 keyword set the verifier flagged.
#[test]
fn schema_combinators_and_references() {
    let validator = OutputValidator::new();
    let instance = json!({});

    assert_eq!(
        validator
            .validate_schema(
                &instance,
                &json!({"oneOf": [{"required": ["a"]}, {"required": ["b"]}]})
            )
            .error(),
        "root: {} is not valid under any of the given schemas"
    );
    assert_eq!(
        validator
            .validate_schema(
                &json!({}),
                &json!({"oneOf": [{"type": "object"}, {"required": []}]})
            )
            .error(),
        "root: {} is valid under each of {'required': []}, {'type': 'object'}"
    );
    assert_eq!(
        validator
            .validate_schema(
                &json!(true),
                &json!({"anyOf": [{"type": "string"}, {"type": "integer"}]})
            )
            .error(),
        "root: True is not valid under any of the given schemas"
    );
    assert_eq!(
        validator
            .validate_schema(
                &json!({"a": 1}),
                &json!({"allOf": [{"properties": {"a": {"type": "string"}}}]})
            )
            .error(),
        "a: 1 is not of type 'string'"
    );
    assert_eq!(
        validator
            .validate_schema(&json!("x"), &json!({"not": {"type": "string"}}))
            .error(),
        "root: 'x' should not be valid under {'type': 'string'}"
    );

    let ref_schema = json!({
        "definitions": {"s": {"type": "string"}},
        "$ref": "#/definitions/s"
    });
    assert_eq!(
        validator.validate_schema(&json!(1), &ref_schema).error(),
        "root: 1 is not of type 'string'"
    );
    assert!(validator.validate_schema(&json!("ok"), &ref_schema).success);
    let missing = validator.validate_schema(&json!(1), &json!({"$ref": "#/definitions/nope"}));
    assert!(!missing.success);
    assert!(
        missing.error().contains("cannot be resolved"),
        "{:?}",
        missing.errors
    );
}

// Parity-exempt: pins object/array/number keyword messages.
#[test]
fn schema_object_array_number_keywords() {
    let validator = OutputValidator::new();

    assert_eq!(
        validator
            .validate_schema(
                &json!({"x1": "no"}),
                &json!({"patternProperties": {"^x": {"type": "integer"}}})
            )
            .error(),
        "x1: 'no' is not of type 'integer'"
    );
    assert_eq!(
        validator
            .validate_schema(
                &json!({"a": 1}),
                &json!({"dependencies": {"a": ["b", "c"]}})
            )
            .errors,
        vec![
            "root: 'b' is a dependency of 'a'".to_owned(),
            "root: 'c' is a dependency of 'a'".to_owned(),
        ]
    );
    assert_eq!(
        validator
            .validate_schema(
                &json!({"a": 1}),
                &json!({"dependencies": {"a": {"required": ["b"]}}})
            )
            .error(),
        "root: 'b' is a required property"
    );
    assert_eq!(
        validator
            .validate_schema(
                &json!({"Bad": 1}),
                &json!({"propertyNames": {"pattern": "^[a-z]+$"}})
            )
            .error(),
        "root: 'Bad' does not match '^[a-z]+$'"
    );
    assert_eq!(
        validator
            .validate_schema(
                &json!(["a", "b"]),
                &json!({"contains": {"type": "integer"}})
            )
            .error(),
        "root: None of ['a', 'b'] are valid under the given schema"
    );
    assert_eq!(
        validator
            .validate_schema(&json!([1, 2, 1]), &json!({"uniqueItems": true}))
            .error(),
        "root: [1, 2, 1] has non-unique elements"
    );
    assert_eq!(
        validator
            .validate_schema(&json!(7), &json!({"multipleOf": 3}))
            .error(),
        "root: 7 is not a multiple of 3"
    );
    assert_eq!(
        validator
            .validate_schema(&json!(5), &json!({"exclusiveMinimum": 5}))
            .error(),
        "root: 5 is less than or equal to the minimum of 5"
    );
    assert_eq!(
        validator
            .validate_schema(&json!(5), &json!({"exclusiveMaximum": 5}))
            .error(),
        "root: 5 is greater than or equal to the maximum of 5"
    );
    assert_eq!(
        validator
            .validate_schema(&json!([1]), &json!({"minItems": 2}))
            .error(),
        "root: [1] is too short"
    );
    assert_eq!(
        validator
            .validate_schema(&json!([1, 2]), &json!({"maxItems": 1}))
            .error(),
        "root: [1, 2] is too long"
    );
    assert_eq!(
        validator
            .validate_schema(&json!({"a": 1}), &json!({"minProperties": 2}))
            .error(),
        "root: {'a': 1} does not have enough properties"
    );
    assert_eq!(
        validator
            .validate_schema(&json!({"a": 1, "b": 2}), &json!({"maxProperties": 1}))
            .error(),
        "root: {'a': 1, 'b': 2} has too many properties"
    );
    assert_eq!(
        validator
            .validate_schema(
                &json!([1, "x"]),
                &json!({"items": [{"type": "integer"}], "additionalItems": false})
            )
            .error(),
        "root: Additional items are not allowed ('x' was unexpected)"
    );
    assert_eq!(
        validator
            .validate_schema(
                &json!([1, 2]),
                &json!({"items": [{"type": "integer"}], "additionalItems": {"type": "string"}})
            )
            .error(),
        "1: 2 is not of type 'string'"
    );
    assert_eq!(
        validator
            .validate_schema(
                &json!({"a": 1, "b": "x"}),
                &json!({"properties": {"a": {}}, "additionalProperties": {"type": "integer"}})
            )
            .error(),
        "b: 'x' is not of type 'integer'"
    );
}

// Parity-exempt: if/then/else and boolean schemas.
#[test]
fn schema_conditionals_and_boolean_schemas() {
    let validator = OutputValidator::new();
    let schema = json!({
        "if": {"required": ["a"]},
        "then": {"properties": {"b": {"type": "string"}}},
        "else": {"required": ["c"]}
    });
    assert_eq!(
        validator
            .validate_schema(&json!({"a": 1, "b": 2}), &schema)
            .error(),
        "b: 2 is not of type 'string'"
    );
    assert_eq!(
        validator.validate_schema(&json!({"b": 1}), &schema).error(),
        "root: 'c' is a required property"
    );
    assert_eq!(
        validator.validate_schema(&json!(1), &json!(false)).error(),
        "root: False schema does not allow 1"
    );
    assert!(validator.validate_schema(&json!(1), &json!(true)).success);
}

// Parity-exempt: unsupported keywords must not pass silently.
#[test]
fn schema_unknown_keyword_is_error() {
    let validator = OutputValidator::new();
    let result = validator.validate_schema(&json!(1), &json!({"unknownKeyword": true}));
    assert!(!result.success);
    assert_eq!(
        result.error(),
        "root: unsupported schema keyword 'unknownKeyword'"
    );
}
