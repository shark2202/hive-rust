//! Header helpers shared by the transports.
//!
//! Trace: RT-03. Parity: `litellm.py` `extra_headers` forwarding and Go
//! `transport.go::extraHeadersFromKwargs` / `newProviderHTTPError`.

use std::collections::BTreeMap;

use reqwest::header::HeaderMap;

/// Capture response headers (first value per name) for retry classification.
///
/// Header names are normalized to lowercase so `Retry-After` lookups are
/// case-insensitive without depending on the upstream spelling.
pub fn response_headers_to_map(headers: &HeaderMap) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for (name, value) in headers {
        if let Ok(text) = value.to_str() {
            map.insert(name.as_str().to_ascii_lowercase(), text.to_string());
        }
    }
    map
}

/// Merge `extra` on top of `base` (extra wins), matching upstream's
/// `kwargs["extra_headers"]` override semantics.
pub fn merge_extra_headers(
    base: BTreeMap<String, String>,
    extra: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut merged = base;
    for (key, value) in extra {
        merged.insert(key.clone(), value.clone());
    }
    merged
}

/// Content type of a response, lowercased, if present.
pub fn content_type(headers: &HeaderMap) -> String {
    headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::{HeaderValue, RETRY_AFTER};

    #[test]
    fn response_headers_are_lowercased() {
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_static("7"));
        headers.insert("X-Trace", HeaderValue::from_static("abc"));
        let map = response_headers_to_map(&headers);
        assert_eq!(map.get("retry-after").map(String::as_str), Some("7"));
        assert_eq!(map.get("x-trace").map(String::as_str), Some("abc"));
    }

    #[test]
    fn merge_prefers_extra() {
        let mut base = BTreeMap::new();
        base.insert("Authorization".to_string(), "Bearer base".to_string());
        let mut extra = BTreeMap::new();
        extra.insert("Authorization".to_string(), "Bearer extra".to_string());
        extra.insert("X-Extra".to_string(), "1".to_string());
        let merged = merge_extra_headers(base, &extra);
        assert_eq!(
            merged.get("Authorization").map(String::as_str),
            Some("Bearer extra")
        );
        assert_eq!(merged.get("X-Extra").map(String::as_str), Some("1"));
    }

    #[test]
    fn content_type_is_lowercased() {
        let mut headers = HeaderMap::new();
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            HeaderValue::from_static("Text/Event-Stream; charset=utf-8"),
        );
        assert_eq!(content_type(&headers), "text/event-stream; charset=utf-8");
    }
}
