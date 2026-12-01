//! Behaviour parity for the Google Cloud Vision module (TOOL-04).
//!
//! Every request goes through `MockHttpClient`; no test touches the public
//! network (R-020). Each action has a success case asserting the complete JSON
//! plus method, URL, the `key` query parameter, empty headers, body order and
//! timeout, and an error path (credential guard, local-file guards, status
//! table, empty/error responses, timeouts and key redaction, R-018).

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::EnvCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient, RecordedRequest};
use hive_integrations::tools::vision::{self, MAX_FILE_SIZE, VISION_API_URL};

const API_KEY: &str = "vision-key";
const TIMEOUT: Duration = Duration::from_secs(30);
const IMAGE_URL: &str = "https://example.com/image.jpg";

fn tool(name: &str) -> RegisteredTool {
    vision::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("google_vision", API_KEY)])),
    )
}

fn no_key_context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(
        mock,
        Arc::new(EnvCredentials::for_testing(&[("google_vision", "")])),
    )
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn assert_request(request: &RecordedRequest, body: Value) {
    assert_eq!(request.method, HttpMethod::Post);
    assert_eq!(request.url, VISION_API_URL);
    assert_eq!(
        request.query,
        vec![("key".to_string(), API_KEY.to_string())]
    );
    assert!(request.headers.is_empty());
    assert_eq!(request.body, Some(body.to_string()));
    assert_eq!(request.timeout, TIMEOUT);
    assert!(!request.follow_redirects);
}

fn features(value: Value) -> Value {
    json!({"requests": [{"image": {"source": {"imageUri": IMAGE_URL}}, "features": value}]})
}

fn url_args() -> Map<String, Value> {
    args(&[("image_source", json!(IMAGE_URL))])
}

fn required_args(registered: &RegisteredTool) -> Map<String, Value> {
    registered
        .definition
        .params
        .iter()
        .filter(|param| param.required)
        .map(|param| {
            let value = match param.json_type {
                "integer" => json!(1),
                "number" => json!(1.0),
                "boolean" => json!(true),
                "array" => json!(["x"]),
                "object" => json!({}),
                _ => json!("x"),
            };
            (param.name.to_string(), value)
        })
        .collect()
}

#[test]
fn every_action_requires_credentials() {
    for registered in vision::tools() {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = no_key_context(mock);
        let value = futures::executor::block_on(registered.call(required_args(&registered), &ctx));
        assert_eq!(
            value,
            json!({
                "error": "GOOGLE_CLOUD_VISION_API_KEY not configured",
                "help": "Get an API key at https://console.cloud.google.com/apis/credentials",
            }),
            "credential guard for {}",
            registered.definition.name
        );
    }
}

#[tokio::test]
async fn detect_labels_success_projects_and_clamps() {
    let response = json!({
        "responses": [{
            "labelAnnotations": [
                {"description": "cat", "score": 0.98765},
                {"description": "pet"},
            ],
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        VISION_API_URL,
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("vision_detect_labels")
        .call(
            args(&[
                ("image_source", json!(IMAGE_URL)),
                ("max_labels", json!(500)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "labels": [
                {"description": "cat", "score": 0.988},
                {"description": "pet", "score": 0.0},
            ],
        })
    );
    assert_request(
        &mock.requests()[0],
        features(json!([{"type": "LABEL_DETECTION", "maxResults": 100}])),
    );
}

#[tokio::test]
async fn detect_text_success_projects_blocks() {
    let response = json!({
        "responses": [{
            "textAnnotations": [
                {"description": "hello world"},
                {"description": "hello", "boundingPoly": {"vertices": [{"x": 1, "y": 2}]}},
                {"description": "world"},
            ],
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        VISION_API_URL,
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("vision_detect_text").call(url_args(), &ctx).await;
    assert_eq!(
        value,
        json!({
            "text": "hello world",
            "blocks": [
                {"text": "hello", "bounds": [{"x": 1, "y": 2}]},
                {"text": "world", "bounds": []},
            ],
        })
    );
    assert_request(
        &mock.requests()[0],
        features(json!([{"type": "TEXT_DETECTION"}])),
    );
}

#[tokio::test]
async fn detect_faces_success_projects_emotions() {
    let response = json!({
        "responses": [{
            "faceAnnotations": [{
                "joyLikelihood": "LIKELY",
                "sorrowLikelihood": "UNLIKELY",
                "angerLikelihood": "VERY_UNLIKELY",
                "surpriseLikelihood": "POSSIBLE",
                "detectionConfidence": 0.98765,
                "boundingPoly": {"vertices": [{"x": 1}]},
            }],
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        VISION_API_URL,
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("vision_detect_faces")
        .call(
            args(&[("image_source", json!(IMAGE_URL)), ("max_faces", json!(0))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({
            "faces": [{
                "joy": "LIKELY",
                "sorrow": "UNLIKELY",
                "anger": "VERY_UNLIKELY",
                "surprise": "POSSIBLE",
                "confidence": 0.988,
                "bounds": [{"x": 1}],
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        features(json!([{"type": "FACE_DETECTION", "maxResults": 1}])),
    );
}

#[tokio::test]
async fn localize_objects_success_projects_normalized_bounds() {
    let response = json!({
        "responses": [{
            "localizedObjectAnnotations": [{
                "name": "Cat",
                "score": 0.5,
                "boundingPoly": {"normalizedVertices": [{"x": 0.1, "y": 0.2}]},
            }],
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        VISION_API_URL,
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("vision_localize_objects").call(url_args(), &ctx).await;
    assert_eq!(
        value,
        json!({
            "objects": [{
                "name": "Cat",
                "score": 0.5,
                "bounds": [{"x": 0.1, "y": 0.2}],
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        features(json!([{"type": "OBJECT_LOCALIZATION", "maxResults": 10}])),
    );
}

#[tokio::test]
async fn detect_logos_success_projects() {
    let response =
        json!({"responses": [{"logoAnnotations": [{"description": "Acme", "score": 1.0}]}]});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        VISION_API_URL,
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("vision_detect_logos").call(url_args(), &ctx).await;
    assert_eq!(
        value,
        json!({"logos": [{"description": "Acme", "score": 1.0}]})
    );
    assert_request(
        &mock.requests()[0],
        features(json!([{"type": "LOGO_DETECTION", "maxResults": 5}])),
    );
}

#[tokio::test]
async fn detect_landmarks_success_projects_location() {
    let response = json!({
        "responses": [{
            "landmarkAnnotations": [
                {
                    "description": "Eiffel Tower",
                    "score": 0.9,
                    "locations": [{"latLng": {"latitude": 48.8, "longitude": 2.2}}],
                },
                {"description": "Unknown", "score": 0.1},
            ],
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        VISION_API_URL,
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("vision_detect_landmarks").call(url_args(), &ctx).await;
    assert_eq!(
        value,
        json!({
            "landmarks": [
                {
                    "description": "Eiffel Tower",
                    "score": 0.9,
                    "location": {"latitude": 48.8, "longitude": 2.2},
                },
                {"description": "Unknown", "score": 0.1, "location": {}},
            ],
        })
    );
    assert_request(
        &mock.requests()[0],
        features(json!([{"type": "LANDMARK_DETECTION", "maxResults": 5}])),
    );
}

#[tokio::test]
async fn image_properties_success_projects_colors_and_crop_hints() {
    let colors: Vec<Value> = (0..6)
        .map(|index| {
            json!({
                "color": {"red": 10.9, "green": 20, "blue": 30},
                "score": 0.12345,
                "pixelFraction": 0.5,
                "index": index,
            })
        })
        .collect();
    let response = json!({
        "responses": [{
            "imagePropertiesAnnotation": {"dominantColors": {"colors": colors}},
            "cropHintsAnnotation": {"cropHints": [{
                "boundingPoly": {"vertices": [{"x": 0}]},
                "confidence": 0.7777,
            }]},
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        VISION_API_URL,
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("vision_image_properties").call(url_args(), &ctx).await;
    let expected_color = json!({
        "red": 10,
        "green": 20,
        "blue": 30,
        "score": 0.123,
        "pixel_fraction": 0.5,
    });
    assert_eq!(
        value,
        json!({
            "colors": [
                expected_color,
                expected_color,
                expected_color,
                expected_color,
                expected_color,
            ],
            "crop_hints": [{
                "bounds": [{"x": 0}],
                "confidence": 0.778,
            }],
        })
    );
    assert_request(
        &mock.requests()[0],
        features(json!([{"type": "IMAGE_PROPERTIES"}, {"type": "CROP_HINTS"}])),
    );
}

#[tokio::test]
async fn web_detection_success_projects_and_caps() {
    let response = json!({
        "responses": [{
            "webDetection": {
                "webEntities": [
                    {"description": "a", "score": 0.5},
                    {"description": "b"},
                ],
                "visuallySimilarImages": [
                    {"url": "u1"}, {"url": "u2"}, {"url": "u3"},
                    {"url": "u4"}, {"url": "u5"}, {"url": "u6"},
                ],
                "pagesWithMatchingImages": [
                    {"url": "p1", "pageTitle": "t1"},
                    {"url": "p2"},
                ],
            },
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        VISION_API_URL,
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("vision_web_detection").call(url_args(), &ctx).await;
    assert_eq!(
        value,
        json!({
            "web_entities": [
                {"description": "a", "score": 0.5},
                {"description": "b", "score": 0.0},
            ],
            "similar_images": ["u1", "u2", "u3", "u4", "u5"],
            "pages_with_image": [
                {"url": "p1", "title": "t1"},
                {"url": "p2", "title": ""},
            ],
        })
    );
    assert_request(
        &mock.requests()[0],
        features(json!([{"type": "WEB_DETECTION"}])),
    );
}

#[tokio::test]
async fn safe_search_success_projects_likelihoods() {
    let response = json!({
        "responses": [{
            "safeSearchAnnotation": {
                "adult": "VERY_UNLIKELY",
                "spoof": "UNLIKELY",
                "medical": "POSSIBLE",
                "violence": "LIKELY",
                "racy": "VERY_LIKELY",
            },
        }],
    });
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        VISION_API_URL,
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());

    let value = tool("vision_safe_search").call(url_args(), &ctx).await;
    assert_eq!(
        value,
        json!({
            "adult": "VERY_UNLIKELY",
            "spoof": "UNLIKELY",
            "medical": "POSSIBLE",
            "violence": "LIKELY",
            "racy": "VERY_LIKELY",
        })
    );
    assert_request(
        &mock.requests()[0],
        features(json!([{"type": "SAFE_SEARCH_DETECTION"}])),
    );
}

#[tokio::test]
async fn local_files_are_base64_encoded_and_guarded() {
    let directory = tempfile::tempdir().expect("tempdir");
    let path = directory.path().join("image.bin");
    std::fs::write(&path, b"hello").expect("write image");
    let source = path.to_string_lossy().to_string();

    let response = json!({"responses": [{"labelAnnotations": []}]});
    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        VISION_API_URL,
        200,
        response.to_string(),
    ));
    let ctx = context(mock.clone());
    let value = tool("vision_detect_labels")
        .call(args(&[("image_source", json!(source))]), &ctx)
        .await;
    assert_eq!(value, json!({"labels": []}));
    assert_request(
        &mock.requests()[0],
        json!({"requests": [{
            "image": {"content": "aGVsbG8="},
            "features": [{"type": "LABEL_DETECTION", "maxResults": 10}],
        }]}),
    );

    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());
    assert_eq!(
        tool("vision_detect_labels")
            .call(
                args(&[("image_source", json!("/definitely/missing.png"))]),
                &ctx,
            )
            .await,
        json!({"error": "File not found: /definitely/missing.png"})
    );

    let big_path = directory.path().join("big.bin");
    let file = std::fs::File::create(&big_path).expect("create big file");
    file.set_len(MAX_FILE_SIZE + 1).expect("sparse file");
    let mock = Arc::new(MockHttpClient::new());
    let ctx = context(mock.clone());
    let value = tool("vision_detect_labels")
        .call(
            args(&[("image_source", json!(big_path.to_string_lossy()))]),
            &ctx,
        )
        .await;
    assert_eq!(value, json!({"error": "File exceeds 10MB limit (10.0MB)"}));
    assert!(mock.requests().is_empty());
}

#[tokio::test]
async fn status_and_response_errors_match_upstream() {
    for (status, message) in [
        (400, "Invalid request. Check image format and size."),
        (401, "Invalid API key"),
        (
            403,
            "API key not authorized. Enable Vision API in Google Cloud Console.",
        ),
        (429, "Rate limit exceeded. Try again later."),
        (500, "Vision API error (HTTP 500)"),
    ] {
        let mock = Arc::new(MockHttpClient::new().with_response_for(
            HttpMethod::Post,
            VISION_API_URL,
            status,
            "{}",
        ));
        let ctx = context(mock);
        assert_eq!(
            tool("vision_detect_text").call(url_args(), &ctx).await,
            json!({"error": message}),
            "status {status}"
        );
    }

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        VISION_API_URL,
        200,
        json!({"responses": []}).to_string(),
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("vision_detect_text").call(url_args(), &ctx).await,
        json!({"error": "Empty response from API"})
    );

    let mock = Arc::new(MockHttpClient::new().with_response_for(
        HttpMethod::Post,
        VISION_API_URL,
        200,
        json!({"responses": [{"error": {"message": "bad image"}}]}).to_string(),
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("vision_detect_text").call(url_args(), &ctx).await,
        json!({"error": "bad image"})
    );
}

#[tokio::test]
async fn transport_failures_match_upstream_and_redact_the_key() {
    let mock = Arc::new(MockHttpClient::new().with_timeout_for(HttpMethod::Post, VISION_API_URL));
    let ctx = context(mock);
    assert_eq!(
        tool("vision_detect_text").call(url_args(), &ctx).await,
        json!({"error": "Request timed out"})
    );

    let message = format!("connection failed for {API_KEY}");
    let mock = Arc::new(MockHttpClient::new().with_network_error_for(
        HttpMethod::Post,
        VISION_API_URL,
        &message,
    ));
    let ctx = context(mock);
    assert_eq!(
        tool("vision_detect_text").call(url_args(), &ctx).await,
        json!({"error": "Network error: connection failed for [REDACTED]"})
    );
}
