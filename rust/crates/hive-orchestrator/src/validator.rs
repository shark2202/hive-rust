//! Output validation for agent nodes.
//!
//! Trace: RT-13. Upstream: `framework/orchestrator/validator.py`
//! (`OutputValidator`, `ValidationResult`). Go reference: the session backup
//! `untracked_*_repo_internal_orchestrator_validator.go`.
//!
//! `validate_schema` implements the Draft 7 validation keyword set upstream
//! delegates to `jsonschema.Draft7Validator`:
//!
//! * core/applicators: `$ref` (local JSON Pointer), `allOf`, `anyOf`, `oneOf`,
//!   `not`, `if`/`then`/`else`, boolean schemas;
//! * numbers: `multipleOf`, `maximum`, `exclusiveMaximum`, `minimum`,
//!   `exclusiveMinimum`;
//! * strings: `minLength`, `maxLength`, `pattern` (Python-compatible regex via
//!   `fancy-regex`);
//! * arrays: `items` (schema or tuple form), `additionalItems`, `minItems`,
//!   `maxItems`, `uniqueItems`, `contains`;
//! * objects: `properties`, `patternProperties`, `additionalProperties`,
//!   `required`, `dependencies`, `propertyNames`, `minProperties`,
//!   `maxProperties`;
//! * values: `type`, `enum`, `const`.
//!
//! Error text is built with Python `repr` so it matches `jsonschema` alerts
//! (`'x'`, `True`, `None`). Deviations, all explicit:
//!
//! * an unrecognised schema keyword is reported as an error instead of being
//!   silently ignored (the verifier's requirement; upstream ignores unknown
//!   annotations);
//! * `$ref` supports local JSON Pointers only; remote/circular refs, unknown
//!   `type` names and invalid regex patterns surface as `ValidationResult`
//!   errors (upstream raises). Other malformed keyword values are ignored
//!   rather than raising `SchemaError`;
//! * schema nesting is bounded at [`MAX_SCHEMA_DEPTH`] to keep hostile
//!   schemas from exhausting the stack;
//! * `format`/content keywords are annotations in Draft 7 without a configured
//!   format checker, so they validate nothing, matching upstream's default;
//! * `safe_eval` resource caps are recorded in ADR-015.
//!
//! `Parity-exempt`: upstream logs a warning when an output value contains code
//! indicators. Logging is not part of the observable boundary (ADR-003), so
//! [`OutputValidator::contains_code_indicators`] exposes the predicate instead.

use std::collections::BTreeSet;

use fancy_regex::Regex;
use serde_json::{Map, Number, Value};

use crate::code::{char_length, contains_code_indicator};

/// Default maximum length for hallucination screening.
const DEFAULT_MAX_LENGTH: usize = 50_000;

/// Maximum schema nesting (including `$ref` hops).
pub const MAX_SCHEMA_DEPTH: usize = 128;

/// Code indicators used by `OutputValidator.validate_no_hallucination`.
const VALIDATOR_CODE_INDICATORS: &[&str] = &[
    "def ",
    "class ",
    "import ",
    "from ",
    "if __name__",
    "async def ",
    "await ",
    "try:",
    "except:",
    "function ",
    "const ",
    "let ",
    "=> {",
    "require(",
    "export ",
    "SELECT ",
    "INSERT ",
    "UPDATE ",
    "DELETE ",
    "DROP ",
    "<script",
    "<?php",
    "<%",
];

/// Draft 7 keywords recognised by the validator. Any other keyword is reported
/// as unsupported instead of silently passing.
const KNOWN_KEYWORDS: &[&str] = &[
    "$schema",
    "$id",
    "id",
    "$ref",
    "$comment",
    "$defs",
    "title",
    "description",
    "default",
    "readOnly",
    "writeOnly",
    "examples",
    "definitions",
    "multipleOf",
    "maximum",
    "exclusiveMaximum",
    "minimum",
    "exclusiveMinimum",
    "maxLength",
    "minLength",
    "pattern",
    "additionalItems",
    "items",
    "maxItems",
    "minItems",
    "uniqueItems",
    "contains",
    "maxProperties",
    "minProperties",
    "required",
    "additionalProperties",
    "properties",
    "patternProperties",
    "dependencies",
    "propertyNames",
    "const",
    "enum",
    "type",
    "format",
    "contentMediaType",
    "contentEncoding",
    "if",
    "then",
    "else",
    "allOf",
    "anyOf",
    "oneOf",
    "not",
];

/// Result of validating an output.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ValidationResult {
    /// Whether validation passed.
    pub success: bool,
    /// Individual validation errors (joined with `"; "` by [`Self::error`]).
    pub errors: Vec<String>,
}

impl ValidationResult {
    /// A successful result with no errors.
    pub fn ok() -> Self {
        Self {
            success: true,
            errors: Vec::new(),
        }
    }

    /// Upstream `ValidationResult.error` property.
    pub fn error(&self) -> String {
        self.errors.join("; ")
    }

    fn from_errors(errors: Vec<String>) -> Self {
        Self {
            success: errors.is_empty(),
            errors,
        }
    }
}

/// Validates node outputs against expected keys, schemas and hallucination
/// heuristics.
#[derive(Debug, Clone, Copy, Default)]
pub struct OutputValidator;

impl OutputValidator {
    /// Create a validator (upstream has no state).
    pub const fn new() -> Self {
        Self
    }

    /// Whether `value` contains any code indicator anywhere in the string.
    pub fn contains_code_indicators(&self, value: &str) -> bool {
        contains_code_indicator(value, VALIDATOR_CODE_INDICATORS)
    }

    /// Validate that all expected keys are present and non-empty.
    ///
    /// Upstream checks `isinstance(output, dict)`; a non-object value produces
    /// `"Output is not a dict, got <type>"`.
    pub fn validate_output_keys(
        &self,
        output: &Value,
        expected_keys: &[&str],
        allow_empty: bool,
        nullable_keys: &[&str],
    ) -> ValidationResult {
        let Value::Object(output) = output else {
            return ValidationResult::from_errors(vec![format!(
                "Output is not a dict, got {}",
                json_type_name(output)
            )]);
        };

        let mut errors = Vec::new();
        for key in expected_keys {
            let nullable = nullable_keys.contains(key);
            let Some(value) = output.get(*key) else {
                if !nullable {
                    errors.push(format!("Missing required output key: '{key}'"));
                }
                continue;
            };
            if allow_empty || nullable {
                continue;
            }
            match value {
                Value::Null => errors.push(format!("Output key '{key}' is None")),
                Value::String(text) if text.trim().is_empty() => {
                    errors.push(format!("Output key '{key}' is empty string"));
                }
                _ => {}
            }
        }
        ValidationResult::from_errors(errors)
    }

    /// Check output values for hallucination signals using the default maximum
    /// length.
    pub fn validate_no_hallucination(&self, output: &Value) -> ValidationResult {
        self.validate_no_hallucination_with_max(output, DEFAULT_MAX_LENGTH)
    }

    /// Check output values for hallucination signals with a custom maximum
    /// string length.
    ///
    /// Upstream iterates `output.items()`, so a non-object raises
    /// `AttributeError`; this returns a failed [`ValidationResult`] carrying the
    /// same message.
    pub fn validate_no_hallucination_with_max(
        &self,
        output: &Value,
        max_length: usize,
    ) -> ValidationResult {
        let Value::Object(output) = output else {
            return ValidationResult::from_errors(vec![format!(
                "'{}' object has no attribute 'items'",
                json_type_name(output)
            )]);
        };
        let mut errors = Vec::new();
        for (key, value) in output {
            let Value::String(text) = value else {
                continue;
            };
            // Upstream logs a warning when code indicators are present. Logging
            // is not a boundary contract (ADR-003); the predicate is public as
            // `contains_code_indicators` for callers that want it.
            let length = char_length(text);
            if length > max_length {
                errors.push(format!(
                    "Output key '{key}' exceeds max length ({length} > {max_length})"
                ));
            }
        }
        ValidationResult::from_errors(errors)
    }

    /// Validate `output` against Draft 7 JSON Schema.
    pub fn validate_schema(&self, output: &Value, schema: &Value) -> ValidationResult {
        let mut validator = SchemaValidator {
            root: schema,
            errors: Vec::new(),
        };
        validator.validate(output, schema, "", 0);
        ValidationResult::from_errors(validator.errors)
    }

    /// Run every requested validation in upstream order: expected keys, schema,
    /// then hallucination screening.
    pub fn validate_all(
        &self,
        output: &Value,
        expected_keys: &[&str],
        schema: Option<&Value>,
        check_hallucination: bool,
        nullable_keys: &[&str],
    ) -> ValidationResult {
        let mut errors = Vec::new();
        if !expected_keys.is_empty() {
            errors.extend(
                self.validate_output_keys(output, expected_keys, false, nullable_keys)
                    .errors,
            );
        }
        if let Some(schema) = schema {
            errors.extend(self.validate_schema(output, schema).errors);
        }
        if check_hallucination {
            errors.extend(self.validate_no_hallucination(output).errors);
        }
        ValidationResult::from_errors(errors)
    }
}

struct SchemaValidator<'a> {
    root: &'a Value,
    errors: Vec<String>,
}

impl<'a> SchemaValidator<'a> {
    fn push(&mut self, path: &str, message: String) {
        self.errors
            .push(format!("{}: {message}", schema_path(path)));
    }

    fn is_valid(&self, value: &Value, schema: &Value, path: &str, depth: usize) -> bool {
        let mut validator = Self {
            root: self.root,
            errors: Vec::new(),
        };
        validator.validate(value, schema, path, depth);
        validator.errors.is_empty()
    }

    fn validate(&mut self, value: &Value, schema: &Value, path: &str, depth: usize) {
        if depth > MAX_SCHEMA_DEPTH {
            self.push(path, format!("schema nesting exceeds {MAX_SCHEMA_DEPTH}"));
            return;
        }
        let schema = match schema {
            Value::Bool(true) => return,
            Value::Bool(false) => {
                self.push(
                    path,
                    format!("False schema does not allow {}", python_repr(value)),
                );
                return;
            }
            Value::Object(schema) => schema,
            _ => {
                self.push(path, "schema must be an object or boolean".to_owned());
                return;
            }
        };

        if let Some(Value::String(reference)) = schema.get("$ref") {
            let root = self.root;
            match resolve_ref(root, reference) {
                Some(resolved) => self.validate(value, resolved, path, depth + 1),
                None => self.push(path, format!("$ref '{reference}' cannot be resolved")),
            }
            // Draft 7 ignores `$ref` siblings.
            return;
        }

        for keyword in schema.keys() {
            if !is_known_keyword(keyword) {
                self.push(path, format!("unsupported schema keyword '{keyword}'"));
            }
        }

        self.validate_type(value, schema, path);
        self.validate_values(value, schema, path);
        self.validate_number(value, schema, path);
        self.validate_string(value, schema, path);
        self.validate_array(value, schema, path, depth);
        self.validate_object(value, schema, path, depth);
        self.validate_combinators(value, schema, path, depth);
    }

    fn validate_type(&mut self, value: &Value, schema: &Map<String, Value>, path: &str) {
        let Some(raw) = schema.get("type") else {
            return;
        };
        let types = schema_types(raw);
        if types.is_empty() {
            self.push(path, "type must be a string or array of strings".to_owned());
            return;
        }
        let mut unknown = false;
        for name in &types {
            if !is_known_type(name) {
                self.push(
                    path,
                    format!("Unknown type '{name}' for validator with schema"),
                );
                unknown = true;
            }
        }
        if !unknown && !types.iter().any(|name| matches_type(value, name)) {
            self.push(
                path,
                format!(
                    "{} is not of type {}",
                    python_repr(value),
                    quoted_list(&types)
                ),
            );
        }
    }

    fn validate_values(&mut self, value: &Value, schema: &Map<String, Value>, path: &str) {
        if let Some(Value::Array(candidates)) = schema.get("enum")
            && !candidates
                .iter()
                .any(|candidate| json_values_equal(value, candidate))
        {
            let rendered = python_repr(&Value::Array(candidates.clone()));
            self.push(
                path,
                format!("{} is not one of {rendered}", python_repr(value)),
            );
        }
        if let Some(constant) = schema.get("const")
            && !json_values_equal(value, constant)
        {
            self.push(path, format!("{} was expected", python_repr(constant)));
        }
    }

    fn validate_number(&mut self, value: &Value, schema: &Map<String, Value>, path: &str) {
        let Some(number) = value.as_f64() else {
            return;
        };
        if let Some(raw_divisor) = schema.get("multipleOf")
            && let Some(divisor) = raw_divisor.as_f64()
        {
            if divisor <= 0.0 {
                self.push(path, "multipleOf must be greater than 0".to_owned());
            } else {
                // CPython: integer % integer; otherwise `int(q) != q`.
                let failed = match (value.as_i64(), raw_divisor.as_i64()) {
                    (Some(instance), Some(divisor_int)) => instance % divisor_int != 0,
                    _ => {
                        let quotient = number / divisor;
                        quotient.trunc() != quotient
                    }
                };
                if failed {
                    self.push(
                        path,
                        format!(
                            "{} is not a multiple of {}",
                            python_repr(value),
                            python_repr(raw_divisor)
                        ),
                    );
                }
            }
        }
        if let Some(raw_limit) = schema.get("maximum")
            && let Some(limit) = raw_limit.as_f64()
            && number > limit
        {
            self.push(
                path,
                format!(
                    "{} is greater than the maximum of {}",
                    python_repr(value),
                    python_repr(raw_limit)
                ),
            );
        }
        if let Some(raw_limit) = schema.get("exclusiveMaximum")
            && let Some(limit) = raw_limit.as_f64()
            && number >= limit
        {
            self.push(
                path,
                format!(
                    "{} is greater than or equal to the maximum of {}",
                    python_repr(value),
                    python_repr(raw_limit)
                ),
            );
        }
        if let Some(raw_limit) = schema.get("minimum")
            && let Some(limit) = raw_limit.as_f64()
            && number < limit
        {
            self.push(
                path,
                format!(
                    "{} is less than the minimum of {}",
                    python_repr(value),
                    python_repr(raw_limit)
                ),
            );
        }
        if let Some(raw_limit) = schema.get("exclusiveMinimum")
            && let Some(limit) = raw_limit.as_f64()
            && number <= limit
        {
            self.push(
                path,
                format!(
                    "{} is less than or equal to the minimum of {}",
                    python_repr(value),
                    python_repr(raw_limit)
                ),
            );
        }
    }

    fn validate_string(&mut self, value: &Value, schema: &Map<String, Value>, path: &str) {
        let Value::String(text) = value else {
            return;
        };
        let length = char_length(text);
        if let Some(minimum) = integer_keyword(schema, "minLength")
            && length < minimum
        {
            self.push(path, format!("{} is too short", python_repr(value)));
        }
        if let Some(maximum) = integer_keyword(schema, "maxLength")
            && length > maximum
        {
            self.push(path, format!("{} is too long", python_repr(value)));
        }
        if let Some(Value::String(pattern)) = schema.get("pattern") {
            match Regex::new(pattern) {
                Err(_) => self.push(
                    path,
                    format!(
                        "invalid schema pattern {}",
                        python_repr(&Value::String(pattern.clone()))
                    ),
                ),
                Ok(regex) => {
                    if !regex.is_match(text).unwrap_or(false) {
                        self.push(
                            path,
                            format!(
                                "{} does not match {}",
                                python_repr(value),
                                python_repr(&Value::String(pattern.clone()))
                            ),
                        );
                    }
                }
            }
        }
    }

    fn validate_array(
        &mut self,
        value: &Value,
        schema: &Map<String, Value>,
        path: &str,
        depth: usize,
    ) {
        let Value::Array(items) = value else {
            return;
        };
        if let Some(minimum) = integer_keyword(schema, "minItems")
            && items.len() < minimum
        {
            self.push(path, format!("{} is too short", python_repr(value)));
        }
        if let Some(maximum) = integer_keyword(schema, "maxItems")
            && items.len() > maximum
        {
            self.push(path, format!("{} is too long", python_repr(value)));
        }
        if matches!(schema.get("uniqueItems"), Some(Value::Bool(true))) {
            let mut duplicate = false;
            'outer: for left in 0..items.len() {
                for right in (left + 1)..items.len() {
                    if json_values_equal(&items[left], &items[right]) {
                        duplicate = true;
                        break 'outer;
                    }
                }
            }
            if duplicate {
                self.push(
                    path,
                    format!("{} has non-unique elements", python_repr(value)),
                );
            }
        }
        if let Some(contains) = schema.get("contains")
            && !items
                .iter()
                .any(|item| self.is_valid(item, contains, path, depth + 1))
        {
            self.push(
                path,
                format!(
                    "None of {} are valid under the given schema",
                    python_repr(value)
                ),
            );
        }

        let Some(item_schema) = schema.get("items") else {
            return;
        };
        if let Value::Array(schemas) = item_schema {
            for (index, item) in items.iter().enumerate().take(schemas.len()) {
                self.validate(
                    item,
                    &schemas[index],
                    &child_path(path, &index.to_string()),
                    depth + 1,
                );
            }
            let extras = &items[schemas.len().min(items.len())..];
            match schema.get("additionalItems") {
                Some(Value::Bool(false)) => {
                    for extra in extras {
                        self.push(
                            path,
                            format!(
                                "Additional items are not allowed ({} was unexpected)",
                                python_repr(extra)
                            ),
                        );
                    }
                }
                Some(additional) if !additional.is_boolean() => {
                    for (offset, extra) in extras.iter().enumerate() {
                        let index = schemas.len() + offset;
                        self.validate(
                            extra,
                            additional,
                            &child_path(path, &index.to_string()),
                            depth + 1,
                        );
                    }
                }
                _ => {}
            }
        } else {
            for (index, item) in items.iter().enumerate() {
                self.validate(
                    item,
                    item_schema,
                    &child_path(path, &index.to_string()),
                    depth + 1,
                );
            }
        }
    }

    fn validate_object(
        &mut self,
        value: &Value,
        schema: &Map<String, Value>,
        path: &str,
        depth: usize,
    ) {
        let Value::Object(object) = value else {
            return;
        };
        if let Some(minimum) = integer_keyword(schema, "minProperties")
            && object.len() < minimum
        {
            self.push(
                path,
                format!("{} does not have enough properties", python_repr(value)),
            );
        }
        if let Some(maximum) = integer_keyword(schema, "maxProperties")
            && object.len() > maximum
        {
            self.push(
                path,
                format!("{} has too many properties", python_repr(value)),
            );
        }
        if let Some(Value::Array(required)) = schema.get("required") {
            for name in required.iter().filter_map(Value::as_str) {
                if !object.contains_key(name) {
                    self.push(
                        path,
                        format!(
                            "{} is a required property",
                            python_repr(&Value::String(name.to_owned()))
                        ),
                    );
                }
            }
        }

        let properties = schema.get("properties").and_then(Value::as_object);
        let pattern_properties = schema.get("patternProperties").and_then(Value::as_object);
        let mut matched: BTreeSet<&str> = BTreeSet::new();

        if let Some(properties) = properties {
            for (name, child_schema) in properties {
                if let Some(child) = object.get(name) {
                    matched.insert(name.as_str());
                    self.validate(child, child_schema, &child_path(path, name), depth + 1);
                }
            }
        }

        if let Some(patterns) = pattern_properties {
            for (pattern, child_schema) in patterns {
                let regex = match Regex::new(pattern) {
                    Ok(regex) => regex,
                    Err(_) => {
                        self.push(
                            path,
                            format!(
                                "invalid schema pattern {}",
                                python_repr(&Value::String(pattern.clone()))
                            ),
                        );
                        continue;
                    }
                };
                for (name, child) in object {
                    if regex.is_match(name).unwrap_or(false) {
                        matched.insert(name.as_str());
                        self.validate(child, child_schema, &child_path(path, name), depth + 1);
                    }
                }
            }
        }

        if let Some(additional) = schema.get("additionalProperties") {
            for (name, child) in object {
                if matched.contains(name.as_str()) {
                    continue;
                }
                match additional {
                    Value::Bool(true) => {}
                    Value::Bool(false) => self.push(
                        path,
                        format!(
                            "Additional properties are not allowed ({} was unexpected)",
                            python_repr(&Value::String(name.clone()))
                        ),
                    ),
                    _ => self.validate(child, additional, &child_path(path, name), depth + 1),
                }
            }
        }

        if let Some(dependencies) = schema.get("dependencies").and_then(Value::as_object) {
            for (property, dependency) in dependencies {
                if !object.contains_key(property) {
                    continue;
                }
                if let Value::Array(names) = dependency {
                    for name in names.iter().filter_map(Value::as_str) {
                        if !object.contains_key(name) {
                            self.push(
                                path,
                                format!(
                                    "{} is a dependency of {}",
                                    python_repr(&Value::String(name.to_owned())),
                                    python_repr(&Value::String(property.clone()))
                                ),
                            );
                        }
                    }
                } else {
                    self.validate(value, dependency, path, depth + 1);
                }
            }
        }

        if let Some(property_names) = schema.get("propertyNames") {
            for name in object.keys() {
                self.validate(
                    &Value::String(name.clone()),
                    property_names,
                    path,
                    depth + 1,
                );
            }
        }
    }

    fn validate_combinators(
        &mut self,
        value: &Value,
        schema: &Map<String, Value>,
        path: &str,
        depth: usize,
    ) {
        if let Some(Value::Array(subschemas)) = schema.get("allOf") {
            for subschema in subschemas {
                self.validate(value, subschema, path, depth + 1);
            }
        }
        if let Some(Value::Array(subschemas)) = schema.get("anyOf")
            && !subschemas
                .iter()
                .any(|subschema| self.is_valid(value, subschema, path, depth + 1))
        {
            self.push(
                path,
                format!(
                    "{} is not valid under any of the given schemas",
                    python_repr(value)
                ),
            );
        }
        if let Some(Value::Array(subschemas)) = schema.get("oneOf") {
            let valid: Vec<&Value> = subschemas
                .iter()
                .filter(|subschema| self.is_valid(value, subschema, path, depth + 1))
                .collect();
            match valid.len() {
                1 => {}
                0 => self.push(
                    path,
                    format!(
                        "{} is not valid under any of the given schemas",
                        python_repr(value)
                    ),
                ),
                _ => {
                    let mut rendered: Vec<String> = valid
                        .iter()
                        .map(|subschema| python_repr(subschema))
                        .collect();
                    rendered.sort();
                    self.push(
                        path,
                        format!(
                            "{} is valid under each of {}",
                            python_repr(value),
                            rendered.join(", ")
                        ),
                    );
                }
            }
        }
        if let Some(subschema) = schema.get("not")
            && self.is_valid(value, subschema, path, depth + 1)
        {
            self.push(
                path,
                format!(
                    "{} should not be valid under {}",
                    python_repr(value),
                    python_repr(subschema)
                ),
            );
        }
        if let Some(condition) = schema.get("if") {
            if self.is_valid(value, condition, path, depth + 1) {
                if let Some(then) = schema.get("then") {
                    self.validate(value, then, path, depth + 1);
                }
            } else if let Some(otherwise) = schema.get("else") {
                self.validate(value, otherwise, path, depth + 1);
            }
        }
    }
}

fn is_known_keyword(keyword: &str) -> bool {
    KNOWN_KEYWORDS.contains(&keyword)
}

fn schema_types(raw: &Value) -> Vec<String> {
    match raw {
        Value::String(name) => vec![name.clone()],
        Value::Array(names) => names
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

fn is_known_type(name: &str) -> bool {
    matches!(
        name,
        "object" | "array" | "string" | "boolean" | "null" | "number" | "integer"
    )
}

fn matches_type(value: &Value, name: &str) -> bool {
    match name {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "number" => value.is_number(),
        "integer" => match value {
            Value::Number(number) => number_is_integral(number),
            _ => false,
        },
        _ => false,
    }
}

fn number_is_integral(number: &Number) -> bool {
    if number.is_i64() || number.is_u64() {
        return true;
    }
    number.as_f64().is_some_and(|value| value.fract() == 0.0)
}

fn integer_keyword(schema: &Map<String, Value>, key: &str) -> Option<usize> {
    let number = schema.get(key)?.as_f64()?;
    if number < 0.0 {
        return None;
    }
    // INFALLIBLE: bounded non-negative schema keyword.
    Some(number as usize)
}

fn resolve_ref<'a>(root: &'a Value, reference: &str) -> Option<&'a Value> {
    let pointer = reference.strip_prefix('#')?;
    if pointer.is_empty() {
        return Some(root);
    }
    if !pointer.starts_with('/') {
        return None;
    }
    let mut current = root;
    for raw in pointer[1..].split('/') {
        let token = raw.replace("~1", "/").replace("~0", "~");
        current = match current {
            Value::Object(map) => map.get(&token)?,
            Value::Array(items) => items.get(token.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(current)
}

fn schema_path(path: &str) -> &str {
    if path.is_empty() { "root" } else { path }
}

fn child_path(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_owned()
    } else {
        format!("{path}.{key}")
    }
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) => {
            if number_is_integral(number) {
                "int"
            } else {
                "float"
            }
        }
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

fn json_values_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(left), Value::Number(right)) => numbers_equal(left, right),
        (Value::Array(left), Value::Array(right)) => {
            left.len() == right.len()
                && left
                    .iter()
                    .zip(right)
                    .all(|(left, right)| json_values_equal(left, right))
        }
        (Value::Object(left), Value::Object(right)) => {
            left.len() == right.len()
                && left.iter().all(|(key, value)| {
                    right
                        .get(key)
                        .is_some_and(|other| json_values_equal(value, other))
                })
        }
        _ => left == right,
    }
}

fn numbers_equal(left: &Number, right: &Number) -> bool {
    if let (Some(left), Some(right)) = (left.as_i64(), right.as_i64()) {
        return left == right;
    }
    if let (Some(left), Some(right)) = (left.as_u64(), right.as_u64()) {
        return left == right;
    }
    left.as_f64()
        .zip(right.as_f64())
        .is_some_and(|(left, right)| left.partial_cmp(&right) == Some(std::cmp::Ordering::Equal))
}

fn quoted_list(values: &[String]) -> String {
    values
        .iter()
        .map(|value| format!("'{value}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Python `repr` for JSON values (matches `jsonschema` error messages).
fn python_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".to_owned(),
        Value::Bool(true) => "True".to_owned(),
        Value::Bool(false) => "False".to_owned(),
        Value::Number(number) => python_number_repr(number),
        Value::String(text) => python_str_repr(text),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(python_repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(map) => format!(
            "{{{}}}",
            map.iter()
                .map(|(key, value)| format!("{}: {}", python_str_repr(key), python_repr(value)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn python_number_repr(number: &Number) -> String {
    if let Some(value) = number.as_i64() {
        return value.to_string();
    }
    if let Some(value) = number.as_u64() {
        return value.to_string();
    }
    number
        .as_f64()
        .map(python_float_repr)
        .unwrap_or_else(|| number.to_string())
}

fn python_float_repr(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_owned();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-inf".to_owned()
        } else {
            "inf".to_owned()
        };
    }
    let debug = format!("{value:?}");
    if let Some(index) = debug.find(['e', 'E']) {
        let (mantissa, exponent) = debug.split_at(index);
        // INFALLIBLE: Rust's float Debug always emits a valid decimal exponent.
        let exponent: i32 = exponent[1..].parse().unwrap_or(0);
        format!("{mantissa}e{exponent:+03}")
    } else if debug.contains('.') {
        debug
    } else {
        format!("{debug}.0")
    }
}

fn python_str_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || (c as u32) == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}
