//! Queen routing selection (the CEO classifier) and colony-name selection.
//!
//! Trace: RT-10. Parity: `framework/agents/queen/queen_profiles.py`
//! (`select_queen_with_reason`, `select_queen`, `select_queen_and_colony`,
//! `_queen_selector_system_prompt`, `_colony_selector_system_prompt`,
//! `_allowed_queen_ids`, `_sanitize_colony_name`, `_slugify`).
//! Reference: `go_hive/go-hive/internal/queen` (`selector.go`).
//!
//! The classifier itself is a single non-streaming LLM call; the crate takes
//! [`hive_llm::LlmProvider`], so tests inject a scripted provider and no code
//! path opens a socket (ADR-012).

use std::collections::BTreeSet;

use hive_llm::{CompletionRequest, LlmProvider};
use serde_json::{Map, Value};

use crate::profile::DEFAULT_QUEEN_IDS;

/// A routing decision plus the reason, for diagnostics.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueenSelection {
    pub queen_id: String,
    pub reason: String,
}

/// A colony-session routing decision (queen + proposed colony slug).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColonySessionSelection {
    pub queen_id: String,
    pub colony_name: String,
    pub reason: String,
}

/// The fallback queen (`_DEFAULT_QUEEN_ID`).
pub const DEFAULT_QUEEN_ID: &str = "queen_growth";
/// The fallback colony slug.
pub const DEFAULT_COLONY_NAME: &str = "new_colony";
/// Longest colony name accepted on disk.
pub const COLONY_NAME_MAX_LEN: usize = 64;

/// One-line domain blurb per default queen, used to build the selector prompt.
///
/// Parity: `queen_profiles.py::_QUEEN_SELECTOR_DESCRIPTIONS`.
pub const QUEEN_SELECTOR_DESCRIPTIONS: [(&str, &str); 13] = [
    (
        "queen_brand_design",
        "Brand identity, visual design, UX, design systems, creative direction, messaging",
    ),
    (
        "queen_content_creation",
        "Content strategy, copywriting, short-form video, social media, brand storytelling, editorial calendars",
    ),
    (
        "queen_finance_fundraising",
        "Financial modeling, fundraising, investor relations, cap tables, unit economics, budgeting",
    ),
    (
        "queen_growth",
        "User acquisition, retention, growth experiments, PLG, marketing funnels, analytics, brand and demand",
    ),
    (
        "queen_lead_gen",
        "Lead generation, offer design, paid acquisition, list building, inbound/demand capture, ICP, lead qualification",
    ),
    (
        "queen_legal",
        "Contracts, IP, compliance, corporate governance, employment law, regulatory matters",
    ),
    (
        "queen_market_research",
        "Market sizing (TAM/SAM), competitive analysis, customer interviews, surveys, trend forecasting, positioning research",
    ),
    (
        "queen_operations",
        "Founder coaching, strategic decisions, leadership challenges, company growth, pivots",
    ),
    (
        "queen_outbound",
        "Outbound prospecting on LinkedIn/Twitter/email, cold sequences, ICP definition, deliverability, reply-rate optimization",
    ),
    (
        "queen_product_strategy",
        "Product vision, roadmapping, user research, feature prioritization, go-to-market",
    ),
    (
        "queen_sales",
        "The CRM itself — pipeline stages, fields, the shape of the sales process — plus pipeline and forecast ownership, deal qualification, enterprise/mid-market selling, sales coaching, comp design, channel and partnership sales",
    ),
    (
        "queen_talent",
        "Hiring, recruiting, team building, culture, compensation, organizational design",
    ),
    (
        "queen_technology",
        "Technical architecture, software engineering, infrastructure, DevOps, system design",
    ),
];

fn description_for(queen_id: &str) -> Option<&'static str> {
    QUEEN_SELECTOR_DESCRIPTIONS
        .iter()
        .find(|(id, _)| *id == queen_id)
        .map(|(_, description)| *description)
}

/// Queens the selector may pick from.
///
/// Parity: `_allowed_queen_ids`: the caller's active set restricted to known
/// defaults still in the catalog; `None`/empty falls back to the full catalog.
/// With every default removed there is still someone to route to.
pub fn allowed_queen_ids(
    active_queen_ids: Option<&[String]>,
    removed: &BTreeSet<String>,
) -> Vec<String> {
    let catalog: Vec<String> = DEFAULT_QUEEN_IDS
        .iter()
        .filter(|id| !removed.contains(**id))
        .map(|id| (*id).to_string())
        .collect();
    let catalog = if catalog.is_empty() {
        DEFAULT_QUEEN_IDS
            .iter()
            .map(|id| (*id).to_string())
            .collect()
    } else {
        catalog
    };
    let allowed: Vec<String> = active_queen_ids
        .unwrap_or(&[])
        .iter()
        .filter(|id| catalog.contains(id))
        .cloned()
        .collect();
    if allowed.is_empty() { catalog } else { allowed }
}

const SELECTOR_REPLY_BLOCK: &str = "Reply with ONLY a valid JSON object — no markdown, no prose:\n{\"reason\": \"<reason and thinking of selecting who will take the request>\", \"queen_id\": \"<one of the IDs above>\"}";

/// Build the queen-selector system prompt.
///
/// Parity: `_queen_selector_system_prompt`.
pub fn queen_selector_system_prompt(allowed_ids: &[String]) -> String {
    let queen_lines: Vec<String> = allowed_ids
        .iter()
        .map(|id| {
            let description = description_for(id).unwrap_or(id.as_str());
            format!("- {id}: {description}")
        })
        .collect();
    format!(
        "You are a routing classifier acting as the CEO of the company.\n\n\
         Treat the incoming request as something you personally want to accomplish.\n\
         Select the single best-matching queen identity from the list below to take on that goal.\n\n\
         Queens:\n{}\n\n\
         {SELECTOR_REPLY_BLOCK}\n\n\
         Rules:\n\
         - Think about the request from the CEO's perspective: this is your goal and you need the best queen to own it.\n\
         - Pick the queen whose domain most directly applies to the goal.\n\
         - If the request spans multiple domains, pick the one most central to the ask.\n\
         - The reason must briefly explain why that queen should take this request.\n",
        queen_lines.join("\n")
    )
}

const COLONY_REPLY_BLOCK: &str = "You are also spinning up a dedicated colony (a project workspace) to own this goal.\nGive the colony a short, human-friendly name that captures the goal.\n\nReply with ONLY a valid JSON object — no markdown, no prose:\n{\"reason\": \"<why this queen and colony name>\", \"queen_id\": \"<one of the IDs above>\", \"colony_name\": \"<lowercase_snake_case slug, e.g. fintech_competitor_research>\"}";

/// Build the colony-selector system prompt.
///
/// Parity: `_colony_selector_system_prompt`.
pub fn colony_selector_system_prompt(allowed_ids: &[String]) -> String {
    let base = queen_selector_system_prompt(allowed_ids);
    let replaced = base.replace(SELECTOR_REPLY_BLOCK, COLONY_REPLY_BLOCK);
    format!(
        "{replaced}\n- colony_name must be lowercase letters, digits, and underscores only (e.g. 'morning_hn_digest'), max 64 characters, derived from the goal."
    )
}

/// Coerce an LLM-proposed colony name into a valid on-disk slug.
///
/// Parity: `_sanitize_colony_name`: lowercase, runs of disallowed characters
/// become one underscore, trim underscores, clamp to 64, fallback when empty.
pub fn sanitize_colony_name(raw: &str, fallback: &str) -> String {
    let mut slug = String::new();
    let mut pending = false;
    for ch in raw.trim().to_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            if pending && !slug.is_empty() {
                slug.push('_');
            }
            pending = false;
            slug.push(ch);
        } else {
            pending = true;
        }
    }
    slug = slug.trim_matches('_').to_string();
    if slug.len() > COLONY_NAME_MAX_LEN {
        slug.truncate(COLONY_NAME_MAX_LEN);
        slug = slug.trim_end_matches('_').to_string();
    }
    if slug.is_empty()
        || !slug
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
    {
        fallback.to_string()
    } else {
        slug
    }
}

/// Whether a colony name is a valid on-disk slug (`^[a-z0-9_]+$`).
pub fn is_valid_colony_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
}

fn py_string(value: Option<&Value>) -> String {
    match value {
        // Missing key: upstream's `.get(key, "")` default.
        None => String::new(),
        // Present null: upstream `str(None)`.
        Some(Value::Null) => "None".to_string(),
        Some(Value::Bool(true)) => "True".to_string(),
        Some(Value::Bool(false)) => "False".to_string(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(_) => String::new(),
    }
}

/// Extract the first JSON object from a model reply.
///
/// Parity: the selector's preamble/fence tolerance (`raw` starting with `{`,
/// else first `{` through last `}`).
pub fn parse_json_object(raw: &str) -> Result<Map<String, Value>, String> {
    let raw = raw.trim();
    let candidate = if raw.starts_with('{') {
        raw.to_string()
    } else {
        match (raw.find('{'), raw.rfind('}')) {
            (Some(start), Some(end)) if end > start => raw[start..=end].to_string(),
            _ => raw.to_string(),
        }
    };
    match serde_json::from_str::<Value>(&candidate) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err("the classifier reply was not a JSON object".to_string()),
        // Parity-exempt: serde_json's diagnostic text; the fallback behaviour
        // and the reason prefix are the contract.
        Err(error) => Err(error.to_string()),
    }
}

fn fallback_selection(reason: String) -> QueenSelection {
    QueenSelection {
        queen_id: DEFAULT_QUEEN_ID.to_string(),
        reason,
    }
}

fn fallback_queen_id(allowed: &[String]) -> String {
    if allowed.iter().any(|id| id == DEFAULT_QUEEN_ID) {
        DEFAULT_QUEEN_ID.to_string()
    } else {
        allowed
            .first()
            .cloned()
            .unwrap_or_else(|| DEFAULT_QUEEN_ID.to_string())
    }
}

fn selection_request(user_message: &str, system: String, max_tokens: i64) -> CompletionRequest {
    let message = serde_json::json!({"role": "user", "content": user_message});
    CompletionRequest {
        messages: vec![message.as_object().cloned().unwrap_or_default()],
        system,
        tools: None,
        max_tokens: Some(max_tokens),
        response_format: None,
        json_mode: true,
        max_retries: None,
        system_dynamic_suffix: None,
    }
}

/// Classify a user message into the best-matching queen id and reason.
///
/// Parity: `select_queen_with_reason`. Falls back to `queen_growth` on an
/// empty message, an LLM error, invalid JSON, or an unknown id.
pub async fn select_queen_with_reason(
    llm: &dyn LlmProvider,
    user_message: &str,
    max_tokens: i64,
) -> QueenSelection {
    if user_message.trim().is_empty() {
        return fallback_selection(
            "User message was empty, so routing defaulted to queen_technology.".to_string(),
        );
    }
    let request = selection_request(
        user_message,
        queen_selector_system_prompt(&DEFAULT_QUEEN_IDS.map(str::to_string)),
        max_tokens,
    );
    let response = match llm.acomplete(request).await {
        Ok(response) => response,
        Err(error) => {
            return fallback_selection(format!(
                "Selection failed because the classifier errored: {error}"
            ));
        }
    };
    let raw = response.content.trim();
    let parsed = match parse_json_object(raw) {
        Ok(parsed) => parsed,
        Err(detail) => {
            return fallback_selection(format!(
                "Selection failed because the classifier returned invalid JSON: {detail}"
            ));
        }
    };
    let queen_id = py_string(parsed.get("queen_id")).trim().to_string();
    let mut reason = py_string(parsed.get("reason")).trim().to_string();
    if !DEFAULT_QUEEN_IDS.contains(&queen_id.as_str()) {
        let fallback_reason = if reason.is_empty() {
            format!(
                "Selection failed because the classifier returned unknown queen_id {queen_id:?}."
            )
        } else {
            reason
        };
        return fallback_selection(fallback_reason);
    }
    if reason.is_empty() {
        reason = format!("Classifier selected {queen_id} but did not provide an explicit reason.");
    }
    QueenSelection { queen_id, reason }
}

/// Classify a user message into a queen id.
pub async fn select_queen(llm: &dyn LlmProvider, user_message: &str, max_tokens: i64) -> String {
    select_queen_with_reason(llm, user_message, max_tokens)
        .await
        .queen_id
}

/// Pick the best queen AND a colony name in one call.
///
/// Parity: `select_queen_and_colony`. Only `active` (or the full catalog)
/// queens are offered; the fallback queen and a sanitized/default colony name
/// are used on any failure.
pub async fn select_queen_and_colony(
    llm: &dyn LlmProvider,
    user_message: &str,
    active_queen_ids: Option<&[String]>,
    removed: &BTreeSet<String>,
    max_tokens: i64,
) -> ColonySessionSelection {
    let allowed = allowed_queen_ids(active_queen_ids, removed);
    let fallback_id = fallback_queen_id(&allowed);
    if user_message.trim().is_empty() {
        return ColonySessionSelection {
            queen_id: fallback_id,
            colony_name: DEFAULT_COLONY_NAME.to_string(),
            reason: "User message was empty, so routing defaulted to the default queen."
                .to_string(),
        };
    }
    let request = selection_request(
        user_message,
        colony_selector_system_prompt(&allowed),
        max_tokens,
    );
    let response = match llm.acomplete(request).await {
        Ok(response) => response,
        Err(error) => {
            return ColonySessionSelection {
                queen_id: fallback_id,
                colony_name: DEFAULT_COLONY_NAME.to_string(),
                reason: format!("Selection failed because the classifier errored: {error}"),
            };
        }
    };
    let raw = response.content.trim();
    let parsed = match parse_json_object(raw) {
        Ok(parsed) => parsed,
        Err(detail) => {
            return ColonySessionSelection {
                queen_id: fallback_id,
                colony_name: DEFAULT_COLONY_NAME.to_string(),
                reason: format!(
                    "Selection failed because the classifier returned invalid JSON: {detail}"
                ),
            };
        }
    };
    let queen_id = py_string(parsed.get("queen_id")).trim().to_string();
    let mut reason = py_string(parsed.get("reason")).trim().to_string();
    let colony_name =
        sanitize_colony_name(&py_string(parsed.get("colony_name")), DEFAULT_COLONY_NAME);
    if !allowed.contains(&queen_id) {
        let fallback_reason = if reason.is_empty() {
            format!(
                "Selection failed because the classifier returned disallowed queen_id {queen_id:?}."
            )
        } else {
            reason
        };
        return ColonySessionSelection {
            queen_id: fallback_id,
            colony_name,
            reason: fallback_reason,
        };
    }
    if reason.is_empty() {
        reason = format!("Classifier selected {queen_id} but did not provide an explicit reason.");
    }
    ColonySessionSelection {
        queen_id,
        colony_name,
        reason,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use hive_llm::{LlmError, LlmResponse, LlmResult};

    use super::*;

    fn ids(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_string()).collect()
    }

    struct FakeLlm {
        content: String,
        fail: bool,
        seen: Mutex<Vec<(String, Option<i64>, bool)>>,
    }

    impl FakeLlm {
        fn new(content: &str) -> Self {
            Self {
                content: content.to_string(),
                fail: false,
                seen: Mutex::new(Vec::new()),
            }
        }

        fn failing() -> Self {
            Self {
                content: String::new(),
                fail: true,
                seen: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl LlmProvider for FakeLlm {
        fn model_name(&self) -> &str {
            "fake"
        }

        fn complete(&self, request: CompletionRequest) -> LlmResult<LlmResponse> {
            self.seen
                .lock()
                .unwrap()
                .push((request.system, request.max_tokens, request.json_mode));
            if self.fail {
                return Err(LlmError::provider("boom"));
            }
            Ok(LlmResponse {
                content: self.content.clone(),
                model: "fake".into(),
                ..LlmResponse::default()
            })
        }
    }

    fn removed(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| (*id).to_string()).collect()
    }

    #[test]
    fn allowed_ids_respect_active_and_removed() {
        let active = ids(&["queen_growth", "queen_nope", "queen_legal"]);
        let allowed = allowed_queen_ids(Some(&active), &removed(&["queen_legal"]));
        assert_eq!(allowed, vec!["queen_growth"]);

        let empty: Vec<String> = Vec::new();
        assert_eq!(
            allowed_queen_ids(Some(&empty), &BTreeSet::new()),
            DEFAULT_QUEEN_IDS.to_vec()
        );

        let all_removed: BTreeSet<String> = DEFAULT_QUEEN_IDS
            .iter()
            .map(|id| (*id).to_string())
            .collect();
        assert_eq!(
            allowed_queen_ids(None, &all_removed).len(),
            DEFAULT_QUEEN_IDS.len()
        );
    }

    #[test]
    fn selector_prompt_lists_only_allowed_queens() {
        let prompt = queen_selector_system_prompt(&ids(&["queen_growth"]));
        assert!(prompt.contains("- queen_growth: User acquisition"));
        assert!(!prompt.contains("queen_legal:"));
        assert!(prompt.contains("\"queen_id\": \"<one of the IDs above>\""));
        assert!(prompt.contains("You are a routing classifier acting as the CEO"));
    }

    #[test]
    fn colony_prompt_swaps_the_reply_block() {
        let prompt = colony_selector_system_prompt(&ids(&["queen_growth"]));
        assert!(prompt.contains("You are also spinning up a dedicated colony"));
        assert!(prompt.contains("\"colony_name\""));
        assert!(prompt.contains("colony_name must be lowercase letters"));
        assert!(!prompt.contains("<reason and thinking of selecting who will take the request>"));
    }

    #[test]
    fn colony_names_are_sanitized() {
        assert_eq!(
            sanitize_colony_name("Morning HN Digest!!", "fallback"),
            "morning_hn_digest"
        );
        assert_eq!(sanitize_colony_name("___hi___", "fallback"), "hi");
        assert_eq!(sanitize_colony_name("", "fallback"), "fallback");
        assert_eq!(sanitize_colony_name("李雷", "fallback"), "fallback");
        let long = "a".repeat(100);
        assert_eq!(sanitize_colony_name(&long, "fallback").len(), 64);
        assert!(is_valid_colony_name("abc_123"));
        assert!(!is_valid_colony_name("ABC"));
        assert!(!is_valid_colony_name(""));
    }

    #[test]
    fn parse_json_tolerates_preamble() {
        let map = parse_json_object("here you go {\"queen_id\":\"queen_legal\"} thanks").unwrap();
        assert_eq!(map["queen_id"], "queen_legal");
        assert!(parse_json_object("not json").is_err());
        assert!(parse_json_object("[1]").is_err());
    }

    #[tokio::test]
    async fn empty_message_routes_to_growth_without_calling_llm() {
        let llm = FakeLlm::new("{}");
        let selection = select_queen_with_reason(&llm, "   ", 128).await;
        assert_eq!(selection.queen_id, "queen_growth");
        assert!(selection.reason.contains("queen_technology"));
        assert!(llm.seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn valid_selection_preserves_id_and_reason() {
        let llm = FakeLlm::new("{\"queen_id\": \"queen_legal\", \"reason\": \"contracts 合同\"}");
        let selection = select_queen_with_reason(&llm, "review this contract", 321).await;
        assert_eq!(selection.queen_id, "queen_legal");
        assert_eq!(selection.reason, "contracts 合同");
        let seen = llm.seen.lock().unwrap();
        assert_eq!(seen[0].1, Some(321));
        assert!(seen[0].2, "json_mode must be on");
        assert!(seen[0].0.contains("routing classifier"));
    }

    #[tokio::test]
    async fn invalid_json_and_llm_error_fall_back() {
        let llm = FakeLlm::new("not json");
        let selection = select_queen_with_reason(&llm, "hi", 128).await;
        assert_eq!(selection.queen_id, "queen_growth");
        assert!(
            selection
                .reason
                .starts_with("Selection failed because the classifier returned invalid JSON")
        );

        let llm = FakeLlm::failing();
        let selection = select_queen_with_reason(&llm, "hi", 128).await;
        assert_eq!(selection.queen_id, "queen_growth");
        assert!(selection.reason.contains("classifier errored: boom"));
    }

    #[tokio::test]
    async fn unknown_id_falls_back_and_keeps_reason() {
        let llm = FakeLlm::new("{\"queen_id\": \"queen_nope\", \"reason\": \"why not\"}");
        let selection = select_queen_with_reason(&llm, "hi", 128).await;
        assert_eq!(selection.queen_id, "queen_growth");
        assert_eq!(selection.reason, "why not");

        let llm = FakeLlm::new("{\"queen_id\": \"queen_nope\"}");
        let selection = select_queen_with_reason(&llm, "hi", 128).await;
        assert!(selection.reason.contains("unknown queen_id"));
    }

    #[tokio::test]
    async fn missing_reason_is_synthesized() {
        let llm = FakeLlm::new("{\"queen_id\": \"queen_talent\"}");
        let selection = select_queen_with_reason(&llm, "hire", 128).await;
        assert_eq!(selection.queen_id, "queen_talent");
        assert_eq!(
            selection.reason,
            "Classifier selected queen_talent but did not provide an explicit reason."
        );
    }

    #[tokio::test]
    async fn colony_selection_sanitizes_and_respects_active_set() {
        let llm = FakeLlm::new(
            "{\"queen_id\": \"queen_growth\", \"colony_name\": \"Morning HN Digest\", \"reason\": \"fits\"}",
        );
        let active = ids(&["queen_growth", "queen_legal"]);
        let selection =
            select_queen_and_colony(&llm, "daily digest", Some(&active), &BTreeSet::new(), 128)
                .await;
        assert_eq!(selection.queen_id, "queen_growth");
        assert_eq!(selection.colony_name, "morning_hn_digest");
        assert_eq!(selection.reason, "fits");
    }

    #[tokio::test]
    async fn colony_disallowed_queen_keeps_sanitized_colony() {
        let llm = FakeLlm::new("{\"queen_id\": \"queen_legal\", \"colony_name\": \"legal work\"}");
        let active = ids(&["queen_growth"]);
        let selection =
            select_queen_and_colony(&llm, "x", Some(&active), &BTreeSet::new(), 128).await;
        assert_eq!(selection.queen_id, "queen_growth");
        assert_eq!(selection.colony_name, "legal_work");
        assert!(selection.reason.contains("disallowed queen_id"));
    }

    #[tokio::test]
    async fn colony_empty_message_uses_first_allowed() {
        let llm = FakeLlm::new("{}");
        let selection = select_queen_and_colony(
            &llm,
            "",
            Some(&ids(&["queen_legal"])),
            &BTreeSet::new(),
            128,
        )
        .await;
        assert_eq!(selection.queen_id, "queen_legal");
        assert_eq!(selection.colony_name, DEFAULT_COLONY_NAME);
        assert!(llm.seen.lock().unwrap().is_empty());
    }
}
