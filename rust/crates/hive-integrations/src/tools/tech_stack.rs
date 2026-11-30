//! Technology-stack detector (passive fingerprinting).
//!
//! Trace: TOOL-03. Upstream:
//! `tools/src/aden_tools/tools/tech_stack_detector/tech_stack_detector.py`
//! (`tech_stack_detect`).
//!
//! Parity: one main GET (redirects followed, 15 s), ten path probes (no
//! redirects), header/cookie/HTML fingerprints, the generator meta fallback,
//! `Set-Cookie` flag analysis and `grade_input`.

use std::time::Duration;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::catalog::{ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, required_str};
use crate::http::{HttpError, HttpResponse};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "tech_stack_detector";
/// Upstream request timeout (`httpx.AsyncClient(timeout=15)`).
pub const TIMEOUT: Duration = Duration::from_secs(15);

const JS_PATTERNS: &[(&str, &[&str])] = &[
    (
        "React",
        &[r"react(?:\.min)?\.js", r"data-reactroot", r"__NEXT_DATA__"],
    ),
    (
        "Angular",
        &[r"angular(?:\.min)?\.js", r"ng-app", r"ng-version"],
    ),
    (
        "Vue.js",
        &[r"vue(?:\.min)?\.js", r"data-v-[a-f0-9]", r"__vue__"],
    ),
    (
        "jQuery",
        &[r"jquery[.-](\d+\.\d+(?:\.\d+)?)", r"jquery(?:\.min)?\.js"],
    ),
    (
        "Bootstrap",
        &[
            r"bootstrap[.-](\d+\.\d+(?:\.\d+)?)",
            r"bootstrap(?:\.min)?\.(?:js|css)",
        ],
    ),
    ("Tailwind CSS", &[r"tailwind"]),
    ("Svelte", &[r"svelte", r"__svelte"]),
    ("Next.js", &[r"_next/static", r"__NEXT_DATA__"]),
    ("Nuxt.js", &[r"__nuxt", r"_nuxt/"]),
];

const COOKIE_TECH_MAP: &[(&str, &str)] = &[
    ("PHPSESSID", "PHP"),
    ("JSESSIONID", "Java"),
    ("ASP.NET_SessionId", "ASP.NET"),
    ("csrftoken", "Django"),
    ("laravel_session", "Laravel"),
    ("rack.session", "Ruby/Rails"),
    ("connect.sid", "Node.js/Express"),
    ("_rails_session", "Ruby on Rails"),
];

const ANALYTICS_PATTERNS: &[(&str, &[&str])] = &[
    (
        "Google Analytics",
        &[
            r"google-analytics\.com/analytics\.js",
            r"googletagmanager\.com",
            r"gtag\(",
        ],
    ),
    ("Facebook Pixel", &[r"connect\.facebook\.net"]),
    ("Hotjar", &[r"static\.hotjar\.com"]),
    ("Mixpanel", &[r"cdn\.mxpnl\.com"]),
    ("Segment", &[r"cdn\.segment\.com"]),
];

const CDN_HEADERS: &[(&str, Option<&str>)] = &[
    ("cf-ray", Some("Cloudflare")),
    ("x-cdn", None),
    ("x-served-by", Some("Fastly")),
    ("x-amz-cf-id", Some("AWS CloudFront")),
    ("x-cache", None),
    ("via", None),
    ("x-vercel-id", Some("Vercel")),
    ("x-netlify-request-id", Some("Netlify")),
    ("fly-request-id", Some("Fly.io")),
];

const PROBE_PATHS: &[(&str, Option<&str>)] = &[
    ("/wp-admin/", Some("WordPress")),
    ("/wp-json/wp/v2/", Some("WordPress")),
    ("/wp-login.php", Some("WordPress")),
    ("/administrator/", Some("Joomla")),
    ("/user/login", Some("Drupal")),
    ("/admin/", None),
    ("/api/", None),
    ("/.well-known/security.txt", None),
    ("/robots.txt", None),
    ("/sitemap.xml", None),
];

fn matches_any(html: &str, patterns: &[&str]) -> bool {
    patterns.iter().any(|pattern| {
        Regex::new(&format!("(?i){pattern}"))
            .map(|regex| regex.is_match(html))
            .unwrap_or(false)
    })
}

fn header<'a>(response: &'a HttpResponse, name: &str) -> Option<&'a str> {
    response
        .headers
        .iter()
        .find(|(header, _)| header.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn detect_server(response: &HttpResponse) -> Value {
    let Some(raw) = header(response, "server") else {
        return Value::Null;
    };
    let pattern = Regex::new(r"^([\w.-]+)(?:/(\S+))?").expect("constant server regex");
    match pattern.captures(raw) {
        Some(captures) => json!({
            "name": captures.get(1).map(|m| m.as_str()).unwrap_or_default(),
            "version": captures.get(2).map(|m| m.as_str()),
            "raw": raw,
        }),
        None => json!({"name": raw, "version": Value::Null, "raw": raw}),
    }
}

fn detect_cdn(response: &HttpResponse) -> Value {
    for (name, mapped) in CDN_HEADERS {
        let Some(value) = header(response, name) else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        if let Some(mapped) = mapped {
            return json!(mapped);
        }
        let lower = value.to_lowercase();
        for (needle, label) in [
            ("cloudflare", "Cloudflare"),
            ("cloudfront", "AWS CloudFront"),
            ("fastly", "Fastly"),
            ("akamai", "Akamai"),
            ("varnish", "Varnish"),
        ] {
            if lower.contains(needle) {
                return json!(label);
            }
        }
    }
    Value::Null
}

fn detect_framework_from_headers(response: &HttpResponse) -> Value {
    match header(response, "x-powered-by") {
        Some(value) if !value.is_empty() => json!(value),
        _ => Value::Null,
    }
}

fn detect_framework_from_html(html: &str) -> Value {
    if html.contains("csrfmiddlewaretoken") {
        return json!("Django");
    }
    if html.contains("csrf-token") && html.contains("data-turbo") {
        return json!("Ruby on Rails");
    }
    if html.to_lowercase().contains("laravel") {
        return json!("Laravel");
    }
    Value::Null
}

fn cookie_names(response: &HttpResponse) -> Vec<String> {
    response
        .headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
        .map(|(_, value)| value.split('=').next().unwrap_or("").trim().to_string())
        .collect()
}

fn detect_language(response: &HttpResponse) -> Value {
    let powered_by = header(response, "x-powered-by")
        .unwrap_or_default()
        .to_lowercase();
    if powered_by.contains("php") {
        return json!("PHP");
    }
    if powered_by.contains("asp.net") {
        return json!("ASP.NET");
    }
    if powered_by.contains("express") {
        return json!("Node.js");
    }
    for name in cookie_names(response) {
        if let Some((_, tech)) = COOKIE_TECH_MAP.iter().find(|(cookie, _)| *cookie == name)
            && matches!(*tech, "PHP" | "Java" | "ASP.NET" | "Node.js/Express")
        {
            return json!(tech);
        }
    }
    Value::Null
}

fn detect_js_libraries(html: &str) -> Vec<Value> {
    let mut found = Vec::new();
    for (lib_name, patterns) in JS_PATTERNS {
        for pattern in *patterns {
            let Ok(regex) = Regex::new(&format!("(?i){pattern}")) else {
                continue;
            };
            if regex.is_match(html) {
                let version_pattern = format!(
                    r"(?i){}[/-](\d+\.\d+(?:\.\d+)?)",
                    regex::escape(&lib_name.to_lowercase())
                );
                let version = Regex::new(&version_pattern)
                    .ok()
                    .and_then(|regex| regex.captures(html))
                    .and_then(|captures| captures.get(1))
                    .map(|m| m.as_str().to_string());
                found.push(match version {
                    Some(version) => json!(format!("{lib_name} {version}")),
                    None => json!(lib_name),
                });
                break;
            }
        }
    }
    found
}

fn detect_analytics(html: &str) -> Vec<Value> {
    let mut found = Vec::new();
    for (name, patterns) in ANALYTICS_PATTERNS {
        if matches_any(html, patterns) {
            found.push(json!(name));
        }
    }
    found
}

fn detect_cms_from_html(html: &str) -> Value {
    for (needle, label) in [("wp-content", "WordPress"), ("wp-includes", "WordPress")] {
        if html.contains(needle) {
            return json!(label);
        }
    }
    if html.contains("Drupal") || html.contains("drupal.js") {
        return json!("Drupal");
    }
    if html.contains("/media/jui/") || html.contains("Joomla") {
        return json!("Joomla");
    }
    if html.contains("cdn.shopify.com") {
        return json!("Shopify");
    }
    if html.to_lowercase().contains("squarespace") {
        return json!("Squarespace");
    }
    if html.contains("wix.com") {
        return json!("Wix");
    }
    if html.contains("ghost-") || html.contains("ghost/") {
        return json!("Ghost");
    }
    let generator = Regex::new(r#"(?i)<meta[^>]+name=["']generator["'][^>]+content=["'](.*?)["']"#)
        .ok()
        .and_then(|regex| regex.captures(html))
        .or_else(|| {
            Regex::new(r#"(?i)<meta[^>]+content=["'](.*?)["'][^>]+name=["']generator["']"#)
                .ok()
                .and_then(|regex| regex.captures(html))
        });
    generator
        .and_then(|captures| captures.get(1))
        .map_or(Value::Null, |m| json!(m.as_str()))
}

fn analyze_cookies(response: &HttpResponse) -> Vec<Value> {
    let mut result = Vec::new();
    for (_, raw) in response
        .headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("set-cookie"))
    {
        let name = raw.split('=').next().unwrap_or("").trim().to_string();
        let parts: Vec<String> = raw
            .split(';')
            .map(|part| part.trim().to_lowercase())
            .collect();
        result.push(json!({
            "name": name,
            "secure": parts.iter().any(|part| part.as_str() == "secure"),
            "httponly": parts.iter().any(|part| part.as_str() == "httponly"),
            "samesite": extract_samesite(&raw.to_lowercase()),
        }));
    }
    result
}

fn extract_samesite(raw_lower: &str) -> Value {
    for part in raw_lower.split(';') {
        let part = part.trim();
        if let Some(value) = part.strip_prefix("samesite=") {
            let value = value.trim();
            let mut chars = value.chars();
            return match chars.next() {
                Some(first) => json!(format!(
                    "{}{}",
                    first.to_uppercase(),
                    chars.as_str().to_lowercase()
                )),
                None => json!(""),
            };
        }
    }
    Value::Null
}

fn has_version(value: &str) -> bool {
    Regex::new(r"\d+\.\d+")
        .map(|regex| regex.is_match(value))
        .unwrap_or(false)
}

fn definition() -> ToolDef {
    ToolDef::new(
        MODULE,
        "tech_stack_detect",
        "Detect the technology stack of a website through passive analysis.",
        vec![ParamDef::required("url", "string")],
    )
}

fn handler(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { detect(&args, &ctx).await })
}

/// Implementation behind the handler (public for the parity tests).
pub async fn detect(args: &Map<String, Value>, ctx: &ToolContext) -> Value {
    let Ok(raw_url) = required_str(args, "url") else {
        return error_object("url is required");
    };
    let url = if raw_url.starts_with("http://") || raw_url.starts_with("https://") {
        raw_url.clone()
    } else {
        format!("https://{raw_url}")
    };
    let base_url = url.trim_end_matches('/').to_string();

    let response = match ctx
        .http
        .get_with_redirects(&base_url, &[], &[], TIMEOUT, true)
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
            return error_object(format!("Detection failed: {message}"));
        }
    };

    let html = response.body.clone();
    let server = detect_server(&response);
    let cdn = detect_cdn(&response);
    let mut framework = detect_framework_from_headers(&response);
    let mut language = detect_language(&response);
    // Parity: upstream's second pass maps any remaining cookie name in
    // COOKIE_TECH_MAP when `_detect_language` stayed empty (first match wins).
    if language.is_null() {
        for name in cookie_names(&response) {
            if let Some((_, tech)) = COOKIE_TECH_MAP.iter().find(|(cookie, _)| *cookie == name) {
                language = json!(tech);
                break;
            }
        }
    }
    let javascript_libraries = detect_js_libraries(&html);
    let analytics = detect_analytics(&html);
    let mut cms = detect_cms_from_html(&html);
    let cookies = analyze_cookies(&response);

    let mut security_txt = false;
    let mut robots_txt = false;
    let mut interesting_paths = Vec::new();
    let mut cms_from_paths = Value::Null;
    for (path, tech) in PROBE_PATHS {
        let probe_url = format!("{base_url}{path}");
        let Ok(probe) = ctx
            .http
            .get_with_redirects(&probe_url, &[], &[], TIMEOUT, false)
            .await
        else {
            continue;
        };
        if !matches!(probe.status, 200 | 301 | 302 | 403) {
            continue;
        }
        if *path == "/.well-known/security.txt" {
            security_txt = probe.status == 200;
        } else if *path == "/robots.txt" {
            robots_txt = probe.status == 200;
        } else if tech.is_some() && matches!(probe.status, 200 | 301 | 302) {
            cms_from_paths = json!(tech.unwrap_or_default());
        } else if matches!(probe.status, 200 | 301 | 302) {
            interesting_paths.push(json!(path));
        }
    }

    if cms.is_null() && !cms_from_paths.is_null() {
        cms = cms_from_paths;
    }
    if framework.is_null() {
        framework = detect_framework_from_html(&html);
    }

    let server_version_hidden = server.get("version").is_none_or(Value::is_null);
    let framework_version_hidden =
        framework.is_null() || !framework.as_str().is_some_and(has_version);
    let cookies_secure = cookies.iter().all(|cookie| {
        cookie
            .get("secure")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    });
    let cookies_httponly = cookies.iter().all(|cookie| {
        cookie
            .get("httponly")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    });

    json!({
        "url": response.url,
        "server": server,
        "framework": framework,
        "language": language,
        "cms": cms,
        "javascript_libraries": javascript_libraries,
        "cdn": cdn,
        "analytics": analytics,
        "security_txt": security_txt,
        "robots_txt": robots_txt,
        "interesting_paths": interesting_paths,
        "cookies": cookies,
        "grade_input": {
            "server_version_hidden": server_version_hidden,
            "framework_version_hidden": framework_version_hidden,
            "security_txt_present": security_txt,
            "cookies_secure": cookies_secure,
            "cookies_httponly": cookies_httponly,
        },
    })
}

/// Every tool in this module.
pub fn tools() -> Vec<RegisteredTool> {
    vec![RegisteredTool::new(definition(), handler)]
}
