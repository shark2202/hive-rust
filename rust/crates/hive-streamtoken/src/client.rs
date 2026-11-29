//! Refresh-endpoint client.
//!
//! Trace: RT-22. Parity: `framework/server/streamtoken_refresh.py::post_refresh`
//! (15s timeout, strips the base URL's trailing slash, POSTs
//! `{"streamToken": <current>}`, requires a non-empty `streamToken` in a 200
//! response); reference `go_hive/go-hive/internal/streamtoken/client.go`.
//!
//! The transport is injectable so tests never reach the network; the default
//! transport is `reqwest` with the same 15s bound as upstream.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use thiserror::Error;

/// Cloud endpoint that re-mints a streamToken from the streamToken itself.
///
/// Parity: `streamtoken_refresh.py::post_refresh`.
pub const REFRESH_PATH: &str = "/user/refresh-stream-token-from-stream";

/// One POST's timeout.
///
/// Parity: `streamtoken_refresh.py::post_refresh`
/// (`httpx.AsyncClient(timeout=15.0)`).
pub const REFRESH_TIMEOUT: Duration = Duration::from_secs(15);

/// A raw HTTP reply from the refresh endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpReply {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Failures from the refresh endpoint.
///
/// Upstream collapses all of these to `None` and logs a warning; the Go port
/// surfaces them as errors so the loop can log the cause. Both amount to "the
/// stored credential is left untouched and the next tick retries".
#[derive(Debug, Error, PartialEq, Eq)]
pub enum RefreshError {
    /// The backend answered 200 without a usable token.
    #[error("streamtoken: response missing streamToken")]
    MissingToken,
    /// Any non-200 status; `detail` is the first 200 characters of the body.
    #[error("streamtoken: backend returned {status}: {detail}")]
    Backend { status: u16, detail: String },
    /// The 200 body was not JSON in the expected shape.
    #[error("streamtoken: decode response: {message}")]
    Decode { message: String },
    /// Transport-level failure (DNS, connect, timeout).
    #[error("streamtoken: POST {url}: {message}")]
    Transport { url: String, message: String },
    /// Serialising the request body failed (cannot normally happen).
    #[error("streamtoken: encode request: {message}")]
    Encode { message: String },
}

/// Transport seam for the refresh POST.
#[async_trait]
pub trait RefreshTransport: Send + Sync {
    /// POST a JSON body and return the raw reply.
    async fn post_json(&self, url: &str, body: &Value) -> Result<HttpReply, String>;
}

/// Production transport: `reqwest` with a 15s per-request timeout.
pub struct ReqwestRefreshTransport {
    client: reqwest::Client,
}

impl ReqwestRefreshTransport {
    pub fn new() -> Self {
        Self {
            client: reqwest::Client::new(),
        }
    }
}

impl Default for ReqwestRefreshTransport {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl RefreshTransport for ReqwestRefreshTransport {
    async fn post_json(&self, url: &str, body: &Value) -> Result<HttpReply, String> {
        let response = self
            .client
            .post(url)
            .timeout(REFRESH_TIMEOUT)
            .json(body)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status().as_u16();
        let body = response
            .bytes()
            .await
            .map_err(|error| error.to_string())?
            .to_vec();
        Ok(HttpReply { status, body })
    }
}

/// Re-mints the managed `hive` streamToken.
pub struct RefreshClient {
    transport: Arc<dyn RefreshTransport>,
}

impl RefreshClient {
    /// Production client (15s `reqwest` transport).
    pub fn new() -> Self {
        Self {
            transport: Arc::new(ReqwestRefreshTransport::new()),
        }
    }

    /// Client over an injected transport (tests, alternate HTTP stacks).
    pub fn with_transport(transport: Arc<dyn RefreshTransport>) -> Self {
        Self { transport }
    }

    /// POST the current token and return the rotated one.
    ///
    /// A non-200 status, a transport error or a missing body token is an
    /// error; the caller leaves the stored credential untouched.
    ///
    /// Parity: `streamtoken_refresh.py::post_refresh`.
    pub async fn refresh(
        &self,
        base_url: &str,
        current_token: &str,
    ) -> Result<String, RefreshError> {
        let endpoint = format!("{}{REFRESH_PATH}", base_url.trim().trim_end_matches('/'));
        let body = serde_json::json!({ "streamToken": current_token });
        let reply = self
            .transport
            .post_json(&endpoint, &body)
            .await
            .map_err(|message| RefreshError::Transport {
                url: endpoint.clone(),
                message,
            })?;
        if reply.status != 200 {
            let text = String::from_utf8_lossy(&reply.body);
            let detail: String = text.trim().chars().take(200).collect();
            return Err(RefreshError::Backend {
                status: reply.status,
                detail,
            });
        }
        let decoded: Value =
            serde_json::from_slice(&reply.body).map_err(|error| RefreshError::Decode {
                message: error.to_string(),
            })?;
        match decoded.get("streamToken").and_then(Value::as_str) {
            Some(token) if !token.is_empty() => Ok(token.to_string()),
            _ => Err(RefreshError::MissingToken),
        }
    }
}

impl Default for RefreshClient {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{ScriptedResponse, spawn_server};

    // Parity: core/tests/test_streamtoken_refresh.py::TestPostRefresh::test_happy_path_returns_new_token
    #[tokio::test]
    async fn happy_path_posts_the_current_token() {
        let (base, recorded) = spawn_server(vec![ScriptedResponse::json(
            200,
            r#"{"success":true,"streamToken":"new-token-xyz"}"#,
        )])
        .await;
        let token = RefreshClient::new()
            .refresh(&format!("{base}/"), "old-token")
            .await
            .expect("refresh");
        assert_eq!(token, "new-token-xyz");
        let requests = recorded.lock().expect("lock");
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "POST");
        assert_eq!(requests[0].path, REFRESH_PATH);
        let body: Value = serde_json::from_slice(&requests[0].body).expect("body json");
        assert_eq!(body["streamToken"], "old-token");
    }

    // Parity: core/tests/test_streamtoken_refresh.py::TestPostRefresh::test_non_200_returns_none
    #[tokio::test]
    async fn non_200_is_an_error_and_keeps_the_status() {
        let (base, _) = spawn_server(vec![ScriptedResponse::json(
            401,
            r#"{"success":false,"msg":"expired"}"#,
        )])
        .await;
        let error = RefreshClient::new()
            .refresh(&base, "old-token")
            .await
            .expect_err("non-200");
        match error {
            RefreshError::Backend { status, detail } => {
                assert_eq!(status, 401);
                assert!(detail.contains("expired"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    // Parity: core/tests/test_streamtoken_refresh.py::TestPostRefresh::test_200_with_missing_streamToken_returns_none
    #[tokio::test]
    async fn missing_token_is_not_accepted() {
        let (base, _) =
            spawn_server(vec![ScriptedResponse::json(200, r#"{"success":true}"#)]).await;
        let error = RefreshClient::new()
            .refresh(&base, "old-token")
            .await
            .expect_err("missing token");
        assert_eq!(error, RefreshError::MissingToken);
    }

    // Parity: core/tests/test_streamtoken_refresh.py::TestPostRefresh::test_network_error_returns_none
    #[tokio::test]
    async fn transport_errors_are_surfaced() {
        // Bind then drop so the port is closed before the request.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("addr");
        drop(listener);
        let error = RefreshClient::new()
            .refresh(&format!("http://{address}"), "old-token")
            .await
            .expect_err("closed port");
        assert!(matches!(error, RefreshError::Transport { .. }), "{error:?}");
    }

    #[tokio::test]
    async fn invalid_json_on_200_is_a_decode_error() {
        let (base, _) = spawn_server(vec![ScriptedResponse::json(200, "not json")]).await;
        let error = RefreshClient::new()
            .refresh(&base, "old-token")
            .await
            .expect_err("bad json");
        assert!(matches!(error, RefreshError::Decode { .. }), "{error:?}");
    }

    #[tokio::test]
    async fn empty_stream_token_is_rejected() {
        let (base, _) =
            spawn_server(vec![ScriptedResponse::json(200, r#"{"streamToken":""}"#)]).await;
        assert_eq!(
            RefreshClient::new().refresh(&base, "old").await,
            Err(RefreshError::MissingToken)
        );
    }

    #[tokio::test]
    async fn non_ascii_error_detail_is_preserved() {
        let (base, _) =
            spawn_server(vec![ScriptedResponse::json(403, r#"{"msg":"令牌已撤销"}"#)]).await;
        let error = RefreshClient::new()
            .refresh(&base, "old")
            .await
            .expect_err("403");
        let RefreshError::Backend { detail, .. } = error else {
            panic!("unexpected error");
        };
        assert!(detail.contains("令牌已撤销"), "{detail:?}");
    }
}
