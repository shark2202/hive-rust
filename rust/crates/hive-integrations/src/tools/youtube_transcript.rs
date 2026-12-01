//! YouTube transcript retrieval (no credentials).
//!
//! Trace: TOOL-03. Upstream:
//! `tools/src/aden_tools/tools/youtube_transcript_tool/youtube_transcript_tool.py`
//! (`youtube_get_transcript`, `youtube_list_transcripts`), which calls the
//! `youtube-transcript-api` library.
//!
//! Endpoint parity (approximate, replacing the dynamic import per R-019):
//! `GET https://www.youtube.com/watch?v=<id>` (with `Accept-Language: en-US`),
//! extract `"INNERTUBE_API_KEY"` with a regex, `POST
//! https://www.youtube.com/youtubei/v1/player?key=<key>` with the library's
//! ANDROID client context, read
//! `captions.playerCaptionsTracklistRenderer.captionTracks`, and finally
//! `GET <baseUrl>` (the library removes `&fmt=srv3`) for the transcript XML.
//! The XML is parsed with a regex instead of ElementTree; entities are decoded
//! like ElementTree + `html.unescape`, and `preserve_formatting` keeps only the
//! library's formatting tags (`strong`, `em`, `b`, `i`, `mark`, `small`,
//! `del`, `ins`, `sub`, `sup`).
//!
//! Output JSON matches upstream: `video_id`, `language`, `language_code`,
//! `is_generated`, `snippets` (first 500) and `snippet_count` (the full count);
//! the list action returns `video_id`, `transcripts` (manually created tracks
//! first, then generated) and `count`. Failures keep the upstream
//! `{"error": "<ExceptionType>: <message>"}` shape. Tests are fully mocked
//! (R-020).

use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use serde_json::{Map, Value, json};

use crate::catalog::{
    ParamDef, RegisteredTool, ToolContext, ToolDef, error_object, optional_bool, optional_str,
    required_str,
};
use crate::http::{HttpError, HttpRequest};
use crate::tools::ToolFuture;

/// Upstream module name.
pub const MODULE: &str = "youtube_transcript_tool";
/// Library `WATCH_URL`.
pub const WATCH_URL: &str = "https://www.youtube.com/watch";
/// Library `INNERTUBE_API_URL`.
pub const INNERTUBE_API_URL: &str = "https://www.youtube.com/youtubei/v1/player";
/// Library `INNERTUBE_CONTEXT` client version.
pub const INNERTUBE_CLIENT_VERSION: &str = "20.10.38";
/// Finite request timeout (the Python `requests` session has no explicit one).
pub const TIMEOUT: Duration = Duration::from_secs(15);
/// Upstream caps `snippets[:500]` in the response.
pub const SNIPPET_LIMIT: usize = 500;

/// Formatting tags kept by `preserve_formatting=True`.
const FORMATTING_TAGS: &[&str] = &[
    "strong", "em", "b", "i", "mark", "small", "del", "ins", "sub", "sup",
];

/// One caption track from `captionTracks`.
struct Track {
    language: String,
    language_code: String,
    is_generated: bool,
    is_translatable: bool,
    base_url: String,
}

/// Caption tracks split like the library: manually created then generated.
struct Captions {
    manual: Vec<Track>,
    generated: Vec<Track>,
}

impl Captions {
    fn find(&self, language_code: &str) -> Option<&Track> {
        self.manual
            .iter()
            .find(|track| track.language_code == language_code)
            .or_else(|| {
                self.generated
                    .iter()
                    .find(|track| track.language_code == language_code)
            })
    }

    fn ordered(&self) -> impl Iterator<Item = &Track> {
        self.manual.iter().chain(self.generated.iter())
    }
}

fn innertube_key_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // INFALLIBLE: constant pattern covered by the caption tests.
    RE.get_or_init(|| {
        Regex::new(r#""INNERTUBE_API_KEY":\s*"([a-zA-Z0-9_-]+)""#)
            .expect("constant innertube-key regex")
    })
}

fn text_element_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // INFALLIBLE: constant pattern covered by the transcript tests.
    RE.get_or_init(|| {
        Regex::new(r"(?is)<text\b([^>]*)>(.*?)</text>").expect("constant text-element regex")
    })
}

fn start_attr_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // INFALLIBLE: constant pattern covered by the transcript tests.
    RE.get_or_init(|| {
        Regex::new(r#"(?is)\bstart\s*=\s*(?:"([^"]*)"|'([^']*)')"#)
            .expect("constant start-attribute regex")
    })
}

fn dur_attr_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // INFALLIBLE: constant pattern covered by the transcript tests.
    RE.get_or_init(|| {
        Regex::new(r#"(?is)\bdur\s*=\s*(?:"([^"]*)"|'([^']*)')"#)
            .expect("constant dur-attribute regex")
    })
}

fn tag_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    // INFALLIBLE: constant pattern covered by the transcript tests.
    RE.get_or_init(|| Regex::new(r"(?is)<[^>]*>").expect("constant tag regex"))
}

fn typed_error(kind: &str, message: impl std::fmt::Display) -> Value {
    error_object(format!("{kind}: {message}"))
}

/// The library's multi-line `CouldNotRetrieveTranscript.__str__` wrapper.
const GITHUB_REFERRAL: &str = "\n\nIf you are sure that the described cause is not responsible for this error and that a transcript should be retrievable, please create an issue at https://github.com/jdepoix/youtube-transcript-api/issues. Please add which version of youtube_transcript_api you are using and provide the information needed to replicate the error. Also make sure that there are no open issues which already describe your problem!";

/// `RequestBlocked.CAUSE_MESSAGE` (library `_errors.py`).
const REQUEST_BLOCKED_CAUSE: &str = "YouTube is blocking requests from your IP. This usually is due to one of the following reasons:\n- You have done too many requests and your IP has been blocked by YouTube\n- You are doing requests from an IP belonging to a cloud provider (like AWS, Google Cloud Platform, Azure, etc.). Unfortunately, most IPs from cloud providers are blocked by YouTube.\n\nThere are two things you can do to work around this:\n1. Use proxies to hide your IP address, as explained in the \"Working around IP bans\" section of the README (https://github.com/jdepoix/youtube-transcript-api?tab=readme-ov-file#working-around-ip-bans-requestblocked-or-ipblocked-exception).\n2. (NOT RECOMMENDED) If you authenticate your requests using cookies, you will be able to continue doing requests for a while. However, YouTube will eventually permanently ban the account that you have used to authenticate with! So only do this if you don't mind your account being banned!";

/// `IpBlocked.CAUSE_MESSAGE` (library `_errors.py`).
const IP_BLOCKED_CAUSE: &str = "YouTube is blocking requests from your IP. This usually is due to one of the following reasons:\n- You have done too many requests and your IP has been blocked by YouTube\n- You are doing requests from an IP belonging to a cloud provider (like AWS, Google Cloud Platform, Azure, etc.). Unfortunately, most IPs from cloud providers are blocked by YouTube.\n\nWays to work around this are explained in the \"Working around IP bans\" section of the README (https://github.com/jdepoix/youtube-transcript-api?tab=readme-ov-file#working-around-ip-bans-requestblocked-or-ipblocked-exception).\n";

/// `AgeRestricted.CAUSE_MESSAGE` (library `_errors.py`).
const AGE_RESTRICTED_CAUSE: &str = "This video is age-restricted. Therefore, you are unable to retrieve transcripts for it without authenticating yourself.\n\nUnfortunately, Cookie Authentication is temporarily unsupported in youtube-transcript-api, as recent changes in YouTube's API broke the previous implementation. I will do my best to re-implement it as soon as possible.";

/// `YouTubeDataUnparsable.CAUSE_MESSAGE` (library `_errors.py`).
const DATA_UNPARSABLE_CAUSE: &str = "The data required to fetch the transcript is not parsable. This should not happen, please open an issue (make sure to include the video ID)!";

fn library_error(kind: &str, video_id: &str, cause: impl std::fmt::Display) -> Value {
    let text = format!(
        "\nCould not retrieve a transcript for the video https://www.youtube.com/watch?v={video_id}! This is most likely caused by:\n\n{cause}{GITHUB_REFERRAL}"
    );
    error_object(format!("{kind}: {text}"))
}

fn transport_error(error: HttpError) -> Value {
    match error {
        HttpError::Timeout => typed_error("Timeout", "request timed out"),
        HttpError::Network(message) | HttpError::Other(message) => {
            typed_error("ConnectionError", message)
        }
    }
}

fn attribute(attrs: &str, regex: &Regex) -> Option<String> {
    regex
        .captures(attrs)
        .and_then(|captures| captures.get(1).or_else(|| captures.get(2)))
        .map(|capture| capture.as_str().to_string())
}

fn decode_entity(entity: &str) -> Option<char> {
    match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some('\u{a0}'),
        _ => {
            let code = if let Some(hex) = entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
            {
                u32::from_str_radix(hex, 16).ok()?
            } else {
                let decimal = entity.strip_prefix('#')?;
                decimal.parse::<u32>().ok()?
            };
            char::from_u32(code)
        }
    }
}

/// Minimal `html.unescape` equivalent (ElementTree already decoded once, so the
/// transcript path applies this twice like the library's `unescape(...)`).
fn html_unescape(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(position) = rest.find('&') {
        output.push_str(&rest[..position]);
        let after = &rest[position + 1..];
        if let Some(semicolon) = after.find(';')
            && semicolon <= 12
            && let Some(character) = decode_entity(&after[..semicolon])
        {
            output.push(character);
            rest = &after[semicolon + 1..];
            continue;
        }
        output.push('&');
        rest = after;
    }
    output.push_str(rest);
    output
}

fn is_formatting_tag(tag: &str) -> bool {
    let name = tag
        .trim_start_matches('<')
        .trim_start_matches('/')
        .trim_start();
    let name: String = name
        .chars()
        .take_while(|character| character.is_ascii_alphanumeric())
        .collect();
    FORMATTING_TAGS
        .iter()
        .any(|allowed| allowed.eq_ignore_ascii_case(&name))
}

/// Mirror the library's two regexes: strip all tags, or keep formatting tags.
fn strip_tags(text: &str, preserve_formatting: bool) -> String {
    if !preserve_formatting {
        return tag_re().replace_all(text, "").into_owned();
    }
    let mut output = String::with_capacity(text.len());
    let mut last = 0;
    for matched in tag_re().find_iter(text) {
        output.push_str(&text[last..matched.start()]);
        if is_formatting_tag(matched.as_str()) {
            output.push_str(matched.as_str());
        }
        last = matched.end();
    }
    output.push_str(&text[last..]);
    output
}

/// Parse the timedtext XML into the upstream snippet objects.
pub fn parse_transcript(xml: &str, preserve_formatting: bool) -> Result<Vec<Value>, Value> {
    let mut snippets = Vec::new();
    for captures in text_element_re().captures_iter(xml) {
        let Some(attrs) = captures.get(1) else {
            continue;
        };
        let Some(inner) = captures.get(2) else {
            continue;
        };
        let Some(start_raw) = attribute(attrs.as_str(), start_attr_re()) else {
            return Err(typed_error("KeyError", "'start'"));
        };
        let start: f64 = start_raw
            .parse()
            .map_err(|_| typed_error("ValueError", "could not convert string to float: 'start'"))?;
        let duration: f64 = match attribute(attrs.as_str(), dur_attr_re()) {
            Some(raw) => raw.parse().map_err(|_| {
                typed_error("ValueError", "could not convert string to float: 'dur'")
            })?,
            None => 0.0,
        };
        // ElementTree decodes XML entities, then the library calls `html.unescape`.
        let decoded = html_unescape(&html_unescape(inner.as_str()));
        snippets.push(json!({
            "text": strip_tags(&decoded, preserve_formatting),
            "start": start,
            "duration": duration,
        }));
    }
    Ok(snippets)
}

fn caption_name(track: &Value) -> Option<String> {
    track
        .get("name")?
        .get("runs")?
        .as_array()?
        .first()?
        .get("text")?
        .as_str()
        .map(str::to_string)
}

fn parse_track(track: &Value) -> Result<Track, Value> {
    let Some(language_code) = track.get("languageCode").and_then(Value::as_str) else {
        return Err(typed_error("KeyError", "'languageCode'"));
    };
    let Some(language) = caption_name(track) else {
        return Err(typed_error("KeyError", "'name'"));
    };
    let Some(base_url) = track.get("baseUrl").and_then(Value::as_str) else {
        return Err(typed_error("KeyError", "'baseUrl'"));
    };
    let is_generated = track.get("kind").and_then(Value::as_str) == Some("asr");
    let is_translatable = track
        .get("isTranslatable")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || track
            .get("isTranslatable")
            .and_then(Value::as_str)
            .is_some_and(|value| value.eq_ignore_ascii_case("true"));
    Ok(Track {
        language,
        language_code: language_code.to_string(),
        is_generated,
        is_translatable,
        base_url: base_url.replace("&fmt=srv3", ""),
    })
}

fn playability_error(data: &Value, video_id: &str) -> Option<Value> {
    let status = data.get("playabilityStatus")?;
    let status = status.get("status").and_then(Value::as_str);
    match status {
        None | Some("OK") => None,
        Some("LOGIN_REQUIRED") => {
            let reason = data
                .get("playabilityStatus")
                .and_then(|value| value.get("reason"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if reason == "Sign in to confirm you’re not a bot" {
                Some(library_error(
                    "RequestBlocked",
                    video_id,
                    REQUEST_BLOCKED_CAUSE,
                ))
            } else if reason == "This video may be inappropriate for some users." {
                Some(library_error(
                    "AgeRestricted",
                    video_id,
                    AGE_RESTRICTED_CAUSE,
                ))
            } else {
                Some(library_error(
                    "VideoUnplayable",
                    video_id,
                    format!("The video is unplayable for the following reason: {reason}"),
                ))
            }
        }
        Some("ERROR") => {
            let reason = data
                .get("playabilityStatus")
                .and_then(|value| value.get("reason"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            if reason == "This video is unavailable" {
                if video_id.starts_with("http://") || video_id.starts_with("https://") {
                    Some(library_error(
                        "InvalidVideoId",
                        video_id,
                        "You provided an invalid video id",
                    ))
                } else {
                    Some(library_error(
                        "VideoUnavailable",
                        video_id,
                        "The video is no longer available",
                    ))
                }
            } else {
                Some(library_error(
                    "VideoUnplayable",
                    video_id,
                    format!("The video is unplayable for the following reason: {reason}"),
                ))
            }
        }
        Some(reason) => Some(library_error(
            "VideoUnplayable",
            video_id,
            format!("The video is unplayable for the following reason: {reason}"),
        )),
    }
}

async fn fetch_captions(ctx: &ToolContext, video_id: &str) -> Result<Captions, Value> {
    let watch_url = format!("{WATCH_URL}?v={video_id}");
    let watch = match ctx
        .http
        .get(
            &watch_url,
            &[],
            &[("Accept-Language", "en-US".to_string())],
            TIMEOUT,
        )
        .await
    {
        Ok(response) => response,
        Err(error) => return Err(transport_error(error)),
    };
    if watch.status != 200 {
        return Err(library_error(
            "YouTubeRequestFailed",
            video_id,
            format!(
                "Request to YouTube failed: HTTP error {}: {}",
                watch.status, watch.body
            ),
        ));
    }
    let Some(api_key) = innertube_key_re()
        .captures(&watch.body)
        .and_then(|captures| captures.get(1))
        .map(|capture| capture.as_str().to_string())
    else {
        // Parity: the library raises IpBlocked for a reCAPTCHA wall and
        // YouTubeDataUnparsable otherwise.
        if watch.body.contains("class=\"g-recaptcha\"") {
            return Err(library_error("IpBlocked", video_id, IP_BLOCKED_CAUSE));
        }
        return Err(library_error(
            "YouTubeDataUnparsable",
            video_id,
            DATA_UNPARSABLE_CAUSE,
        ));
    };

    let player_url = format!("{INNERTUBE_API_URL}?key={api_key}");
    let body = json!({
        "context": {"client": {
            "clientName": "ANDROID",
            "clientVersion": INNERTUBE_CLIENT_VERSION,
        }},
        "videoId": video_id,
    })
    .to_string();
    let request = HttpRequest::post(
        &player_url,
        &[
            ("Content-Type", "application/json".to_string()),
            ("Accept", "application/json".to_string()),
        ],
        body,
        TIMEOUT,
    );
    let player = match ctx.http.send(request).await {
        Ok(response) => response,
        Err(error) => return Err(transport_error(error)),
    };
    if player.status != 200 {
        return Err(library_error(
            "YouTubeRequestFailed",
            video_id,
            format!(
                "Request to YouTube failed: HTTP error {}: {}",
                player.status, player.body
            ),
        ));
    }
    let data: Value = match serde_json::from_str(&player.body) {
        Ok(value) => value,
        Err(error) => return Err(typed_error("JSONDecodeError", error)),
    };
    if let Some(error) = playability_error(&data, video_id) {
        return Err(error);
    }

    let renderer = data
        .get("captions")
        .and_then(|captions| captions.get("playerCaptionsTracklistRenderer"));
    let Some(tracks) = renderer
        .and_then(|renderer| renderer.get("captionTracks"))
        .and_then(Value::as_array)
    else {
        return Err(library_error(
            "TranscriptsDisabled",
            video_id,
            "Subtitles are disabled for this video",
        ));
    };
    let mut captions = Captions {
        manual: Vec::new(),
        generated: Vec::new(),
    };
    for track in tracks {
        let track = parse_track(track)?;
        if track.is_generated {
            captions.generated.push(track);
        } else {
            captions.manual.push(track);
        }
    }
    Ok(captions)
}

fn missing_video_id() -> Value {
    error_object("video_id is required")
}

fn handler_get_transcript(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { get_transcript(&args, &ctx).await })
}

fn handler_list_transcripts(args: Map<String, Value>, ctx: &ToolContext) -> ToolFuture {
    let ctx = ctx.clone();
    Box::pin(async move { list_transcripts(&args, &ctx).await })
}

/// Implementation behind `youtube_get_transcript` (public for parity tests).
pub async fn get_transcript(args: &Map<String, Value>, ctx: &ToolContext) -> Value {
    let Ok(video_id) = required_str(args, "video_id") else {
        return missing_video_id();
    };
    if video_id.is_empty() {
        return missing_video_id();
    }
    let language = optional_str(args, "language", "en");
    let preserve_formatting = optional_bool(args, "preserve_formatting", false);

    let captions = match fetch_captions(ctx, &video_id).await {
        Ok(captions) => captions,
        Err(error) => return error,
    };
    let Some(track) = captions.find(&language) else {
        return library_error(
            "NoTranscriptFound",
            &video_id,
            format!(
                "No transcripts were found for any of the requested language codes: ['{language}']"
            ),
        );
    };
    if track.base_url.contains("&exp=xpe") {
        return library_error(
            "PoTokenRequired",
            &video_id,
            "The requested video cannot be retrieved without a PO Token",
        );
    }
    let response = match ctx
        .http
        .get(
            &track.base_url,
            &[],
            &[("Accept-Language", "en-US".to_string())],
            TIMEOUT,
        )
        .await
    {
        Ok(response) => response,
        Err(error) => return transport_error(error),
    };
    if response.status != 200 {
        return library_error(
            "YouTubeRequestFailed",
            &video_id,
            format!(
                "Request to YouTube failed: HTTP error {}: {}",
                response.status, response.body
            ),
        );
    }
    let snippets = match parse_transcript(&response.body, preserve_formatting) {
        Ok(snippets) => snippets,
        Err(error) => return error,
    };
    let snippet_count = snippets.len();
    let snippets: Vec<Value> = snippets.into_iter().take(SNIPPET_LIMIT).collect();
    json!({
        "video_id": video_id,
        "language": track.language,
        "language_code": track.language_code,
        "is_generated": track.is_generated,
        "snippets": snippets,
        "snippet_count": snippet_count,
    })
}

/// Implementation behind `youtube_list_transcripts` (public for parity tests).
pub async fn list_transcripts(args: &Map<String, Value>, ctx: &ToolContext) -> Value {
    let Ok(video_id) = required_str(args, "video_id") else {
        return missing_video_id();
    };
    if video_id.is_empty() {
        return missing_video_id();
    }
    let captions = match fetch_captions(ctx, &video_id).await {
        Ok(captions) => captions,
        Err(error) => return error,
    };
    let transcripts: Vec<Value> = captions
        .ordered()
        .map(|track| {
            json!({
                "language": track.language,
                "language_code": track.language_code,
                "is_generated": track.is_generated,
                "is_translatable": track.is_translatable,
            })
        })
        .collect();
    json!({
        "video_id": video_id,
        "transcripts": transcripts,
        "count": transcripts.len(),
    })
}

/// Every tool in this module, in upstream registration order.
pub fn tools() -> Vec<RegisteredTool> {
    vec![
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "youtube_get_transcript",
                "Get the transcript/captions for a YouTube video.",
                vec![
                    ParamDef::required("video_id", "string"),
                    ParamDef::optional("language", "string", json!("en")),
                    ParamDef::optional("preserve_formatting", "boolean", json!(false)),
                ],
            ),
            handler_get_transcript,
        ),
        RegisteredTool::new(
            ToolDef::new(
                MODULE,
                "youtube_list_transcripts",
                "List available transcripts/caption tracks for a YouTube video.",
                vec![ParamDef::required("video_id", "string")],
            ),
            handler_list_transcripts,
        ),
    ]
}
