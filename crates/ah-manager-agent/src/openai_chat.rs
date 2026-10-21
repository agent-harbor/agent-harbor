// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reading an OpenAI-style chat-completions response
//! (<https://platform.openai.com/docs/api-reference/chat/object>).
//!
//! Shared by the two clients that speak `POST {base}/chat/completions` to the
//! deployment's LLM API proxy: the Manager's [`HttpManagerLlm`] (text only)
//! and the Tier-2 forwarding-setup agent's `LlmSetupPolicy` in `ah-cli`
//! (text and `tool_calls`). Both read the first choice's assistant message
//! the same way, so the tolerance for the array-of-parts `content` form some
//! providers and proxies emit lives in one place.
//!
//! [`HttpManagerLlm`]: crate::decision::llm::HttpManagerLlm

use serde_json::Value;

/// The assistant message of the first choice (`choices[0].message`).
pub fn first_choice_message(value: &Value) -> Option<&Value> {
    value.get("choices")?.as_array()?.first()?.get("message")
}

/// The text of an assistant `message` object: its `content` as a plain
/// string, or the concatenated `text` of its parts. `None` when there is no
/// text (a `null` content, as a tool-call-only message has, or no parts with
/// text).
pub fn message_text(message: &Value) -> Option<String> {
    match message.get("content")? {
        Value::String(s) => Some(s.clone()),
        Value::Array(parts) => {
            let joined = parts
                .iter()
                .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("");
            (!joined.is_empty()).then_some(joined)
        }
        _ => None,
    }
}

/// The assistant message text of a whole chat-completions response body
/// ([`first_choice_message`], then [`message_text`]).
pub fn extract_openai_message_text(value: &Value) -> Option<String> {
    message_text(first_choice_message(value)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_string_content() {
        let v = serde_json::json!({
            "choices": [ { "message": { "role": "assistant", "content": "hello" } } ]
        });
        assert_eq!(extract_openai_message_text(&v).as_deref(), Some("hello"));
    }

    #[test]
    fn extracts_array_content_parts() {
        let v = serde_json::json!({
            "choices": [ { "message": { "content": [
                { "type": "text", "text": "part-a " },
                { "type": "text", "text": "part-b" }
            ] } } ]
        });
        assert_eq!(
            extract_openai_message_text(&v).as_deref(),
            Some("part-a part-b")
        );
    }

    #[test]
    fn missing_or_null_content_yields_none() {
        assert!(extract_openai_message_text(&serde_json::json!({ "choices": [] })).is_none());
        let tool_only = serde_json::json!({
            "choices": [ { "message": { "content": null, "tool_calls": [] } } ]
        });
        assert!(first_choice_message(&tool_only).is_some());
        assert!(extract_openai_message_text(&tool_only).is_none());
    }
}
