//! Behaviour parity for the YouTube transcript module (TOOL-03).
//!
//! Every test drives the ported tools through `MockHttpClient`; no test touches
//! the public network (R-020). The watch-page → Innertube → timedtext flow is
//! asserted request by request (URL, query, headers, timeout), and the complete
//! returned JSON object is compared for every action.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use hive_integrations::RegisteredTool;
use hive_integrations::catalog::ToolContext;
use hive_integrations::credentials::NoCredentials;
use hive_integrations::http::{HttpMethod, MockHttpClient};
use hive_integrations::tools::youtube_transcript;

const VIDEO: &str = "dQw4w9WgXcQ";
const WATCH_HTML: &str = r#"<html><script>{"INNERTUBE_API_KEY": "test-key"}</script></html>"#;
const TRANSCRIPT_XML: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<transcript>
  <text start="0.0" dur="1.5">Hello &amp; world</text>
  <text start="1.5" dur="2.0">Line &lt;b&gt;two&lt;/b&gt;</text>
</transcript>"#;

fn tool(name: &str) -> RegisteredTool {
    youtube_transcript::tools()
        .into_iter()
        .find(|registered| registered.definition.name == name)
        .unwrap_or_else(|| panic!("missing tool {name}"))
}

fn context(mock: Arc<MockHttpClient>) -> ToolContext {
    ToolContext::new(mock, Arc::new(NoCredentials))
}

/// The library's wrapper for a specific `video_id` (it is interpolated into
/// the watch URL verbatim, even when the caller passed a URL).
fn wrapped_id(video_id: &str, kind: &str, cause: &str) -> String {
    format!(
        "{kind}: \nCould not retrieve a transcript for the video https://www.youtube.com/watch?v={video_id}! This is most likely caused by:\n\n{cause}\n\nIf you are sure that the described cause is not responsible for this error and that a transcript should be retrievable, please create an issue at https://github.com/jdepoix/youtube-transcript-api/issues. Please add which version of youtube_transcript_api you are using and provide the information needed to replicate the error. Also make sure that there are no open issues which already describe your problem!"
    )
}

/// The library's `CouldNotRetrieveTranscript.__str__` wrapper for the test id.
fn wrapped(kind: &str, cause: &str) -> String {
    format!(
        "{kind}: \nCould not retrieve a transcript for the video https://www.youtube.com/watch?v=dQw4w9WgXcQ! This is most likely caused by:\n\n{cause}\n\nIf you are sure that the described cause is not responsible for this error and that a transcript should be retrievable, please create an issue at https://github.com/jdepoix/youtube-transcript-api/issues. Please add which version of youtube_transcript_api you are using and provide the information needed to replicate the error. Also make sure that there are no open issues which already describe your problem!"
    )
}

fn args(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect()
}

fn watch_url(video_id: &str) -> String {
    format!("https://www.youtube.com/watch?v={video_id}")
}

fn player_url(key: &str) -> String {
    format!("https://www.youtube.com/youtubei/v1/player?key={key}")
}

fn caption_url(language: &str) -> String {
    format!("https://www.youtube.com/api/timedtext?v={VIDEO}&lang={language}")
}

fn watch_headers() -> Vec<(String, String)> {
    vec![("Accept-Language".to_string(), "en-US".to_string())]
}

fn player_headers() -> Vec<(String, String)> {
    vec![
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "application/json".to_string()),
    ]
}

fn player_body(tracks: Value, playability: Value) -> String {
    json!({
        "playabilityStatus": playability,
        "captions": {
            "playerCaptionsTracklistRenderer": {
                "captionTracks": tracks,
                "translationLanguages": [
                    {"languageName": {"runs": [{"text": "English"}]}, "languageCode": "en"}
                ],
            }
        },
    })
    .to_string()
}

fn standard_tracks() -> Value {
    json!([
        {
            "baseUrl": format!("https://www.youtube.com/api/timedtext?v={VIDEO}&lang=en&fmt=srv3"),
            "name": {"runs": [{"text": "English"}]},
            "languageCode": "en",
            "kind": "asr",
            "isTranslatable": true,
        },
        {
            "baseUrl": format!("https://www.youtube.com/api/timedtext?v={VIDEO}&lang=de"),
            "name": {"runs": [{"text": "German"}]},
            "languageCode": "de",
            "isTranslatable": true,
        },
    ])
}

fn standard_player() -> String {
    player_body(standard_tracks(), json!({"status": "OK"}))
}

fn standard_mock() -> MockHttpClient {
    MockHttpClient::new()
        .with_response(&watch_url(VIDEO), 200, WATCH_HTML)
        .with_response_for(
            HttpMethod::Post,
            &player_url("test-key"),
            200,
            standard_player(),
        )
        .with_response(&caption_url("en"), 200, TRANSCRIPT_XML)
        .with_response(&caption_url("de"), 200, TRANSCRIPT_XML)
}

#[test]
fn module_registers_both_actions() {
    let tools = youtube_transcript::tools();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0].definition.name, "youtube_get_transcript");
    assert_eq!(tools[1].definition.name, "youtube_list_transcripts");
    assert!(
        tools
            .iter()
            .all(|tool| tool.definition.module == "youtube_transcript_tool")
    );
}

#[tokio::test]
async fn get_transcript_follows_the_library_flow_and_returns_the_upstream_object() {
    let mock = Arc::new(standard_mock());
    let ctx = context(mock.clone());
    let value = tool("youtube_get_transcript")
        .call(args(&[("video_id", json!(VIDEO))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "video_id": VIDEO,
            "language": "English",
            "language_code": "en",
            "is_generated": true,
            "snippets": [
                {"text": "Hello & world", "start": 0.0, "duration": 1.5},
                {"text": "Line two", "start": 1.5, "duration": 2.0},
            ],
            "snippet_count": 2,
        })
    );

    let requests = mock.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].method, HttpMethod::Get);
    assert_eq!(requests[0].url, watch_url(VIDEO));
    assert!(requests[0].query.is_empty());
    assert_eq!(requests[0].headers, watch_headers());
    assert_eq!(requests[0].timeout, Duration::from_secs(15));

    assert_eq!(requests[1].method, HttpMethod::Post);
    assert_eq!(requests[1].url, player_url("test-key"));
    assert_eq!(requests[1].headers, player_headers());
    assert_eq!(requests[1].timeout, Duration::from_secs(15));
    let sent: Value =
        serde_json::from_str(requests[1].body.as_deref().unwrap_or_default()).unwrap();
    assert_eq!(
        sent,
        json!({
            "context": {"client": {
                "clientName": "ANDROID",
                "clientVersion": "20.10.38",
            }},
            "videoId": VIDEO,
        })
    );

    assert_eq!(requests[2].method, HttpMethod::Get);
    assert_eq!(requests[2].url, caption_url("en"));
    assert!(requests[2].query.is_empty());
    assert_eq!(requests[2].headers, watch_headers());
    assert_eq!(requests[2].timeout, Duration::from_secs(15));
}

#[tokio::test]
async fn get_transcript_selects_a_manual_track_by_language() {
    let mock = Arc::new(standard_mock());
    let ctx = context(mock.clone());
    let value = tool("youtube_get_transcript")
        .call(
            args(&[("video_id", json!(VIDEO)), ("language", json!("de"))]),
            &ctx,
        )
        .await;
    assert_eq!(value["language"], "German");
    assert_eq!(value["language_code"], "de");
    assert_eq!(value["is_generated"], false);
    assert_eq!(mock.requests()[2].url, caption_url("de"));
}

#[tokio::test]
async fn preserve_formatting_keeps_only_the_library_tags() {
    let xml = r#"<transcript>
      <text start="0" dur="1">A &lt;b&gt;bold&lt;/b&gt; and &lt;i&gt;it&lt;/i&gt; with &lt;span&gt;span&lt;/span&gt;</text>
    </transcript>"#;
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(&watch_url(VIDEO), 200, WATCH_HTML)
            .with_response_for(
                HttpMethod::Post,
                &player_url("test-key"),
                200,
                standard_player(),
            )
            .with_response(&caption_url("en"), 200, xml),
    );
    let ctx = context(mock);
    let value = tool("youtube_get_transcript")
        .call(
            args(&[
                ("video_id", json!(VIDEO)),
                ("preserve_formatting", json!(true)),
            ]),
            &ctx,
        )
        .await;
    assert_eq!(
        value["snippets"][0]["text"],
        "A <b>bold</b> and <i>it</i> with span"
    );

    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(&watch_url(VIDEO), 200, WATCH_HTML)
            .with_response_for(
                HttpMethod::Post,
                &player_url("test-key"),
                200,
                standard_player(),
            )
            .with_response(&caption_url("en"), 200, xml),
    );
    let ctx = context(mock);
    let value = tool("youtube_get_transcript")
        .call(args(&[("video_id", json!(VIDEO))]), &ctx)
        .await;
    assert_eq!(value["snippets"][0]["text"], "A bold and it with span");
}

#[tokio::test]
async fn list_transcripts_returns_manual_tracks_before_generated_ones() {
    let mock = Arc::new(standard_mock());
    let ctx = context(mock.clone());
    let value = tool("youtube_list_transcripts")
        .call(args(&[("video_id", json!(VIDEO))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({
            "video_id": VIDEO,
            "transcripts": [
                {
                    "language": "German",
                    "language_code": "de",
                    "is_generated": false,
                    "is_translatable": true,
                },
                {
                    "language": "English",
                    "language_code": "en",
                    "is_generated": true,
                    "is_translatable": true,
                },
            ],
            "count": 2,
        })
    );
    let requests = mock.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].url, watch_url(VIDEO));
    assert_eq!(requests[1].url, player_url("test-key"));
}

#[tokio::test]
async fn transcript_snippets_are_capped_at_500_but_the_count_is_complete() {
    let mut xml = String::from("<transcript>");
    for index in 0..501 {
        xml.push_str(&format!(
            r#"<text start="{index}" dur="1">line {index}</text>"#
        ));
    }
    xml.push_str("</transcript>");
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(&watch_url(VIDEO), 200, WATCH_HTML)
            .with_response_for(
                HttpMethod::Post,
                &player_url("test-key"),
                200,
                standard_player(),
            )
            .with_response(&caption_url("en"), 200, xml),
    );
    let ctx = context(mock);
    let value = tool("youtube_get_transcript")
        .call(args(&[("video_id", json!(VIDEO))]), &ctx)
        .await;
    assert_eq!(value["snippet_count"], 501);
    assert_eq!(value["snippets"].as_array().map(Vec::len), Some(500));
    assert_eq!(value["snippets"][0]["text"], "line 0");
    assert_eq!(value["snippets"][499]["text"], "line 499");
}

#[tokio::test]
async fn every_action_rejects_a_missing_video_id_without_a_request() {
    for name in ["youtube_get_transcript", "youtube_list_transcripts"] {
        let mock = Arc::new(MockHttpClient::new());
        let ctx = context(mock.clone());
        let value = tool(name)
            .call(args(&[("video_id", json!(""))]), &ctx)
            .await;
        assert_eq!(value, json!({"error": "video_id is required"}), "{name}");
        assert!(mock.requests().is_empty(), "{name}");

        let value = tool(name).call(Map::new(), &ctx).await;
        assert_eq!(value, json!({"error": "video_id is required"}), "{name}");
    }
}

#[tokio::test]
async fn watch_page_failures_map_to_the_library_exception_names() {
    let mock = Arc::new(MockHttpClient::new().with_response(&watch_url(VIDEO), 500, "oops"));
    let ctx = context(mock);
    let value = tool("youtube_get_transcript")
        .call(args(&[("video_id", json!(VIDEO))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": wrapped("YouTubeRequestFailed", "Request to YouTube failed: HTTP error 500: oops")})
    );

    let mock = Arc::new(MockHttpClient::new().with_response(
        &watch_url(VIDEO),
        200,
        "<html>no key</html>",
    ));
    let ctx = context(mock.clone());
    let value = tool("youtube_list_transcripts")
        .call(args(&[("video_id", json!(VIDEO))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": wrapped("YouTubeDataUnparsable", "The data required to fetch the transcript is not parsable. This should not happen, please open an issue (make sure to include the video ID)!")})
    );
    assert_eq!(mock.requests().len(), 1);

    let mock =
        Arc::new(MockHttpClient::new().with_network_error(&watch_url(VIDEO), "connection refused"));
    let ctx = context(mock);
    let value = tool("youtube_get_transcript")
        .call(args(&[("video_id", json!(VIDEO))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": "ConnectionError: connection refused"})
    );

    let mock = Arc::new(MockHttpClient::new().with_timeout(&watch_url(VIDEO)));
    let ctx = context(mock);
    let value = tool("youtube_list_transcripts")
        .call(args(&[("video_id", json!(VIDEO))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "Timeout: request timed out"}));
}

#[tokio::test]
async fn player_failures_and_playability_statuses_are_reported() {
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(&watch_url(VIDEO), 200, WATCH_HTML)
            .with_response_for(HttpMethod::Post, &player_url("test-key"), 200, "not json"),
    );
    let ctx = context(mock);
    let value = tool("youtube_list_transcripts")
        .call(args(&[("video_id", json!(VIDEO))]), &ctx)
        .await;
    let error = value["error"].as_str().unwrap_or_default();
    assert!(
        error.starts_with("JSONDecodeError: "),
        "unexpected payload: {value}"
    );

    let unavailable = player_body(
        json!([]),
        json!({"status": "ERROR", "reason": "This video is unavailable"}),
    );
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(&watch_url(VIDEO), 200, WATCH_HTML)
            .with_response_for(HttpMethod::Post, &player_url("test-key"), 200, unavailable),
    );
    let ctx = context(mock);
    let value = tool("youtube_get_transcript")
        .call(args(&[("video_id", json!(VIDEO))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": wrapped("VideoUnavailable", "The video is no longer available")})
    );

    let url_id = "https://youtu.be/dQw4w9WgXcQ";
    let invalid = player_body(
        json!([]),
        json!({"status": "ERROR", "reason": "This video is unavailable"}),
    );
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(&watch_url(url_id), 200, WATCH_HTML)
            .with_response_for(HttpMethod::Post, &player_url("test-key"), 200, invalid),
    );
    let ctx = context(mock);
    let value = tool("youtube_get_transcript")
        .call(args(&[("video_id", json!(url_id))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": wrapped_id(url_id, "InvalidVideoId", "You provided an invalid video id")})
    );
}

#[tokio::test]
async fn disabled_captions_and_missing_languages_are_reported() {
    let no_captions = json!({
        "playabilityStatus": {"status": "OK"},
    })
    .to_string();
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(&watch_url(VIDEO), 200, WATCH_HTML)
            .with_response_for(
                HttpMethod::Post,
                &player_url("test-key"),
                200,
                no_captions.clone(),
            ),
    );
    let ctx = context(mock);
    let value = tool("youtube_list_transcripts")
        .call(args(&[("video_id", json!(VIDEO))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": wrapped("TranscriptsDisabled", "Subtitles are disabled for this video")})
    );

    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(&watch_url(VIDEO), 200, WATCH_HTML)
            .with_response_for(HttpMethod::Post, &player_url("test-key"), 200, no_captions),
    );
    let ctx = context(mock);
    let value = tool("youtube_get_transcript")
        .call(args(&[("video_id", json!(VIDEO))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": wrapped("TranscriptsDisabled", "Subtitles are disabled for this video")})
    );

    let mock = Arc::new(standard_mock());
    let ctx = context(mock.clone());
    let value = tool("youtube_get_transcript")
        .call(
            args(&[("video_id", json!(VIDEO)), ("language", json!("fr"))]),
            &ctx,
        )
        .await;
    assert_eq!(
        value,
        json!({"error": wrapped("NoTranscriptFound", "No transcripts were found for any of the requested language codes: ['fr']")})
    );
    assert_eq!(mock.requests().len(), 2);
}

#[tokio::test]
async fn transcript_download_failures_are_reported() {
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(&watch_url(VIDEO), 200, WATCH_HTML)
            .with_response_for(
                HttpMethod::Post,
                &player_url("test-key"),
                200,
                standard_player(),
            )
            .with_response(&caption_url("en"), 403, "forbidden"),
    );
    let ctx = context(mock.clone());
    let value = tool("youtube_get_transcript")
        .call(args(&[("video_id", json!(VIDEO))]), &ctx)
        .await;
    assert_eq!(
        value,
        json!({"error": wrapped("YouTubeRequestFailed", "Request to YouTube failed: HTTP error 403: forbidden")})
    );
    assert_eq!(mock.requests().len(), 3);

    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(&watch_url(VIDEO), 200, WATCH_HTML)
            .with_response_for(
                HttpMethod::Post,
                &player_url("test-key"),
                200,
                standard_player(),
            )
            .with_response(
                &caption_url("en"),
                200,
                "<transcript><text>no start</text></transcript>",
            ),
    );
    let ctx = context(mock);
    let value = tool("youtube_get_transcript")
        .call(args(&[("video_id", json!(VIDEO))]), &ctx)
        .await;
    assert_eq!(value, json!({"error": "KeyError: 'start'"}));
}

fn assert_wrapped(value: &Value, kind: &str, video_id: &str, cause_fragment: &str) {
    let message = value["error"].as_str().expect("error string");
    let prefix = format!(
        "{kind}: \nCould not retrieve a transcript for the video https://www.youtube.com/watch?v={video_id}! This is most likely caused by:\n\n"
    );
    assert!(message.starts_with(&prefix), "{message}");
    assert!(message.contains(cause_fragment), "{message}");
    assert!(message.ends_with("problem!"), "{message}");
}

#[tokio::test]
async fn blocked_and_age_restricted_statuses_use_the_library_wrapper() {
    let blocked = json!({
        "playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in to confirm you’re not a bot"}
    });
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(&watch_url(VIDEO), 200, WATCH_HTML)
            .with_response_for(
                HttpMethod::Post,
                &player_url("test-key"),
                200,
                blocked.to_string(),
            ),
    );
    let value = tool("youtube_get_transcript")
        .call(args(&[("video_id", json!(VIDEO))]), &context(mock))
        .await;
    assert_wrapped(
        &value,
        "RequestBlocked",
        VIDEO,
        "YouTube is blocking requests from your IP",
    );

    let age = json!({
        "playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "This video may be inappropriate for some users."}
    });
    let mock = Arc::new(
        MockHttpClient::new()
            .with_response(&watch_url(VIDEO), 200, WATCH_HTML)
            .with_response_for(
                HttpMethod::Post,
                &player_url("test-key"),
                200,
                age.to_string(),
            ),
    );
    let value = tool("youtube_get_transcript")
        .call(args(&[("video_id", json!(VIDEO))]), &context(mock))
        .await;
    assert_wrapped(
        &value,
        "AgeRestricted",
        VIDEO,
        "This video is age-restricted.",
    );
}

#[tokio::test]
async fn recaptcha_wall_reports_ip_blocked() {
    let html = r#"<html><div class="g-recaptcha"></div></html>"#;
    let mock = Arc::new(MockHttpClient::new().with_response(&watch_url(VIDEO), 200, html));
    let value = tool("youtube_get_transcript")
        .call(args(&[("video_id", json!(VIDEO))]), &context(mock))
        .await;
    assert_wrapped(
        &value,
        "IpBlocked",
        VIDEO,
        "Ways to work around this are explained",
    );
}
