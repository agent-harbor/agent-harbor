// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mapping tables for translating between API formats
//!
//! This module provides bidirectional mappings for concepts that have different
//! names across APIs but similar semantics (e.g., stop reasons, roles).

use super::types::ApiFormat;

/// Map a stop reason from one API format to another
///
/// Different APIs use different terminology for why generation stopped:
///
/// | Semantic | OpenAI Chat | OpenAI Responses | Anthropic |
/// |----------|-------------|------------------|-----------|
/// | Normal end | `stop` | `completed` | `end_turn` |
/// | Token limit | `length` | `incomplete` | `max_tokens` |
/// | Tool use | `tool_calls` | `completed` (with fn_call) | `tool_use` |
/// | Content filter | `content_filter` | `failed` | N/A (unmapped) |
///
/// # Arguments
/// * `from` - Source API format
/// * `to` - Target API format
/// * `reason` - The stop reason string in the source format
///
/// # Returns
/// The stop reason string in the target format, or the input if no mapping exists
///
/// # Example
/// ```rust
/// use llm_api_proxy::translation_common::{map_stop_reason, ApiFormat};
///
/// let openai_reason = "stop";
/// let anthropic_reason = map_stop_reason(
///     ApiFormat::OpenAIChat,
///     ApiFormat::Anthropic,
///     openai_reason
/// );
/// assert_eq!(anthropic_reason, "end_turn");
/// ```
pub fn map_stop_reason(from: ApiFormat, to: ApiFormat, reason: &str) -> String {
    // If formats are the same, no mapping needed
    if from == to {
        return reason.to_string();
    }

    // Map to semantic meaning first, then to target format
    let semantic = match from {
        ApiFormat::OpenAIChat => match reason {
            "stop" => Semantic::NormalEnd,
            "length" => Semantic::TokenLimit,
            "tool_calls" => Semantic::ToolUse,
            "function_call" => Semantic::ToolUse,
            "content_filter" => Semantic::ContentFilter,
            _ => return reason.to_string(), // Unknown, pass through
        },
        ApiFormat::OpenAIResponses => match reason {
            "completed" => Semantic::NormalEnd,
            "incomplete" => Semantic::TokenLimit,
            "failed" => Semantic::ContentFilter,
            _ => return reason.to_string(),
        },
        ApiFormat::Anthropic => match reason {
            "end_turn" => Semantic::NormalEnd,
            "stop_sequence" => Semantic::NormalEnd,
            "max_tokens" => Semantic::TokenLimit,
            "tool_use" => Semantic::ToolUse,
            "refusal" => Semantic::ContentFilter,
            _ => return reason.to_string(),
        },
    };

    // Map from semantic to target format
    match to {
        ApiFormat::OpenAIChat => match semantic {
            Semantic::NormalEnd => "stop",
            Semantic::TokenLimit => "length",
            Semantic::ToolUse => "tool_calls",
            Semantic::ContentFilter => "content_filter",
        }
        .to_string(),
        ApiFormat::OpenAIResponses => match semantic {
            Semantic::NormalEnd => "completed",
            Semantic::TokenLimit => "incomplete",
            Semantic::ToolUse => "completed", // Note: needs function_call in response
            Semantic::ContentFilter => "failed",
        }
        .to_string(),
        ApiFormat::Anthropic => match semantic {
            Semantic::NormalEnd => "end_turn",
            Semantic::TokenLimit => "max_tokens",
            Semantic::ToolUse => "tool_use",
            Semantic::ContentFilter => {
                // Anthropic doesn't have a direct equivalent, use end_turn
                "end_turn"
            }
        }
        .to_string(),
    }
}

/// Internal semantic representation of stop reasons
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Semantic {
    /// Normal completion - model finished naturally
    NormalEnd,
    /// Hit token limit
    TokenLimit,
    /// Model wants to use a tool
    ToolUse,
    /// Content was filtered
    ContentFilter,
}

/// Map a role name from one API format to another
///
/// Most APIs use similar role names, but there are some differences:
/// - OpenAI has "system", "user", "assistant", "tool", "function"
/// - Anthropic has "user", "assistant" (system is separate)
/// - OpenAI Responses may have variations
///
/// # Arguments
/// * `from` - Source API format
/// * `to` - Target API format
/// * `role` - The role string in the source format
///
/// # Returns
/// The role string in the target format, or the input if no mapping needed
pub fn map_role(from: ApiFormat, to: ApiFormat, role: &str) -> String {
    // If formats are the same, no mapping needed
    if from == to {
        return role.to_string();
    }

    // Most role names are consistent, but handle special cases
    match (from, to) {
        // When going from OpenAI to Anthropic, tool/function becomes user
        (ApiFormat::OpenAIChat, ApiFormat::Anthropic) => match role {
            "tool" | "function" => "user".to_string(),
            "system" => "user".to_string(), // System messages are extracted separately
            "developer" => "user".to_string(),
            other => other.to_string(),
        },
        // When going from Anthropic to OpenAI, roles map directly
        (ApiFormat::Anthropic, ApiFormat::OpenAIChat) => role.to_string(),
        // OpenAI Responses likely uses similar role names
        _ => role.to_string(),
    }
}

/// Get the default model name for an API format
///
/// When converting between formats and the model name doesn't map directly,
/// use these reasonable defaults.
///
/// # Arguments
/// * `format` - The API format
///
/// # Returns
/// A default model name for that format
pub fn default_model_for_format(format: ApiFormat) -> &'static str {
    match format {
        ApiFormat::OpenAIChat => "gpt-4o",
        ApiFormat::OpenAIResponses => "gpt-5.1-codex-max",
        ApiFormat::Anthropic => "claude-sonnet-4-5-20250929",
    }
}

/// Check if a stop reason indicates tool use
///
/// This is useful when deciding whether to look for tool calls in a response.
///
/// # Arguments
/// * `format` - The API format
/// * `reason` - The stop reason string
///
/// # Returns
/// true if this stop reason indicates the model wants to use tools
pub fn is_tool_use_stop_reason(format: ApiFormat, reason: &str) -> bool {
    match format {
        ApiFormat::OpenAIChat => reason == "tool_calls" || reason == "function_call",
        ApiFormat::OpenAIResponses => {
            // In Responses API, tool use is indicated by "completed" + presence of function_call
            // So we can't determine from stop reason alone
            false
        }
        ApiFormat::Anthropic => reason == "tool_use",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests OpenAI Chat stop reasons map correctly to Anthropic equivalents.
    #[test]
    fn test_stop_reason_openai_to_anthropic() {
        assert_eq!(
            map_stop_reason(ApiFormat::OpenAIChat, ApiFormat::Anthropic, "stop"),
            "end_turn"
        );
        assert_eq!(
            map_stop_reason(ApiFormat::OpenAIChat, ApiFormat::Anthropic, "length"),
            "max_tokens"
        );
        assert_eq!(
            map_stop_reason(ApiFormat::OpenAIChat, ApiFormat::Anthropic, "tool_calls"),
            "tool_use"
        );
        assert_eq!(
            map_stop_reason(
                ApiFormat::OpenAIChat,
                ApiFormat::Anthropic,
                "content_filter"
            ),
            "end_turn" // Anthropic doesn't have content_filter
        );
    }

    /// Tests Anthropic stop reasons map correctly to OpenAI Chat equivalents.
    #[test]
    fn test_stop_reason_anthropic_to_openai() {
        assert_eq!(
            map_stop_reason(ApiFormat::Anthropic, ApiFormat::OpenAIChat, "end_turn"),
            "stop"
        );
        assert_eq!(
            map_stop_reason(ApiFormat::Anthropic, ApiFormat::OpenAIChat, "max_tokens"),
            "length"
        );
        assert_eq!(
            map_stop_reason(ApiFormat::Anthropic, ApiFormat::OpenAIChat, "tool_use"),
            "tool_calls"
        );
    }

    /// Tests OpenAI Chat stop reasons map correctly to Responses status values.
    #[test]
    fn test_stop_reason_openai_to_responses() {
        assert_eq!(
            map_stop_reason(ApiFormat::OpenAIChat, ApiFormat::OpenAIResponses, "stop"),
            "completed"
        );
        assert_eq!(
            map_stop_reason(ApiFormat::OpenAIChat, ApiFormat::OpenAIResponses, "length"),
            "incomplete"
        );
    }

    /// Verifies mapping same format to itself returns the input unchanged.
    #[test]
    fn test_stop_reason_same_format() {
        let reason = "stop";
        assert_eq!(
            map_stop_reason(ApiFormat::OpenAIChat, ApiFormat::OpenAIChat, reason),
            reason
        );
    }

    /// Verifies unknown stop reasons pass through unchanged.
    #[test]
    fn test_stop_reason_unknown() {
        let unknown = "unknown_reason";
        assert_eq!(
            map_stop_reason(ApiFormat::OpenAIChat, ApiFormat::Anthropic, unknown),
            unknown
        );
    }

    /// Tests role names map correctly between OpenAI and Anthropic formats.
    #[test]
    fn test_role_mapping() {
        assert_eq!(
            map_role(ApiFormat::OpenAIChat, ApiFormat::Anthropic, "tool"),
            "user"
        );
        assert_eq!(
            map_role(ApiFormat::OpenAIChat, ApiFormat::Anthropic, "function"),
            "user"
        );
        assert_eq!(
            map_role(ApiFormat::OpenAIChat, ApiFormat::Anthropic, "assistant"),
            "assistant"
        );
    }

    /// Verifies tool_use stop reasons are correctly identified per API format.
    #[test]
    fn test_is_tool_use_stop_reason() {
        assert!(is_tool_use_stop_reason(ApiFormat::OpenAIChat, "tool_calls"));
        assert!(is_tool_use_stop_reason(ApiFormat::Anthropic, "tool_use"));
        assert!(!is_tool_use_stop_reason(ApiFormat::OpenAIChat, "stop"));
        assert!(!is_tool_use_stop_reason(ApiFormat::Anthropic, "end_turn"));
    }
}
