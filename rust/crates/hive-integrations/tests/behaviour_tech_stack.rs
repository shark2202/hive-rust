//! Behaviour parity for the tech-stack detector (TOOL-03): fingerprints from
//! headers, cookies and HTML, path probes, and the upstream error texts.

use std::sync::Arc;

use serde_json::{Map, Value, json};

use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::NoCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::tech_stack;

fn context(mock: impl Into<Arc<MockHttpClient>>) -> ToolContext {
    ToolContext::new(mock.into(), Arc::new(NoCredentials))
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

fn main_response() -> MockHttpClient {
    let html = r#"<html><script src="/wp-content/a.js"></script>
        <script src="jquery-3.6.0.min.js"></script>
        <script src="googletagmanager.com/gtag/js"></script></html>"#;
    MockHttpClient::new()
        .with_response_headers(
            HttpMethod::Get,
            "https://example.com",
            200,
            headers(&[
                ("server", "nginx/1.18.0"),
                ("x-powered-by", "PHP/8.1.2"),
                ("cf-ray", "8a8b"),
                (
                    "set-cookie",
                    "PHPSESSID=abc; Secure; HttpOnly; SameSite=Lax",
                ),
            ]),
            html,
        )
        .with_response("https://example.com/wp-admin/", 200, "<html></html>")
        .with_response(
            "https://example.com/.well-known/security.txt",
            200,
            "Contact: x",
        )
        .with_response("https://example.com/robots.txt", 200, "User-agent: *")
        .with_response("https://example.com/api/", 301, "")
        .with_response("https://example.com/admin/", 403, "")
}

#[tokio::test]
async fn detects_stack_from_headers_html_and_probes() {
    let mock = Arc::new(main_response());
    let ctx = context(mock.clone());
    let value = tech_stack::detect(&args(&[("url", json!("example.com"))]), &ctx).await;

    assert_eq!(value["url"], "https://example.com");
    assert_eq!(
        value["server"],
        json!({"name": "nginx", "version": "1.18.0", "raw": "nginx/1.18.0"})
    );
    assert_eq!(value["framework"], "PHP/8.1.2");
    assert_eq!(value["language"], "PHP");
    assert_eq!(value["cms"], "WordPress");
    assert_eq!(value["javascript_libraries"], json!(["jQuery 3.6.0"]));
    assert_eq!(value["cdn"], "Cloudflare");
    assert_eq!(value["analytics"], json!(["Google Analytics"]));
    assert_eq!(value["security_txt"], true);
    assert_eq!(value["robots_txt"], true);
    assert_eq!(value["interesting_paths"], json!(["/api/"]));
    assert_eq!(
        value["cookies"],
        json!([{
            "name": "PHPSESSID",
            "secure": true,
            "httponly": true,
            "samesite": "Lax",
        }])
    );
    assert_eq!(
        value["grade_input"],
        json!({
            "server_version_hidden": false,
            "framework_version_hidden": false,
            "security_txt_present": true,
            "cookies_secure": true,
            "cookies_httponly": true,
        })
    );

    // Main request follows redirects; probes do not.
    let requests = mock.requests();
    assert!(requests[0].follow_redirects);
    assert!(
        requests[1..]
            .iter()
            .all(|request| !request.follow_redirects)
    );
}

#[tokio::test]
async fn hidden_versions_and_generator_cms() {
    let html = r#"<html><meta name="generator" content="Hugo 0.120.4">
        <script src="vue.min.js"></script></html>"#;
    let mock = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Get,
        "https://example.com",
        200,
        headers(&[("server", "nginx")]),
        html,
    ));
    let ctx = context(mock);
    let value = tech_stack::detect(&args(&[("url", json!("https://example.com/"))]), &ctx).await;

    // No version after the server name → version is null and hidden.
    assert_eq!(
        value["server"],
        json!({"name": "nginx", "version": null, "raw": "nginx"})
    );
    assert_eq!(value["cms"], "Hugo 0.120.4");
    assert_eq!(value["javascript_libraries"], json!(["Vue.js"]));
    assert_eq!(value["grade_input"]["server_version_hidden"], true);
    // No `x-powered-by` and no framework fingerprint: the generator meta
    // populates `cms`, not `framework`, so the upstream grade says hidden.
    assert_eq!(value["grade_input"]["framework_version_hidden"], true);
    assert_eq!(value["grade_input"]["cookies_secure"], true);
    assert_eq!(value["grade_input"]["cookies_httponly"], true);
}

#[tokio::test]
async fn cookie_only_language_uses_second_pass() {
    // No `x-powered-by`: upstream's second cookie pass maps the session name.
    let cases = [
        ("laravel_session=abc", "Laravel"),
        ("csrftoken=abc", "Django"),
        ("rack.session=abc", "Ruby/Rails"),
        ("_rails_session=abc", "Ruby on Rails"),
        ("ASP.NET_SessionId=abc", "ASP.NET"),
    ];
    for (cookie, expected) in cases {
        let mock = Arc::new(MockHttpClient::new().with_response_headers(
            HttpMethod::Get,
            "https://example.com",
            200,
            headers(&[("server", "nginx"), ("set-cookie", cookie)]),
            "",
        ));
        let ctx = context(mock);
        let value = tech_stack::detect(&args(&[("url", json!("example.com"))]), &ctx).await;
        assert_eq!(value["language"], json!(expected), "cookie {cookie}");
    }
}

#[tokio::test]
async fn empty_mapped_headers_are_ignored() {
    let mock = Arc::new(MockHttpClient::new().with_response_headers(
        HttpMethod::Get,
        "https://example.com",
        200,
        headers(&[("cf-ray", ""), ("x-powered-by", "")]),
        "",
    ));
    let ctx = context(mock);
    let value = tech_stack::detect(&args(&[("url", json!("example.com"))]), &ctx).await;
    // Python `if value:` skips empty header values.
    assert_eq!(value["cdn"], Value::Null);
    assert_eq!(value["framework"], Value::Null);
    assert_eq!(value["language"], Value::Null);
}

#[tokio::test]
async fn error_paths_match_upstream() {
    let ctx_timeout = context(MockHttpClient::new().with_timeout("https://example.com"));
    assert_eq!(
        tech_stack::detect(&args(&[("url", json!("example.com"))]), &ctx_timeout).await,
        json!({"error": "Request to https://example.com timed out"})
    );

    let ctx_network =
        context(MockHttpClient::new().with_network_error("https://example.com", "boom"));
    assert_eq!(
        tech_stack::detect(&args(&[("url", json!("example.com"))]), &ctx_network).await,
        json!({"error": "Connection failed: boom"})
    );

    let ctx_other = context(MockHttpClient::new().with_other_error_for(
        HttpMethod::Get,
        "https://example.com",
        "weird",
    ));
    assert_eq!(
        tech_stack::detect(&args(&[("url", json!("example.com"))]), &ctx_other).await,
        json!({"error": "Detection failed: weird"})
    );
}
