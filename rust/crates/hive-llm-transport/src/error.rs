//! Transport error types.
//!
//! Trace: RT-03/RT-04. Parity: `framework/llm/litellm.py` (litellm provider
//! exceptions carry a status/headers/body detail) and the Go
//! `llm.ProviderError` shape (`Message`, `StatusCode`, `Headers`).

use std::collections::BTreeMap;
use std::fmt;

use thiserror::Error;

use crate::types::ErrorType;

/// A non-2xx upstream response.
///
/// `message` keeps the Go/Python observable shape:
/// `llm: <label> returned status <code>: <detail>`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProviderHttpError {
    /// Transport label (`openai`, `anthropic`, `openai stream`, ...).
    pub label: String,
    /// HTTP status code.
    pub status: u16,
    /// Response headers (first value per name), used for `Retry-After`.
    pub headers: BTreeMap<String, String>,
    /// Extracted upstream error message (trimmed, capped at 400 bytes).
    pub detail: String,
}

impl ProviderHttpError {
    /// Build the upstream-shaped message.
    pub fn message(&self) -> String {
        let mut message = format!("llm: {} returned status {}", self.label, self.status);
        if !self.detail.is_empty() {
            message.push_str(": ");
            message.push_str(&self.detail);
        }
        message
    }

    /// Fetch a header case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

impl fmt::Display for ProviderHttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for ProviderHttpError {}

/// A failed wire operation.
#[derive(Debug, Error)]
pub enum TransportError {
    /// Upstream returned a non-2xx status.
    #[error("{0}")]
    Http(#[from] ProviderHttpError),
    /// The HTTP request itself failed (connect, timeout, body read).
    #[error("llm: {label} request failed: {source}")]
    Request {
        /// Transport label.
        label: String,
        /// reqwest failure.
        #[source]
        source: reqwest::Error,
    },
    /// A successful response body did not decode.
    #[error("llm: decode {label} response: {detail}")]
    Decode {
        /// Transport label.
        label: String,
        /// Decoder detail.
        detail: String,
    },
    /// The request could not be built (bad URL, bad message shape).
    #[error("{0}")]
    InvalidRequest(String),
    /// The upstream stream carried an in-band `error` frame.
    #[error("llm: {label} error: {detail}")]
    Provider {
        /// Transport label.
        label: String,
        /// Upstream error text.
        detail: String,
    },
}

impl TransportError {
    /// HTTP status when the failure came from a response.
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Http(error) => Some(error.status),
            _ => None,
        }
    }

    /// Response headers when the failure came from a response.
    pub fn headers(&self) -> Option<&BTreeMap<String, String>> {
        match self {
            Self::Http(error) => Some(&error.headers),
            _ => None,
        }
    }

    /// Classify into the coarse client category plus upstream status.
    ///
    /// Trace: RT-04. Parity: `framework/llm/litellm.py::_classify_llm_error`.
    pub fn classify(&self) -> (Option<ErrorType>, Option<u16>) {
        use crate::retry::classify_llm_error;

        classify_llm_error(self)
    }
}

impl From<serde_json::Error> for TransportError {
    fn from(value: serde_json::Error) -> Self {
        Self::Decode {
            label: "body".to_string(),
            detail: value.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(status: u16, detail: &str) -> ProviderHttpError {
        ProviderHttpError {
            label: "openai".into(),
            status,
            headers: BTreeMap::new(),
            detail: detail.into(),
        }
    }

    #[test]
    fn http_error_message_matches_upstream_shape() {
        assert_eq!(
            sample(500, "boom").message(),
            "llm: openai returned status 500: boom"
        );
        assert_eq!(sample(401, "").message(), "llm: openai returned status 401");
    }

    #[test]
    fn header_lookup_is_case_insensitive() {
        let mut error = sample(429, "slow down");
        error.headers.insert("Retry-After".into(), "3".to_string());
        assert_eq!(error.header("retry-after"), Some("3"));
        assert_eq!(error.header("missing"), None);
    }

    #[test]
    fn classify_maps_payment_and_rate_limit() {
        let payment = TransportError::Http(sample(402, ""));
        assert_eq!(
            payment.classify(),
            (Some(ErrorType::PaymentRequired), Some(402))
        );
        let rate = TransportError::Http(sample(429, ""));
        assert_eq!(rate.classify(), (Some(ErrorType::RateLimit), Some(429)));
        let auth = TransportError::Http(sample(401, ""));
        assert_eq!(auth.classify(), (None, Some(401)));
    }
}
