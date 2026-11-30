//! Subdomain enumerator (Certificate Transparency).
//!
//! Trace: TOOL-03. Upstream:
//! `tools/src/aden_tools/tools/subdomain_enumerator/subdomain_enumerator.py::subdomain_enumerate`.
//!
//! Parity: domain normalisation (strip scheme, path, port), `max_results`
//! clamp to 200, crt.sh query `%.<domain>` with `output=json`, 30 s timeout,
//! wildcard filtering, case folding, lexicographic ordering, the interesting
//! keyword table (first match wins) and `grade_input` derivation.

use std::collections::BTreeSet;
use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, required_str,
};
use crate::http::HttpError;
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "subdomain_enumerator";
/// Certificate Transparency log endpoint.
pub const CRT_SH_URL: &str = "https://crt.sh/";
/// Upstream request timeout (`httpx.AsyncClient(timeout=30)`).
pub const TIMEOUT: Duration = Duration::from_secs(30);

/// Keywords flagged as interesting, in upstream insertion order.
const INTERESTING_KEYWORDS: &[(&str, &str, &str, &str)] = &[
    (
        "staging",
        "Staging environment exposed publicly",
        "medium",
        "Restrict staging to VPN or internal network access.",
    ),
    (
        "dev",
        "Development environment exposed publicly",
        "medium",
        "Restrict development servers to internal access only.",
    ),
    (
        "test",
        "Test environment exposed publicly",
        "medium",
        "Restrict test servers to internal access only.",
    ),
    (
        "admin",
        "Admin panel subdomain exposed publicly",
        "high",
        "Restrict admin panels to VPN or trusted IP ranges.",
    ),
    (
        "internal",
        "Internal subdomain exposed in CT logs",
        "medium",
        "Review if internal subdomains should have public certificates.",
    ),
    (
        "vpn",
        "VPN endpoint discoverable via CT logs",
        "low",
        "Consider if VPN endpoint exposure is acceptable for your threat model.",
    ),
    (
        "api",
        "API subdomain discovered — potential attack surface",
        "low",
        "Ensure API is properly authenticated and rate-limited.",
    ),
    (
        "mail",
        "Mail server subdomain discovered",
        "info",
        "Ensure mail server has proper SPF, DKIM, and DMARC configuration.",
    ),
    (
        "ftp",
        "FTP subdomain discovered — legacy protocol",
        "medium",
        "Replace FTP with SFTP. Restrict access to trusted networks.",
    ),
    (
        "debug",
        "Debug subdomain exposed publicly",
        "high",
        "Remove debug endpoints from production. Restrict to internal access.",
    ),
    (
        "backup",
        "Backup subdomain exposed publicly",
        "high",
        "Restrict backup infrastructure to internal access only.",
    ),
];

fn keyword_re(keyword: &'static str) -> &'static Regex {
    static RES: OnceLock<std::collections::HashMap<&'static str, Regex>> = OnceLock::new();
    let map = RES.get_or_init(|| {
        INTERESTING_KEYWORDS
            .iter()
            .map(|(keyword, ..)| {
                // INFALLIBLE: keywords are fixed ASCII words.
                (
                    *keyword,
                    Regex::new(&format!(r"\b{keyword}\b")).expect("keyword regex"),
                )
            })
            .collect()
    });
    // INFALLIBLE: every keyword is in the table.
    map.get(keyword).expect("keyword in table")
}

/// Upstream normalisation: strip scheme, path and embedded port.
pub fn normalize_domain(domain: &str) -> String {
    let domain = domain.replace("https://", "").replace("http://", "");
    let domain = domain.trim_matches('/');
    let domain = domain.split('/').next().unwrap_or("");
    domain.split(':').next().unwrap_or("").to_string()
}

fn definition() -> ToolDef {
    ToolDef::new(
        MODULE,
        "subdomain_enumerate",
        "Discover subdomains using Certificate Transparency (CT) logs.",
        vec![
            ParamDef::required("domain", "string"),
            ParamDef::optional("max_results", "integer", json!(50)),
        ],
    )
}

fn handler(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { enumerate(&args, &ctx).await })
}

/// Implementation behind the handler (public for the parity tests).
pub async fn enumerate(args: &Map<String, Value>, ctx: &ToolContext) -> Value {
    let Ok(raw_domain) = required_str(args, "domain") else {
        return error_object("domain is required");
    };
    let domain = normalize_domain(&raw_domain);
    // Upstream: `max_results = min(max_results, 200)` then a Python slice,
    // where a negative bound counts from the end.
    let max_results = optional_i64(args, "max_results", 50).min(200);

    let response = match ctx
        .http
        .get(
            CRT_SH_URL,
            &[("q", format!("%.{domain}")), ("output", "json".to_string())],
            &[],
            TIMEOUT,
        )
        .await
    {
        Ok(response) => response,
        Err(HttpError::Timeout) => {
            return json!({
                "error": "crt.sh request timed out (try again later)",
                "domain": domain,
            });
        }
        Err(HttpError::Network(message) | HttpError::Other(message)) => {
            return json!({"error": format!("CT log query failed: {message}"), "domain": domain});
        }
    };

    if response.status != 200 {
        return json!({
            "error": format!("crt.sh returned HTTP {}", response.status),
            "domain": domain,
        });
    }

    let data: Vec<Value> = match serde_json::from_str(&response.body) {
        Ok(value) => value,
        Err(error) => {
            return json!({"error": format!("CT log query failed: {error}"), "domain": domain});
        }
    };

    let suffix = format!(".{domain}");
    let mut raw_names: BTreeSet<String> = BTreeSet::new();
    for entry in &data {
        let Some(name_value) = entry.get("name_value").and_then(Value::as_str) else {
            continue;
        };
        for name in name_value.split('\n') {
            let name = name.trim().to_lowercase();
            if name.is_empty() {
                continue;
            }
            if name.ends_with(&suffix) || name == domain {
                raw_names.insert(name);
            }
        }
    }

    let mut subdomains: Vec<String> = raw_names
        .into_iter()
        .filter(|name| !name.starts_with("*."))
        .collect();
    if max_results < 0 {
        let keep = subdomains.len() as i64 + max_results;
        subdomains.truncate(keep.max(0) as usize);
    } else {
        subdomains.truncate(max_results as usize);
    }

    let mut interesting = Vec::new();
    for subdomain in &subdomains {
        let prefix = subdomain.replace(&suffix, "").to_lowercase();
        for (keyword, reason, severity, remediation) in INTERESTING_KEYWORDS {
            if keyword_re(keyword).is_match(&prefix) || prefix == *keyword {
                interesting.push(json!({
                    "subdomain": subdomain,
                    "reason": reason,
                    "severity": severity,
                    "remediation": remediation,
                }));
                break;
            }
        }
    }

    let has_dev_staging = interesting.iter().any(|entry| {
        let severity = entry["severity"].as_str().unwrap_or("");
        let subdomain = entry["subdomain"].as_str().unwrap_or("");
        matches!(severity, "medium" | "high")
            && ["staging", "dev", "test", "debug"]
                .iter()
                .any(|keyword| subdomain.contains(keyword))
    });
    let has_admin = interesting.iter().any(|entry| {
        let subdomain = entry["subdomain"].as_str().unwrap_or("");
        ["admin", "backup"]
            .iter()
            .any(|keyword| subdomain.contains(keyword))
    });
    let reasonable_surface = subdomains.len() < 50;

    json!({
        "domain": domain,
        "source": "crt.sh (Certificate Transparency)",
        "total_found": subdomains.len(),
        "subdomains": subdomains,
        "interesting": interesting,
        "grade_input": {
            "no_dev_staging_exposed": !has_dev_staging,
            "no_admin_exposed": !has_admin,
            "reasonable_surface_area": reasonable_surface,
        },
    })
}

/// Every tool in this module.
pub fn tools() -> Vec<RegisteredTool> {
    vec![RegisteredTool::new(definition(), handler)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_scheme_path_and_port() {
        assert_eq!(normalize_domain("https://example.com/path"), "example.com");
        assert_eq!(normalize_domain("example.com:8443"), "example.com");
        assert_eq!(normalize_domain("http://example.com/"), "example.com");
        assert_eq!(normalize_domain("example.com"), "example.com");
    }

    #[test]
    fn keyword_boundaries_do_not_match_substrings() {
        assert!(keyword_re("dev").is_match("api-dev"));
        assert!(!keyword_re("dev").is_match("developer"));
        assert!(keyword_re("api").is_match("api"));
    }
}
