//! HTTP client for the cloud team global DB (`/v1/global-db/*`).
//!
//! Trace: DATA-04. Parity: `framework/global_db/client.py`; reference
//! `go_hive/go-hive/internal/globaldb/client.go`.
//!
//! The upstream client is a thin `httpx.AsyncClient` wrapper. This port keeps
//! the request/response contract but takes an injectable [`Transport`], so the
//! storage crate does not pull an HTTP stack into the workspace dependency
//! set; the server/runtime crate supplies the real transport.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::error::StorageError;

/// Environment variable holding the JWT.
pub const ENV_JWT: &str = "HIVE_CLOUD_JWT";
/// Environment variable holding the backend base URL.
pub const ENV_BASE: &str = "HIVE_CLOUD_BASE";

/// An outbound global-db request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpRequest {
    /// HTTP method.
    pub method: String,
    /// Full URL (query string already encoded).
    pub url: String,
    /// Request headers.
    pub headers: Vec<(String, String)>,
    /// JSON body, when present.
    pub body: Option<Vec<u8>>,
}

/// An inbound global-db response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    /// HTTP status code.
    pub status: u16,
    /// Raw body.
    pub body: Vec<u8>,
}

/// Minimal transport seam (mirrors `_TRANSPORT_OVERRIDE`).
pub trait Transport: Send + Sync {
    /// Send one request.
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, StorageError>;
}

/// Cloud client bound to a transport.
#[derive(Clone)]
pub struct Client {
    base_url: String,
    jwt: String,
    transport: Arc<dyn Transport>,
}

impl Client {
    /// Create a client from explicit credentials.
    pub fn new(
        base_url: impl Into<String>,
        jwt: impl Into<String>,
        transport: Arc<dyn Transport>,
    ) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            jwt: jwt.into(),
            transport,
        }
    }

    /// Create a client from `HIVE_CLOUD_JWT` / `HIVE_CLOUD_BASE`.
    pub fn from_env(transport: Arc<dyn Transport>) -> Result<Self, StorageError> {
        let (base, jwt) = parse_cloud_config(
            std::env::var(ENV_JWT).ok().as_deref(),
            std::env::var(ENV_BASE).ok().as_deref(),
        )?;
        Ok(Self::new(base, jwt, transport))
    }

    /// Backend base URL.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Issue an authenticated request.
    pub fn request(
        &self,
        method: &str,
        path: &str,
        json: Option<&Value>,
        params: Option<&[(&str, &str)]>,
    ) -> Result<Value, StorageError> {
        let mut url = format!("{}{path}", self.base_url);
        if let Some(params) = params
            && !params.is_empty()
        {
            url.push('?');
            url.push_str(&form_encode(params));
        }
        let body = json
            .map(serde_json::to_vec)
            .transpose()
            .map_err(StorageError::Json)?;
        let mut headers = vec![("Authorization".to_string(), format!("jwt {}", self.jwt))];
        if body.is_some() {
            headers.push(("Content-Type".to_string(), "application/json".to_string()));
        }
        let response = self.transport.send(&HttpRequest {
            method: method.to_string(),
            url,
            headers,
            body,
        })?;
        if response.status == 401 {
            return Err(StorageError::NotSignedIn(
                "Cloud session rejected (401) — sign in again.".to_string(),
            ));
        }
        if response.status >= 400 {
            return Err(StorageError::GlobalDb {
                message: extract_error(&response.body, response.status),
                status: Some(response.status),
            });
        }
        if response.body.is_empty() {
            return Ok(Value::Object(Map::new()));
        }
        Ok(serde_json::from_slice(&response.body)?)
    }

    /// `POST /v1/global-db/sql`.
    pub fn sql(&self, sql_text: &str, row_cap: Option<i64>) -> Result<Value, StorageError> {
        let mut body = Map::new();
        body.insert("sql".to_string(), Value::String(sql_text.to_string()));
        if let Some(row_cap) = row_cap.filter(|cap| *cap != 0) {
            body.insert("row_cap".to_string(), Value::from(row_cap));
        }
        self.request(
            "POST",
            "/v1/global-db/sql",
            Some(&Value::Object(body)),
            None,
        )
    }

    /// `POST /v1/global-db/query`.
    pub fn query(&self, sql_text: &str, row_cap: Option<i64>) -> Result<Value, StorageError> {
        let mut body = Map::new();
        body.insert("sql".to_string(), Value::String(sql_text.to_string()));
        if let Some(row_cap) = row_cap.filter(|cap| *cap != 0) {
            body.insert("row_cap".to_string(), Value::from(row_cap));
        }
        self.request(
            "POST",
            "/v1/global-db/query",
            Some(&Value::Object(body)),
            None,
        )
    }

    /// `POST /v1/global-db/upsert`.
    ///
    /// `mode=None`/`"upsert"` updates on conflict; `"insert"` raises a 409
    /// `GlobalDbError` instead of overwriting.
    pub fn upsert(
        &self,
        table: &str,
        row: &Map<String, Value>,
        source_colony: Option<&str>,
        mode: Option<&str>,
    ) -> Result<Value, StorageError> {
        let mut body = Map::new();
        body.insert("table".to_string(), Value::String(table.to_string()));
        body.insert("row".to_string(), Value::Object(row.clone()));
        if let Some(source_colony) = source_colony.filter(|value| !value.is_empty()) {
            body.insert(
                "source_colony".to_string(),
                Value::String(source_colony.to_string()),
            );
        }
        if let Some(mode) = mode.filter(|value| !value.is_empty()) {
            body.insert("mode".to_string(), Value::String(mode.to_string()));
        }
        self.request(
            "POST",
            "/v1/global-db/upsert",
            Some(&Value::Object(body)),
            None,
        )
    }

    /// `POST /v1/global-db/import`.
    pub fn import_rows(
        &self,
        table: &str,
        rows: &[Map<String, Value>],
        source_colony: Option<&str>,
    ) -> Result<Value, StorageError> {
        let mut body = Map::new();
        body.insert("table".to_string(), Value::String(table.to_string()));
        body.insert(
            "rows".to_string(),
            Value::Array(rows.iter().cloned().map(Value::Object).collect()),
        );
        if let Some(source_colony) = source_colony.filter(|value| !value.is_empty()) {
            body.insert(
                "source_colony".to_string(),
                Value::String(source_colony.to_string()),
            );
        }
        self.request(
            "POST",
            "/v1/global-db/import",
            Some(&Value::Object(body)),
            None,
        )
    }

    /// `GET /v1/global-db/tables`.
    pub fn list_tables(&self) -> Result<Value, StorageError> {
        self.request("GET", "/v1/global-db/tables", None, None)
    }

    /// `GET /v1/global-db/changes`.
    pub fn list_changes(&self, since: Option<&str>) -> Result<Value, StorageError> {
        let params: Vec<(&str, &str)> = since
            .filter(|value| !value.is_empty())
            .map(|since| vec![("since", since)])
            .unwrap_or_default();
        self.request(
            "GET",
            "/v1/global-db/changes",
            None,
            if params.is_empty() {
                None
            } else {
                Some(&params)
            },
        )
    }

    /// `GET /v1/global-db/tables/{table}/rows`.
    pub fn list_rows(
        &self,
        table: &str,
        params: Option<&[(&str, &str)]>,
    ) -> Result<Value, StorageError> {
        let path = format!("/v1/global-db/tables/{}/rows", quote_table(table));
        self.request("GET", &path, None, params)
    }

    /// `PATCH /v1/global-db/tables/{table}/rows`.
    pub fn update_row(
        &self,
        table: &str,
        pk: &Map<String, Value>,
        updates: &Map<String, Value>,
    ) -> Result<Value, StorageError> {
        let mut body = Map::new();
        body.insert("pk".to_string(), Value::Object(pk.clone()));
        body.insert("updates".to_string(), Value::Object(updates.clone()));
        let path = format!("/v1/global-db/tables/{}/rows", quote_table(table));
        self.request("PATCH", &path, Some(&Value::Object(body)), None)
    }
}

/// Validate and normalize `(jwt, base)` from environment-like values.
pub fn parse_cloud_config(
    jwt: Option<&str>,
    base: Option<&str>,
) -> Result<(String, String), StorageError> {
    let jwt = jwt.unwrap_or_default().trim();
    let base = base.unwrap_or_default().trim();
    if jwt.is_empty() || base.is_empty() {
        return Err(StorageError::NotSignedIn(
            "Sign in to use the shared global DB — no cloud session (HIVE_CLOUD_JWT / HIVE_CLOUD_BASE unset)."
                .to_string(),
        ));
    }
    Ok((base.trim_end_matches('/').to_string(), jwt.to_string()))
}

fn extract_error(body: &[u8], status: u16) -> String {
    let generic = || format!("HTTP {status}");
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(body) else {
        return generic();
    };
    match map.get("error") {
        Some(Value::Object(error)) => {
            if let Some(message) = error.get("message").and_then(Value::as_str)
                && !message.is_empty()
            {
                return message.to_string();
            }
            if let Some(code) = error.get("code").and_then(Value::as_str)
                && !code.is_empty()
            {
                return code.to_string();
            }
            generic()
        }
        Some(Value::String(error)) => error.clone(),
        _ => generic(),
    }
}

/// Python `urllib.parse.quote(value, safe="")`.
pub fn quote_table(value: &str) -> String {
    percent_encode(value, false)
}

fn form_encode(params: &[(&str, &str)]) -> String {
    params
        .iter()
        .map(|(key, value)| {
            format!(
                "{}={}",
                percent_encode(key, true),
                percent_encode(value, true)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn percent_encode(value: &str, space_as_plus: bool) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.' | b'-' | b'~' => {
                out.push(char::from(byte));
            }
            b' ' if space_as_plus => out.push('+'),
            _ => {
                out.push('%');
                out.push(char::from(HEX[(byte >> 4) as usize]));
                out.push(char::from(HEX[(byte & 0x0f) as usize]));
            }
        }
    }
    out
}

/// A tiny in-memory transport for tests and offline callers.
#[derive(Debug, Default)]
pub struct RecordingTransport {
    /// Requests observed, in order.
    pub requests: std::sync::Mutex<Vec<HttpRequest>>,
    /// Canned response.
    pub response: std::sync::Mutex<Option<HttpResponse>>,
}

impl RecordingTransport {
    /// Build a transport that returns `response` for every request.
    pub fn new(response: HttpResponse) -> Self {
        Self {
            requests: std::sync::Mutex::new(Vec::new()),
            response: std::sync::Mutex::new(Some(response)),
        }
    }

    /// Requests observed so far.
    pub fn requests(&self) -> Vec<HttpRequest> {
        self.requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl Transport for RecordingTransport {
    fn send(&self, request: &HttpRequest) -> Result<HttpResponse, StorageError> {
        self.requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(request.clone());
        self.response
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or_else(|| StorageError::Transport("no canned response".to_string()))
    }
}

/// Convenience alias for query parameter maps.
pub type QueryParams = BTreeMap<String, String>;

#[cfg(test)]
mod tests {
    // Parity: framework/global_db/client.py
    use super::*;
    use serde_json::json;

    fn make_client(response: HttpResponse) -> (Client, Arc<RecordingTransport>) {
        let transport = Arc::new(RecordingTransport::new(response));
        (
            Client::new("https://api.example.com/", "token-123", transport.clone()),
            transport,
        )
    }

    #[test]
    fn quote_and_form_encoding_match_python() {
        assert_eq!(quote_table("leads"), "leads");
        assert_eq!(quote_table("a b/c"), "a%20b%2Fc");
        assert_eq!(quote_table("你好"), "%E4%BD%A0%E5%A5%BD");
        assert_eq!(form_encode(&[("since", "a b+c")]), "since=a+b%2Bc");
    }

    #[test]
    fn parse_cloud_config_requires_both_values() {
        assert!(parse_cloud_config(None, Some("https://x")).is_err());
        assert!(parse_cloud_config(Some("jwt"), None).is_err());
        assert!(parse_cloud_config(Some(" "), Some(" ")).is_err());
        let (base, jwt) = parse_cloud_config(Some(" jwt "), Some("https://x/")).unwrap();
        assert_eq!(base, "https://x");
        assert_eq!(jwt, "jwt");
    }

    #[test]
    fn sql_builds_authenticated_request() {
        let (client, transport) = make_client(HttpResponse {
            status: 200,
            body: br#"{"rows":[{"a":1}]}"#.to_vec(),
        });
        let value = client.sql("SELECT 1", Some(10)).unwrap();
        assert_eq!(value["rows"][0]["a"], json!(1));

        let requests = transport.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].url, "https://api.example.com/v1/global-db/sql");
        assert!(
            requests[0]
                .headers
                .contains(&("Authorization".to_string(), "jwt token-123".to_string()))
        );
        assert!(
            requests[0]
                .headers
                .contains(&("Content-Type".to_string(), "application/json".to_string()))
        );
        let body: Value = serde_json::from_slice(requests[0].body.as_ref().unwrap()).unwrap();
        assert_eq!(body, json!({"sql": "SELECT 1", "row_cap": 10}));
    }

    #[test]
    fn row_cap_zero_is_omitted() {
        let (client, transport) = make_client(HttpResponse {
            status: 200,
            body: b"{}".to_vec(),
        });
        client.query("SELECT 1", Some(0)).unwrap();
        let requests = transport.requests();
        let body: Value = serde_json::from_slice(requests[0].body.as_ref().unwrap()).unwrap();
        assert_eq!(body, json!({"sql": "SELECT 1"}));
    }

    #[test]
    fn empty_body_is_empty_object() {
        let (client, _) = make_client(HttpResponse {
            status: 204,
            body: Vec::new(),
        });
        assert_eq!(client.list_tables().unwrap(), Value::Object(Map::new()));
    }

    #[test]
    fn unauthorized_and_backend_errors_map_to_upstream_exceptions() {
        let (client, _) = make_client(HttpResponse {
            status: 401,
            body: b"{}".to_vec(),
        });
        match client.list_tables().unwrap_err() {
            StorageError::NotSignedIn(message) => {
                assert!(message.contains("Cloud session rejected (401)"));
            }
            other => panic!("unexpected error: {other:?}"),
        }

        let (client, _) = make_client(HttpResponse {
            status: 409,
            body: br#"{"error":{"message":"duplicate key"}}"#.to_vec(),
        });
        let error = client.list_tables().unwrap_err();
        assert_eq!(error.to_string(), "duplicate key");
        assert_eq!(error.status(), Some(409));

        let (client, _) = make_client(HttpResponse {
            status: 500,
            body: b"not json".to_vec(),
        });
        assert_eq!(client.list_tables().unwrap_err().to_string(), "HTTP 500");
    }

    #[test]
    fn endpoint_paths_and_query_parameters() {
        let (client, transport) = make_client(HttpResponse {
            status: 200,
            body: b"{}".to_vec(),
        });
        client.list_changes(Some("cursor 1")).unwrap();
        client
            .list_rows("a b", Some(&[("limit", "500"), ("offset", "0")]))
            .unwrap();
        let requests = transport.requests();
        assert_eq!(
            requests[0].url,
            "https://api.example.com/v1/global-db/changes?since=cursor+1"
        );
        assert_eq!(
            requests[1].url,
            "https://api.example.com/v1/global-db/tables/a%20b/rows?limit=500&offset=0"
        );
    }

    #[test]
    fn upsert_import_and_update_bodies() {
        let (client, transport) = make_client(HttpResponse {
            status: 200,
            body: b"{}".to_vec(),
        });
        let row = json!({"id": "1"}).as_object().unwrap().clone();
        client
            .upsert("leads", &row, Some("colony"), Some("insert"))
            .unwrap();
        client
            .import_rows("leads", std::slice::from_ref(&row), None)
            .unwrap();
        client.update_row("leads", &row, &row).unwrap();
        let requests = transport.requests();
        let bodies: Vec<Value> = requests
            .iter()
            .map(|request| serde_json::from_slice(request.body.as_ref().unwrap()).unwrap())
            .collect();
        assert_eq!(
            bodies[0],
            json!({"table": "leads", "row": {"id": "1"}, "source_colony": "colony", "mode": "insert"})
        );
        assert_eq!(bodies[1], json!({"table": "leads", "rows": [{"id": "1"}]}));
        assert_eq!(
            bodies[2],
            json!({"pk": {"id": "1"}, "updates": {"id": "1"}})
        );
    }
}
