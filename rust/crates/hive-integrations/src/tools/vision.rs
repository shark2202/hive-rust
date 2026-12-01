//! Google Cloud Vision image analysis (9 actions).
//!
//! Trace: TOOL-04. Upstream:
//! `tools/src/aden_tools/tools/vision_tool/vision_tool.py`. Credentials:
//! `tools/src/aden_tools/credentials/gcp_vision.py` (`google_vision` ->
//! `GOOGLE_CLOUD_VISION_API_KEY`). Contract:
//! `contracts/integration-tools.json` module `vision_tool`. Python is the
//! parity source.
//!
//! Parity: every action is a `POST https://vision.googleapis.com/v1/images:annotate`
//! with the API key in the `key` query parameter and a
//! `{"requests": [{"image": ..., "features": ...}]}` body, 30 s timeout.
//! `image_source` accepts an `http(s)://` URL (sent as `source.imageUri`) or a
//! local file (base64 in `content`, 10 MB limit). Feature limits are clamped as
//! upstream (labels/faces/objects 1..100, logos/landmarks 1..20). Scores are
//! rounded to three decimals with Python's round-half-to-even semantics.
//!
//! Known differences: non-JSON success bodies return
//! `Vision API error: invalid JSON response` (R-036); missing annotation
//! fields fall back to empty values instead of raising `KeyError` (R-036). The
//! API key is redacted from surfaced transport messages (R-018).

use std::path::Path;
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_i64, optional_str,
};
use crate::http::{HttpError, HttpMethod, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "vision_tool";
/// Vision annotate endpoint.
pub const VISION_API_URL: &str = "https://vision.googleapis.com/v1/images:annotate";
/// Upstream maximum local image size (10 MiB).
pub const MAX_FILE_SIZE: u64 = 10 * 1024 * 1024;
/// Upstream request timeout (`httpx.post(..., timeout=30.0)`).
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Credential-store key registered by `credentials/gcp_vision.py`.
pub const CREDENTIAL_NAME: &str = "google_vision";
/// Environment variable backing the API key.
pub const ENV_VAR: &str = "GOOGLE_CLOUD_VISION_API_KEY";

fn api_key(ctx: &ToolContext) -> Option<String> {
    match ctx.credentials.get(CREDENTIAL_NAME) {
        Some(value) => (!value.is_empty()).then_some(value),
        None => std::env::var(ENV_VAR)
            .ok()
            .filter(|value| !value.is_empty()),
    }
}

fn auth_error() -> Value {
    json!({
        "error": "GOOGLE_CLOUD_VISION_API_KEY not configured",
        "help": "Get an API key at https://console.cloud.google.com/apis/credentials",
    })
}

// ---------------------------------------------------------------------------
// JSON helpers
// ---------------------------------------------------------------------------

/// Python `value.get(key, default)` without assuming an object.
fn get_or(value: &Value, key: &str, default: Value) -> Value {
    value.get(key).cloned().unwrap_or(default)
}

fn number(value: &Value) -> f64 {
    value.as_f64().unwrap_or(0.0)
}

/// Python `int(value)` for a JSON number (truncates toward zero).
fn integer(value: &Value) -> i64 {
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64))
            .unwrap_or(0),
        _ => 0,
    }
}

/// Python `round(value, 3)` (round half to even).
fn round3(value: f64) -> f64 {
    (value * 1000.0).round_ties_even() / 1000.0
}

fn score(value: &Value) -> f64 {
    round3(number(value))
}

fn parse_json(body: &str) -> Value {
    match serde_json::from_str(body) {
        Ok(value) => value,
        Err(_) => error_object("Vision API error: invalid JSON response"),
    }
}

fn has_error(data: &Value) -> bool {
    data.is_object() && data.get("error").is_some()
}

fn clamp(value: i64, low: i64, high: i64) -> i64 {
    value.max(low).min(high)
}

/// Load an image source into the Vision API `image` object.
fn load_image(image_source: &str) -> Result<Value, Value> {
    if image_source.starts_with("http://") || image_source.starts_with("https://") {
        return Ok(json!({"source": {"imageUri": image_source}}));
    }

    let path = Path::new(image_source);
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(_) => return Err(error_object(format!("File not found: {image_source}"))),
    };
    if !metadata.is_file() {
        return Err(error_object(format!("Not a file: {image_source}")));
    }
    if metadata.len() > MAX_FILE_SIZE {
        // Python `f"{size_mb:.1f}MB"`.
        let size_mb = metadata.len() as f64 / (1024.0 * 1024.0);
        return Err(error_object(format!(
            "File exceeds 10MB limit ({size_mb:.1}MB)"
        )));
    }
    match std::fs::read(path) {
        Ok(content) => Ok(json!({
            "content": base64::engine::general_purpose::STANDARD.encode(content),
        })),
        Err(error) => Err(error_object(format!("Failed to read file: {error}"))),
    }
}

fn handle_response(status: u16, body: &str) -> Value {
    match status {
        400 => error_object("Invalid request. Check image format and size."),
        401 => error_object("Invalid API key"),
        403 => error_object("API key not authorized. Enable Vision API in Google Cloud Console."),
        429 => error_object("Rate limit exceeded. Try again later."),
        status if status != 200 => error_object(format!("Vision API error (HTTP {status})")),
        _ => {
            let data = parse_json(body);
            if has_error(&data) {
                return data;
            }
            let responses = data
                .get("responses")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let Some(first) = responses.first() else {
                return error_object("Empty response from API");
            };
            if let Some(error) = first.get("error") {
                return error_object(
                    error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("Unknown API error"),
                );
            }
            first.clone()
        }
    }
}

async fn call_api(
    ctx: &ToolContext,
    api_key: &str,
    image: Value,
    features: Value,
) -> Result<Value, Value> {
    let body = json!({"requests": [{"image": image, "features": features}]});
    let request = HttpRequest {
        method: HttpMethod::Post,
        url: VISION_API_URL.to_string(),
        query: vec![("key".to_string(), api_key.to_string())],
        headers: Vec::new(),
        body: Some(body.to_string()),
        timeout: TIMEOUT,
        follow_redirects: false,
    };
    match ctx.http.send(request).await {
        Ok(response) => Ok(handle_response(response.status, &response.body)),
        Err(HttpError::Timeout) => Err(error_object("Request timed out")),
        Err(HttpError::Network(message)) | Err(HttpError::Other(message)) => Err(error_object(
            format!("Network error: {}", message.replace(api_key, "[REDACTED]")),
        )),
    }
}

/// Run one annotation: load the image, call the API and return the raw result.
async fn annotate(ctx: &ToolContext, image_source: &str, features: Value) -> Result<Value, Value> {
    let Some(api_key) = api_key(ctx) else {
        return Err(auth_error());
    };
    let image = load_image(image_source)?;
    let result = call_api(ctx, &api_key, image, features).await?;
    // Upstream `_call_api` returns the error dictionary and every action
    // returns it unchanged before projecting annotations.
    if has_error(&result) {
        return Err(result);
    }
    Ok(result)
}

/// Read `boundingPoly.vertices` (or another vertices key) from an annotation.
fn bounds(value: &Value, key: &str) -> Value {
    value
        .get("boundingPoly")
        .and_then(|poly| poly.get(key))
        .cloned()
        .unwrap_or(json!([]))
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

fn handler_detect_labels(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let image_source = optional_str(&args, "image_source", "");
        let max_labels = clamp(optional_i64(&args, "max_labels", 10), 1, 100);
        let result = match annotate(
            &ctx,
            &image_source,
            json!([{"type": "LABEL_DETECTION", "maxResults": max_labels}]),
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        let labels: Vec<Value> = result
            .get("labelAnnotations")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|label| {
                        json!({
                            "description": get_or(label, "description", Value::Null),
                            "score": score(&get_or(label, "score", json!(0.0))),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"labels": labels})
    })
}

fn handler_detect_text(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let image_source = optional_str(&args, "image_source", "");
        let result = match annotate(&ctx, &image_source, json!([{"type": "TEXT_DETECTION"}])).await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        let annotations = result
            .get("textAnnotations")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let Some(first) = annotations.first() else {
            return json!({"text": "", "blocks": []});
        };
        let full_text = get_or(first, "description", json!(""));
        let blocks: Vec<Value> = annotations
            .iter()
            .skip(1)
            .map(|annotation| {
                json!({
                    "text": get_or(annotation, "description", json!("")),
                    "bounds": bounds(annotation, "vertices"),
                })
            })
            .collect();
        json!({"text": full_text, "blocks": blocks})
    })
}

fn handler_detect_faces(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let image_source = optional_str(&args, "image_source", "");
        let max_faces = clamp(optional_i64(&args, "max_faces", 10), 1, 100);
        let result = match annotate(
            &ctx,
            &image_source,
            json!([{"type": "FACE_DETECTION", "maxResults": max_faces}]),
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        let faces: Vec<Value> = result
            .get("faceAnnotations")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|face| {
                        json!({
                            "joy": get_or(face, "joyLikelihood", json!("UNKNOWN")),
                            "sorrow": get_or(face, "sorrowLikelihood", json!("UNKNOWN")),
                            "anger": get_or(face, "angerLikelihood", json!("UNKNOWN")),
                            "surprise": get_or(face, "surpriseLikelihood", json!("UNKNOWN")),
                            "confidence": score(&get_or(face, "detectionConfidence", json!(0.0))),
                            "bounds": bounds(face, "vertices"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"faces": faces})
    })
}

fn handler_localize_objects(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let image_source = optional_str(&args, "image_source", "");
        let max_objects = clamp(optional_i64(&args, "max_objects", 10), 1, 100);
        let result = match annotate(
            &ctx,
            &image_source,
            json!([{"type": "OBJECT_LOCALIZATION", "maxResults": max_objects}]),
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        let objects: Vec<Value> = result
            .get("localizedObjectAnnotations")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|object| {
                        json!({
                            "name": get_or(object, "name", json!("")),
                            "score": score(&get_or(object, "score", json!(0.0))),
                            "bounds": bounds(object, "normalizedVertices"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"objects": objects})
    })
}

fn handler_detect_logos(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let image_source = optional_str(&args, "image_source", "");
        let max_logos = clamp(optional_i64(&args, "max_logos", 5), 1, 20);
        let result = match annotate(
            &ctx,
            &image_source,
            json!([{"type": "LOGO_DETECTION", "maxResults": max_logos}]),
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        let logos: Vec<Value> = result
            .get("logoAnnotations")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|logo| {
                        json!({
                            "description": get_or(logo, "description", json!("")),
                            "score": score(&get_or(logo, "score", json!(0.0))),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"logos": logos})
    })
}

fn handler_detect_landmarks(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let image_source = optional_str(&args, "image_source", "");
        let max_landmarks = clamp(optional_i64(&args, "max_landmarks", 5), 1, 20);
        let result = match annotate(
            &ctx,
            &image_source,
            json!([{"type": "LANDMARK_DETECTION", "maxResults": max_landmarks}]),
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        let landmarks: Vec<Value> = result
            .get("landmarkAnnotations")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|landmark| {
                        let location = landmark
                            .get("locations")
                            .and_then(Value::as_array)
                            .and_then(|locations| locations.first())
                            .map(|location| {
                                let lat_lng = location.get("latLng").cloned().unwrap_or(json!({}));
                                json!({
                                    "latitude": get_or(&lat_lng, "latitude", Value::Null),
                                    "longitude": get_or(&lat_lng, "longitude", Value::Null),
                                })
                            })
                            .unwrap_or(json!({}));
                        json!({
                            "description": get_or(landmark, "description", json!("")),
                            "score": score(&get_or(landmark, "score", json!(0.0))),
                            "location": location,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        json!({"landmarks": landmarks})
    })
}

fn handler_image_properties(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let image_source = optional_str(&args, "image_source", "");
        let result = match annotate(
            &ctx,
            &image_source,
            json!([{"type": "IMAGE_PROPERTIES"}, {"type": "CROP_HINTS"}]),
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };

        let colors: Vec<Value> = result
            .get("imagePropertiesAnnotation")
            .and_then(|annotation| annotation.get("dominantColors"))
            .and_then(|colors| colors.get("colors"))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .take(5)
                    .map(|color| {
                        let rgb = get_or(color, "color", json!({}));
                        json!({
                            "red": integer(&get_or(&rgb, "red", json!(0))),
                            "green": integer(&get_or(&rgb, "green", json!(0))),
                            "blue": integer(&get_or(&rgb, "blue", json!(0))),
                            "score": score(&get_or(color, "score", json!(0.0))),
                            "pixel_fraction": score(&get_or(color, "pixelFraction", json!(0.0))),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let crop_hints: Vec<Value> = result
            .get("cropHintsAnnotation")
            .and_then(|annotation| annotation.get("cropHints"))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|hint| {
                        json!({
                            "bounds": bounds(hint, "vertices"),
                            "confidence": score(&get_or(hint, "confidence", json!(0.0))),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        json!({"colors": colors, "crop_hints": crop_hints})
    })
}

fn handler_web_detection(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let image_source = optional_str(&args, "image_source", "");
        let result = match annotate(&ctx, &image_source, json!([{"type": "WEB_DETECTION"}])).await {
            Ok(result) => result,
            Err(error) => return error,
        };
        let web = get_or(&result, "webDetection", json!({}));

        let web_entities: Vec<Value> = web
            .get("webEntities")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .take(10)
                    .map(|entity| {
                        json!({
                            "description": get_or(entity, "description", json!("")),
                            "score": score(&get_or(entity, "score", json!(0.0))),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let similar_images: Vec<Value> = web
            .get("visuallySimilarImages")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .take(5)
                    .map(|image| json!(get_or(image, "url", json!(""))))
                    .collect()
            })
            .unwrap_or_default();

        let pages_with_image: Vec<Value> = web
            .get("pagesWithMatchingImages")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .take(5)
                    .map(|page| {
                        json!({
                            "url": get_or(page, "url", json!("")),
                            "title": get_or(page, "pageTitle", json!("")),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        json!({
            "web_entities": web_entities,
            "similar_images": similar_images,
            "pages_with_image": pages_with_image,
        })
    })
}

fn handler_safe_search(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move {
        let image_source = optional_str(&args, "image_source", "");
        let result = match annotate(
            &ctx,
            &image_source,
            json!([{"type": "SAFE_SEARCH_DETECTION"}]),
        )
        .await
        {
            Ok(result) => result,
            Err(error) => return error,
        };
        let safe = get_or(&result, "safeSearchAnnotation", json!({}));
        json!({
            "adult": get_or(&safe, "adult", json!("UNKNOWN")),
            "spoof": get_or(&safe, "spoof", json!("UNKNOWN")),
            "medical": get_or(&safe, "medical", json!("UNKNOWN")),
            "violence": get_or(&safe, "violence", json!("UNKNOWN")),
            "racy": get_or(&safe, "racy", json!("UNKNOWN")),
        })
    })
}

// ---------------------------------------------------------------------------
// Registry
// ---------------------------------------------------------------------------

fn definition(name: &'static str, description: &'static str, params: Vec<ParamDef>) -> ToolDef {
    ToolDef::new(MODULE, name, description, params)
}

fn optional(name: &'static str, json_type: &'static str, default: Value) -> ParamDef {
    ParamDef::optional(name, json_type, default)
}

fn image_param() -> ParamDef {
    ParamDef::required("image_source", "string")
}

/// Every tool in this module, in contract order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            definition(
                "vision_detect_faces",
                "Detect faces and emotions in an image.",
                vec![image_param(), optional("max_faces", "integer", json!(10))],
            ),
            handler_detect_faces,
        ),
        RegisteredTool::new(
            definition(
                "vision_detect_labels",
                "Detect labels (objects, scenes, activities) in an image.",
                vec![image_param(), optional("max_labels", "integer", json!(10))],
            ),
            handler_detect_labels,
        ),
        RegisteredTool::new(
            definition(
                "vision_detect_landmarks",
                "Detect famous landmarks in an image.",
                vec![
                    image_param(),
                    optional("max_landmarks", "integer", json!(5)),
                ],
            ),
            handler_detect_landmarks,
        ),
        RegisteredTool::new(
            definition(
                "vision_detect_logos",
                "Detect brand logos in an image.",
                vec![image_param(), optional("max_logos", "integer", json!(5))],
            ),
            handler_detect_logos,
        ),
        RegisteredTool::new(
            definition(
                "vision_detect_text",
                "Extract text from an image (OCR).",
                vec![image_param()],
            ),
            handler_detect_text,
        ),
        RegisteredTool::new(
            definition(
                "vision_image_properties",
                "Get image properties including dominant colors and crop hints.",
                vec![image_param()],
            ),
            handler_image_properties,
        ),
        RegisteredTool::new(
            definition(
                "vision_localize_objects",
                "Detect objects with bounding box coordinates in an image.",
                vec![image_param(), optional("max_objects", "integer", json!(10))],
            ),
            handler_localize_objects,
        ),
        RegisteredTool::new(
            definition(
                "vision_safe_search",
                "Detect inappropriate content in an image.",
                vec![image_param()],
            ),
            handler_safe_search,
        ),
        RegisteredTool::new(
            definition(
                "vision_web_detection",
                "Find similar images and web references for an image.",
                vec![image_param()],
            ),
            handler_web_detection,
        ),
    ]
}
