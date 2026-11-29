//! Parity tests for the sandboxed evaluator.
#![allow(clippy::approx_constant)]

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::eval::safe_eval_with_clock;
use super::{EvalError, EvalOptions, PySet, Value, safe_eval};

fn context(pairs: &[(&str, Value)]) -> HashMap<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect()
}

fn evaluate(expression: &str, context: &HashMap<String, Value>) -> Value {
    match safe_eval(expression, context) {
        Ok(value) => value,
        Err(error) => panic!("safe_eval({expression:?}) failed: {error}"),
    }
}

fn no_context() -> HashMap<String, Value> {
    HashMap::new()
}

fn assert_py_eq(expression: &str, actual: &Value, expected: &Value) {
    assert!(
        super::value::py_eq(actual, expected),
        "safe_eval({expression:?}) = {actual:?}, want {expected:?}"
    );
}

fn expect_error(expression: &str, context: &HashMap<String, Value>) -> EvalError {
    match safe_eval(expression, context) {
        Ok(value) => panic!("safe_eval({expression:?}) unexpectedly returned {value:?}"),
        Err(error) => error,
    }
}

fn assert_value_error(expression: &str, context: &HashMap<String, Value>, needle: &str) {
    match expect_error(expression, context) {
        EvalError::ValueError(message) => assert!(
            message.contains(needle),
            "error {message:?} does not contain {needle:?}"
        ),
        other => panic!("safe_eval({expression:?}) returned {other:?}, want ValueError"),
    }
}

fn assert_error_kind(expression: &str, context: &HashMap<String, Value>, expected: &str) {
    let error = expect_error(expression, context);
    assert_eq!(
        error.python_type(),
        expected,
        "safe_eval({expression:?}) returned {error:?}"
    );
}

fn list(values: &[Value]) -> Value {
    Value::List(values.to_vec())
}

fn int(value: i64) -> Value {
    Value::Int(value)
}

fn string(value: &str) -> Value {
    Value::Str(value.to_owned())
}

fn sorted_strings(value: &Value) -> Vec<String> {
    match value {
        Value::List(items) => {
            let mut values: Vec<String> = items.iter().map(super::value::py_str).collect();
            values.sort();
            values
        }
        other => panic!("expected list, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Literals and constants
// ---------------------------------------------------------------------------

// Parity: core/tests/test_safe_eval.py::TestLiterals
#[test]
fn literals() {
    assert_py_eq("42", &evaluate("42", &no_context()), &int(42));
    assert_py_eq("1_000", &evaluate("1_000", &no_context()), &int(1000));
    assert_py_eq("5.", &evaluate("5.", &no_context()), &Value::Float(5.0));
    assert_py_eq(".5", &evaluate(".5", &no_context()), &Value::Float(0.5));
    assert_py_eq("-1", &evaluate("-1", &no_context()), &int(-1));
    assert_py_eq(
        "3.14",
        &evaluate("3.14", &no_context()),
        &Value::Float(3.14),
    );
    assert_py_eq(
        "'hello'",
        &evaluate("'hello'", &no_context()),
        &string("hello"),
    );
    assert_py_eq(
        "\"world\"",
        &evaluate("\"world\"", &no_context()),
        &string("world"),
    );
    assert_py_eq("True", &evaluate("True", &no_context()), &Value::Bool(true));
    assert_py_eq(
        "False",
        &evaluate("False", &no_context()),
        &Value::Bool(false),
    );
    assert_py_eq("None", &evaluate("None", &no_context()), &Value::None);
}

// Parity: core/tests/test_safe_eval.py::TestDataStructures
#[test]
fn data_structures() {
    assert_py_eq(
        "[1, 2, 3]",
        &evaluate("[1, 2, 3]", &no_context()),
        &list(&[int(1), int(2), int(3)]),
    );
    assert_py_eq(
        "[]",
        &evaluate("[]", &no_context()),
        &Value::List(Vec::new()),
    );
    assert_py_eq(
        "[[1, 2], [3, 4]]",
        &evaluate("[[1, 2], [3, 4]]", &no_context()),
        &list(&[list(&[int(1), int(2)]), list(&[int(3), int(4)])]),
    );
    assert_py_eq(
        "(1, 2, 3)",
        &evaluate("(1, 2, 3)", &no_context()),
        &Value::Tuple(vec![int(1), int(2), int(3)]),
    );
    assert_py_eq(
        "{'a': 1, 'b': 2}",
        &evaluate("{'a': 1, 'b': 2}", &no_context()),
        &Value::Dict(super::PyDict::from_pairs([
            (string("a"), int(1)),
            (string("b"), int(2)),
        ])),
    );
    assert_py_eq(
        "{}",
        &evaluate("{}", &no_context()),
        &Value::Dict(super::PyDict::new()),
    );
}

// ---------------------------------------------------------------------------
// Arithmetic
// ---------------------------------------------------------------------------

// Parity: core/tests/test_safe_eval.py::TestArithmetic
#[test]
fn arithmetic() {
    assert_py_eq("2 + 3", &evaluate("2 + 3", &no_context()), &int(5));
    assert_py_eq("10 - 4", &evaluate("10 - 4", &no_context()), &int(6));
    assert_py_eq("3 * 7", &evaluate("3 * 7", &no_context()), &int(21));
    assert_py_eq(
        "10 / 4",
        &evaluate("10 / 4", &no_context()),
        &Value::Float(2.5),
    );
    assert_py_eq("10 // 3", &evaluate("10 // 3", &no_context()), &int(3));
    assert_py_eq("10 % 3", &evaluate("10 % 3", &no_context()), &int(1));
    assert_py_eq("2 ** 10", &evaluate("2 ** 10", &no_context()), &int(1024));
    assert_value_error("2 ** 1001", &no_context(), "Power exponent");
    assert_value_error("99 ** 1000", &no_context(), "Power operation");
    assert_value_error("2 ** 2 ** 20", &no_context(), "Power exponent");
    assert_py_eq(
        "(2 + 3) * 4 - 1",
        &evaluate("(2 + 3) * 4 - 1", &no_context()),
        &int(19),
    );
}

// Parity: core/tests/test_safe_eval.py::TestExecutionTimeout
#[test]
fn execution_timeout_default_and_validation() {
    assert_eq!(super::DEFAULT_TIMEOUT_MS, 100);
    match super::safe_eval_with_options("1 + 1", &no_context(), EvalOptions::with_timeout(0)) {
        Err(EvalError::ValueError(message)) => assert!(message.contains("timeout_ms")),
        other => panic!("expected ValueError for zero timeout, got {other:?}"),
    }
    let result =
        super::safe_eval_with_options("1 + 1", &no_context(), EvalOptions::without_timeout());
    assert!(matches!(result, Ok(Value::Int(2))));
}

// Parity: core/tests/test_safe_eval.py::TestExecutionTimeout::test_timeout_exceeded_raises
#[test]
fn execution_timeout_exceeded() {
    let base = Instant::now();
    let mut ticks = vec![base, base + Duration::from_secs(1)].into_iter();
    let mut clock = move || ticks.next().unwrap_or(base + Duration::from_secs(2));
    let error = safe_eval_with_clock(
        "1 + 1",
        &no_context(),
        EvalOptions::with_timeout(1),
        &mut clock,
    )
    .expect_err("timeout should fire");
    match error {
        EvalError::TimeoutError(message) => assert!(message.contains("1ms")),
        other => panic!("expected TimeoutError, got {other:?}"),
    }
}

// Parity-exempt: upstream asserts SIGALRM/getitimer side effects; Rust polls a
// monotonic clock instead.
#[test]
fn execution_timeout_uses_deadline_polling() {
    let base = Instant::now();
    let mut ticks = vec![base, base, base + Duration::from_secs(2)].into_iter();
    let mut clock = move || ticks.next().unwrap_or(base + Duration::from_secs(3));
    let error = safe_eval_with_clock(
        "1 + 1",
        &no_context(),
        EvalOptions::with_timeout(5),
        &mut clock,
    )
    .expect_err("timeout should fire");
    assert!(matches!(error, EvalError::TimeoutError(_)));
}

// ---------------------------------------------------------------------------
// Unary / comparisons / boolean / ternary
// ---------------------------------------------------------------------------

// Parity: core/tests/test_safe_eval.py::TestUnaryOps
#[test]
fn unary_ops() {
    assert_py_eq("-5", &evaluate("-5", &no_context()), &int(-5));
    assert_py_eq("+5", &evaluate("+5", &no_context()), &int(5));
    assert_py_eq(
        "not True",
        &evaluate("not True", &no_context()),
        &Value::Bool(false),
    );
    assert_py_eq(
        "not False",
        &evaluate("not False", &no_context()),
        &Value::Bool(true),
    );
    assert_py_eq("~0", &evaluate("~0", &no_context()), &int(-1));
}

// Parity: core/tests/test_safe_eval.py::TestComparisons
#[test]
fn comparisons() {
    for expression in ["1 == 1", "1 != 2", "1 < 2", "2 > 1", "2 <= 2", "3 >= 2"] {
        assert_py_eq(
            expression,
            &evaluate(expression, &no_context()),
            &Value::Bool(true),
        );
    }
    assert_py_eq(
        "x is None",
        &evaluate("x is None", &context(&[("x", Value::None)])),
        &Value::Bool(true),
    );
    assert_py_eq(
        "x is not None",
        &evaluate("x is not None", &context(&[("x", int(42))])),
        &Value::Bool(true),
    );
    let values = context(&[("x", list(&[string("a"), string("b"), string("c")]))]);
    assert_py_eq(
        "'a' in x",
        &evaluate("'a' in x", &values),
        &Value::Bool(true),
    );
    let values = context(&[("x", list(&[string("a"), string("b")]))]);
    assert_py_eq(
        "'z' not in x",
        &evaluate("'z' not in x", &values),
        &Value::Bool(true),
    );
    let five = context(&[("x", int(5))]);
    assert_py_eq(
        "1 < x < 10",
        &evaluate("1 < x < 10", &five),
        &Value::Bool(true),
    );
    assert_py_eq(
        "1 < x < 3",
        &evaluate("1 < x < 3", &five),
        &Value::Bool(false),
    );
    let fifty = context(&[("x", int(50))]);
    assert_py_eq(
        "0 <= x <= 100",
        &evaluate("0 <= x <= 100", &fifty),
        &Value::Bool(true),
    );
}

// Parity: core/tests/test_safe_eval.py::TestBooleanOps
#[test]
fn boolean_ops() {
    assert_py_eq(
        "True and True",
        &evaluate("True and True", &no_context()),
        &Value::Bool(true),
    );
    assert_py_eq(
        "True and False",
        &evaluate("True and False", &no_context()),
        &Value::Bool(false),
    );
    assert_py_eq(
        "False or True",
        &evaluate("False or True", &no_context()),
        &Value::Bool(true),
    );
    assert_py_eq(
        "False or False",
        &evaluate("False or False", &no_context()),
        &Value::Bool(false),
    );
    assert_py_eq(
        "1 and 2 and 3",
        &evaluate("1 and 2 and 3", &no_context()),
        &int(3),
    );
    assert_py_eq(
        "1 and 0 and 3",
        &evaluate("1 and 0 and 3", &no_context()),
        &int(0),
    );
    assert_py_eq(
        "0 or '' or 42",
        &evaluate("0 or '' or 42", &no_context()),
        &int(42),
    );
    assert_py_eq(
        "0 or '' or None",
        &evaluate("0 or '' or None", &no_context()),
        &Value::None,
    );
    assert_py_eq(
        "x is not None and x.get('key')",
        &evaluate(
            "x is not None and x.get('key')",
            &context(&[("x", Value::None)]),
        ),
        &Value::Bool(false),
    );
    let values = context(&[
        ("x", string("found")),
        ("y", Value::Dict(super::PyDict::new())),
    ]);
    assert_py_eq(
        "x or y.get('missing')",
        &evaluate("x or y.get('missing')", &values),
        &string("found"),
    );
    let values = context(&[(
        "x",
        Value::Dict(super::PyDict::from_pairs([(
            string("key"),
            string("value"),
        )])),
    )]);
    assert_py_eq(
        "x is not None and x.get('key')",
        &evaluate("x is not None and x.get('key')", &values),
        &string("value"),
    );
    assert_py_eq(
        "True and True and True",
        &evaluate("True and True and True", &no_context()),
        &Value::Bool(true),
    );
    assert_py_eq(
        "False or False or True",
        &evaluate("False or False or True", &no_context()),
        &Value::Bool(true),
    );
    assert_py_eq(
        "True or False and False",
        &evaluate("True or False and False", &no_context()),
        &Value::Bool(true),
    );
}

// Parity: core/tests/test_safe_eval.py::TestTernary
#[test]
fn ternary() {
    assert_py_eq(
        "'yes' if True else 'no'",
        &evaluate("'yes' if True else 'no'", &no_context()),
        &string("yes"),
    );
    assert_py_eq(
        "'yes' if False else 'no'",
        &evaluate("'yes' if False else 'no'", &no_context()),
        &string("no"),
    );
    assert_py_eq(
        "x * 2 if x > 0 else -x",
        &evaluate("x * 2 if x > 0 else -x", &context(&[("x", int(5))])),
        &int(10),
    );
    assert_py_eq(
        "x * 2 if x > 0 else -x",
        &evaluate("x * 2 if x > 0 else -x", &context(&[("x", int(-3))])),
        &int(3),
    );
}

// ---------------------------------------------------------------------------
// Names / subscripts / attributes
// ---------------------------------------------------------------------------

// Parity: core/tests/test_safe_eval.py::TestVariables
#[test]
fn variables() {
    assert_py_eq("x", &evaluate("x", &context(&[("x", int(42))])), &int(42));
    assert_py_eq(
        "name",
        &evaluate("name", &context(&[("name", string("Alice"))])),
        &string("Alice"),
    );
    let values = context(&[(
        "output",
        Value::Dict(super::PyDict::from_pairs([(
            string("status"),
            string("ok"),
        )])),
    )]);
    assert_py_eq(
        "output",
        &evaluate("output", &values),
        &Value::Dict(super::PyDict::from_pairs([(
            string("status"),
            string("ok"),
        )])),
    );
    assert_error_kind("undefined_var", &no_context(), "NameError");
    assert_py_eq(
        "x + y",
        &evaluate("x + y", &context(&[("x", int(10)), ("y", int(20))])),
        &int(30),
    );
}

// Parity: core/tests/test_safe_eval.py::TestSubscript
#[test]
fn subscript() {
    let values = context(&[(
        "d",
        Value::Dict(super::PyDict::from_pairs([(
            string("key"),
            string("value"),
        )])),
    )]);
    assert_py_eq("d['key']", &evaluate("d['key']", &values), &string("value"));
    assert_py_eq(
        "items[0]",
        &evaluate(
            "items[0]",
            &context(&[("items", list(&[int(10), int(20), int(30)]))]),
        ),
        &int(10),
    );
    let nested = context(&[(
        "data",
        Value::Dict(super::PyDict::from_pairs([(
            string("users"),
            list(&[Value::Dict(super::PyDict::from_pairs([(
                string("name"),
                string("Alice"),
            )]))]),
        )])),
    )]);
    assert_py_eq(
        "data['users'][0]['name']",
        &evaluate("data['users'][0]['name']", &nested),
        &string("Alice"),
    );
    assert_error_kind(
        "d['missing']",
        &context(&[("d", Value::Dict(super::PyDict::new()))]),
        "KeyError",
    );
}

// Parity: core/tests/test_safe_eval.py::TestAttributeAccess
#[test]
fn attribute_access() {
    assert_value_error(
        "x.__class__",
        &context(&[("x", int(42))]),
        "private attribute",
    );
    assert_value_error(
        "x.__dict__",
        &context(&[("x", Value::Dict(super::PyDict::new()))]),
        "private attribute",
    );
    assert_value_error(
        "x._internal",
        &context(&[("x", Value::Dict(super::PyDict::new()))]),
        "private attribute",
    );
}

// ---------------------------------------------------------------------------
// Calls
// ---------------------------------------------------------------------------

fn dict_context() -> HashMap<String, Value> {
    context(&[(
        "d",
        Value::Dict(super::PyDict::from_pairs([
            (string("a"), int(1)),
            (string("b"), int(2)),
        ])),
    )])
}

// Parity: core/tests/test_safe_eval.py::TestFunctionCalls
#[test]
fn function_calls() {
    assert_py_eq(
        "len(x)",
        &evaluate(
            "len(x)",
            &context(&[("x", list(&[int(1), int(2), int(3)]))]),
        ),
        &int(3),
    );
    assert_py_eq("int('42')", &evaluate("int('42')", &no_context()), &int(42));
    assert_py_eq(
        "float('3.14')",
        &evaluate("float('3.14')", &no_context()),
        &Value::Float(3.14),
    );
    assert_py_eq(
        "str(42)",
        &evaluate("str(42)", &no_context()),
        &string("42"),
    );
    assert_py_eq(
        "bool(1)",
        &evaluate("bool(1)", &no_context()),
        &Value::Bool(true),
    );
    assert_py_eq("abs(-5)", &evaluate("abs(-5)", &no_context()), &int(5));
    assert_py_eq(
        "min(3, 1, 2)",
        &evaluate("min(3, 1, 2)", &no_context()),
        &int(1),
    );
    assert_py_eq(
        "max(3, 1, 2)",
        &evaluate("max(3, 1, 2)", &no_context()),
        &int(3),
    );
    assert_py_eq(
        "sum(x)",
        &evaluate(
            "sum(x)",
            &context(&[("x", list(&[int(1), int(2), int(3)]))]),
        ),
        &int(6),
    );
    assert_py_eq(
        "round(3.7)",
        &evaluate("round(3.7)", &no_context()),
        &int(4),
    );
    assert_py_eq(
        "round(3.7, None)",
        &evaluate("round(3.7, None)", &no_context()),
        &int(4),
    );
    assert_py_eq(
        "int('ff', 16)",
        &evaluate("int('ff', 16)", &no_context()),
        &int(255),
    );
    assert_py_eq(
        "int('0b101', 0)",
        &evaluate("int('0b101', 0)", &no_context()),
        &int(5),
    );
    assert_error_kind("sum(['a', 'b'])", &no_context(), "TypeError");
    assert_error_kind("int('10', 1)", &no_context(), "ValueError");
    assert_py_eq(
        "all([True, True, True])",
        &evaluate("all([True, True, True])", &no_context()),
        &Value::Bool(true),
    );
    assert_py_eq(
        "any([False, False, True])",
        &evaluate("any([False, False, True])", &no_context()),
        &Value::Bool(true),
    );
    assert_py_eq(
        "list(x)",
        &evaluate(
            "list(x)",
            &context(&[("x", Value::Tuple(vec![int(1), int(2), int(3)]))]),
        ),
        &list(&[int(1), int(2), int(3)]),
    );
    assert_py_eq(
        "dict(a=1, b=2)",
        &evaluate("dict(a=1, b=2)", &no_context()),
        &Value::Dict(super::PyDict::from_pairs([
            (string("a"), int(1)),
            (string("b"), int(2)),
        ])),
    );
    assert_py_eq(
        "tuple(x)",
        &evaluate("tuple(x)", &context(&[("x", list(&[int(1), int(2)]))])),
        &Value::Tuple(vec![int(1), int(2)]),
    );
    let set = evaluate(
        "set(x)",
        &context(&[("x", list(&[int(1), int(2), int(2), int(3)]))]),
    );
    let mut expected = PySet::new();
    for value in [int(1), int(2), int(3)] {
        expected.insert(value).expect("hashable");
    }
    assert_py_eq("set(x)", &set, &Value::Set(expected));
}

// Parity: core/tests/test_safe_eval.py::TestMethodCalls
#[test]
fn method_calls() {
    assert_py_eq(
        "d.get('key', 'default')",
        &evaluate(
            "d.get('key', 'default')",
            &context(&[(
                "d",
                Value::Dict(super::PyDict::from_pairs([(string("key"), string("val"))])),
            )]),
        ),
        &string("val"),
    );
    assert_py_eq(
        "d.get('missing', 'default')",
        &evaluate(
            "d.get('missing', 'default')",
            &context(&[("d", Value::Dict(super::PyDict::new()))]),
        ),
        &string("default"),
    );
    assert_eq!(
        sorted_strings(&evaluate("list(d.keys())", &dict_context())),
        vec!["a".to_owned(), "b".to_owned()]
    );
    assert_eq!(
        sorted_strings(&evaluate("list(d.values())", &dict_context())),
        vec!["1".to_owned(), "2".to_owned()]
    );
    assert_py_eq(
        "s.lower()",
        &evaluate("s.lower()", &context(&[("s", string("HELLO"))])),
        &string("hello"),
    );
    assert_py_eq(
        "s.upper()",
        &evaluate("s.upper()", &context(&[("s", string("hello"))])),
        &string("HELLO"),
    );
    assert_py_eq(
        "s.strip()",
        &evaluate("s.strip()", &context(&[("s", string("  hi  "))])),
        &string("hi"),
    );
    assert_py_eq(
        "s.split(',')",
        &evaluate("s.split(',')", &context(&[("s", string("a,b,c"))])),
        &list(&[string("a"), string("b"), string("c")]),
    );
}

// ---------------------------------------------------------------------------
// Security boundaries
// ---------------------------------------------------------------------------

// Parity: core/tests/test_safe_eval.py::TestSecurity
#[test]
fn security() {
    assert_error_kind("__import__('os')", &no_context(), "NameError");
    assert_value_error("(lambda: 1)()", &no_context(), "not allowed");
    assert_value_error("[x for x in range(10)]", &no_context(), "not allowed");
    assert_error_kind("x = 5", &no_context(), "SyntaxError");
    assert_error_kind("eval('1+1')", &no_context(), "NameError");
    assert_error_kind("exec('x=1')", &no_context(), "NameError");
    assert_error_kind("type(42)", &no_context(), "NameError");
    assert_error_kind(
        "getattr(x, '__class__')",
        &context(&[("x", int(42))]),
        "NameError",
    );
    assert_error_kind("", &no_context(), "SyntaxError");
    assert_error_kind("dict(a=1, a=2)", &no_context(), "SyntaxError");
    assert_error_kind("dict(a=1, 2)", &no_context(), "SyntaxError");
    assert_value_error("dict(x for x in y)", &no_context(), "GeneratorExp");
}

// ---------------------------------------------------------------------------
// Real-world edge-condition patterns
// ---------------------------------------------------------------------------

// Parity: core/tests/test_safe_eval.py::TestEdgeConditionPatterns
#[test]
fn edge_condition_patterns() {
    let values = context(&[(
        "output",
        Value::Dict(super::PyDict::from_pairs([(
            string("approved_contacts"),
            list(&[string("alice@example.com")]),
        )])),
    )]);
    assert_py_eq(
        "output.get('approved_contacts') is not None",
        &evaluate("output.get('approved_contacts') is not None", &values),
        &Value::Bool(true),
    );
    let empty = context(&[("output", Value::Dict(super::PyDict::new()))]);
    assert_py_eq(
        "output.get('approved_contacts') is not None",
        &evaluate("output.get('approved_contacts') is not None", &empty),
        &Value::Bool(false),
    );
    let fallback = context(&[(
        "output",
        Value::Dict(super::PyDict::from_pairs([(
            string("redo_extraction"),
            Value::Bool(true),
        )])),
    )]);
    assert_py_eq(
        "output.get('redo_extraction') is not None",
        &evaluate("output.get('redo_extraction') is not None", &fallback),
        &Value::Bool(true),
    );

    let results = context(&[(
        "output",
        Value::Dict(super::PyDict::from_pairs([(
            string("results"),
            list(&[int(1), int(2), int(3)]),
        )])),
    )]);
    let expression = "output.get('results') is not None and len(output['results']) > 0";
    assert_py_eq(
        expression,
        &evaluate(expression, &results),
        &Value::Bool(true),
    );
    assert_py_eq(
        expression,
        &evaluate(expression, &empty),
        &Value::Bool(false),
    );

    let success = context(&[
        (
            "output",
            Value::Dict(super::PyDict::from_pairs([(
                string("success"),
                Value::Bool(true),
            )])),
        ),
        (
            "buffer",
            Value::Dict(super::PyDict::from_pairs([(string("attempts"), int(2))])),
        ),
    ]);
    assert_py_eq(
        "output.get('success') == True",
        &evaluate("output.get('success') == True", &success),
        &Value::Bool(true),
    );
    let threshold = context(&[(
        "buffer",
        Value::Dict(super::PyDict::from_pairs([(
            string("score"),
            Value::Float(0.85),
        )])),
    )]);
    assert_py_eq(
        "buffer.get('score', 0) >= 0.8",
        &evaluate("buffer.get('score', 0) >= 0.8", &threshold),
        &Value::Bool(true),
    );
    let status = context(&[(
        "output",
        Value::Dict(super::PyDict::from_pairs([(
            string("status"),
            string("completed_with_warnings"),
        )])),
    )]);
    let expression = "'completed' in output.get('status', '')";
    assert_py_eq(
        expression,
        &evaluate(expression, &status),
        &Value::Bool(true),
    );
    let expression = "output.get('primary') or output.get('secondary') or 'default'";
    assert_py_eq(
        expression,
        &evaluate(expression, &empty),
        &string("default"),
    );
    assert_py_eq("True", &evaluate("True", &no_context()), &Value::Bool(true));
    assert_py_eq(
        "1 == 1",
        &evaluate("1 == 1", &no_context()),
        &Value::Bool(true),
    );
}

// ---------------------------------------------------------------------------
// Additional parity boundaries: operator semantics and hardening
// ---------------------------------------------------------------------------

// Parity: core/tests/test_safe_eval.py::TestArithmetic (floor division and
// modulo follow Python's sign rules for negative operands).
#[test]
fn negative_floor_division_and_modulo() {
    assert_py_eq("-7 // 2", &evaluate("-7 // 2", &no_context()), &int(-4));
    assert_py_eq("7 // -2", &evaluate("7 // -2", &no_context()), &int(-4));
    assert_py_eq("-7 % 2", &evaluate("-7 % 2", &no_context()), &int(1));
    assert_py_eq("7 % -2", &evaluate("7 % -2", &no_context()), &int(-1));
}

// Parity-exempt: upstream has no explicit input bound; oversized expressions
// are rejected before evaluation (R-030 hardening).
#[test]
fn large_input_rejected() {
    let expression = "1 + ".repeat(40_000) + "1";
    match safe_eval(&expression, &no_context()) {
        Err(EvalError::ValueError(message)) => {
            assert!(message.contains("expression exceeds"), "{message}");
        }
        other => panic!("expected ValueError, got {other:?}"),
    }
}

// Parity-exempt: upstream hits RecursionError; deeply nested expressions are
// rejected deterministically at the parser boundary.
#[test]
fn recursion_rejected() {
    let expression = format!("{}1{}", "(".repeat(500), ")".repeat(500));
    match safe_eval(&expression, &no_context()) {
        Err(EvalError::ValueError(message)) => {
            assert!(message.contains("nesting exceeds"), "{message}");
        }
        other => panic!("expected ValueError, got {other:?}"),
    }
}

// Parity-exempt: bounds on sequence repetition and shift counts (R-030).
#[test]
fn oversized_operations_rejected() {
    assert_value_error("'a' * 10000000", &no_context(), "Repetition count");
    assert_value_error("[1] * 10000000", &no_context(), "Repetition count");
    assert_value_error("1 << 5000", &no_context(), "Shift operation");
    assert_value_error("1 << -1", &no_context(), "negative shift count");
}

// Parity: core/tests/test_safe_eval.py::TestSubscript (Python indexes strings
// by character, not UTF-8 byte; R-013).
#[test]
fn non_ascii_strings() {
    assert_py_eq(
        "len(s)",
        &evaluate("len(s)", &context(&[("s", string("héllo"))])),
        &int(5),
    );
    assert_py_eq(
        "s[1]",
        &evaluate("s[1]", &context(&[("s", string("héllo"))])),
        &string("é"),
    );
    assert_py_eq(
        "s[-1]",
        &evaluate("s[-1]", &context(&[("s", string("a😀"))])),
        &string("😀"),
    );
    assert_py_eq(
        "s.upper()",
        &evaluate("s.upper()", &context(&[("s", string("héllo"))])),
        &string("HÉLLO"),
    );
    assert_py_eq(
        "len(s)",
        &evaluate("len(s)", &context(&[("s", string("😀😀"))])),
        &int(2),
    );
}

// Parity: core/tests/test_safe_eval.py::TestSubscript (negative indices and
// out-of-range errors).
#[test]
fn subscript_boundaries() {
    let values = context(&[("items", list(&[int(10), int(20), int(30)]))]);
    assert_py_eq("items[-1]", &evaluate("items[-1]", &values), &int(30));
    assert_error_kind("items[3]", &values, "IndexError");
    assert_error_kind("items[-4]", &values, "IndexError");
    assert_error_kind("items['x']", &values, "TypeError");
}

// Parity: core/tests/test_safe_eval.py::TestBooleanOps (guards rely on
// short-circuiting before the subscript).
#[test]
fn short_circuit_prevents_missing_key() {
    let empty = context(&[("output", Value::Dict(super::PyDict::new()))]);
    assert_py_eq(
        "output.get('results') is not None and output['results'][0]",
        &evaluate(
            "output.get('results') is not None and output['results'][0]",
            &empty,
        ),
        &Value::Bool(false),
    );
}
