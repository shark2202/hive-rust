//! Image generation tool (Hive LLM proxy, OpenAI-compatible images API).
//!
//! Trace: TOOL-06. Upstream:
//! `tools/src/aden_tools/tools/image_gen_tool/image_gen_tool.py`
//! (`image_generate`). Contract: `contracts/integration-tools.json` module
//! `image_gen_tool`.
//!
//! Parity: `{HIVE_LLM_BASE_URL or https://llm.open-hive.com}/v1/
//! images/generations`, `HIVE_API_KEY` bearer auth, the 225 s request timeout,
//! the `n` clamp to `1..=4`, the forced `low` quality and `png` fallback, the
//! upstream body order (`model`, `prompt`, `size`, `quality`, `n`,
//! `output_format`, then `image`), reference loading (10 images, 10 MiB each,
//! 20 MiB total, local or `http(s)`), the SSRF public-address guard, the
//! status-specific error payloads, the artifact directory
//! (`$HIVE_STORAGE_PATH/data` or `$HIVE_HOME/tool-artifacts`), the
//! `image_gen_<ms>_<idx>.<ext>` filenames, and the upstream result shape: a
//! JSON summary `TextContent` plus one inline `ImageContent` preview.
//!
//! Differences from upstream:
//! - Pillow's `_postprocess_image` pass (median denoise, unsharp mask, metadata
//!   stripping) is not reproduced: it would require an image-codec dependency
//!   (R-023). Bytes are saved exactly as returned.
//! - The upstream code only reads `b64_json`; this port also downloads an
//!   item's `url` into the same artifact directory when present (the task's
//!   base64/URL requirement). `b64_json` still wins when both are present.
//! - SSRF host resolution is blocking (same as upstream's `getaddrinfo`) and
//!   uses a manual RFC-1918/loopback/link-local classification instead of
//!   Python's `ipaddress.is_global`; exotic reserved ranges may differ.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
    required_str,
};
use crate::http::{HttpError, HttpRequest};
use crate::tools::ToolFuture;
use crate::tools::pyjson;

/// Upstream module name.
pub const MODULE: &str = "image_gen_tool";
/// Proxy default host (mirrors `framework.config.HIVE_LLM_ENDPOINT`).
pub const DEFAULT_PROXY_BASE: &str = "https://llm.open-hive.com";
/// Images generations path.
pub const IMAGES_PATH: &str = "/v1/images/generations";
/// Default image model.
pub const DEFAULT_MODEL: &str = "gpt-image-2";
/// Per-call image cap (each image is billed).
pub const MAX_N: i64 = 4;
/// Reference-image count cap.
pub const MAX_REFERENCE_IMAGES: usize = 10;
/// Per-reference byte cap.
pub const MAX_REF_BYTES: u64 = 10 * 1024 * 1024;
/// Total reference payload cap over the proxy.
pub const MAX_TOTAL_REF_BYTES: u64 = 20 * 1024 * 1024;
/// Image generation timeout (under the 235 s background-tool budget).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(225);
/// Reference-image fetch timeout (`httpx.get(..., timeout=30.0)`).
pub const REFERENCE_TIMEOUT: Duration = Duration::from_secs(30);

fn text_block(text: impl Into<String>) -> Value {
    json!({"type": "text", "text": text.into()})
}

fn image_block(data: String, mime: &str) -> Value {
    json!({"type": "image", "data": data, "mimeType": mime})
}

fn err(message: impl Into<String>) -> Value {
    Value::Array(vec![text_block(pyjson::dumps(&error_object(
        message.into(),
    )))])
}

fn err_status(message: impl Into<String>, status: u16) -> Value {
    let payload = json!({"error": message.into(), "status": status});
    Value::Array(vec![text_block(pyjson::dumps(&payload))])
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// `_resolve_image_artifact_dir`.
pub fn artifact_dir() -> PathBuf {
    if let Some(storage) = env_nonempty("HIVE_STORAGE_PATH") {
        return PathBuf::from(storage).join("data");
    }
    let base = match env_nonempty("HIVE_HOME") {
        Some(home) => PathBuf::from(crate::security::expand_user(&home)),
        None => crate::security::home_dir().join(".hive"),
    };
    base.join("tool-artifacts")
}

fn token(ctx: &ToolContext) -> Option<String> {
    ctx.credentials
        .get("HIVE_API_KEY")
        .or_else(|| std::env::var("HIVE_API_KEY").ok())
        .filter(|value| !value.is_empty())
}

fn truncate_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn py_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// `_proxy_error`: pull the nested message out of a proxy/OpenAI error body.
fn proxy_error(body: &str) -> String {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return truncate_chars(body, 300);
    };
    let Some(error) = value.get("error") else {
        return truncate_chars(body, 300);
    };
    match error {
        Value::Object(map) => map
            .get("message")
            .filter(|value| !value.is_null() && value.as_str() != Some(""))
            .or_else(|| {
                map.get("type")
                    .filter(|value| !value.is_null() && value.as_str() != Some(""))
            })
            .map_or_else(|| truncate_chars(body, 300), py_str),
        Value::String(text) => text.clone(),
        other if !other.is_null() => py_str(other),
        _ => truncate_chars(body, 300),
    }
}

// -------------------------------------------------------------------------
// SSRF guard (`_is_internal_address` / `_url_target_is_public`)
// -------------------------------------------------------------------------

fn is_multicast(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_multicast(),
        IpAddr::V6(ip) => ip.is_multicast(),
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    if ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
    {
        return false;
    }
    // Python's `is_global` also excludes these reserved/shared ranges.
    let first = octets[0];
    if first == 0 || first >= 240 {
        return false;
    }
    if first == 100 && (64..=127).contains(&octets[1]) {
        return false;
    }
    if first == 198 && (octets[1] == 18 || octets[1] == 19) {
        return false;
    }
    if first == 192 && octets[1] == 0 && octets[2] == 0 {
        return false;
    }
    true
}

fn is_public_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_public_ipv4(mapped);
    }
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    let segments = ip.segments();
    // Unique-local fc00::/7 and link-local fe80::/10.
    if (segments[0] & 0xfe00) == 0xfc00 || (segments[0] & 0xffc0) == 0xfe80 {
        return false;
    }
    // Documentation 2001:db8::/32.
    !(segments[0] == 0x2001 && segments[1] == 0x0db8)
}

/// `_is_internal_address`: true for any non-public address (fails closed).
fn is_internal_address(raw: &str) -> bool {
    let stripped = raw.split('%').next().unwrap_or(raw);
    let Ok(address) = stripped.parse::<IpAddr>() else {
        return true;
    };
    let internal = match address {
        IpAddr::V4(ip) => !is_public_ipv4(ip),
        IpAddr::V6(ip) => !is_public_ipv6(ip),
    };
    internal || is_multicast(address)
}

/// Extract the host from an `http(s)` URL (no full URL crate needed).
fn url_host(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next()?;
    if let Some(inner) = host_port.strip_prefix('[') {
        let end = inner.find(']')?;
        let host = &inner[..end];
        if host.is_empty() {
            return None;
        }
        return Some(host.to_string());
    }
    let host = host_port.split(':').next()?;
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

/// `_url_target_is_public`: resolve the host and reject internal targets.
fn url_target_is_public(url: &str) -> bool {
    let Some(host) = url_host(url) else {
        return false;
    };
    if let Ok(address) = host.parse::<IpAddr>() {
        return !is_internal_address(&address.to_string());
    }
    let Ok(addresses) = (host.as_str(), 0_u16).to_socket_addrs() else {
        return false;
    };
    let resolved: Vec<IpAddr> = addresses.map(|address| address.ip()).collect();
    !resolved.is_empty()
        && resolved
            .iter()
            .all(|address| !is_internal_address(&address.to_string()))
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

/// Python `base64.b64decode(validate=False)`: ignore non-alphabet bytes.
fn decode_b64(text: &str) -> Option<Vec<u8>> {
    let filtered: String = text
        .chars()
        .filter(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '+' | '/' | '=')
        })
        .collect();
    base64::engine::general_purpose::STANDARD
        .decode(filtered)
        .ok()
}

/// `_load_reference_image`: `(base64, byte_len)` or the upstream error text.
async fn load_reference_image(source: &str, ctx: &ToolContext) -> Result<(String, u64), String> {
    if source.starts_with("http://") || source.starts_with("https://") {
        if !url_target_is_public(source) {
            return Err(format!(
                "Blocked non-public or unresolvable image URL: {source}"
            ));
        }
        let response = match ctx.http.get_bytes(source, &[], REFERENCE_TIMEOUT).await {
            Ok(response) => response,
            Err(HttpError::Timeout) => {
                return Err(format!("Reference image download timed out: {source}"));
            }
            Err(HttpError::Network(message) | HttpError::Other(message)) => {
                return Err(format!(
                    "Failed to fetch reference image {source}: {message}"
                ));
            }
        };
        if response.status != 200 {
            return Err(format!(
                "Reference image fetch failed (HTTP {}): {source}",
                response.status
            ));
        }
        let content_type = header(&response.headers, "content-type")
            .unwrap_or("")
            .to_lowercase();
        if !content_type.starts_with("image/") {
            let shown = if content_type.is_empty() {
                "unknown"
            } else {
                content_type.as_str()
            };
            return Err(format!(
                "Reference URL is not an image (content-type {shown}): {source}"
            ));
        }
        let size = response.body.len() as u64;
        if size > MAX_REF_BYTES {
            return Err(format!(
                "Reference image exceeds {}MB: {source}",
                MAX_REF_BYTES / (1024 * 1024)
            ));
        }
        return Ok((
            base64::engine::general_purpose::STANDARD.encode(&response.body),
            size,
        ));
    }

    let path = PathBuf::from(crate::security::expand_user(source));
    if !path.exists() || !path.is_file() {
        return Err(format!("Reference image not found: {source}"));
    }
    let size = std::fs::metadata(&path)
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    if size > MAX_REF_BYTES {
        return Err(format!(
            "Reference image exceeds {}MB: {source}",
            MAX_REF_BYTES / (1024 * 1024)
        ));
    }
    let raw = std::fs::read(&path)
        .map_err(|error| format!("Failed to read reference image {source}: {error}"))?;
    Ok((
        base64::engine::general_purpose::STANDARD.encode(&raw),
        raw.len() as u64,
    ))
}

/// Extract the reference-image list (upstream `list[str] | None`).
fn reference_images(args: &Map<String, Value>) -> Vec<String> {
    match args.get("reference_images") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// `image_generate` implementation with an injected artifact directory.
///
/// The tool handler resolves [`artifact_dir`]; tests pass a temp directory under
/// `~/.hive` so no test writes to (or depends on) the process environment.
pub async fn generate(args: &Map<String, Value>, ctx: &ToolContext, out_dir: &Path) -> Value {
    let Some(token) = token(ctx) else {
        return err(
            "Image generation unavailable: missing Hive proxy token. Sign in to refresh credentials, then retry.",
        );
    };

    let Ok(prompt) = required_str(args, "prompt") else {
        return err("prompt is required");
    };
    let size = optional_str(args, "size", "1024x1024");
    let mut quality = optional_str(args, "quality", "low");
    if quality != "low" {
        // medium/high/auto are disabled — cost control.
        quality = "low".to_string();
    }
    let n = optional_i64(args, "n", 1).clamp(1, MAX_N);
    let mut output_format = optional_str(args, "output_format", "png");
    if !matches!(output_format.as_str(), "png" | "jpeg" | "webp") {
        output_format = "png".to_string();
    }
    let model = optional_str(args, "model", DEFAULT_MODEL);

    let mut body = Map::new();
    body.insert("model".into(), json!(model));
    body.insert("prompt".into(), json!(prompt));
    body.insert("size".into(), json!(size));
    body.insert("quality".into(), json!(quality));
    body.insert("n".into(), json!(n));
    body.insert("output_format".into(), json!(output_format));

    let references = reference_images(args);
    if !references.is_empty() {
        if references.len() > MAX_REFERENCE_IMAGES {
            return err(format!(
                "Too many reference images: {} (max {MAX_REFERENCE_IMAGES}).",
                references.len()
            ));
        }
        let mut encoded: Vec<Value> = Vec::new();
        let mut total: u64 = 0;
        for source in &references {
            let (b64, size) = match load_reference_image(source, ctx).await {
                Ok(loaded) => loaded,
                Err(message) => return err(message),
            };
            total = total.saturating_add(size);
            if total > MAX_TOTAL_REF_BYTES {
                return err(format!(
                    "Reference images total exceeds {}MB.",
                    MAX_TOTAL_REF_BYTES / (1024 * 1024)
                ));
            }
            encoded.push(json!(b64));
        }
        body.insert("image".into(), Value::Array(encoded));
    }

    let base = env_nonempty("HIVE_LLM_BASE_URL").unwrap_or_else(|| DEFAULT_PROXY_BASE.to_string());
    let url = format!("{}{IMAGES_PATH}", base.trim_end_matches('/'));
    let headers = [
        ("Authorization", format!("Bearer {token}")),
        ("Content-Type", "application/json".to_string()),
    ];
    let request_body = Value::Object(body).to_string();

    let response = match ctx
        .http
        .send(HttpRequest::post(
            url,
            &headers,
            request_body,
            REQUEST_TIMEOUT,
        ))
        .await
    {
        Ok(response) => response,
        Err(HttpError::Timeout) => {
            // Don't auto-retry: the image may have been generated and billed.
            return err("Image generation timed out. Try again; do not retry repeatedly.");
        }
        Err(HttpError::Network(message) | HttpError::Other(message)) => {
            return err(format!("Network error reaching image service: {message}"));
        }
    };

    if response.status != 200 {
        let detail = proxy_error(&response.body);
        return match response.status {
            402 => err_status(
                format!("Out of Hive credits (or subscription inactive): {detail}"),
                402,
            ),
            401 => err_status(
                "Authentication failed reaching the image service (proxy token rejected).",
                401,
            ),
            403 => err_status(
                format!("Image model unavailable (provider access / org verification): {detail}"),
                403,
            ),
            429 => err_status(
                "Image service rate-limited. Wait a moment, then retry once.",
                429,
            ),
            400 => err_status(
                format!(
                    "Image request rejected: {detail}. Rephrase the prompt if it was moderated."
                ),
                400,
            ),
            status => err_status(
                format!("Image service error (HTTP {status}): {detail}"),
                status,
            ),
        };
    }

    let data: Value = match serde_json::from_str(&response.body) {
        Ok(data) => data,
        Err(_) => return err("Image service returned a non-JSON response."),
    };
    let items: Vec<Value> = data
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if items.is_empty() {
        return err("Image service returned no image data.");
    }

    if let Err(error) = std::fs::create_dir_all(out_dir) {
        return err(format!("Failed to create output directory: {error}"));
    }

    let (ext, mime) = match output_format.as_str() {
        "jpeg" => ("jpg", "image/jpeg"),
        "webp" => ("webp", "image/webp"),
        _ => ("png", "image/png"),
    };
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let mut saved: Vec<Value> = Vec::new();
    let mut image_count = 0_usize;
    let mut first_preview: Option<String> = None;

    for (index, item) in items.iter().enumerate() {
        let raw = match item.get("b64_json").and_then(Value::as_str) {
            Some(encoded) if !encoded.is_empty() => match decode_b64(encoded) {
                Some(bytes) => bytes,
                None => continue,
            },
            _ => {
                let Some(url) = item
                    .get("url")
                    .and_then(Value::as_str)
                    .filter(|url| !url.is_empty())
                else {
                    continue;
                };
                match ctx.http.get_bytes(url, &[], REFERENCE_TIMEOUT).await {
                    Ok(response) if response.status == 200 => response.body,
                    _ => continue,
                }
            }
        };
        let path = out_dir.join(format!("image_gen_{timestamp}_{index}.{ext}"));
        if let Err(error) = std::fs::write(&path, &raw) {
            return err(format!("Failed to write generated image: {error}"));
        }
        let resolved = path.canonicalize().unwrap_or(path);
        image_count += 1;
        saved.push(json!({
            "path": resolved.to_string_lossy(),
            "size": size,
            "quality": quality,
            "format": output_format,
            "bytes": raw.len(),
        }));
        if first_preview.is_none() {
            first_preview = Some(base64::engine::general_purpose::STANDARD.encode(&raw));
        }
    }

    if saved.is_empty() {
        return err("Image service returned data but no decodable image.");
    }

    let usage = match &data {
        Value::Object(map) => map.get("usage").cloned().unwrap_or(Value::Null),
        _ => Value::Null,
    };
    let mut summary = Map::new();
    summary.insert("images".into(), Value::Array(saved));
    summary.insert("model".into(), json!(model));
    summary.insert("n".into(), json!(image_count));
    summary.insert("usage".into(), usage);
    summary.insert(
        "next_step".into(),
        json!("Call attach_file(path) on an image path to show the user a downloadable chip."),
    );
    if image_count > 1 {
        summary.insert(
            "note".into(),
            json!("Only the first image is previewed inline; the rest are on disk — attach_file them to show the user."),
        );
    }

    let mut blocks = vec![text_block(pyjson::dumps(&Value::Object(summary)))];
    if let Some(preview) = first_preview {
        blocks.push(image_block(preview, mime));
    }
    Value::Array(blocks)
}

fn handler(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { generate(&args, &ctx, &artifact_dir()).await })
}

/// Every tool in this module.
pub fn tools() -> Vec<RegisteredTool> {
    vec![RegisteredTool::new(
        ToolDef::new(
            MODULE,
            "image_generate",
            "Generate or edit an image from a text prompt. Billed to Hive credits.",
            vec![
                ParamDef::required("prompt", "string"),
                ParamDef::optional("reference_images", "array", Value::Null),
                ParamDef::optional("size", "string", json!("1024x1024")),
                ParamDef::optional("quality", "string", json!("low")),
                ParamDef::optional("n", "integer", json!(1)),
                ParamDef::optional("output_format", "string", json!("png")),
                ParamDef::optional("model", "string", json!(DEFAULT_MODEL)),
            ],
        ),
        handler,
    )]
}
