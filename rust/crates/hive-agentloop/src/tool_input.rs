//! Schema-driven coercion of LLM-emitted tool arguments.
//!
//! Parity: `framework/agent_loop/internals/tool_input_coercer.py`. Heals the
//! predictable drift patterns (numbers/booleans as strings, arrays of
//! `{label}` wrappers, JSON-encoded arrays/objects, singleton scalars) and
//! leaves unrecognized shapes untouched so real bugs surface.

use hive_llm::Tool;
use serde_json::{Map, Value};

/// Keys that may carry text inside a wrapper object.
const STRING_EXTRACT_KEYS: [&str; 6] = ["label", "value", "text", "name", "title", "display"];

/// Coerce `raw_input` in place to match `tool`'s JSON schema.
/// Returns `true` when at least one property changed.
///
/// Parity: `tool_input_coercer.py::coerce_tool_input`.
pub fn coerce_tool_input(tool: &Tool, raw_input: &mut Map<String, Value>) -> bool {
    let Some(properties) = tool.parameters.get("properties").and_then(Value::as_object) else {
        return false;
    };
    let keys: Vec<String> = raw_input.keys().cloned().collect();
    let mut changed = false;
    for key in keys {
        let Some(property_schema) = properties.get(&key).and_then(Value::as_object) else {
            continue;
        };
        let original = raw_input.get(&key).cloned().unwrap_or(Value::Null);
        let coerced = coerce(&original, property_schema);
        if coerced != original {
            raw_input.insert(key, coerced);
            changed = true;
        }
    }
    changed
}

fn coerce(value: &Value, schema: &Map<String, Value>) -> Value {
    let Some(expected) = schema.get("type") else {
        return value.clone();
    };
    if let Value::Array(types) = expected {
        for kind in types {
            let mut sub_schema = schema.clone();
            sub_schema.insert("type".into(), kind.clone());
            let coerced = coerce(value, &sub_schema);
            if &coerced != value {
                return coerced;
            }
        }
        return value.clone();
    }
    let Some(expected) = expected.as_str() else {
        return value.clone();
    };
    match expected {
        "integer" => coerce_integer(value),
        "number" => coerce_number(value),
        "boolean" => coerce_boolean(value),
        "string" => coerce_string(value),
        "array" => coerce_array(value, schema),
        "object" => coerce_object(value, schema),
        _ => value.clone(),
    }
}

fn parse_number(raw: &str) -> Option<f64> {
    let parsed: f64 = raw.trim().parse().ok()?;
    if parsed.is_finite() {
        Some(parsed)
    } else {
        None
    }
}

fn coerce_integer(value: &Value) -> Value {
    match value {
        Value::Bool(_) => value.clone(),
        Value::Number(number) if number.as_i64().is_some() || number.as_u64().is_some() => {
            value.clone()
        }
        Value::String(text) => match parse_number(text) {
            Some(parsed)
                if parsed.trunc() == parsed
                    && parsed >= i64::MIN as f64
                    && parsed <= i64::MAX as f64 =>
            {
                Value::from(parsed as i64)
            }
            _ => value.clone(),
        },
        _ => value.clone(),
    }
}

fn coerce_number(value: &Value) -> Value {
    match value {
        Value::Bool(_) | Value::Number(_) => value.clone(),
        Value::String(text) => match parse_number(text) {
            Some(parsed)
                if parsed.trunc() == parsed
                    && parsed >= i64::MIN as f64
                    && parsed <= i64::MAX as f64 =>
            {
                Value::from(parsed as i64)
            }
            Some(parsed) => Value::from(parsed),
            None => value.clone(),
        },
        _ => value.clone(),
    }
}

fn coerce_boolean(value: &Value) -> Value {
    match value {
        Value::Bool(_) => value.clone(),
        Value::String(text) => match text.trim().to_lowercase().as_str() {
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            _ => value.clone(),
        },
        _ => value.clone(),
    }
}

fn coerce_string(value: &Value) -> Value {
    match value {
        Value::String(_) => value.clone(),
        Value::Object(map) => extract_string_from_object(map)
            .map(Value::String)
            .unwrap_or_else(|| value.clone()),
        _ => value.clone(),
    }
}

fn extract_string_from_object(map: &Map<String, Value>) -> Option<String> {
    for key in STRING_EXTRACT_KEYS {
        if let Some(Value::String(text)) = map.get(key)
            && !text.is_empty()
        {
            return Some(text.clone());
        }
    }
    if map.len() == 1
        && let Some(Value::String(text)) = map.values().next()
        && !text.is_empty()
    {
        return Some(text.clone());
    }
    None
}

fn try_parse_json(raw: &str) -> Option<Value> {
    serde_json::from_str(raw).ok()
}

fn coerce_array(value: &Value, schema: &Map<String, Value>) -> Value {
    let mut value = value.clone();
    if let Value::String(text) = &value {
        match try_parse_json(text) {
            Some(Value::Array(parsed)) => value = Value::Array(parsed),
            _ => return Value::Array(vec![value]),
        }
    } else if !value.is_array() {
        return Value::Array(vec![value]);
    }
    let Some(items_schema) = schema.get("items").and_then(Value::as_object) else {
        return value;
    };
    let Value::Array(items) = value else {
        return value;
    };
    let mut changed = false;
    let coerced: Vec<Value> = items
        .iter()
        .map(|item| {
            let next = coerce(item, items_schema);
            if &next != item {
                changed = true;
            }
            next
        })
        .collect();
    if changed {
        Value::Array(coerced)
    } else {
        Value::Array(items)
    }
}

fn coerce_object(value: &Value, schema: &Map<String, Value>) -> Value {
    let mut value = value.clone();
    if let Value::String(text) = &value {
        match try_parse_json(text) {
            Some(Value::Object(parsed)) => value = Value::Object(parsed),
            _ => return value,
        }
    }
    let Value::Object(mut map) = value else {
        return value;
    };
    let Some(sub_properties) = schema.get("properties").and_then(Value::as_object) else {
        return Value::Object(map);
    };
    let keys: Vec<String> = map.keys().cloned().collect();
    for key in keys {
        let Some(sub_schema) = sub_properties.get(&key).and_then(Value::as_object) else {
            continue;
        };
        let original = map.get(&key).cloned().unwrap_or(Value::Null);
        let coerced = coerce(&original, sub_schema);
        if coerced != original {
            map.insert(key, coerced);
        }
    }
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tool(properties: Value) -> Tool {
        let mut tool = Tool::new("test", "test tool");
        tool.parameters = serde_json::from_value(json!({"properties": properties})).unwrap();
        tool
    }

    fn input(value: Value) -> Map<String, Value> {
        serde_json::from_value(value).unwrap()
    }

    // Parity: tool_input_coercer.py::_coerce_integer
    #[test]
    fn integer_strings_and_fractional_values() {
        let tool = tool(json!({"n": {"type": "integer"}}));
        let mut args = input(json!({"n": "42"}));
        assert!(coerce_tool_input(&tool, &mut args));
        assert_eq!(args["n"], json!(42));

        let mut fractional = input(json!({"n": "42.5"}));
        assert!(!coerce_tool_input(&tool, &mut fractional));
        assert_eq!(fractional["n"], json!("42.5"));

        let mut boolean = input(json!({"n": true}));
        assert!(!coerce_tool_input(&tool, &mut boolean));
        assert_eq!(boolean["n"], json!(true));
    }

    // Parity: tool_input_coercer.py::_coerce_number
    #[test]
    fn number_strings_normalize_integral_floats() {
        let tool = tool(json!({"n": {"type": "number"}}));
        let mut integral = input(json!({"n": "3.0"}));
        assert!(coerce_tool_input(&tool, &mut integral));
        assert_eq!(integral["n"], json!(3));

        let mut float = input(json!({"n": "3.5"}));
        assert!(coerce_tool_input(&tool, &mut float));
        assert_eq!(float["n"], json!(3.5));

        let mut nan = input(json!({"n": "NaN"}));
        assert!(!coerce_tool_input(&tool, &mut nan));
        assert_eq!(nan["n"], json!("NaN"));
    }

    // Parity: tool_input_coercer.py::_coerce_boolean
    #[test]
    fn boolean_strings_are_trimmed_and_lowercased() {
        let tool = tool(json!({"b": {"type": "boolean"}}));
        let mut args = input(json!({"b": " TRUE "}));
        assert!(coerce_tool_input(&tool, &mut args));
        assert_eq!(args["b"], json!(true));

        let mut falsey = input(json!({"b": "false"}));
        assert!(coerce_tool_input(&tool, &mut falsey));
        assert_eq!(falsey["b"], json!(false));

        let mut other = input(json!({"b": "yes"}));
        assert!(!coerce_tool_input(&tool, &mut other));
        assert_eq!(other["b"], json!("yes"));
    }

    // Parity: tool_input_coercer.py::_coerce_string
    #[test]
    fn wrapper_objects_extract_strings() {
        let tool = tool(json!({"s": {"type": "string"}}));
        let mut label = input(json!({"s": {"label": "hello"}}));
        assert!(coerce_tool_input(&tool, &mut label));
        assert_eq!(label["s"], json!("hello"));

        let mut single = input(json!({"s": {"whatever": "only"}}));
        assert!(coerce_tool_input(&tool, &mut single));
        assert_eq!(single["s"], json!("only"));

        let mut ambiguous = input(json!({"s": {"a": "x", "b": "y"}}));
        assert!(!coerce_tool_input(&tool, &mut ambiguous));
    }

    // Parity: tool_input_coercer.py::_coerce_array
    #[test]
    fn arrays_heal_json_strings_wrappers_and_scalars() {
        let tool = tool(json!({"a": {"type": "array", "items": {"type": "string"}}}));

        let mut encoded = input(json!({"a": "[\"x\",\"y\"]"}));
        assert!(coerce_tool_input(&tool, &mut encoded));
        assert_eq!(encoded["a"], json!(["x", "y"]));

        let mut wrappers = input(json!({"a": [{"label": "x"}, {"value": "y"}]}));
        assert!(coerce_tool_input(&tool, &mut wrappers));
        assert_eq!(wrappers["a"], json!(["x", "y"]));

        let mut scalar = input(json!({"a": "x"}));
        assert!(coerce_tool_input(&tool, &mut scalar));
        assert_eq!(scalar["a"], json!(["x"]));

        let mut json_object = input(json!({"a": "{\"k\":1}"}));
        assert!(coerce_tool_input(&tool, &mut json_object));
        assert_eq!(json_object["a"], json!(["{\"k\":1}"]));
    }

    #[test]
    fn nested_objects_are_coerced_recursively() {
        let tool = tool(json!({
            "o": {
                "type": "object",
                "properties": {"n": {"type": "integer"}}
            }
        }));
        let mut args = input(json!({"o": {"n": "7"}}));
        assert!(coerce_tool_input(&tool, &mut args));
        assert_eq!(args["o"], json!({"n": 7}));

        let mut encoded = input(json!({"o": "{\"n\":\"8\"}"}));
        assert!(coerce_tool_input(&tool, &mut encoded));
        assert_eq!(encoded["o"], json!({"n": 8}));
    }

    #[test]
    fn union_types_try_each_in_order() {
        let tool = tool(json!({"u": {"type": ["integer", "string"]}}));
        let mut args = input(json!({"u": "5"}));
        assert!(coerce_tool_input(&tool, &mut args));
        assert_eq!(args["u"], json!(5));

        let mut text = input(json!({"u": "abc"}));
        assert!(!coerce_tool_input(&tool, &mut text));
        assert_eq!(text["u"], json!("abc"));
    }

    #[test]
    fn unknown_properties_and_missing_schema_are_untouched() {
        let tool = tool(json!({"n": {"type": "integer"}}));
        let mut args = input(json!({"other": "5"}));
        assert!(!coerce_tool_input(&tool, &mut args));
        assert_eq!(args["other"], json!("5"));

        let plain = Tool::new("plain", "no schema");
        let mut args = input(json!({"n": "5"}));
        assert!(!coerce_tool_input(&plain, &mut args));
    }
}
