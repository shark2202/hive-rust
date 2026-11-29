//! Vision fallback for text-only main models.
//!
//! Trace: RT-22. Parity: `framework/agent_loop/internals/vision_fallback.py`
//! (`caption_tool_image`, `extract_intent_for_tool`, `crop_box_from_tool_result`,
//! `remap_caption_for_crop`, `_VISION_SUBAGENT_SYSTEM`); reference
//! `go_hive/go-hive/internal/visionfallback`.
//!
//! Every helper degrades rather than raises: a captioning failure must never
//! kill the main agent's run. The model call goes through the
//! [`hive_llm::LlmProvider`] trait, so tests inject a fake provider and no
//! network is involved.

use std::sync::Arc;
use std::time::Duration;

use hive_credentials::SecretString;
use hive_home::Home;
use hive_llm::{CompletionRequest, LlmProvider};
use serde_json::{Map, Value};

/// One captioning round trip's default bound.
///
/// Parity: `vision_fallback.py::caption_tool_image(timeout_s=30.0)`.
pub const CAPTION_TIMEOUT: Duration = Duration::from_secs(30);

/// Auxiliary output budget fallback when the caller gives no `max_tokens`.
///
/// Parity: `framework/config.py::get_aux_max_tokens` default
/// (`min(DEFAULT_MAX_TOKENS, llm.max_tokens)` = 8192); reference
/// `llm.DefaultAuxMaxTokens`.
pub const DEFAULT_AUX_MAX_TOKENS: i64 = 8192;

/// Cap on the intent string handed to the vision subagent.
///
/// Parity: `vision_fallback.py::_INTENT_MAX_CHARS`.
pub const INTENT_MAX_CHARS: usize = 4096;

/// Cap on the tool-args JSON snippet inside the intent.
///
/// Parity: `vision_fallback.py::_TOOL_ARGS_MAX_CHARS`.
pub const TOOL_ARGS_MAX_CHARS: usize = 4096;

/// Marker prefixed to a caption spliced into a tool result.
///
/// Parity: upstream's `[vision-fallback caption]` marker.
pub const CAPTION_MARKER: &str = "[vision-fallback caption]";

/// Marker replacing images when captioning produced nothing.
///
/// Parity: upstream's `[image stripped — vision fallback exhausted]`.
pub const EXHAUSTED_MARKER: &str = "[image stripped — vision fallback exhausted]";

/// The vision subagent's system prompt, byte-for-byte with upstream.
///
/// Parity: `vision_fallback.py::_VISION_SUBAGENT_SYSTEM`.
pub const SYSTEM_PROMPT: &str = concat!(
    "You are a vision subagent for a text-only main agent. The main ",
    "agent invoked a tool that returned the image(s) attached. Their ",
    "intent (their reasoning + the tool call) is below. The intent ",
    "names a specific entity and target element — anchor your ",
    "description on that entity, locate the target element, and ",
    "provide its coordinates. Describe what the image shows in service ",
    "of their intent — concrete, factual, no speculation. If their ",
    "intent asks a yes/no question, answer it directly first.\n\n",
    "Coordinate labeling: the main agent uses fractional viewport ",
    "coordinates (x, y) in [0..1] — (0, 0) is the top-left of the ",
    "image, (1, 1) is the bottom-right — to drive its click / hover / ",
    "key-press tools. For every interactive element you mention ",
    "(button, link, input, checkbox, radio, dropdown, tab, menu item, ",
    "dialog control, icon), append its approximate centre as ",
    "``(fx, fy)`` immediately after the element's name or label, e.g. ",
    "``\"Submit\" button (0.83, 0.92)`` or ``profile avatar icon ",
    "(0.05, 0.07)``. Use two decimal places — more is false precision. ",
    "Skip coordinates for pure body text and decorative elements that ",
    "aren't clickable. If an element is partially off-screen or you ",
    "cannot reliably locate its centre, omit the coordinate rather ",
    "than guessing.\n\n",
    "Output plain text, no markdown, ≤ 600 words."
);

/// A produced caption and the configured model that produced it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caption {
    pub text: String,
    pub model: String,
}

/// A live vision slot: transport + model id + caption budget.
#[derive(Clone)]
pub struct ResolvedSlot {
    pub provider: Arc<dyn LlmProvider>,
    pub model: String,
    pub max_tokens: i64,
}

/// Re-resolve the live `vision_fallback` slot before every caption.
///
/// `None` means the slot is absent or unusable (no provider, no key).
///
/// Parity: upstream re-reads `configuration.json` per `caption_tool_image`
/// call; reference `visionfallback.Resolver`.
pub type Resolver = Arc<dyn Fn() -> Option<ResolvedSlot> + Send + Sync>;

/// Whether tool-result images should be routed through the vision fallback.
///
/// The trigger is the model catalogue's explicit `supports_vision: false`;
/// unknown models default to vision-capable. The `vision_fallback` config
/// block is the substitution model and does not widen the trigger.
///
/// Parity: `agent_loop.py::_vision_fallback_active`.
pub fn vision_fallback_active(model: &str) -> bool {
    if model.is_empty() {
        return false;
    }
    !hive_llm::capabilities::supports_image_tool_results(model).unwrap_or(true)
}

/// A configured vision slot from `configuration.json` (provider wiring is the
/// caller's job).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisionSlotConfig {
    pub model: String,
    pub api_base: Option<String>,
    pub api_key: SecretString,
    pub max_tokens: i64,
}

/// Resolve the configured vision-fallback slot, or `None` when the model is
/// unset or no API key resolves.
///
/// Parity: `config.py::get_vision_fallback_model` /
/// `get_vision_fallback_api_key` / `get_vision_fallback_api_base` plus
/// `get_aux_max_tokens`.
pub fn resolve_vision_slot(
    home: &Home,
    env: impl Fn(&str) -> Option<String>,
) -> Option<VisionSlotConfig> {
    let model = hive_conf::vision_fallback_model(home)?;
    if model.trim().is_empty() {
        return None;
    }
    let api_key = vision_fallback_api_key(home, env)?;
    if api_key.is_empty() {
        return None;
    }
    Some(VisionSlotConfig {
        model,
        api_base: hive_conf::vision_fallback_api_base(home),
        api_key: SecretString::new(api_key),
        max_tokens: hive_conf::aux_max_tokens(home),
    })
}

/// Resolve the vision-fallback API key.
///
/// Order: the `vision_fallback` section's literal `api_key`, then its
/// `api_key_env_var`, then the main `llm` section's `api_key` /
/// `api_key_env_var` / first `api_keys` entry (upstream falls back to
/// `get_api_key()`).
///
/// Parity: `config.py::get_vision_fallback_api_key`.
pub fn vision_fallback_api_key(
    home: &Home,
    env: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    if let Some(section) = hive_conf::section(home, "vision_fallback") {
        if let Some(key) = non_empty_string(section.get("api_key")) {
            return Some(key.to_string());
        }
        if let Some(name) = non_empty_string(section.get("api_key_env_var"))
            && let Some(value) = env(name).filter(|value| !value.is_empty())
        {
            return Some(value);
        }
    }
    if let Some(section) = hive_conf::section(home, "llm") {
        if let Some(key) = non_empty_string(section.get("api_key")) {
            return Some(key.to_string());
        }
        if let Some(name) = non_empty_string(section.get("api_key_env_var"))
            && let Some(value) = env(name).filter(|value| !value.is_empty())
        {
            return Some(value);
        }
    }
    hive_conf::api_keys(home).and_then(|keys| keys.into_iter().next())
}

fn non_empty_string(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// A configured captioner.
///
/// Either a fixed provider/model, or a [`Resolver`] that re-reads the slot per
/// caption (upstream's write semantics: a configuration PUT applies to the
/// next tool image without a session rebuild).
pub struct Captioner {
    provider: Option<Arc<dyn LlmProvider>>,
    model: String,
    max_tokens: i64,
    timeout: Duration,
    resolver: Option<Resolver>,
}

impl Captioner {
    /// Fixed-slot captioner; `None` when there is no transport or model.
    ///
    /// Parity: `visionfallback.New`.
    pub fn new(
        provider: Arc<dyn LlmProvider>,
        model: impl Into<String>,
        max_tokens: i64,
    ) -> Option<Self> {
        let model = model.into();
        if model.trim().is_empty() {
            return None;
        }
        Some(Self {
            provider: Some(provider),
            model,
            max_tokens,
            timeout: CAPTION_TIMEOUT,
            resolver: None,
        })
    }

    /// Per-caption resolver captioner (the live-session form).
    pub fn with_resolver(resolver: Resolver) -> Option<Self> {
        Some(Self {
            provider: None,
            model: String::new(),
            max_tokens: 0,
            timeout: CAPTION_TIMEOUT,
            resolver: Some(resolver),
        })
    }

    /// Override the per-call timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        if !timeout.is_zero() {
            self.timeout = timeout;
        }
        self
    }

    fn resolve(&self) -> Option<(Arc<dyn LlmProvider>, String, i64)> {
        if let Some(resolver) = &self.resolver {
            let slot = resolver()?;
            if slot.model.trim().is_empty() {
                return None;
            }
            return Some((slot.provider, slot.model, budget(slot.max_tokens)));
        }
        let provider = self.provider.as_ref()?.clone();
        if self.model.trim().is_empty() {
            return None;
        }
        Some((provider, self.model.clone(), budget(self.max_tokens)))
    }

    /// Ask the vision model to describe the images in service of `intent`.
    ///
    /// `None` on any failure — no provider, no deliverable image, empty
    /// response, transport error or timeout — so the caller falls back to
    /// [`EXHAUSTED_MARKER`] instead of failing the turn.
    ///
    /// Parity: `vision_fallback.py::caption_tool_image`.
    pub async fn caption(&self, intent: &str, images: &[Map<String, Value>]) -> Option<Caption> {
        let (provider, model, max_tokens) = self.resolve()?;
        let blocks = deliverable_image_blocks(images);
        if blocks.is_empty() {
            return None;
        }
        let mut parts = Vec::with_capacity(blocks.len() + 1);
        parts.push(serde_json::json!({"type": "text", "text": intent}));
        parts.extend(blocks.into_iter().map(Value::Object));
        let mut message = Map::new();
        message.insert("role".into(), Value::String("user".into()));
        message.insert("content".into(), Value::Array(parts));
        let request = CompletionRequest {
            messages: vec![message],
            system: SYSTEM_PROMPT.to_string(),
            max_tokens: Some(max_tokens),
            ..CompletionRequest::default()
        };
        let response = tokio::time::timeout(self.timeout, provider.acomplete(request))
            .await
            .ok()?
            .ok()?;
        let text = response.content.trim();
        if text.is_empty() {
            return None;
        }
        Some(Caption {
            text: text.to_string(),
            model,
        })
    }
}

fn budget(max_tokens: i64) -> i64 {
    if max_tokens > 0 {
        max_tokens
    } else {
        DEFAULT_AUX_MAX_TOKENS
    }
}

/// One attempt in a caption retry chain.
#[derive(Clone)]
pub struct CaptionSlot {
    pub provider: Arc<dyn LlmProvider>,
    pub model: String,
    pub max_tokens: i64,
    pub timeout: Option<Duration>,
}

/// Ordered caption attempts. The first non-empty caption wins; unusable slots
/// (empty model) are skipped without a call.
///
/// The configured-slot-only chain (one slot) is what upstream's
/// `_captioning_chain` builds; a multi-slot chain is available for callers
/// that carry an explicit fallback model.
pub struct CaptionChain {
    slots: Vec<CaptionSlot>,
}

impl CaptionChain {
    pub fn new(slots: Vec<CaptionSlot>) -> Self {
        Self { slots }
    }

    /// Number of configured attempts (including skipped ones).
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub async fn caption(&self, intent: &str, images: &[Map<String, Value>]) -> Option<Caption> {
        for slot in &self.slots {
            if slot.model.trim().is_empty() {
                continue;
            }
            let mut captioner =
                Captioner::new(slot.provider.clone(), slot.model.clone(), slot.max_tokens)?;
            if let Some(timeout) = slot.timeout {
                captioner = captioner.with_timeout(timeout);
            }
            if let Some(caption) = captioner.caption(intent, images).await {
                return Some(caption);
            }
        }
        None
    }
}

/// Build the intent string handed to the vision subagent.
///
/// An explicit `intent` argument wins; a `hive-browser ... --intent=…` command
/// inside a terminal tool argument is next; otherwise the tool descriptor plus
/// the most recent assistant text carries the reasoning.
///
/// Parity: `vision_fallback.py::extract_intent_for_tool`.
pub fn intent_for_tool(
    tool_name: &str,
    tool_args: Option<&Map<String, Value>>,
    assistant_text: Option<&str>,
) -> String {
    let mut explicit = tool_args
        .and_then(|args| args.get("intent"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if explicit.is_empty()
        && let Some(command) = tool_args
            .and_then(|args| args.get("command"))
            .and_then(Value::as_str)
        && command.contains("hive-browser")
        && let Some(found) = extract_intent_flag(command)
    {
        explicit = found;
    }
    if !explicit.is_empty() {
        return format!("Agent intent: {explicit}");
    }

    let args_json = python_json(&Value::Object(tool_args.cloned().unwrap_or_default()));
    let args_json = truncate_with_ellipsis(&args_json, TOOL_ARGS_MAX_CHARS);
    let tool_line = format!("Called: {tool_name}({args_json})");

    let assistant = assistant_text.unwrap_or("").trim();
    let assistant = if assistant.is_empty() {
        "<no preceding reasoning>"
    } else {
        assistant
    };

    // Lengths are characters, as Python's len() counts them.
    let head = format!("{tool_line}\n\nReasoning before call:\n");
    let budget = INTENT_MAX_CHARS as i64 - head.chars().count() as i64;
    if budget < 100 {
        return truncate_chars(&head, INTENT_MAX_CHARS);
    }
    let assistant = if assistant.chars().count() as i64 > budget {
        format!(
            "{}…",
            truncate_chars(assistant, (budget - 1).max(0) as usize)
        )
    } else {
        assistant.to_string()
    };
    format!("{head}{assistant}")
}

fn extract_intent_flag(command: &str) -> Option<String> {
    let chars: Vec<char> = command.chars().collect();
    let needle: Vec<char> = "--intent".chars().collect();
    let mut index = 0;
    while index + needle.len() <= chars.len() {
        if chars[index..index + needle.len()] == needle[..] {
            let mut cursor = index + needle.len();
            match chars.get(cursor) {
                Some('=') => cursor += 1,
                Some(character) if character.is_whitespace() => {
                    while cursor < chars.len() && chars[cursor].is_whitespace() {
                        cursor += 1;
                    }
                }
                _ => {
                    index += 1;
                    continue;
                }
            }
            if cursor >= chars.len() {
                return None;
            }
            let first = chars[cursor];
            if (first == '"' || first == '\'')
                && let Some(offset) = chars[cursor + 1..].iter().position(|value| *value == first)
            {
                let token: String = chars[cursor + 1..cursor + 1 + offset].iter().collect();
                return Some(token.trim().to_string());
            }
            let end = chars[cursor..]
                .iter()
                .position(|value| value.is_whitespace())
                .map(|offset| cursor + offset)
                .unwrap_or(chars.len());
            let token: String = chars[cursor..end].iter().collect();
            return Some(
                token
                    .trim_matches(|value| value == '"' || value == '\'')
                    .trim()
                    .to_string(),
            );
        }
        index += 1;
    }
    None
}

/// Keep only blocks a vision endpoint can fetch (data: URIs). A `hive://` or
/// other non-fetchable reference would fail the whole request, so it is
/// dropped.
///
/// Parity: `vision_fallback.py::caption_tool_image` attachment filter.
fn deliverable_image_blocks(images: &[Map<String, Value>]) -> Vec<Map<String, Value>> {
    images
        .iter()
        .filter(|block| match block.get("type").and_then(Value::as_str) {
            Some("image_url") => {
                let url = block
                    .get("image_url")
                    .and_then(Value::as_object)
                    .and_then(|image| image.get("url"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                url.starts_with("data:image/") || url.starts_with("data:application/pdf")
            }
            Some("file") => block
                .get("file")
                .and_then(Value::as_object)
                .and_then(|file| file.get("file_data"))
                .and_then(Value::as_str)
                .is_some_and(|data| data.starts_with("data:application/pdf")),
            _ => false,
        })
        .cloned()
        .collect()
}

/// Render a JSON value the way Python's `json.dumps(default=str)` does:
/// `", "` / `": "` separators and `ensure_ascii=True`. Maps keep insertion
/// order (serde_json's `preserve_order`), matching Python's dict order.
///
/// Parity: `vision_fallback.py::extract_intent_for_tool`.
fn python_json(value: &Value) -> String {
    let mut out = String::new();
    write_python_json(&mut out, value);
    out
}

fn write_python_json(out: &mut String, value: &Value) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::String(text) => write_python_json_string(out, text),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                out.push_str(&int.to_string());
            } else if let Some(uint) = number.as_u64() {
                out.push_str(&uint.to_string());
            } else if let Some(float) = number.as_f64() {
                out.push_str(&python_number(float));
            } else {
                out.push_str("null");
            }
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_python_json(out, item);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_python_json_string(out, key);
                out.push_str(": ");
                write_python_json(out, item);
            }
            out.push('}');
        }
    }
}

/// Python's `repr()` for the floats a parsed tool call carries: decimal form
/// for exponents in [-4, 15], scientific otherwise, and `10.0` keeps its
/// `.0`.
fn python_number(value: f64) -> String {
    if !value.is_finite() {
        return "null".to_string();
    }
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0.0".to_string()
        } else {
            "0.0".to_string()
        };
    }
    let exponent = value.abs().log10().floor() as i32;
    if !(-4..16).contains(&exponent) {
        return python_scientific(value);
    }
    if value == value.trunc() {
        format!("{value:.1}")
    } else {
        format!("{value}")
    }
}

fn python_scientific(value: f64) -> String {
    let formatted = format!("{value:e}");
    let (mantissa, exponent) = formatted
        .split_once('e')
        .unwrap_or((formatted.as_str(), "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    format!(
        "{mantissa}e{}{:02}",
        if exponent < 0 { "-" } else { "+" },
        exponent.unsigned_abs()
    )
}

/// Python's `json.dumps(ensure_ascii=True)` escaping: the JSON shortcuts,
/// `\u00XX` for other control characters, and `\uXXXX` (lowercase, surrogate
/// pairs above the BMP) for every non-ASCII rune. `<`, `>` and `&` stay
/// literal, unlike Go's `json.Marshal`.
fn write_python_json_string(out: &mut String, text: &str) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            value if (value as u32) < 0x20 || value == '\u{7f}' => {
                out.push_str(&format!("\\u{:04x}", value as u32));
            }
            value if (value as u32) < 0x80 => out.push(value),
            value if (value as u32) <= 0xFFFF => {
                out.push_str(&format!("\\u{:04x}", value as u32));
            }
            value => {
                let adjusted = value as u32 - 0x1_0000;
                let high = 0xD800 + (adjusted >> 10);
                let low = 0xDC00 + (adjusted & 0x3FF);
                out.push_str(&format!("\\u{high:04x}\\u{low:04x}"));
            }
        }
    }
    out.push('"');
}

fn truncate_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn truncate_with_ellipsis(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        text.to_string()
    } else {
        format!("{}…", truncate_chars(text, limit))
    }
}

fn number_as_float(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        Value::Bool(flag) => Some(if *flag { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// Pull a `crop_box` (`[vx0, vy0, vx1, vy1]`) out of an image tool's JSON text
/// envelope.
///
/// `None` for a plain viewport screenshot (no crop box, or one covering the
/// whole viewport) and for any parse failure.
///
/// Parity: `vision_fallback.py::crop_box_from_tool_result`.
pub fn crop_box_from_tool_result(tool_result_text: Option<&str>) -> Option<[f64; 4]> {
    let text = tool_result_text?.trim();
    if text.is_empty() {
        return None;
    }
    let meta: Value = serde_json::from_str(text).ok()?;
    let Value::Object(meta) = meta else {
        return None;
    };
    let raw = meta.get("crop_box")?.as_array()?;
    if raw.len() != 4 {
        return None;
    }
    let box_values = [
        number_as_float(&raw[0])?,
        number_as_float(&raw[1])?,
        number_as_float(&raw[2])?,
        number_as_float(&raw[3])?,
    ];
    if box_values[2] - box_values[0] <= 0.0 || box_values[3] - box_values[1] <= 0.0 {
        return None;
    }
    if box_values[0].abs() < 1e-6
        && box_values[1].abs() < 1e-6
        && (box_values[2] - 1.0).abs() < 1e-6
        && (box_values[3] - 1.0).abs() < 1e-6
    {
        return None;
    }
    Some(box_values)
}

/// Rewrite the subagent's `(fx, fy)` labels from crop-relative fractions into
/// full-viewport fractions.
///
/// A no-op when the result carries no crop box or the caption has no
/// coordinate labels.
///
/// Parity: `vision_fallback.py::remap_caption_for_crop`.
pub fn remap_caption_for_crop(caption: &str, tool_result_text: Option<&str>) -> String {
    let Some([x0, y0, x1, y1]) = crop_box_from_tool_result(tool_result_text) else {
        return caption.to_string();
    };
    let width = x1 - x0;
    let height = y1 - y0;
    let chars: Vec<char> = caption.chars().collect();
    let mut out = String::with_capacity(caption.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '('
            && let Some((fx, fy, end)) = parse_coordinate_label(&chars, index)
            && (0.0..=1.0).contains(&fx)
            && (0.0..=1.0).contains(&fy)
        {
            out.push('(');
            out.push_str(&python_float_repr(round4(x0 + fx * width)));
            out.push_str(", ");
            out.push_str(&python_float_repr(round4(y0 + fy * height)));
            out.push(')');
            index = end;
            continue;
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

/// Parse `(\s*comp\s*,\s*comp\s*)` at `start`; returns `(fx, fy, end_index)`.
fn parse_coordinate_label(chars: &[char], start: usize) -> Option<(f64, f64, usize)> {
    let mut cursor = start + 1; // '('
    skip_whitespace(chars, &mut cursor);
    let (fx, next) = parse_coordinate_component(chars, cursor)?;
    cursor = next;
    skip_whitespace(chars, &mut cursor);
    if chars.get(cursor) != Some(&',') {
        return None;
    }
    cursor += 1;
    skip_whitespace(chars, &mut cursor);
    let (fy, next) = parse_coordinate_component(chars, cursor)?;
    cursor = next;
    skip_whitespace(chars, &mut cursor);
    if chars.get(cursor) != Some(&')') {
        return None;
    }
    Some((fx, fy, cursor + 1))
}

fn skip_whitespace(chars: &[char], cursor: &mut usize) {
    while *cursor < chars.len() && chars[*cursor].is_whitespace() {
        *cursor += 1;
    }
}

/// `\d?\.\d+| [01]` — a decimal fractional label or a bare 0/1.
fn parse_coordinate_component(chars: &[char], start: usize) -> Option<(f64, usize)> {
    // Decimal first, matching the regex alternative order.
    let decimal_dot = if chars.get(start).is_some_and(char::is_ascii_digit) {
        (chars.get(start + 1) == Some(&'.')).then_some(start + 2)
    } else if chars.get(start) == Some(&'.') {
        Some(start + 1)
    } else {
        None
    };
    if let Some(digits_start) = decimal_dot {
        let mut end = digits_start;
        while chars.get(end).is_some_and(char::is_ascii_digit) {
            end += 1;
        }
        if end > digits_start {
            let text: String = chars[start..end].iter().collect();
            let text = if text.starts_with('.') {
                format!("0{text}")
            } else {
                text
            };
            return Some((text.parse().ok()?, end));
        }
    }
    match chars.get(start) {
        Some(&'0') => Some((0.0, start + 1)),
        Some(&'1') => Some((1.0, start + 1)),
        _ => None,
    }
}

fn round4(value: f64) -> f64 {
    (value * 10_000.0).round() / 10_000.0
}

/// Python `str(float)` shape: integral values keep a `.0`.
fn python_float_repr(value: f64) -> String {
    if value == 0.0 && value.is_sign_negative() {
        return "-0.0".to_string();
    }
    if value == value.trunc() {
        format!("{value:.1}")
    } else {
        format!("{value}")
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use hive_llm::{LlmError, LlmResponse};

    use super::*;

    struct FakeProvider {
        model: String,
        content: String,
        fail: bool,
        calls: Mutex<Vec<CompletionRequest>>,
    }

    impl FakeProvider {
        fn new(content: &str) -> Self {
            Self {
                model: "fake/vision".into(),
                content: content.into(),
                fail: false,
                calls: Mutex::new(Vec::new()),
            }
        }

        fn failing() -> Self {
            Self {
                fail: true,
                ..Self::new("")
            }
        }

        fn calls(&self) -> Vec<CompletionRequest> {
            let calls = self
                .calls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            calls.clone()
        }
    }

    impl LlmProvider for FakeProvider {
        fn model_name(&self) -> &str {
            &self.model
        }

        fn complete(&self, request: CompletionRequest) -> hive_llm::LlmResult<LlmResponse> {
            self.calls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(request.clone());
            if self.fail {
                return Err(LlmError::provider("boom"));
            }
            Ok(LlmResponse::new(self.content.clone(), self.model.clone()))
        }
    }

    fn block(value: Value) -> Map<String, Value> {
        value.as_object().cloned().expect("object block")
    }

    fn png_block() -> Map<String, Value> {
        block(serde_json::json!({
            "type": "image_url",
            "image_url": {"url": "data:image/png;base64,AAAA"}
        }))
    }

    fn pdf_block() -> Map<String, Value> {
        block(serde_json::json!({
            "type": "file",
            "file": {"file_data": "data:application/pdf;base64,JVBE", "filename": "doc.pdf"}
        }))
    }

    fn hive_replay_block() -> Map<String, Value> {
        block(serde_json::json!({
            "type": "image_url",
            "image_url": {"url": "hive://attachments/old.png"}
        }))
    }

    // Parity: core/tests/test_vision_fallback.py::TestCropBoxExtraction::test_returns_crop_box_when_present
    #[test]
    fn reads_a_crop_box() {
        assert_eq!(
            crop_box_from_tool_result(Some(r#"{"ok": true, "crop_box": [0.6, 0.1, 0.8, 0.3]}"#)),
            Some([0.6, 0.1, 0.8, 0.3])
        );
    }

    // Parity: core/tests/test_vision_fallback.py::TestCropBoxExtraction (degenerate inputs)
    #[test]
    fn rejects_degenerate_crop_boxes() {
        for raw in [
            r#"{"ok": true, "crop_box": [0, 0, 1, 1]}"#,
            r#"{"ok": true, "cssWidth": 800}"#,
            "",
            "not json",
            "[1, 2, 3]",
            r#"{"crop_box": [0, 0]}"#,
            r#"{"crop_box": [0.5, 0.5, 0.5, 0.8]}"#,
        ] {
            assert_eq!(crop_box_from_tool_result(Some(raw)), None, "{raw:?}");
        }
        assert_eq!(crop_box_from_tool_result(None), None);
    }

    // Parity: core/tests/test_vision_fallback.py::TestCaptionRemap
    #[test]
    fn remaps_crop_coordinates_into_viewport_space() {
        let meta = r#"{"action": "zoom", "crop_box": [0.6, 0.1, 0.8, 0.3]}"#;
        let caption = r#"The "Submit" button (0.5, 0.5) and a link (0.0, 1.0)."#;
        let remapped = remap_caption_for_crop(caption, Some(meta));
        assert!(remapped.contains("(0.7, 0.2)"), "{remapped}");
        assert!(remapped.contains("(0.6, 0.3)"), "{remapped}");
    }

    // Parity: core/tests/test_vision_fallback.py::TestCaptionRemap::test_non_coordinate_parens_untouched
    #[test]
    fn leaves_non_coordinate_parentheses_alone() {
        let meta = r#"{"crop_box": [0.6, 0.1, 0.8, 0.3]}"#;
        let caption = "Captured at (1920, 1080) — button (0.5, 0.5).";
        let remapped = remap_caption_for_crop(caption, Some(meta));
        assert!(remapped.contains("(1920, 1080)"), "{remapped}");
        assert!(remapped.contains("(0.7, 0.2)"), "{remapped}");
    }

    // Parity: core/tests/test_vision_fallback.py::TestCaptionRemap::test_full_viewport_caption_unchanged
    #[test]
    fn full_viewport_and_missing_crop_are_noops() {
        let caption = "Button (0.5, 0.5).";
        assert_eq!(
            remap_caption_for_crop(caption, Some(r#"{"crop_box": [0, 0, 1, 1]}"#)),
            caption
        );
        assert_eq!(
            remap_caption_for_crop(caption, Some(r#"{"cssWidth": 800}"#)),
            caption
        );
        assert_eq!(remap_caption_for_crop(caption, None), caption);
        assert_eq!(remap_caption_for_crop(caption, Some("not json")), caption);
    }

    // Parity: core/tests/test_vision_fallback.py::TestDrainInjectionFilter::test_image_url_with_data_uri_kept
    #[tokio::test]
    async fn caption_calls_the_vision_model() {
        let provider = Arc::new(FakeProvider::new(r#" "Submit" button (0.83, 0.92)"#));
        let captioner =
            Captioner::new(provider.clone(), "gemini/gemini-3-flash", 640).expect("captioner");
        let caption = captioner
            .caption("Agent intent: click submit", &[png_block(), pdf_block()])
            .await
            .expect("caption");
        assert_eq!(caption.text, r#""Submit" button (0.83, 0.92)"#);
        assert_eq!(caption.model, "gemini/gemini-3-flash");

        let calls = provider.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].max_tokens, Some(640));
        assert!(calls[0].system.contains("fractional viewport"));
        assert!(calls[0].system.contains("(fx, fy)"));
        assert_eq!(calls[0].messages.len(), 1);
        let content = calls[0].messages[0]["content"].as_array().expect("parts");
        assert_eq!(content.len(), 3);
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[1]["type"], "image_url");
        assert_eq!(content[2]["type"], "file");
    }

    // Parity: core/tests/test_vision_fallback.py::TestDrainInjectionFilter (mixed/non-data-uri)
    #[tokio::test]
    async fn drops_non_fetchable_images() {
        let provider = Arc::new(FakeProvider::new("caption"));
        let captioner =
            Captioner::new(provider.clone(), "gemini/gemini-3-flash", 0).expect("captioner");
        assert!(
            captioner
                .caption("intent", &[png_block(), hive_replay_block(), pdf_block()])
                .await
                .is_some()
        );
        let parts = provider.calls()[0].messages[0]["content"]
            .as_array()
            .expect("parts")
            .clone();
        assert_eq!(parts.len(), 3);

        let provider = Arc::new(FakeProvider::new("caption"));
        let captioner =
            Captioner::new(provider.clone(), "gemini/gemini-3-flash", 0).expect("captioner");
        assert!(
            captioner
                .caption("intent", &[hive_replay_block()])
                .await
                .is_none()
        );
        assert!(provider.calls().is_empty());
    }

    // Parity-exempt: upstream's caption failure paths have no unit test; this
    // pins the silent-degradation contract the port mirrors.
    #[tokio::test]
    async fn caption_degrades_silently() {
        let images = [png_block()];
        let failing = Arc::new(FakeProvider::failing());
        let captioner = Captioner::new(failing, "gemini/flash", 0).expect("captioner");
        assert!(captioner.caption("i", &images).await.is_none());

        let blank = Arc::new(FakeProvider::new("   "));
        let captioner = Captioner::new(blank, "gemini/flash", 0).expect("captioner");
        assert!(captioner.caption("i", &images).await.is_none());

        assert!(Captioner::new(Arc::new(FakeProvider::new("x")), "", 0).is_none());
        let missing: Option<Captioner> = None;
        assert!(missing.is_none());
    }

    // Parity-exempt: `extract_intent_for_tool` has no upstream unit test; this
    // pins the three sources the port mirrors.
    #[test]
    fn builds_intent_from_three_sources() {
        let explicit = serde_json::json!({"intent": "  click submit  "});
        assert_eq!(
            intent_for_tool("browser_screenshot", explicit.as_object(), None),
            "Agent intent: click submit"
        );

        let command = serde_json::json!({
            "command": r#"hive-browser interact --intent="open the invoice" --coordinate 0.5,0.5"#
        });
        assert_eq!(
            intent_for_tool("terminal_exec", command.as_object(), None),
            "Agent intent: open the invoice"
        );

        let args = serde_json::json!({"path": "/tmp/a.png"});
        let fallback = intent_for_tool(
            "browser_screenshot",
            args.as_object(),
            Some("looking for the invoice"),
        );
        assert!(fallback.contains("Called: browser_screenshot("));
        assert!(fallback.contains("looking for the invoice"));

        let empty = intent_for_tool("browser_screenshot", None, None);
        assert!(empty.contains("<no preceding reasoning>"));
    }

    // Parity: framework/agent_loop/internals/vision_fallback.py::extract_intent_for_tool
    // (Python json.dumps spacing, ensure_ascii and control-character shortcuts).
    #[test]
    fn intent_json_matches_python_dumps() {
        let cases = [
            (
                "attach_file",
                serde_json::json!({"paths": ["/tmp/a.png"]}),
                "Called: attach_file({\"paths\": [\"/tmp/a.png\"]})\n\nReasoning before call:\n<no preceding reasoning>",
            ),
            (
                "attach_file",
                serde_json::json!({"note": "中文 <&>", "paths": ["/tmp/截图.png"]}),
                "Called: attach_file({\"note\": \"\\u4e2d\\u6587 <&>\", \"paths\": [\"/tmp/\\u622a\\u56fe.png\"]})\n\nReasoning before call:\n<no preceding reasoning>",
            ),
            (
                "tool",
                serde_json::json!({"z": null, "b": true, "n": 10, "f": 1.5}),
                "Called: tool({\"z\": null, \"b\": true, \"n\": 10, \"f\": 1.5})\n\nReasoning before call:\n<no preceding reasoning>",
            ),
            (
                "tool",
                serde_json::json!({"text": "a\tb\nc\"d\\e"}),
                "Called: tool({\"text\": \"a\\tb\\nc\\\"d\\\\e\"})\n\nReasoning before call:\n<no preceding reasoning>",
            ),
        ];
        for (tool, args, want) in cases {
            assert_eq!(
                intent_for_tool(tool, args.as_object(), None),
                want,
                "{tool}"
            );
        }
    }

    // Parity: visionfallback_hotswap_test.go::TestCaptionerResolvesTheSlotPerCaption
    // (upstream re-reads configuration.json per caption call).
    #[tokio::test]
    async fn resolver_rereads_the_slot_per_caption() {
        let first = Arc::new(FakeProvider::new("first caption"));
        let second = Arc::new(FakeProvider::new("second caption"));
        let shared = Arc::new(Mutex::new((first.clone(), "openai/caption-1".to_string())));
        let resolve: Resolver = {
            let shared = shared.clone();
            Arc::new(move || {
                let (provider, model) = shared
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                Some(ResolvedSlot {
                    provider,
                    model,
                    max_tokens: 512,
                })
            })
        };
        let captioner = Captioner::with_resolver(resolve).expect("captioner");

        let first_caption = captioner
            .caption("what is shown?", &[png_block()])
            .await
            .expect("first");
        assert_eq!(first_caption.text, "first caption");
        assert_eq!(first.calls().len(), 1);
        assert!(second.calls().is_empty());

        *shared
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            (second.clone(), "openai/caption-2".to_string());
        let second_caption = captioner
            .caption("and now?", &[png_block()])
            .await
            .expect("second");
        assert_eq!(second_caption.text, "second caption");
        assert_eq!(second_caption.model, "openai/caption-2");
        assert_eq!(first.calls().len(), 1);
        assert_eq!(second.calls().len(), 1);
    }

    // Parity-exempt: upstream's no-key skip branch has no unit test; this pins
    // the `None` resolver → no caption/no call contract.
    #[tokio::test]
    async fn resolver_reports_an_unusable_slot() {
        let calls = Arc::new(Mutex::new(0usize));
        let calls_for_resolver = calls.clone();
        let resolve: Resolver = Arc::new(move || {
            *calls_for_resolver
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) += 1;
            None
        });
        let captioner = Captioner::with_resolver(resolve).expect("captioner");
        assert!(captioner.caption("intent", &[png_block()]).await.is_none());
        assert_eq!(
            *calls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
            1
        );
    }

    // Parity: agent_loop.py::_vision_fallback_active
    #[test]
    fn capability_gate_uses_the_catalog() {
        assert!(vision_fallback_active("deepseek/deepseek-reasoner"));
        assert!(!vision_fallback_active("claude-sonnet-4-5-20250929"));
        assert!(!vision_fallback_active("gpt-5.5"));
        assert!(!vision_fallback_active(""));
        assert!(!vision_fallback_active("some-future-model"));
    }

    // Parity-exempt: the configured+fallback attempt order is the port's
    // retry-chain seam; upstream's current chain is the configured slot alone.
    #[tokio::test]
    async fn caption_chain_tries_slots_in_order() {
        let failing = Arc::new(FakeProvider::failing());
        let backup = Arc::new(FakeProvider::new("backup caption"));
        let skipped = Arc::new(FakeProvider::new("never"));
        let chain = CaptionChain::new(vec![
            CaptionSlot {
                provider: failing.clone(),
                model: "first/vision".into(),
                max_tokens: 100,
                timeout: None,
            },
            CaptionSlot {
                provider: skipped.clone(),
                model: "   ".into(),
                max_tokens: 100,
                timeout: None,
            },
            CaptionSlot {
                provider: backup.clone(),
                model: "backup/vision".into(),
                max_tokens: 200,
                timeout: Some(Duration::from_millis(500)),
            },
        ]);
        let caption = chain
            .caption("intent", &[png_block()])
            .await
            .expect("backup caption");
        assert_eq!(caption.text, "backup caption");
        assert_eq!(caption.model, "backup/vision");
        assert_eq!(failing.calls().len(), 1);
        assert!(skipped.calls().is_empty());
        assert_eq!(backup.calls().len(), 1);
    }

    // Parity: config.py::get_vision_fallback_model / api_key resolution
    #[test]
    fn resolves_the_configured_slot_and_key() {
        let directory = tempfile::tempdir().expect("tempdir");
        let home = Home::new(directory.path());
        std::fs::write(
            home.configuration_file(),
            serde_json::json!({
                "vision_fallback": {
                    "provider": "gemini",
                    "model": "gemini-3-flash-preview",
                    "api_key": "literal-key",
                    "api_base": "https://vision.example"
                },
                "llm": {"aux_max_tokens": 512}
            })
            .to_string(),
        )
        .expect("write config");
        let slot = resolve_vision_slot(&home, |_| None).expect("slot");
        assert_eq!(slot.model, "gemini/gemini-3-flash-preview");
        assert_eq!(slot.api_base.as_deref(), Some("https://vision.example"));
        assert_eq!(slot.api_key.expose(), "literal-key");
        assert_eq!(slot.max_tokens, 512);
    }

    #[test]
    fn no_key_means_no_slot() {
        let directory = tempfile::tempdir().expect("tempdir");
        let home = Home::new(directory.path());
        std::fs::write(
            home.configuration_file(),
            serde_json::json!({
                "vision_fallback": {"provider": "gemini", "model": "gemini-3-flash-preview"}
            })
            .to_string(),
        )
        .expect("write config");
        assert_eq!(resolve_vision_slot(&home, |_| None), None);
        assert_eq!(vision_fallback_api_key(&home, |_| None), None);
    }

    #[test]
    fn resolves_the_key_from_its_env_var() {
        let directory = tempfile::tempdir().expect("tempdir");
        let home = Home::new(directory.path());
        std::fs::write(
            home.configuration_file(),
            serde_json::json!({
                "vision_fallback": {
                    "provider": "gemini",
                    "model": "gemini-3-flash-preview",
                    "api_key_env_var": "MY_VISION_KEY"
                }
            })
            .to_string(),
        )
        .expect("write config");
        let key = vision_fallback_api_key(&home, |name| {
            (name == "MY_VISION_KEY").then(|| "env-key".to_string())
        });
        assert_eq!(key.as_deref(), Some("env-key"));
        let slot = resolve_vision_slot(&home, |name| {
            (name == "MY_VISION_KEY").then(|| "env-key".to_string())
        })
        .expect("slot");
        assert_eq!(slot.api_key.expose(), "env-key");
    }
}
