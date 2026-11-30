//! Risk scorer: weighted letter grades from the security scan outputs.
//!
//! Trace: TOOL-03. Upstream:
//! `tools/src/aden_tools/tools/risk_scorer/risk_scorer.py::risk_score`.
//!
//! Parity: category weights, per-check points, `invert` checks, half credit
//! for missing inputs, Python `round()` (half-to-even), grade thresholds,
//! finding order and the `top_risks` text.

use serde_json::{Map, Value, json};

use crate::catalog::{ParamDef, RegisteredTool, ToolContext, ToolDef};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "risk_scorer";

/// One scoring check.
struct Check {
    key: &'static str,
    points: u32,
    finding: &'static str,
    invert: bool,
}

const fn check(key: &'static str, points: u32, finding: &'static str) -> Check {
    Check {
        key,
        points,
        finding,
        invert: false,
    }
}

const fn inverted(key: &'static str, points: u32, finding: &'static str) -> Check {
    Check {
        key,
        points,
        finding,
        invert: true,
    }
}

/// Categories in upstream insertion order (weights sum to 1.0).
const CATEGORIES: &[(&str, f64, &[Check])] = &[
    (
        "ssl_tls",
        0.20,
        &[
            check("tls_version_ok", 25, "Insecure TLS version in use"),
            check("cert_valid", 30, "SSL certificate is invalid or untrusted"),
            inverted("cert_expiring_soon", 10, "SSL certificate expiring soon"),
            check("strong_cipher", 20, "Weak cipher suite in use"),
            inverted("self_signed", 15, "Self-signed certificate detected"),
        ],
    ),
    (
        "http_headers",
        0.20,
        &[
            check("hsts", 20, "Missing Strict-Transport-Security header"),
            check("csp", 20, "Missing Content-Security-Policy header"),
            check("x_frame_options", 15, "Missing X-Frame-Options header"),
            check(
                "x_content_type_options",
                15,
                "Missing X-Content-Type-Options header",
            ),
            check("referrer_policy", 10, "Missing Referrer-Policy header"),
            check(
                "permissions_policy",
                10,
                "Missing Permissions-Policy header",
            ),
            check(
                "no_leaky_headers",
                10,
                "Server information leaked via headers",
            ),
        ],
    ),
    (
        "dns_security",
        0.15,
        &[
            check("spf_present", 15, "No SPF record found"),
            check("spf_strict", 10, "SPF policy is not strict (hardfail)"),
            check("dmarc_present", 20, "No DMARC record found"),
            check("dmarc_enforcing", 15, "DMARC policy is not enforcing"),
            check("dkim_found", 15, "No DKIM selector found"),
            check("dnssec_enabled", 15, "DNSSEC not enabled"),
            check("zone_transfer_blocked", 10, "DNS zone transfer allowed"),
        ],
    ),
    (
        "network_exposure",
        0.15,
        &[
            check(
                "no_database_ports_exposed",
                35,
                "Database port(s) exposed to internet",
            ),
            check(
                "no_admin_ports_exposed",
                30,
                "Admin/remote access port(s) exposed to internet",
            ),
            check(
                "no_legacy_ports_exposed",
                20,
                "Legacy protocol port(s) still active",
            ),
            check("only_web_ports", 15, "Non-web ports open"),
        ],
    ),
    (
        "technology",
        0.15,
        &[
            check(
                "server_version_hidden",
                25,
                "Server version disclosed in headers",
            ),
            check(
                "framework_version_hidden",
                20,
                "Framework/runtime version disclosed",
            ),
            check("security_txt_present", 20, "No security.txt file found"),
            check("cookies_secure", 20, "Cookies missing Secure flag"),
            check("cookies_httponly", 15, "Cookies missing HttpOnly flag"),
        ],
    ),
    (
        "attack_surface",
        0.15,
        &[
            check(
                "no_dev_staging_exposed",
                40,
                "Dev/staging environment subdomains exposed",
            ),
            check("no_admin_exposed", 35, "Admin/backup subdomains exposed"),
            check(
                "reasonable_surface_area",
                25,
                "Large attack surface (many subdomains)",
            ),
        ],
    ),
];

const GRADE_SCALE: &[(&str, &str)] = &[
    ("A", "90-100: Excellent security posture"),
    ("B", "75-89: Good, minor improvements needed"),
    ("C", "60-74: Fair, notable security gaps"),
    ("D", "40-59: Poor, significant vulnerabilities"),
    ("F", "0-39: Critical, immediate action required"),
];

/// Python `bool(value)`.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|float| float != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python `round()`: banker's rounding (half to even).
fn python_round(value: f64) -> i64 {
    value.round_ties_even() as i64
}

/// `_score_to_grade`.
fn score_to_grade(score: i64) -> &'static str {
    if score >= 90 {
        "A"
    } else if score >= 75 {
        "B"
    } else if score >= 60 {
        "C"
    } else if score >= 40 {
        "D"
    } else {
        "F"
    }
}

/// `_parse_json`: empty or non-object input is "not scanned".
fn parse_json(text: &str) -> Option<Value> {
    if text.trim().is_empty() {
        return None;
    }
    match serde_json::from_str::<Value>(text) {
        Ok(value @ Value::Object(_)) => Some(value),
        _ => None,
    }
}

/// `_score_category`.
fn score_category(grade_input: &Map<String, Value>, checks: &[Check]) -> (i64, Vec<&'static str>) {
    let total_possible: u32 = checks.iter().map(|check| check.points).sum();
    let mut earned: u32 = 0;
    let mut findings = Vec::new();
    for check in checks {
        let Some(value) = grade_input.get(check.key) else {
            // Missing data — half credit, no finding (upstream comment).
            earned += check.points / 2;
            continue;
        };
        if value.is_null() {
            earned += check.points / 2;
            continue;
        }
        let passed = if check.invert {
            !truthy(value)
        } else {
            truthy(value)
        };
        if passed {
            earned += check.points;
        } else {
            findings.push(check.finding);
        }
    }
    let score = if total_possible > 0 {
        python_round((earned as f64 / total_possible as f64) * 100.0)
    } else {
        50
    };
    (score, findings)
}

/// Title-case a category key the way `str.replace("_", " ").title()` does.
fn category_label(category: &str) -> String {
    category
        .replace('_', " ")
        .split(' ')
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn definition() -> ToolDef {
    ToolDef::new(
        MODULE,
        "risk_score",
        "Calculate a weighted risk score from scan results.",
        vec![
            ParamDef::optional("ssl_results", "string", json!("")),
            ParamDef::optional("headers_results", "string", json!("")),
            ParamDef::optional("dns_results", "string", json!("")),
            ParamDef::optional("ports_results", "string", json!("")),
            ParamDef::optional("tech_results", "string", json!("")),
            ParamDef::optional("subdomain_results", "string", json!("")),
        ],
    )
}

fn handler(args: Map<String, Value>, _ctx: &ToolContext) -> ToolFuture {
    Box::pin(async move { score(&args) })
}

fn input_text(args: &Map<String, Value>, name: &str) -> String {
    match args.get(name) {
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    }
}

/// Implementation behind the handler (public for the parity tests).
pub fn score(args: &Map<String, Value>) -> Value {
    let inputs = [
        parse_json(&input_text(args, "ssl_results")),
        parse_json(&input_text(args, "headers_results")),
        parse_json(&input_text(args, "dns_results")),
        parse_json(&input_text(args, "ports_results")),
        parse_json(&input_text(args, "tech_results")),
        parse_json(&input_text(args, "subdomain_results")),
    ];

    let mut categories = Map::new();
    let mut all_findings: Vec<(String, &'static str, i64)> = Vec::new();
    let mut weighted_sum = 0.0_f64;
    let mut total_weight = 0.0_f64;

    for (index, (category, weight, checks)) in CATEGORIES.iter().enumerate() {
        let raw = inputs[index].as_ref();
        let Some(raw) = raw else {
            categories.insert(
                (*category).to_string(),
                json!({
                    "score": Value::Null,
                    "grade": "N/A",
                    "weight": weight,
                    "findings_count": 0,
                    "skipped": true,
                }),
            );
            continue;
        };
        // Upstream: `grade_input = raw.get("grade_input", raw)`.
        let grade_input = raw
            .get("grade_input")
            .and_then(Value::as_object)
            .or_else(|| raw.as_object())
            .cloned()
            .unwrap_or_default();
        let (category_score, findings) = score_category(&grade_input, checks);
        categories.insert(
            (*category).to_string(),
            json!({
                "score": category_score,
                "grade": score_to_grade(category_score),
                "weight": weight,
                "findings_count": findings.len(),
                "skipped": false,
            }),
        );
        weighted_sum += category_score as f64 * weight;
        total_weight += weight;
        for finding in findings {
            all_findings.push(((*category).to_string(), finding, category_score));
        }
    }

    let overall_score = if total_weight > 0.0 {
        python_round(weighted_sum / total_weight)
    } else {
        0
    };
    let overall_grade = score_to_grade(overall_score);

    // Upstream sorts by (category score, category key), worst first.
    all_findings.sort_by(|left, right| {
        left.2
            .cmp(&right.2)
            .then_with(|| left.0.as_str().cmp(right.0.as_str()))
    });
    let top_risks: Vec<Value> = all_findings
        .iter()
        .take(10)
        .map(|(category, finding, _)| {
            let grade = categories
                .get(category)
                .and_then(|entry| entry.get("grade"))
                .and_then(Value::as_str)
                .unwrap_or("N/A");
            json!(format!("{finding} ({}: {grade})", category_label(category)))
        })
        .collect();

    let mut grade_scale = Map::new();
    for (grade, description) in GRADE_SCALE {
        grade_scale.insert((*grade).to_string(), json!(description));
    }

    let mut output = Map::new();
    output.insert("overall_score".into(), json!(overall_score));
    output.insert("overall_grade".into(), json!(overall_grade));
    output.insert("categories".into(), Value::Object(categories));
    output.insert("top_risks".into(), Value::Array(top_risks));
    output.insert("grade_scale".into(), Value::Object(grade_scale));
    Value::Object(output)
}

/// Every tool in this module.
pub fn tools() -> Vec<RegisteredTool> {
    vec![RegisteredTool::new(definition(), handler)]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_string(), value.clone()))
            .collect()
    }

    #[test]
    fn empty_input_scores_zero_and_skips_categories() {
        let value = score(&Map::new());
        assert_eq!(value["overall_score"], 0);
        assert_eq!(value["overall_grade"], "F");
        assert_eq!(value["categories"]["ssl_tls"]["skipped"], true);
        assert_eq!(value["categories"]["ssl_tls"]["grade"], "N/A");
        assert_eq!(value["top_risks"], json!([]));
    }

    #[test]
    fn perfect_headers_score_a() {
        let headers = json!({
            "grade_input": {
                "hsts": true,
                "csp": true,
                "x_frame_options": true,
                "x_content_type_options": true,
                "referrer_policy": true,
                "permissions_policy": true,
                "no_leaky_headers": true
            }
        })
        .to_string();
        let value = score(&args(&[("headers_results", json!(headers))]));
        assert_eq!(value["categories"]["http_headers"]["score"], 100);
        assert_eq!(value["categories"]["http_headers"]["grade"], "A");
        assert_eq!(value["overall_score"], 100);
        assert_eq!(value["overall_grade"], "A");
    }

    #[test]
    fn missing_checks_get_half_credit_without_findings() {
        // Only hsts present; the other six are missing → half credit each.
        let headers = json!({"grade_input": {"hsts": true}}).to_string();
        let value = score(&args(&[("headers_results", json!(headers))]));
        // earned = 20 + 20//2 + 15//2 + 15//2 + 10//2 * 3 = 20 + 10+7+7+15 = 59.
        assert_eq!(value["categories"]["http_headers"]["score"], 59);
        assert_eq!(value["categories"]["http_headers"]["findings_count"], 0);
    }

    #[test]
    fn inverted_checks_and_findings_order() {
        // self_signed=true is bad; cert_expiring_soon=false is good.
        let ssl = json!({
            "grade_input": {
                "tls_version_ok": false,
                "cert_valid": true,
                "cert_expiring_soon": false,
                "strong_cipher": true,
                "self_signed": true
            }
        })
        .to_string();
        let value = score(&args(&[("ssl_results", json!(ssl))]));
        // earned = 30 + 10 + 20 = 60 of 100.
        assert_eq!(value["categories"]["ssl_tls"]["score"], 60);
        assert_eq!(value["categories"]["ssl_tls"]["findings_count"], 2);
        let risks = value["top_risks"].as_array().expect("top_risks");
        assert_eq!(risks.len(), 2);
        // Same category score, sorted by finding text.
        assert_eq!(risks[0], json!("Insecure TLS version in use (Ssl Tls: C)"));
        assert_eq!(
            risks[1],
            json!("Self-signed certificate detected (Ssl Tls: C)")
        );
    }

    #[test]
    fn round_half_to_even_matches_python() {
        assert_eq!(python_round(0.5), 0);
        assert_eq!(python_round(1.5), 2);
        assert_eq!(python_round(2.5), 2);
        assert_eq!(python_round(62.5), 62);
    }

    #[test]
    fn non_object_json_is_treated_as_unscanned() {
        let value = score(&args(&[("ssl_results", json!("[1, 2, 3]"))]));
        assert_eq!(value["categories"]["ssl_tls"]["skipped"], true);
    }
}
