//! Trace: RT-22 — SSE/stream-token/vision-fallback/native HTTP subset.
//!
//! Upstream (semantic source): `core/framework/server/streamtoken_refresh.py`,
//! `core/framework/agent_loop/internals/vision_fallback.py` and the native
//! HTTP tool family. Reference: `go_hive/go-hive/internal/streamtoken`,
//! `internal/visionfallback`, `internal/nativehttp`.
//!
//! Scope of this crate:
//!
//! * [`token`] — JWT `exp` decode and the bounded refresh policy.
//! * [`client`] — POST `/user/refresh-stream-token-from-stream` over an
//!   injectable transport (no public network in tests).
//! * [`refresher`] — the background rotation loop: re-reads the credential
//!   store every tick, refreshes only inside the 2h window, serialises
//!   concurrent `refresh_now` callers, and honours cancellation/force signals.
//! * [`vision`] — text-only-model vision fallback: capability gate, model
//!   selection, crop-coordinate remap, intent construction and an ordered
//!   caption retry chain over the `LlmProvider` trait.
//! * [`nativehttp`] — native HTTP request construction, error classification,
//!   redaction, and bounded response rendering. Response-file spooling and
//!   the on-disk cookie jar are deliberately not ported here (they need a
//!   session root); oversized bodies surface as an error instead.
//!
//! All network access goes through a trait (`RefreshTransport`,
//! `nativehttp::HttpTransport`) so tests use in-process fakes or a local
//! loopback server and never reach the public internet (R-020).
//!
//! Known parity deltas (documented where they occur):
//!
//! * native HTTP response spooling (`mode=file`/`auto` spill) is out of scope;
//!   an oversized body is `response_too_large`.
//! * `nativehttp` omits the SHA-256 digest fields (`sha2` is not an allowed
//!   dependency here); it does emit the byte count and encoding.

#![forbid(unsafe_code)]

pub mod client;
pub mod nativehttp;
pub mod refresher;
pub mod token;
pub mod vision;

pub use client::{REFRESH_PATH, RefreshClient, RefreshError, RefreshTransport};
pub use refresher::{
    CancelToken, CredentialStore, ForceFlag, Refresher, RefresherOptions, SleepResult, TokioSleeper,
};
pub use token::{Policy, REFRESH_BEFORE_SECONDS, compute_sleep_seconds, decode_jwt_exp};
pub use vision::{
    CAPTION_MARKER, Caption, CaptionChain, CaptionSlot, Captioner, EXHAUSTED_MARKER,
    SYSTEM_PROMPT as VISION_SYSTEM_PROMPT, VisionSlotConfig, crop_box_from_tool_result,
    intent_for_tool, remap_caption_for_crop, resolve_vision_slot, vision_fallback_active,
    vision_fallback_api_key,
};

/// Test support shared by the crate's unit tests.
#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// One request captured by the local fake HTTP server.
    #[derive(Clone, Debug, Default)]
    pub struct RecordedRequest {
        pub method: String,
        pub path: String,
        pub headers: Vec<(String, String)>,
        pub body: Vec<u8>,
    }

    /// One scripted HTTP response.
    #[derive(Clone, Debug)]
    pub struct ScriptedResponse {
        pub status: u16,
        pub body: Vec<u8>,
        pub content_type: Option<String>,
    }

    impl ScriptedResponse {
        pub fn json(status: u16, body: impl Into<Vec<u8>>) -> Self {
            Self {
                status,
                body: body.into(),
                content_type: Some("application/json".into()),
            }
        }

        pub fn plain(status: u16, body: impl Into<Vec<u8>>, content_type: &str) -> Self {
            Self {
                status,
                body: body.into(),
                content_type: Some(content_type.into()),
            }
        }
    }

    /// Spawn a loopback HTTP/1.1 server that answers each connection with the
    /// next scripted response and then closes it. The last response repeats.
    pub async fn spawn_server(
        responses: Vec<ScriptedResponse>,
    ) -> (String, Arc<Mutex<Vec<RecordedRequest>>>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind loopback");
        let address = listener.local_addr().expect("local address");
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let recorded_for_task = Arc::clone(&recorded);
        tokio::spawn(async move {
            let mut index = 0usize;
            while let Ok((mut stream, _)) = listener.accept().await {
                let response = responses.get(index).or_else(|| responses.last()).cloned();
                index += 1;
                let Some(response) = response else { break };
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 4096];
                let header_end = loop {
                    let read = match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(read) => read,
                    };
                    buffer.extend_from_slice(&chunk[..read]);
                    if let Some(position) = find_header_end(&buffer) {
                        break position;
                    }
                };
                let headers_text = String::from_utf8_lossy(&buffer[..header_end]).to_string();
                let mut lines = headers_text.split("\r\n");
                let request_line = lines.next().unwrap_or_default();
                let mut request_parts = request_line.split_whitespace();
                let method = request_parts.next().unwrap_or_default().to_string();
                let path = request_parts.next().unwrap_or_default().to_string();
                let mut headers = Vec::new();
                let mut content_length = 0usize;
                for line in lines {
                    let Some((name, value)) = line.split_once(':') else {
                        continue;
                    };
                    let name = name.trim().to_string();
                    let value = value.trim().to_string();
                    if name.eq_ignore_ascii_case("content-length") {
                        content_length = value.parse().unwrap_or(0);
                    }
                    headers.push((name, value));
                }
                let body_start = header_end + 4;
                while buffer.len() < body_start + content_length {
                    match stream.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(read) => buffer.extend_from_slice(&chunk[..read]),
                    }
                }
                let body = buffer
                    .get(body_start..body_start + content_length)
                    .unwrap_or_default()
                    .to_vec();
                recorded_for_task
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(RecordedRequest {
                        method,
                        path,
                        headers,
                        body,
                    });
                let mut head = format!(
                    "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                    response.status,
                    status_reason(response.status),
                    response.body.len()
                );
                if let Some(content_type) = &response.content_type {
                    head.push_str(&format!("Content-Type: {content_type}\r\n"));
                }
                head.push_str("\r\n");
                let mut payload = head.into_bytes();
                payload.extend_from_slice(&response.body);
                let _ = stream.write_all(&payload).await;
                let _ = stream.shutdown().await;
            }
        });
        (format!("http://{address}"), recorded)
    }

    fn find_header_end(buffer: &[u8]) -> Option<usize> {
        buffer.windows(4).position(|window| window == b"\r\n\r\n")
    }

    fn status_reason(status: u16) -> &'static str {
        match status {
            200 => "OK",
            201 => "Created",
            204 => "No Content",
            301 => "Moved Permanently",
            302 => "Found",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            405 => "Method Not Allowed",
            409 => "Conflict",
            422 => "Unprocessable Entity",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            502 => "Bad Gateway",
            503 => "Service Unavailable",
            504 => "Gateway Timeout",
            _ => "Unknown",
        }
    }
}
