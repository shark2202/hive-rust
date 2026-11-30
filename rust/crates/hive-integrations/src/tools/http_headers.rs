//! HTTP security headers scanner.
//!
//! Trace: TOOL-03. Upstream:
//! `tools/src/aden_tools/tools/http_headers_scanner/http_headers_scanner.py`
//! (`http_headers_scan`).
//!
//! Parity: one GET (15 s timeout, redirects per `follow_redirects`), the
//! OWASP header table with severity/description/remediation, case-insensitive
//! header lookup, the deprecated `X-XSS-Protection` marker, information-leak
//! detection and `grade_input`.

use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_bool, required_str,
};
use crate::http::{HttpError, HttpResponse};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "http_headers_scanner";
/// Upstream request timeout (`httpx.AsyncClient(timeout=15)`).
pub const TIMEOUT: Duration = Duration::from_secs(15);

/// `(name, severity, description, remediation)` in upstream order.
const SECURITY_HEADERS: &[(&str, &str, &str, &str)] = &[
    (
        "Strict-Transport-Security",
        "high",
        "No HSTS header. Browsers may connect over plain HTTP, enabling man-in-the-middle attacks.",
        "Add the header: Strict-Transport-Security: max-age=31536000; includeSubDomains",
    ),
    (
        "Content-Security-Policy",
        "high",
        "No CSP header. The site is more vulnerable to XSS attacks from inline scripts and untrusted sources.",
        "Add a Content-Security-Policy header. Start restrictive: default-src 'self'; script-src 'self'",
    ),
    (
        "X-Frame-Options",
        "medium",
        "No X-Frame-Options header. The site may be vulnerable to clickjacking.",
        "Add the header: X-Frame-Options: DENY (or SAMEORIGIN)",
    ),
    (
        "X-Content-Type-Options",
        "medium",
        "No X-Content-Type-Options header. Browsers may MIME-sniff responses, potentially executing malicious content.",
        "Add the header: X-Content-Type-Options: nosniff",
    ),
    (
        "Referrer-Policy",
        "low",
        "No Referrer-Policy header. Full URLs (including query params) may leak to third-party sites via the Referer header.",
        "Add the header: Referrer-Policy: strict-origin-when-cross-origin",
    ),
    (
        "Permissions-Policy",
        "low",
        "No Permissions-Policy header. Browser features like camera, microphone, and geolocation are not explicitly restricted.",
        "Add the header: Permissions-Policy: camera=(), microphone=(), geolocation=()",
    ),
];

/// `(name, severity, remediation)` for information-leaking headers.
const LEAKY_HEADERS: &[(&str, &str, &str)] = &[
    (
        "Server",
        "low",
        "Remove or genericize the Server header to avoid version disclosure.",
    ),
    (
        "X-Powered-By",
        "low",
        "Remove the X-Powered-By header to hide the backend framework.",
    ),
    (
        "X-AspNet-Version",
        "low",
        "Remove the X-AspNet-Version header from IIS/ASP.NET configuration.",
    ),
    (
        "X-AspNetMvc-Version",
        "low",
        "Remove the X-AspNetMvc-Version header.",
    ),
    (
        "X-Generator",
        "low",
        "Remove the X-Generator header to hide the CMS/platform in use.",
    ),
];

/// Case-insensitive header lookup (httpx `Headers` is case-insensitive).
fn header_value<'a>(response: &'a HttpResponse, name: &str) -> Option<&'a str> {
    response
        .headers
        .iter()
        .find(|(header, _)| header.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// Whether any header matches `name` case-insensitively.
fn has_header(response: &HttpResponse, name: &str) -> bool {
    response
        .headers
        .iter()
        .any(|(header, _)| header.eq_ignore_ascii_case(name))
}

fn definition() -> ToolDef {
    ToolDef::new(
        MODULE,
        "http_headers_scan",
        "Scan a URL for OWASP-recommended security headers and information leaks.",
        vec![
            ParamDef::required("url", "string"),
            ParamDef::optional("follow_redirects", "boolean", json!(true)),
        ],
    )
}

fn handler(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { scan(&args, &ctx).await })
}

/// Implementation behind the handler (public for the parity tests).
pub async fn scan(args: &Map<String, Value>, ctx: &ToolContext) -> Value {
    let Ok(raw_url) = required_str(args, "url") else {
        return error_object("url is required");
    };
    let url = if raw_url.starts_with("http://") || raw_url.starts_with("https://") {
        raw_url.clone()
    } else {
        format!("https://{raw_url}")
    };
    let follow_redirects = optional_bool(args, "follow_redirects", true);

    let response = match ctx
        .http
        .get_with_redirects(&url, &[], &[], TIMEOUT, follow_redirects)
        .await
    {
        Ok(response) => response,
        Err(HttpError::Timeout) => {
            return error_object(format!("Request to {url} timed out"));
        }
        Err(HttpError::Network(message)) => {
            return error_object(format!("Connection failed: {message}"));
        }
        Err(HttpError::Other(message)) => {
            return error_object(format!("Request failed: {message}"));
        }
    };

    let mut headers_present = Vec::new();
    let mut headers_missing = Vec::new();
    for (name, severity, description, remediation) in SECURITY_HEADERS {
        if has_header(&response, name) {
            headers_present.push(json!(name));
        } else {
            headers_missing.push(json!({
                "header": name,
                "severity": severity,
                "description": description,
                "remediation": remediation,
            }));
        }
    }

    let mut leaky_found = Vec::new();
    for (name, severity, remediation) in LEAKY_HEADERS {
        if let Some(value) = header_value(&response, name)
            && !value.is_empty()
        {
            leaky_found.push(json!({
                "header": name,
                "value": value,
                "severity": severity,
                "remediation": remediation,
            }));
        }
    }

    if has_header(&response, "X-XSS-Protection") {
        headers_present.push(json!("X-XSS-Protection (deprecated)"));
    }

    json!({
        "url": response.url,
        "status_code": response.status,
        "headers_present": headers_present,
        "headers_missing": headers_missing,
        "leaky_headers": leaky_found,
        "grade_input": {
            "hsts": has_header(&response, "Strict-Transport-Security"),
            "csp": has_header(&response, "Content-Security-Policy"),
            "x_frame_options": has_header(&response, "X-Frame-Options"),
            "x_content_type_options": has_header(&response, "X-Content-Type-Options"),
            "referrer_policy": has_header(&response, "Referrer-Policy"),
            "permissions_policy": has_header(&response, "Permissions-Policy"),
            "no_leaky_headers": leaky_found.is_empty(),
        },
    })
}

/// Every tool in this module.
pub fn tools() -> Vec<RegisteredTool> {
    vec![RegisteredTool::new(definition(), handler)]
}
