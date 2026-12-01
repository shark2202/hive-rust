//! Outbound HTTP for integration tools.
//!
//! Trace: TOOL-02. Upstream: `httpx` calls in
//! `tools/src/aden_tools/tools/**`. Tests inject [`MockHttpClient`]; production
//! uses [`ReqwestClient`] (R-020: tests never touch the public network).
//!
//! Parity notes for `httpx`:
//! - redirects are *not* followed unless a tool asks (the scan tools expose
//!   `follow_redirects`), so the default policy is `none`;
//! - responses expose status, headers, body and the final URL;
//! - transport failures distinguish timeouts from network errors so each tool
//!   can return its upstream dictionary.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;

/// HTTP method used by the integration tools.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum HttpMethod {
    /// GET.
    #[default]
    Get,
    /// POST.
    Post,
    /// DELETE.
    Delete,
    /// PATCH (GitHub `update_issue`: `PATCH /repos/{owner}/{repo}/issues/{n}`).
    Patch,
    /// PUT (Jira/Confluence page updates, Trello card moves).
    Put,
    /// HEAD (AWS S3 `s3_get_object_metadata`).
    Head,
}

impl HttpMethod {
    /// `reqwest::Method` for this verb.
    fn reqwest(self) -> reqwest::Method {
        match self {
            Self::Get => reqwest::Method::GET,
            Self::Post => reqwest::Method::POST,
            Self::Delete => reqwest::Method::DELETE,
            Self::Patch => reqwest::Method::PATCH,
            Self::Put => reqwest::Method::PUT,
            Self::Head => reqwest::Method::HEAD,
        }
    }

    /// Upper-case name recorded in the mock log.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Delete => "DELETE",
            Self::Patch => "PATCH",
            Self::Put => "PUT",
            Self::Head => "HEAD",
        }
    }
}

/// One HTTP response (status, headers, UTF-8 body, final URL).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    /// HTTP status code.
    pub status: u16,
    /// Response headers in wire order.
    pub headers: Vec<(String, String)>,
    /// Response body.
    pub body: String,
    /// Final URL (after redirects when they are followed).
    pub url: String,
}

impl HttpResponse {
    /// Build a response with no headers and an empty URL.
    pub fn new(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.into(),
            url: String::new(),
        }
    }

    /// Attach response headers.
    pub fn with_headers(mut self, headers: Vec<(String, String)>) -> Self {
        self.headers = headers;
        self
    }

    /// Attach the final URL.
    pub fn with_url(mut self, url: impl Into<String>) -> Self {
        self.url = url.into();
        self
    }
}

/// One HTTP response with a binary body.
///
/// Trace: TOOL-03. The arXiv `download_paper` action streams a PDF, so the
/// transport must expose raw bytes instead of a UTF-8 [`String`] body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpBytesResponse {
    /// HTTP status code.
    pub status: u16,
    /// Response headers in wire order.
    pub headers: Vec<(String, String)>,
    /// Raw response body.
    pub body: Vec<u8>,
    /// Final URL (after redirects when they are followed).
    pub url: String,
}

/// Transport-level failure, mapped by each tool onto its upstream error text
/// (`Request timed out`, `Network error: ...`).
#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    /// Request exceeded its timeout.
    #[error("timeout")]
    Timeout,
    /// Connection error (`httpx.ConnectError`).
    #[error("network error: {0}")]
    Network(String),
    /// Any other request error (`httpx.RequestError` other than connect/timeout,
    /// e.g. read or TLS failures).
    #[error("request error: {0}")]
    Other(String),
}

/// One outbound request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpRequest {
    /// HTTP verb.
    pub method: HttpMethod,
    /// Absolute URL.
    pub url: String,
    /// Query parameters in call order.
    pub query: Vec<(String, String)>,
    /// Request headers in call order.
    pub headers: Vec<(String, String)>,
    /// Request body (JSON), when the verb carries one.
    pub body: Option<String>,
    /// Per-request timeout.
    pub timeout: Duration,
    /// Whether redirects are followed (httpx default: `false`).
    pub follow_redirects: bool,
}

impl HttpRequest {
    /// GET request.
    pub fn get(
        url: impl Into<String>,
        query: &[(&str, String)],
        headers: &[(&str, String)],
        timeout: Duration,
    ) -> Self {
        Self {
            method: HttpMethod::Get,
            url: url.into(),
            query: pair_list(query),
            headers: pair_list(headers),
            body: None,
            timeout,
            follow_redirects: false,
        }
    }

    /// POST request with a JSON body.
    pub fn post(
        url: impl Into<String>,
        headers: &[(&str, String)],
        body: impl Into<String>,
        timeout: Duration,
    ) -> Self {
        Self {
            method: HttpMethod::Post,
            url: url.into(),
            query: Vec::new(),
            headers: pair_list(headers),
            body: Some(body.into()),
            timeout,
            follow_redirects: false,
        }
    }

    /// PATCH request with a JSON body.
    pub fn patch(
        url: impl Into<String>,
        headers: &[(&str, String)],
        body: impl Into<String>,
        timeout: Duration,
    ) -> Self {
        Self {
            method: HttpMethod::Patch,
            url: url.into(),
            query: Vec::new(),
            headers: pair_list(headers),
            body: Some(body.into()),
            timeout,
            follow_redirects: false,
        }
    }

    /// PUT request with a JSON body.
    pub fn put(
        url: impl Into<String>,
        headers: &[(&str, String)],
        body: impl Into<String>,
        timeout: Duration,
    ) -> Self {
        Self {
            method: HttpMethod::Put,
            url: url.into(),
            query: Vec::new(),
            headers: pair_list(headers),
            body: Some(body.into()),
            timeout,
            follow_redirects: false,
        }
    }

    /// DELETE request.
    pub fn delete(url: impl Into<String>, headers: &[(&str, String)], timeout: Duration) -> Self {
        Self {
            method: HttpMethod::Delete,
            url: url.into(),
            query: Vec::new(),
            headers: pair_list(headers),
            body: None,
            timeout,
            follow_redirects: false,
        }
    }

    /// Opt into (or out of) redirect following.
    pub fn with_redirects(mut self, follow_redirects: bool) -> Self {
        self.follow_redirects = follow_redirects;
        self
    }
}

fn pair_list(pairs: &[(&str, String)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

/// Minimal HTTP transport used by the integration tools.
#[async_trait]
pub trait HttpClient: Send + Sync {
    /// Send one request.
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError>;

    /// GET `url` with query parameters and headers (no redirect following).
    async fn get(
        &self,
        url: &str,
        query: &[(&str, String)],
        headers: &[(&str, String)],
        timeout: Duration,
    ) -> Result<HttpResponse, HttpError> {
        self.send(HttpRequest::get(url, query, headers, timeout))
            .await
    }

    /// GET with an explicit redirect policy (httpx `follow_redirects`).
    async fn get_with_redirects(
        &self,
        url: &str,
        query: &[(&str, String)],
        headers: &[(&str, String)],
        timeout: Duration,
        follow_redirects: bool,
    ) -> Result<HttpResponse, HttpError> {
        self.send(HttpRequest::get(url, query, headers, timeout).with_redirects(follow_redirects))
            .await
    }

    /// GET `url` as raw bytes, following redirects like `requests.get`.
    ///
    /// Trace: TOOL-03 (arXiv `download_paper`). The default implementation
    /// reuses [`HttpClient::send`] and converts the UTF-8 body; real clients
    /// override it so binary PDFs survive.
    async fn get_bytes(
        &self,
        url: &str,
        headers: &[(&str, String)],
        timeout: Duration,
    ) -> Result<HttpBytesResponse, HttpError> {
        let response = self
            .send(HttpRequest::get(url, &[], headers, timeout).with_redirects(true))
            .await?;
        Ok(HttpBytesResponse {
            status: response.status,
            headers: response.headers,
            body: response.body.into_bytes(),
            url: response.url,
        })
    }

    /// Send one arbitrary request and expose the raw body.
    ///
    /// Trace: TOOL-08. Google Docs exports and OneDrive downloads are binary
    /// responses fetched with method/query/header/follow-redirect semantics, so
    /// the transport must preserve raw bytes. The default implementation
    /// reuses [`HttpClient::send`] and converts the UTF-8 body; real clients
    /// override it so binary payloads survive.
    async fn send_bytes(&self, request: HttpRequest) -> Result<HttpBytesResponse, HttpError> {
        let response = self.send(request).await?;
        Ok(HttpBytesResponse {
            status: response.status,
            headers: response.headers,
            body: response.body.into_bytes(),
            url: response.url,
        })
    }

    /// DELETE `url` with headers.
    async fn delete(
        &self,
        url: &str,
        headers: &[(&str, String)],
        timeout: Duration,
    ) -> Result<HttpResponse, HttpError> {
        self.send(HttpRequest::delete(url, headers, timeout)).await
    }
}

/// Production transport backed by `reqwest` (rustls).
pub struct ReqwestClient;

impl ReqwestClient {
    /// Build a client.
    pub fn new() -> Self {
        Self
    }
}

impl Default for ReqwestClient {
    fn default() -> Self {
        Self::new()
    }
}

/// Build a `reqwest` request builder from an [`HttpRequest`].
fn build_request(request: &HttpRequest) -> Result<reqwest::RequestBuilder, HttpError> {
    let policy = if request.follow_redirects {
        // Parity: httpx `max_redirects=20`.
        reqwest::redirect::Policy::limited(20)
    } else {
        reqwest::redirect::Policy::none()
    };
    let client = reqwest::Client::builder()
        .redirect(policy)
        .build()
        .map_err(|error| HttpError::Network(error.to_string()))?;
    let mut builder = client
        .request(request.method.reqwest(), &request.url)
        .timeout(request.timeout);
    if !request.query.is_empty() {
        builder = builder.query(&request.query);
    }
    for (name, value) in &request.headers {
        builder = builder.header(name, value);
    }
    if let Some(body) = &request.body {
        builder = builder.body(body.clone());
    }
    Ok(builder)
}

/// Map a `reqwest` failure onto the transport error each tool understands.
fn map_reqwest_error(error: reqwest::Error) -> HttpError {
    if error.is_timeout() {
        HttpError::Timeout
    } else if error.is_connect() {
        HttpError::Network(error.to_string())
    } else {
        HttpError::Other(error.to_string())
    }
}

/// Collect response headers in wire order.
fn collect_headers(response: &reqwest::Response) -> Vec<(String, String)> {
    response
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_string(),
                value.to_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

#[async_trait]
impl HttpClient for ReqwestClient {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let response = build_request(&request)?
            .send()
            .await
            .map_err(map_reqwest_error)?;
        let status = response.status().as_u16();
        let url = response.url().to_string();
        let headers = collect_headers(&response);
        let body = response
            .text()
            .await
            .map_err(|error| HttpError::Network(error.to_string()))?;
        Ok(HttpResponse {
            status,
            headers,
            body,
            url,
        })
    }

    async fn get_bytes(
        &self,
        url: &str,
        headers: &[(&str, String)],
        timeout: Duration,
    ) -> Result<HttpBytesResponse, HttpError> {
        let request = HttpRequest::get(url, &[], headers, timeout).with_redirects(true);
        let response = build_request(&request)?
            .send()
            .await
            .map_err(map_reqwest_error)?;
        let status = response.status().as_u16();
        let url = response.url().to_string();
        let response_headers = collect_headers(&response);
        let body = response
            .bytes()
            .await
            .map_err(|error| HttpError::Network(error.to_string()))?
            .to_vec();
        Ok(HttpBytesResponse {
            status,
            headers: response_headers,
            body,
            url,
        })
    }

    async fn send_bytes(&self, request: HttpRequest) -> Result<HttpBytesResponse, HttpError> {
        let response = build_request(&request)?
            .send()
            .await
            .map_err(map_reqwest_error)?;
        let status = response.status().as_u16();
        let url = response.url().to_string();
        let headers = collect_headers(&response);
        let body = response
            .bytes()
            .await
            .map_err(|error| HttpError::Network(error.to_string()))?
            .to_vec();
        Ok(HttpBytesResponse {
            status,
            headers,
            body,
            url,
        })
    }
}

/// One recorded request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedRequest {
    /// HTTP verb.
    pub method: HttpMethod,
    /// Requested URL.
    pub url: String,
    /// Query parameters in call order.
    pub query: Vec<(String, String)>,
    /// Headers in call order.
    pub headers: Vec<(String, String)>,
    /// Request body, when the verb carries one (form/JSON encoded).
    pub body: Option<String>,
    /// Per-request timeout.
    pub timeout: Duration,
    /// Whether redirects were followed.
    pub follow_redirects: bool,
}

/// Canned mock outcome for one (method, URL).
enum MockResponse {
    /// Successful response.
    Response(HttpResponse),
    /// Transport error (mapped to `HttpError::Network`).
    Network(String),
    /// Timeout (mapped to `HttpError::Timeout`).
    Timeout,
    /// Other request error (mapped to `HttpError::Other`).
    Other(String),
}

/// Deterministic transport for tests: canned responses keyed by
/// `(method, url)`.
#[derive(Default)]
pub struct MockHttpClient {
    responses: BTreeMap<(HttpMethod, String), MockResponse>,
    bytes: BTreeMap<String, HttpBytesResponse>,
    requests: Mutex<Vec<RecordedRequest>>,
}

impl MockHttpClient {
    /// Empty mock (every request is a network error).
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a binary GET response for `url` (PDF downloads).
    pub fn with_bytes_response(
        self,
        url: &str,
        status: u16,
        headers: Vec<(String, String)>,
        body: impl Into<Vec<u8>>,
    ) -> Self {
        let mut mock = self;
        mock.bytes.insert(
            url.to_string(),
            HttpBytesResponse {
                status,
                headers,
                body: body.into(),
                url: url.to_string(),
            },
        );
        mock
    }

    /// Register a successful GET response for `url`.
    pub fn with_response(self, url: &str, status: u16, body: impl Into<String>) -> Self {
        self.with_response_for(HttpMethod::Get, url, status, body)
    }

    /// Register a successful response for `(method, url)`.
    pub fn with_response_for(
        mut self,
        method: HttpMethod,
        url: &str,
        status: u16,
        body: impl Into<String>,
    ) -> Self {
        self.responses.insert(
            (method, url.to_string()),
            MockResponse::Response(HttpResponse::new(status, body).with_url(url)),
        );
        self
    }

    /// Register a response with headers for `(method, url)`.
    pub fn with_response_headers(
        mut self,
        method: HttpMethod,
        url: &str,
        status: u16,
        headers: Vec<(String, String)>,
        body: impl Into<String>,
    ) -> Self {
        self.responses.insert(
            (method, url.to_string()),
            MockResponse::Response(
                HttpResponse::new(status, body)
                    .with_headers(headers)
                    .with_url(url),
            ),
        );
        self
    }

    /// Register a GET transport error (mapped to `HttpError::Network`).
    pub fn with_network_error(self, url: &str, message: &str) -> Self {
        self.with_network_error_for(HttpMethod::Get, url, message)
    }

    /// Register a transport error for `(method, url)`.
    pub fn with_network_error_for(mut self, method: HttpMethod, url: &str, message: &str) -> Self {
        self.responses.insert(
            (method, url.to_string()),
            MockResponse::Network(message.to_string()),
        );
        self
    }

    /// Register a GET timeout (mapped to `HttpError::Timeout`).
    pub fn with_timeout(self, url: &str) -> Self {
        self.with_timeout_for(HttpMethod::Get, url)
    }

    /// Register a non-connect request error for `(method, url)`.
    pub fn with_other_error_for(mut self, method: HttpMethod, url: &str, message: &str) -> Self {
        self.responses.insert(
            (method, url.to_string()),
            MockResponse::Other(message.to_string()),
        );
        self
    }

    /// Register a timeout for `(method, url)`.
    pub fn with_timeout_for(mut self, method: HttpMethod, url: &str) -> Self {
        self.responses
            .insert((method, url.to_string()), MockResponse::Timeout);
        self
    }

    /// Every request made so far, in order.
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.requests
            .lock()
            .map(|guard| guard.clone())
            // INFALLIBLE: the mutex only guards a Vec; a poisoned lock means a
            // previous test panicked while holding it, which fails the suite.
            .unwrap_or_default()
    }

    /// Record one outbound request.
    fn record(&self, request: &HttpRequest) {
        if let Ok(mut guard) = self.requests.lock() {
            guard.push(RecordedRequest {
                method: request.method,
                url: request.url.clone(),
                query: request.query.clone(),
                headers: request.headers.clone(),
                body: request.body.clone(),
                timeout: request.timeout,
                follow_redirects: request.follow_redirects,
            });
        }
    }
}

#[async_trait]
impl HttpClient for MockHttpClient {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.record(&request);
        match self.responses.get(&(request.method, request.url.clone())) {
            Some(MockResponse::Response(response)) => Ok(response.clone()),
            Some(MockResponse::Network(message)) => Err(HttpError::Network(message.clone())),
            Some(MockResponse::Timeout) => Err(HttpError::Timeout),
            Some(MockResponse::Other(message)) => Err(HttpError::Other(message.clone())),
            None => Err(HttpError::Network(format!(
                "no mock response for {} {}",
                request.method.as_str(),
                request.url
            ))),
        }
    }

    async fn get_bytes(
        &self,
        url: &str,
        headers: &[(&str, String)],
        timeout: Duration,
    ) -> Result<HttpBytesResponse, HttpError> {
        let request = HttpRequest::get(url, &[], headers, timeout).with_redirects(true);
        self.record(&request);
        if let Some(response) = self.bytes.get(url) {
            return Ok(response.clone());
        }
        // Fall back to string responses so `with_timeout` / `with_network_error`
        // cover download failures too.
        match self.responses.get(&(request.method, request.url.clone())) {
            Some(MockResponse::Response(response)) => Ok(HttpBytesResponse {
                status: response.status,
                headers: response.headers.clone(),
                body: response.body.clone().into_bytes(),
                url: response.url.clone(),
            }),
            Some(MockResponse::Network(message)) => Err(HttpError::Network(message.clone())),
            Some(MockResponse::Timeout) => Err(HttpError::Timeout),
            Some(MockResponse::Other(message)) => Err(HttpError::Other(message.clone())),
            None => Err(HttpError::Network(format!(
                "no mock response for {} {}",
                request.method.as_str(),
                request.url
            ))),
        }
    }
}
