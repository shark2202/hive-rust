//! Errors raised by the sandboxed evaluator.
//!
//! Python raises the builtin exception classes; the variants mirror them so
//! callers can discriminate exactly like upstream (R-011). Message text is
//! preserved where it is observable by a caller.

use thiserror::Error;

/// A `safe_eval` failure.
///
/// Trace: RT-13. Upstream: `framework/orchestrator/safe_eval.py`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EvalError {
    /// Python `ValueError` — disallowed syntax/operation, or a hardening limit.
    #[error("{0}")]
    ValueError(String),
    /// Python `NameError` — a name was not present in the evaluation context.
    #[error("{0}")]
    NameError(String),
    /// Python `SyntaxError` — the expression could not be parsed.
    #[error("{0}")]
    SyntaxError(String),
    /// Python `TimeoutError` — the evaluation deadline elapsed.
    #[error("{0}")]
    TimeoutError(String),
    /// Python `KeyError` — a missing dictionary key (message is the key repr).
    #[error("{0}")]
    KeyError(String),
    /// Python `AttributeError` — no such attribute on the value.
    #[error("{0}")]
    AttributeError(String),
    /// Python `IndexError` — a sequence index was out of range.
    #[error("{0}")]
    IndexError(String),
    /// Python `TypeError` — an operation received an unsupported type.
    #[error("{0}")]
    TypeError(String),
    /// Python `ZeroDivisionError` — division or modulo by zero.
    #[error("{0}")]
    ZeroDivisionError(String),
}

impl EvalError {
    /// The upstream Python exception class name.
    pub fn python_type(&self) -> &'static str {
        match self {
            Self::ValueError(_) => "ValueError",
            Self::NameError(_) => "NameError",
            Self::SyntaxError(_) => "SyntaxError",
            Self::TimeoutError(_) => "TimeoutError",
            Self::KeyError(_) => "KeyError",
            Self::AttributeError(_) => "AttributeError",
            Self::IndexError(_) => "IndexError",
            Self::TypeError(_) => "TypeError",
            Self::ZeroDivisionError(_) => "ZeroDivisionError",
        }
    }
}
