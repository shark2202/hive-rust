//! Sandboxed expression evaluation for graph edge conditions.
//!
//! Trace: RT-13. Upstream: `framework/orchestrator/safe_eval.py`.
//!
//! The public surface is intentionally small: [`safe_eval`],
//! [`safe_eval_with_options`], [`EvalOptions`] and the [`Value`] model. The
//! lexer/parser/evaluator are private; there is no hook to extend the grammar or
//! reach host functions at runtime (ADR-006).

mod error;
mod eval;
mod lexer;
mod parser;
mod value;

pub use error::EvalError;
pub use eval::{
    DEFAULT_TIMEOUT_MS, EvalOptions, MAX_EVAL_STEPS, safe_eval, safe_eval_with_options,
};
pub use value::{BoundMethod, PyDict, PySet, Value};

#[cfg(test)]
mod tests;
