//! Service-account authentication parity for BigQuery (TOOL-04).
//!
//! Every test drives the ported tools through `MockHttpClient`; no test touches
//! the public network (R-020). The tests cover the JWT-bearer exchange:
//! RS256 JWT header/claims, `grant_type`, the form request to the fake token
//! endpoint, the bearer token on the BigQuery request, project inference from
//! the credential, and in-process token caching.
//!
//! The RSA key below is a freshly generated, throwaway test key (PKCS#8). It
//! is not a real credential and exists only to exercise signing (R-018).

use std::io::Write as _;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ring::signature::{RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};
use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::bigquery;

const API: &str = "https://bigquery.googleapis.com/bigquery/v2";
const TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
const EXCHANGED_TOKEN: &str = "exchanged-access-token";
const GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
const SCOPE: &str = "https://www.googleapis.com/auth/bigquery";

/// Throwaway 2048-bit test key (PKCS#8), generated for this test only.
const TEST_PRIVATE_KEY_PEM: &str = r#"-----BEGIN PRIVATE KEY-----
MIIEvAIBADANBgkqhkiG9w0BAQEFAASCBKYwggSiAgEAAoIBAQCsDpsfXsb6KzVx
FSpKPt4bjyIdN6DjSvjswrYSqwipPrsnJvvvMxRMJ/DVUWPdUNruMD8BPAmiL67L
pCDs3SHE7WGQL6UFtk1wG6uHiFa2WHz58nmQhwAdoLGtqV42DHQgWa7axTt5QKSW
4m9t+RQ3C7d7pWtE4KKLThhi1mY3hcEkGCwovji5UpFe9ySw31vNhVOKhSXNUeQT
omhsHQXEKAui4MP45Pt1siycmRcvd/CWH5xIt3kIbU/I7QDiaG5TQ5vyMYScnMFv
S+5sQoSKpYO336hCGen1rDh6N1SHgBieHo5zrzIWZrHMZIf3DN3VIuvBHjUZXF4N
GztaoZ9JAgMBAAECggEAcx+2xa+5/awprweVa2ZTYSdNkTUmjs8cbfb+stEEE5Jo
0ZKxIeUQoMBc0a8K3gv64UMg9SeB3qZ/E703VqXDsauQC1UF2yOW/vtUs3QTaSEe
RnPqyTy7ZBegq21XH10H2pmHeNRdrg0F0/ugyXnO/+H0HGSbuNOBjyprAL8qV90r
VNayYXuTVopeKlKv/11WJIlKuQiv9p++hPOgdNpr+ZXuOr0T97J2CjHLGuhDN/vN
oBOWDxBTNVmSleb+8cshCIHJdXmUa1nwlF8uURCUlw525FrOxQO4qfijV548acU4
68DMghn/OaJU9Hjb+qSI+agj9qAVl3d8ARG1VHLZ3QKBgQDYu+RgrC7+8agMDJPz
Gvcx+Nb9QJXCrb5dwCVVNq74wpO4AJemCtkR6XGrAzP/5Hiz+MM41rTRRtvgLtu6
wsW5UUj2+T6EjqIUS1L1GQMkgEzJniqjosr5yeYopinE4s/4SduKrzUklyP2duQI
9bCJs5ERFTTHylLD38TbEfEhjwKBgQDLOpoXjdQRX/NlzHc6SKg8IK7I+rM1qVGP
lMALrkgy0wowrx2aQBcxWFGLpGixOIUP+nmYTeCGaWGcoI5OZC8yyF2KHclV2voN
VKOc/CDftnL2h7Ug1RKxQFhIfXAQjpHzo8g6uf6kcgFZX9MTv18NJXgEg3Rc9ZIJ
y6WVRiwVpwKBgGSoFq/DJ+xlhTtbWBcOzgFaZVam+Sa6FHBr/aquw+JqU7qgI84M
ubW06oKW8T6F+Hz1Ko2qQb30H8flW01IihXAJ5f0N9HOgH3WYcfM/wWjxIXavEjV
IVmTKB521W1IPXg9rQWiy5abzyr3Gn8CxCOfzt7VL3cegwPPWBi6I3gHAoGAV+Dw
Tu0aXaUDB+sBR2exr8ZmLiwSIEsmJJMq9CIZwDh3uJOQlmnOXZ0WLe8bAj8xcrZZ
rB1I0HZzKhpXTtiNfEUeBaJZtFFrPSZzVWfFA1fOoIIQNbFNUu5C/p2XPuGXhSY2
aAaTcSKHKNGB4ZEoFfQ00KbTQ3tA+hFgeYsNdxMCgYBu3ix5BIjK2ivUuyAJbYek
rjDIfq3imUn/QPDjXBTNuw9sGqAzj6/RqS10s5AlwKw0DbuO+EAG7rEAsbQka5iB
guswxv/ErK+sMREIuj5ryZAyXuvEj9gLiO24SXmNlePaF//sCDwQb1hKsn+LwC+h
cEN0B/HcHA5e1Iehoz2kkA==
-----END PRIVATE KEY-----"#;

/// `RSAPublicKey` (PKCS#1) DER for [`TEST_PRIVATE_KEY_PEM`], base64.
const TEST_PUBLIC_KEY_DER_B64: &str = "MIIBCgKCAQEArA6bH17G+is1cRUqSj7eG48iHTeg40r47MK2EqsIqT67Jyb77zMUTCfw1VFj3VDa7jA/ATwJoi+uy6Qg7N0hxO1hkC+lBbZNcBurh4hWtlh8+fJ5kIcAHaCxraleNgx0IFmu2sU7eUCkluJvbfkUNwu3e6VrROCii04YYtZmN4XBJBgsKL44uVKRXvcksN9bzYVTioUlzVHkE6JobB0FxCgLouDD+OT7dbIsnJkXL3fwlh+cSLd5CG1PyO0A4mhuU0Ob8jGEnJzBb0vubEKEiqWDt9+oQhnp9aw4ejdUh4AYnh6Oc68yFmaxzGSH9wzd1SLrwR41GVxeDRs7WqGfSQIDAQAB";

fn tool(name: &str) -> RegisteredTool {
    bigquery::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

/// Build a fake service-account JSON value (fresh email per test avoids
/// cross-test token-cache hits).
fn service_account(email: &str, project: &str) -> String {
    json!({
        "type": "service_account",
        "project_id": project,
        "private_key_id": "fake-key-id",
        "private_key": TEST_PRIVATE_KEY_PEM,
        "client_email": email,
        "token_uri": TOKEN_URI,
    })
    .to_string()
}

fn token_response() -> String {
    json!({
        "access_token": EXCHANGED_TOKEN,
        "expires_in": 3600,
        "token_type": "Bearer",
    })
    .to_string()
}

fn query_response() -> String {
    json!({
        "jobComplete": true,
        "jobReference": {"jobId": "job-1"},
        "totalRows": "0",
        "schema": {"fields": []},
        "rows": [],
    })
    .to_string()
}

fn context(mock: Arc<MockHttpClient>, credential: &str, project: Option<&str>) -> ToolContext {
    let mut pairs = vec![("bigquery", credential)];
    if let Some(project) = project {
        pairs.push(("bigquery_project", project));
    }
    ToolContext::new(mock, Arc::new(EnvCredentials::for_testing(&pairs)))
}

fn auth_error() -> Value {
    json!({
        "error": "BigQuery authentication failed",
        "help": "Set GOOGLE_APPLICATION_CREDENTIALS to your service account JSON path, or run 'gcloud auth application-default login' for local development.",
    })
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after the Unix epoch")
        .as_secs() as i64
}

/// Assert the form body carries the grant type plus a well-formed, correctly
/// signed RS256 assertion, and return its three segments.
fn assert_token_body(body: &str) -> Vec<String> {
    let prefix = format!("grant_type={GRANT_TYPE}&assertion=");
    let assertion = body
        .strip_prefix(&prefix)
        .unwrap_or_else(|| panic!("unexpected token body: {body}"));
    let parts: Vec<String> = assertion.split('.').map(str::to_string).collect();
    assert_eq!(parts.len(), 3, "JWT segments in {assertion}");

    let header: Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(&parts[0]).expect("header base64"))
            .expect("header JSON");
    // Parity: google-auth adds `kid` when `private_key_id` is present.
    assert_eq!(
        header,
        json!({"typ": "JWT", "alg": "RS256", "kid": "fake-key-id"})
    );

    let claims: Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(&parts[1]).expect("claims base64"))
            .expect("claims JSON");
    assert_eq!(claims["scope"], json!(SCOPE));
    assert_eq!(claims["aud"], json!(TOKEN_URI));
    let iat = claims["iat"].as_i64().expect("numeric iat");
    let exp = claims["exp"].as_i64().expect("numeric exp");
    assert_eq!(exp - iat, 3600, "assertion lifetime");
    assert!(
        (now_unix() - iat).abs() < 120,
        "iat {iat} should be close to now"
    );

    let signature = URL_SAFE_NO_PAD.decode(&parts[2]).expect("signature base64");
    let public_der = STANDARD
        .decode(TEST_PUBLIC_KEY_DER_B64)
        .expect("public key base64");
    UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, &public_der)
        .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
        .expect("RS256 signature over header.payload");
    assert_eq!(signature.len(), 256, "2048-bit RSA signature");
    parts
}

#[tokio::test]
async fn service_account_json_is_exchanged_for_a_bearer_token() {
    let email = "svc-exchange@example.iam.gserviceaccount.com";
    let credential = service_account(email, "sa-project");
    let queries = format!("{API}/projects/sa-project/queries");
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(HttpMethod::Post, TOKEN_URI, 200, token_response())
            .with_response_for(HttpMethod::Post, &queries, 200, query_response()),
    );
    let ctx = context(mock.clone(), &credential, None);

    let value = tool("run_bigquery_query")
        .call(args(&[("sql", json!("SELECT 1"))]), &ctx)
        .await;
    assert_eq!(value["success"], json!(true));

    let requests = mock.requests();
    assert_eq!(requests.len(), 2, "token exchange then query");

    let token_request = &requests[0];
    assert_eq!(token_request.method, HttpMethod::Post);
    assert_eq!(token_request.url, TOKEN_URI);
    assert!(token_request.query.is_empty());
    assert_eq!(
        token_request.headers,
        vec![(
            "Content-Type".to_string(),
            "application/x-www-form-urlencoded".to_string()
        )]
    );
    assert_eq!(token_request.timeout, Duration::from_secs(30));
    assert!(!token_request.follow_redirects);
    let parts = assert_token_body(
        token_request
            .body
            .as_deref()
            .expect("token request form body"),
    );

    let claims: Value =
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(&parts[1]).expect("claims base64"))
            .expect("claims JSON");
    assert_eq!(claims["iss"], json!(email));

    let query_request = &requests[1];
    assert_eq!(query_request.method, HttpMethod::Post);
    assert_eq!(query_request.url, queries);
    assert_eq!(
        query_request.headers,
        vec![
            (
                "Authorization".to_string(),
                format!("Bearer {EXCHANGED_TOKEN}")
            ),
            ("Content-Type".to_string(), "application/json".to_string()),
        ]
    );
}

#[tokio::test]
async fn exchanged_token_is_cached_across_calls() {
    let credential = service_account("svc-cache@example.iam.gserviceaccount.com", "cache-project");
    let queries = format!("{API}/projects/cache-project/queries");
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(HttpMethod::Post, TOKEN_URI, 200, token_response())
            .with_response_for(HttpMethod::Post, &queries, 200, query_response()),
    );
    let ctx = context(mock.clone(), &credential, None);

    for _ in 0..2 {
        let value = tool("run_bigquery_query")
            .call(args(&[("sql", json!("SELECT 1"))]), &ctx)
            .await;
        assert_eq!(value["success"], json!(true));
    }

    let requests = mock.requests();
    assert_eq!(requests.len(), 3, "one exchange plus two queries");
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.url == TOKEN_URI)
            .count(),
        1,
        "second call must reuse the cached token"
    );
    assert_eq!(
        requests
            .iter()
            .filter(|request| request.url == queries)
            .count(),
        2
    );
    assert!(requests[1].headers[0].1.contains(EXCHANGED_TOKEN));
    assert!(requests[2].headers[0].1.contains(EXCHANGED_TOKEN));
}

#[tokio::test]
async fn project_precedence_is_argument_then_env_then_service_account() {
    let credential = service_account("svc-project@example.iam.gserviceaccount.com", "sa-project");
    let arg_queries = format!("{API}/projects/arg-project/queries");
    let env_queries = format!("{API}/projects/env-project/queries");
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(HttpMethod::Post, TOKEN_URI, 200, token_response())
            .with_response_for(HttpMethod::Post, &arg_queries, 200, query_response())
            .with_response_for(HttpMethod::Post, &env_queries, 200, query_response()),
    );
    let ctx = context(mock.clone(), &credential, Some("env-project"));

    let with_argument = tool("run_bigquery_query")
        .call(
            args(&[
                ("sql", json!("SELECT 1")),
                ("project_id", json!("arg-project")),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(with_argument["success"], json!(true));

    let with_env = tool("run_bigquery_query")
        .call(args(&[("sql", json!("SELECT 1"))]), &ctx)
        .await;
    assert_eq!(with_env["success"], json!(true));

    let requests = mock.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[1].url, arg_queries);
    assert_eq!(requests[2].url, env_queries);
}

#[tokio::test]
async fn service_account_file_path_is_read() {
    let credential = service_account("svc-file@example.iam.gserviceaccount.com", "file-project");
    let mut file = tempfile::Builder::new()
        .suffix(".json")
        .tempfile()
        .expect("temporary service-account file");
    file.write_all(credential.as_bytes())
        .expect("write service-account JSON");
    let path = file.path().to_str().expect("UTF-8 temp path").to_string();

    let queries = format!("{API}/projects/file-project/queries");
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(HttpMethod::Post, TOKEN_URI, 200, token_response())
            .with_response_for(HttpMethod::Post, &queries, 200, query_response()),
    );
    let ctx = context(mock.clone(), &path, None);

    let value = tool("run_bigquery_query")
        .call(args(&[("sql", json!("SELECT 1"))]), &ctx)
        .await;
    assert_eq!(value["success"], json!(true));
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].url, TOKEN_URI);
    assert_eq!(requests[1].url, queries);
}

#[tokio::test]
async fn token_endpoint_errors_map_to_the_authentication_error() {
    let credential = service_account("svc-bad-token@example.iam.gserviceaccount.com", "p");
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        TOKEN_URI,
        400,
        json!({"error": "invalid_grant"}).to_string(),
    ));
    let ctx = context(mock.clone(), &credential, None);

    let value = tool("run_bigquery_query")
        .call(args(&[("sql", json!("SELECT 1"))]), &ctx)
        .await;
    assert_eq!(value, auth_error());
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, TOKEN_URI);
}

#[tokio::test]
async fn malformed_credentials_fail_before_any_request() {
    let mock = Arc::new(MockHttpClient::new());

    // Inline JSON without a private key.
    let ctx = context(mock.clone(), r#"{"type":"service_account"}"#, None);
    let value = tool("run_bigquery_query")
        .call(args(&[("sql", json!("SELECT 1"))]), &ctx)
        .await;
    assert_eq!(value, auth_error());

    // Unparseable private key: signing fails before the HTTP call.
    let mut invalid_key: Value =
        serde_json::from_str(&service_account("svc-bad-key@example.com", "p")).expect("JSON");
    invalid_key["private_key"] = json!("not a PEM key");
    let ctx = context(mock.clone(), &invalid_key.to_string(), None);
    let value = tool("run_bigquery_query")
        .call(args(&[("sql", json!("SELECT 1"))]), &ctx)
        .await;
    assert_eq!(value, auth_error());

    // A credential that looks like a path but does not exist.
    let ctx = context(mock.clone(), "/nonexistent/bigquery-key.json", None);
    let value = tool("run_bigquery_query")
        .call(args(&[("sql", json!("SELECT 1"))]), &ctx)
        .await;
    assert_eq!(value, auth_error());

    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn pre_minted_access_token_still_skips_the_exchange() {
    let queries = format!("{API}/projects/literal-project/queries");
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response_for(HttpMethod::Post, TOKEN_URI, 200, token_response())
            .with_response_for(HttpMethod::Post, &queries, 200, query_response()),
    );
    let ctx = context(mock.clone(), "pre-minted-token", Some("literal-project"));

    let value = tool("run_bigquery_query")
        .call(args(&[("sql", json!("SELECT 1"))]), &ctx)
        .await;
    assert_eq!(value["success"], json!(true));

    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, queries);
    assert_eq!(
        requests[0].headers[0],
        (
            "Authorization".to_string(),
            "Bearer pre-minted-token".to_string()
        )
    );
}
