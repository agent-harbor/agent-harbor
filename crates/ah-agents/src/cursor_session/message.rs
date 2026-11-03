// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The model messages Cursor keeps, and the text a user message carries.
//!
//! Every Cursor conversation store holds the conversation as the messages the
//! agent sends to the model, each one JSON in the shape of the Vercel AI SDK's
//! `CoreMessage` (<https://ai-sdk.dev/docs/reference/ai-sdk-core/core-message>):
//! `{"role": "system" | "user" | "assistant" | "tool", "content": …}`, where
//! `content` is a string or an array of parts (`text`, `image`, `file`,
//! `reasoning`, `redacted-reasoning`, `tool-call`, `tool-result`). Cursor adds
//! `providerOptions.cursor` (`isSummary` on a compaction summary,
//! `highLevelToolCallResult` on a tool result, `modelName` on a part).
//!
//! A user message also carries the context Cursor injects for the model: the
//! prompt itself is wrapped in `<user_query>…</user_query>`, beside blocks such
//! as `<user_info>`, `<rules>` and `<git_status>`. Cursor's own transcript
//! writer (`agent-transcript/dist/index.js` in `cursor-agent` 2026.10.14)
//! removes those blocks by tag name before it writes a user message;
//! [`INJECTED_CONTEXT_TAGS`] is that list, and [`user_text`] applies it the
//! same way.

use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

/// The tags of the context blocks Cursor injects into user messages, as its
/// transcript writer lists them (`cursor-agent` 2026.10.14).
pub const INJECTED_CONTEXT_TAGS: &[&str] = &[
    "user_info",
    "project_layout",
    "rules",
    "always_applied_workspace_rules",
    "agent_requestable_workspace_rules",
    "user_rules",
    "agent_skills",
    "available_skills",
    "cloud_instructions",
    "cloud_task_instructions",
    "open_and_recently_viewed_files",
    "system_reminder",
    "system-reminder",
    "instructions_update",
    "mcp_instructions",
    "mcp_file_system",
    "mcp_file_system_servers",
    "git_status",
    "agent_transcripts",
    "cursor_rules_context",
    "attached_files",
    "system_notification",
    "task_notification",
    "agent_notification",
];

/// One regular expression matching every injected block, the way Cursor's
/// writer matches each tag (`<tag(?:\s[^>]*)?>[\s\S]*?</tag>`, ignoring case).
fn injected_context_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        // The `regex` crate has no backreferences, so each tag is its own
        // alternative that closes with that tag.
        let alternatives = INJECTED_CONTEXT_TAGS
            .iter()
            .map(|tag| {
                let tag = regex::escape(tag);
                format!(r"<{tag}(?:\s[^>]*)?>[\s\S]*?</{tag}>")
            })
            .collect::<Vec<_>>()
            .join("|");
        Regex::new(&format!("(?i)(?:{alternatives})"))
            .expect("the pattern is built from fixed tag names")
    })
}

fn user_query_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"(?is)<user_query(?:\s[^>]*)?>\s*(.*?)\s*</user_query>")
            .expect("a fixed pattern compiles")
    })
}

fn blank_lines_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"\n{3,}").expect("a fixed pattern compiles"))
}

/// `text` without the injected context blocks, as Cursor's transcript writer
/// strips them (and with runs of blank lines collapsed, as it does).
pub fn strip_injected_context(text: &str) -> String {
    let stripped = injected_context_pattern().replace_all(text, "");
    blank_lines_pattern().replace_all(&stripped, "\n\n").trim().to_string()
}

/// What a user message says, once the injected context is set aside.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UserText {
    /// The prompt: the `<user_query>` contents when the message has them,
    /// else its text without injected context, with `[Image]` and
    /// `[File: <name>]` markers for attachments (Cursor's transcript writer
    /// marks them the same way).
    pub text: String,
    /// The message had text, all of it injected context.
    pub only_injected_context: bool,
}

/// The prompt of a user `message` (a `CoreMessage` with `role: "user"`).
pub fn user_text(message: &Value) -> UserText {
    let mut texts: Vec<String> = Vec::new();
    let mut attachments: Vec<String> = Vec::new();
    match message.get("content") {
        Some(Value::String(text)) => texts.push(text.clone()),
        Some(Value::Array(parts)) => {
            for part in parts {
                match part.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            texts.push(text.to_string());
                        }
                    }
                    Some("image") => attachments.push("[Image]".to_string()),
                    Some("file") => attachments.push(
                        part.get("filename")
                            .and_then(Value::as_str)
                            .map_or_else(|| "[File]".to_string(), |name| format!("[File: {name}]")),
                    ),
                    _ => {}
                }
            }
        }
        _ => {}
    }
    let mut prompts: Vec<String> = Vec::new();
    let mut had_text = false;
    for text in &texts {
        if text.trim().is_empty() {
            continue;
        }
        had_text = true;
        let queries: Vec<String> = user_query_pattern()
            .captures_iter(text)
            .filter_map(|captures| captures.get(1))
            .map(|query| query.as_str().to_string())
            .filter(|query| !query.trim().is_empty())
            .collect();
        if queries.is_empty() {
            let stripped = strip_injected_context(text);
            if !stripped.is_empty() {
                prompts.push(stripped);
            }
        } else {
            prompts.extend(queries);
        }
    }
    let only_injected_context = had_text && prompts.is_empty() && attachments.is_empty();
    prompts.extend(attachments);
    UserText {
        text: prompts.join("\n"),
        only_injected_context,
    }
}

/// Whether `message` is a compaction summary (`providerOptions.cursor.isSummary`).
pub fn is_summary(message: &Value) -> bool {
    message.pointer("/providerOptions/cursor/isSummary").and_then(Value::as_bool) == Some(true)
}

/// The text of a `tool-result` part: its `result` when that is text, else the
/// text parts of `experimental_content` (the AI SDK's multi-part form of the
/// same output), else `result` as JSON.
pub fn tool_result_text(part: &Value) -> String {
    match part.get("result") {
        Some(Value::String(text)) if !text.is_empty() => return text.clone(),
        _ => {}
    }
    let parts: Vec<&str> = part
        .get("experimental_content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|content| content.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|content| content.get("text").and_then(Value::as_str))
        .collect();
    if !parts.is_empty() {
        return parts.join("\n");
    }
    match part.get("result") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

/// Whether a `tool-result` part, in a tool `message`, reports a failure: the
/// part says `isError`, or Cursor's structured result
/// (`providerOptions.cursor.highLevelToolCallResult.output`, one case of a
/// result oneof such as `success`, `error`, `rejected`) is not `success`.
pub fn tool_result_is_error(message: &Value, part: &Value) -> bool {
    if part.get("isError").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    let output = part
        .pointer("/providerOptions/cursor/highLevelToolCallResult/output")
        .or_else(|| message.pointer("/providerOptions/cursor/highLevelToolCallResult/output"));
    match output.and_then(Value::as_object) {
        Some(cases) if !cases.is_empty() => !cases.contains_key("success"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    #[serial_test::parallel(env)]
    fn user_text_takes_the_query_and_sets_injected_context_aside() {
        let message = json!({"role": "user", "content": [
            {"type": "text", "text": "<user_info>\nOS Version: x\n</user_info>\n\n<rules>r</rules>"},
            {"type": "text", "text": "<user_query>\nfix the build\n</user_query>"},
            {"type": "image", "image": "data"},
        ]});
        assert_eq!(
            user_text(&message),
            UserText {
                text: "fix the build\n[Image]".to_string(),
                only_injected_context: false,
            }
        );
        let context_only = json!({"role": "user", "content": [
            {"type": "text", "text": "<user_info>u</user_info>\n<git_status attr=\"1\">g</git_status>"}
        ]});
        assert!(user_text(&context_only).only_injected_context);
        assert_eq!(user_text(&context_only).text, "");
        // A plain prompt (older releases, and shell turns) is kept whole.
        let plain = json!({"role": "user", "content": "ls -la"});
        assert_eq!(user_text(&plain).text, "ls -la");
        let file = json!({"role": "user", "content": [{"type": "file", "filename": "a.txt"}]});
        assert_eq!(user_text(&file).text, "[File: a.txt]");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn tool_results_read_text_and_failure() {
        let message = json!({"role": "tool", "content": []});
        let text = json!({"type": "tool-result", "result": "out"});
        assert_eq!(tool_result_text(&text), "out");
        assert!(!tool_result_is_error(&message, &text));
        let parts = json!({"type": "tool-result", "result": "",
            "experimental_content": [{"type": "text", "text": "a"}, {"type": "text", "text": "b"}]});
        assert_eq!(tool_result_text(&parts), "a\nb");
        let structured = json!({"type": "tool-result", "result": {"k": 1}});
        assert_eq!(tool_result_text(&structured), "{\"k\":1}");
        let failed = json!({"role": "tool", "content": [],
            "providerOptions": {"cursor": {"highLevelToolCallResult": {"output": {"error": {}}}}}});
        assert!(tool_result_is_error(&failed, &text));
        assert!(tool_result_is_error(&message, &json!({"isError": true})));
        assert!(is_summary(
            &json!({"providerOptions": {"cursor": {"isSummary": true}}})
        ));
    }
}
