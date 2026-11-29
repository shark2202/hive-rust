//! Model capability queries.
//!
//! Trace: RT-02. Upstream: `framework/llm/capabilities.py`; vision data comes
//! from the curated catalogue. Reference:
//! `go_hive/go-hive/internal/llm/capabilities.go`.

use crate::catalog::model_supports_vision;
use crate::error::LlmResult;
use crate::provider::Tool;

/// Whether the model can receive image content in messages.
///
/// Parity: `capabilities.py::supports_image_tool_results`. An empty model is
/// treated as capable so the default path never strips images.
pub fn supports_image_tool_results(model: &str) -> LlmResult<bool> {
    if model.is_empty() {
        return Ok(true);
    }
    model_supports_vision(model)
}

/// Whether the model accepts image blocks inside a tool result.
///
/// Parity: `capabilities.py::supports_images_in_tool_results`.
pub fn supports_images_in_tool_results(model: &str) -> bool {
    if model.is_empty() {
        return true;
    }
    let model = model.to_lowercase();
    ANTHROPIC_ROUTED_PREFIXES
        .iter()
        .any(|prefix| model.starts_with(prefix))
}

/// Anthropic-routed prefixes whose `tool_result` block can hold images.
pub const ANTHROPIC_ROUTED_PREFIXES: &[&str] = &[
    "anthropic/",
    "claude-",
    "kimi/",
    "hive/",
    "openrouter/anthropic/",
];

/// Whether the model accepts image content blocks at all (catalogue lookup).
///
/// Parity-exempt: Go-only helper (`capabilities.go::SupportsImageBlocks`) that
/// wraps upstream `model_supports_vision`; kept for RT-03 callers.
pub fn supports_image_blocks(model: &str) -> LlmResult<bool> {
    model_supports_vision(model)
}

const DOCUMENT_MODEL_PREFIXES: &[&str] = &[
    "anthropic/",
    "claude-",
    "kimi/",
    "hive/",
    "openai/",
    "gpt-",
    "o1-",
    "o3-",
    "o4-",
    "openrouter/",
];

/// Whether the model's endpoint accepts a PDF `file` content part.
///
/// Parity-exempt: Go-only helper (`capabilities.go::SupportsDocumentBlocks`),
/// mirrored from the Python request-shaping rules in `litellm.py`.
pub fn supports_document_blocks(model: &str) -> bool {
    if model.is_empty() {
        return true;
    }
    let model = model.to_lowercase();
    DOCUMENT_MODEL_PREFIXES
        .iter()
        .any(|prefix| model.starts_with(prefix))
}

/// Drop image-producing tools for text-only models.
///
/// Returns `(filtered_tools, hidden_names)`. Vision-capable models (or an empty
/// model string) get the input unchanged and no hidden names.
///
/// Parity: `capabilities.py::filter_tools_for_model`.
pub fn filter_tools_for_model(tools: &[Tool], model: &str) -> LlmResult<(Vec<Tool>, Vec<String>)> {
    if model.is_empty() || supports_image_tool_results(model)? {
        return Ok((tools.to_vec(), Vec::new()));
    }
    let hidden: Vec<String> = tools
        .iter()
        .filter(|tool| tool.produces_image)
        .map(|tool| tool.name.clone())
        .collect();
    if hidden.is_empty() {
        return Ok((tools.to_vec(), Vec::new()));
    }
    let kept = tools
        .iter()
        .filter(|tool| !tool.produces_image)
        .cloned()
        .collect();
    Ok((kept, hidden))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools() -> Vec<Tool> {
        vec![
            Tool::new("read_file", "read a file"),
            Tool::new("browser_screenshot", "take a screenshot").with_produces_image(true),
            Tool::new("browser_snapshot", "get page content"),
        ]
    }

    // Parity: core/tests/test_capabilities.py::TestSupportsImageToolResults::test_supported_models
    #[test]
    fn supported_models() {
        for model in [
            "claude-haiku-4-5-20251001",
            "claude-sonnet-4-5-20250929",
            "claude-opus-4-6",
            "gpt-5.4",
            "gpt-5.4-mini",
            "gemini-3-flash-preview",
            "kimi-k2.5",
            "kimi-k2.6",
            "queen",
            "openrouter/openai/gpt-5.4",
            "openrouter/anthropic/claude-sonnet-4.6",
            "some-future-model",
            "azure/gpt-5",
        ] {
            assert!(supports_image_tool_results(model).unwrap(), "{model}");
        }
    }

    // Parity: core/tests/test_capabilities.py::TestSupportsImageToolResults::test_unsupported_models
    #[test]
    fn unsupported_models() {
        for model in [
            "deepseek-reasoner",
            "deepseek-v4-pro",
            "deepseek-v4-flash",
            "glm-5.1",
            "MiniMax-M2.7",
            "codestral-2508",
            "llama-3.3-70b-versatile",
            "deepseek/deepseek-reasoner",
            "hive/glm-5.1",
            "groq/llama-3.3-70b-versatile",
        ] {
            assert!(!supports_image_tool_results(model).unwrap(), "{model}");
        }
    }

    // Parity: core/tests/test_capabilities.py::TestFilterToolsForModel::test_hides_image_tool_from_text_only_model
    #[test]
    fn hides_image_tool_from_text_only_model() {
        let (kept, hidden) = filter_tools_for_model(&tools(), "glm-5.1").unwrap();
        let names: Vec<&str> = kept.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(names, ["read_file", "browser_snapshot"]);
        assert_eq!(hidden, ["browser_screenshot"]);
    }

    // Parity: core/tests/test_capabilities.py::TestFilterToolsForModel::test_keeps_image_tool_for_vision_model
    #[test]
    fn keeps_image_tool_for_vision_model() {
        let (kept, hidden) =
            filter_tools_for_model(&tools(), "claude-sonnet-4-5-20250929").unwrap();
        assert_eq!(kept.len(), 3);
        assert!(hidden.is_empty());
    }

    // Parity: core/tests/test_capabilities.py::TestFilterToolsForModel::test_default_tools_are_not_filtered
    #[test]
    fn default_tools_are_not_filtered() {
        let plain = vec![Tool::new("read_file", ""), Tool::new("web_search", "")];
        for model in ["glm-5.1", "claude-sonnet-4-5-20250929"] {
            let (kept, hidden) = filter_tools_for_model(&plain, model).unwrap();
            assert_eq!(kept.len(), 2);
            assert!(hidden.is_empty());
        }
    }

    // Parity: core/tests/test_capabilities.py::TestFilterToolsForModel::test_empty_model_string_returns_tools_unchanged
    #[test]
    fn empty_model_string_returns_tools_unchanged() {
        let input = vec![Tool::new("browser_screenshot", "").with_produces_image(true)];
        let (kept, hidden) = filter_tools_for_model(&input, "").unwrap();
        assert_eq!(kept.len(), 1);
        assert!(hidden.is_empty());
    }

    // Parity: core/tests/test_capabilities.py::TestFilterToolsForModel::test_returned_list_is_a_copy
    #[test]
    fn returned_list_is_a_copy() {
        let input = vec![Tool::new("read_file", "")];
        let (mut kept, _) = filter_tools_for_model(&input, "gpt-4o").unwrap();
        kept.push(Tool::new("extra", ""));
        assert_eq!(input.len(), 1);
    }

    // Parity: core/tests/test_capabilities.py::TestSupportsImagesInToolResults::test_anthropic_routed_models_keep_images_in_tool_results
    #[test]
    fn anthropic_routed_models_keep_images_in_tool_results() {
        for model in [
            "anthropic/claude-opus-4-6",
            "claude-sonnet-4-5-20250929",
            "openrouter/anthropic/claude-sonnet-4.6",
            "hive/claude-opus-4-6",
            "kimi/kimi-k2.6",
            "Anthropic/Claude-Opus-4-6",
        ] {
            assert!(supports_images_in_tool_results(model), "{model}");
        }
    }

    // Parity: core/tests/test_capabilities.py::TestSupportsImagesInToolResults::test_other_apis_need_images_hoisted
    #[test]
    fn other_apis_need_images_hoisted() {
        for model in [
            "openai/gpt-6-astra",
            "gpt-5.5",
            "openrouter/openai/gpt-5.4",
            "gemini/gemini-3-flash-preview",
            "azure/gpt-5",
        ] {
            assert!(!supports_images_in_tool_results(model), "{model}");
        }
    }

    // Parity: core/tests/test_capabilities.py::TestSupportsImagesInToolResults::test_empty_model_leaves_messages_alone
    #[test]
    fn empty_model_leaves_messages_alone() {
        assert!(supports_images_in_tool_results(""));
        assert!(supports_document_blocks(""));
    }

    #[test]
    fn document_blocks_follow_endpoint_prefixes() {
        for model in [
            "anthropic/claude-opus-4-6",
            "claude-opus-4-6",
            "hive/queen",
            "openai/gpt-5.5",
            "gpt-5.5",
            "o3-mini",
            "openrouter/openai/gpt-5.4",
        ] {
            assert!(supports_document_blocks(model), "{model}");
        }
        for model in ["deepseek-v4-pro", "gemini/gemini-3-flash-preview"] {
            assert!(!supports_document_blocks(model), "{model}");
        }
        assert!(supports_image_blocks("gpt-5.5").unwrap());
        assert!(!supports_image_blocks("deepseek-v4-pro").unwrap());
    }
}
