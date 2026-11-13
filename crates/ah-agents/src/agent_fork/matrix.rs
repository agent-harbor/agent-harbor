// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-agent **fork capability matrix**: for each agent and fork
//! mechanism, whether the fork's first request reproduces the parent's
//! request prefix, where it first diverges if not, and the
//! `prompt_cache_key` each side sent.
//!
//! A fork is cheap only when its first request repeats the parent's last
//! request byte for byte and then appends the parent's last answer and the
//! question, so the provider reads the cached prefix instead of writing it
//! again (`specs/3rd-Party-Agents/Prompt-Caching.md`). Which mechanism achieves
//! that per agent is measured, not assumed; this module is the measuring
//! instrument, and the matrix is its record.
//!
//! ## What "the prefix" is
//!
//! The cache-relevant part of a request, in the order providers match it:
//! the tool definitions, then the system instructions, then each conversation
//! item. Fields outside it (`metadata`, `stream`, `max_tokens`,
//! `client_metadata`, the cache key itself) do not take part, and neither do
//! Anthropic `cache_control` markers, which move from turn to turn by design
//! (a breakpoint marks a position; it is not content). Each part is
//! serialised canonically (sorted keys), so a difference is a difference in
//! content, never in key order.
//!
//! - Anthropic Messages: `tools`, `system`, `messages[*]`
//!   (<https://platform.claude.com/docs/en/build-with-claude/prompt-caching>).
//! - OpenAI Chat Completions: `tools`, `messages[*]`.
//! - OpenAI Responses: `tools`, `instructions`, `input[*]`
//!   (<https://developers.openai.com/api/docs/guides/prompt-caching>).
//! - Gemini, including the Cloud Code envelope Antigravity (`agy`) sends to
//!   `v1internal:streamGenerateContent`, whose `request` field holds the
//!   Gemini body: `systemInstruction`, `tools`, `contents[*]`
//!   (<https://ai.google.dev/gemini-api/docs/caching>). The envelope's own
//!   fields (`requestId`, `labels`, `sessionId`) are outside the prompt and
//!   are not compared.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The request shape a body follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireFormat {
    /// Anthropic Messages (`/v1/messages`).
    AnthropicMessages,
    /// OpenAI Chat Completions (`/v1/chat/completions`).
    OpenAiChat,
    /// OpenAI Responses (`/v1/responses`).
    OpenAiResponses,
    /// Gemini `generateContent`, bare or in the Cloud Code envelope
    /// (`v1internal:streamGenerateContent`).
    Gemini,
}

impl WireFormat {
    /// Infer the format from the request path, falling back to the body.
    pub fn detect(path: Option<&str>, body: &Value) -> Self {
        match path {
            Some(path) if path.contains("/responses") => Self::OpenAiResponses,
            Some(path) if path.contains("/chat/completions") => Self::OpenAiChat,
            Some(path) if path.contains("/messages") => Self::AnthropicMessages,
            // `generateContent` and `streamGenerateContent`, bare or Cloud Code.
            Some(path) if path.to_ascii_lowercase().contains("generatecontent") => Self::Gemini,
            _ if gemini_body(body).get("contents").is_some() => Self::Gemini,
            _ if body.get("input").is_some() => Self::OpenAiResponses,
            _ if body.get("system").is_some() => Self::AnthropicMessages,
            _ => Self::OpenAiChat,
        }
    }
}

/// One canonically serialised part of a request's cacheable prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrefixPart {
    /// What it is: `tools`, `system`, `instructions`, `messages[3]`, `input[5]`.
    pub label: String,
    /// Its canonical serialisation.
    pub bytes: String,
}

/// Split a request body into its cacheable prefix parts, in matching order.
pub fn cache_prefix_parts(format: WireFormat, body: &Value) -> Vec<PrefixPart> {
    let part = |label: String, value: Option<&Value>| PrefixPart {
        label,
        bytes: canonical(&strip_cache_control(value.unwrap_or(&Value::Null))),
    };
    if format == WireFormat::Gemini {
        let body = gemini_body(body);
        let mut parts = vec![
            part(
                "systemInstruction".to_string(),
                body.get("systemInstruction"),
            ),
            part("tools".to_string(), body.get("tools")),
        ];
        if let Some(contents) = body.get("contents").and_then(Value::as_array) {
            for (index, item) in contents.iter().enumerate() {
                parts.push(part(format!("contents[{index}]"), Some(item)));
            }
        }
        return parts;
    }
    let mut parts = vec![part("tools".to_string(), body.get("tools"))];
    let items = match format {
        WireFormat::AnthropicMessages => {
            parts.push(part("system".to_string(), body.get("system")));
            ("messages", body.get("messages"))
        }
        WireFormat::OpenAiChat => ("messages", body.get("messages")),
        WireFormat::OpenAiResponses => {
            parts.push(part("instructions".to_string(), body.get("instructions")));
            ("input", body.get("input"))
        }
        WireFormat::Gemini => unreachable!("handled above"),
    };
    if let Some(array) = items.1.and_then(Value::as_array) {
        for (index, item) in array.iter().enumerate() {
            parts.push(part(format!("{}[{index}]", items.0), Some(item)));
        }
    }
    parts
}

/// Where the fork's prefix first differs from the parent's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Divergence {
    /// The label of the first differing part (`tools`, `messages[2]`, …).
    pub part: String,
    /// Byte offset of the first differing byte in the concatenation of the
    /// parts (each part followed by `\n`).
    pub byte_offset: usize,
    /// Up to 160 bytes of the parent's side, starting 40 bytes before the
    /// difference.
    pub parent_excerpt: String,
    /// The same window of the fork's side.
    pub fork_excerpt: String,
}

/// The comparison of a fork's first request with its parent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrefixReport {
    /// The parent's last request is, part for part, a prefix of the fork's
    /// first request.
    pub parent_prefix_reproduced: bool,
    /// Where it stops being one, when it does.
    pub divergence: Option<Divergence>,
    /// The part right after the parent's prefix carries the parent's last
    /// answer.
    pub carries_parent_response: bool,
    /// The fork's last part carries the question.
    pub ends_with_question: bool,
    /// The parent's last request's `prompt_cache_key`, if it sent one.
    pub parent_prompt_cache_key: Option<String>,
    /// The fork's first request's `prompt_cache_key`, if it sent one.
    pub fork_prompt_cache_key: Option<String>,
}

impl PrefixReport {
    /// Whether the fork can read the parent's cache: the prefix is
    /// reproduced, and, where the provider routes by `prompt_cache_key`, the
    /// key is the parent's.
    pub fn cache_eligible(&self) -> bool {
        self.parent_prefix_reproduced
            && match (&self.parent_prompt_cache_key, &self.fork_prompt_cache_key) {
                (Some(parent), Some(fork)) => parent == fork,
                (None, None) => true,
                _ => false,
            }
    }
}

/// Compare a fork's first request with the parent's last request, then the
/// parent's last answer, then the question.
pub fn compare_fork_prefix(
    format: WireFormat,
    parent_last_request: &Value,
    parent_last_response: &str,
    question: &str,
    fork_first_request: &Value,
) -> PrefixReport {
    let parent = cache_prefix_parts(format, parent_last_request);
    let fork = cache_prefix_parts(format, fork_first_request);

    let mut divergence = None;
    let mut offset = 0usize;
    for (index, parent_part) in parent.iter().enumerate() {
        let Some(fork_part) = fork.get(index) else {
            divergence = Some(Divergence {
                part: parent_part.label.clone(),
                byte_offset: offset,
                parent_excerpt: excerpt(&parent_part.bytes, 0),
                fork_excerpt: String::new(),
            });
            break;
        };
        if parent_part.bytes != fork_part.bytes || parent_part.label != fork_part.label {
            let local = first_difference(&parent_part.bytes, &fork_part.bytes);
            divergence = Some(Divergence {
                part: parent_part.label.clone(),
                byte_offset: offset + local,
                parent_excerpt: excerpt(&parent_part.bytes, local),
                fork_excerpt: excerpt(&fork_part.bytes, local),
            });
            break;
        }
        offset += parent_part.bytes.len() + 1;
    }

    let response_text = serde_json::to_string(parent_last_response).unwrap_or_default();
    let response_text = response_text.trim_matches('"');
    let question_text = serde_json::to_string(question).unwrap_or_default();
    let question_text = question_text.trim_matches('"');
    PrefixReport {
        parent_prefix_reproduced: divergence.is_none(),
        divergence,
        carries_parent_response: fork
            .get(parent.len())
            .is_some_and(|part| part.bytes.contains(response_text)),
        ends_with_question: fork.last().is_some_and(|part| part.bytes.contains(question_text)),
        parent_prompt_cache_key: prompt_cache_key(parent_last_request),
        fork_prompt_cache_key: prompt_cache_key(fork_first_request),
    }
}

/// One row of the capability matrix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityMatrixRow {
    /// The agent (`claude-code`, `codex`, `goose`, …).
    pub agent: String,
    /// The agent version measured.
    pub agent_version: String,
    /// The mechanism's stable name ([`super::ForkMechanism::stable_name`]).
    pub mechanism: String,
    /// Whether this row is expected to reproduce the parent's prefix; the
    /// fork tests assert equality only where this is `true`.
    pub expected_prefix_match: bool,
    /// What was measured.
    pub report: PrefixReport,
}

/// The capability matrix: every measured (agent, mechanism) pair.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityMatrix {
    /// The rows, in measurement order.
    pub rows: Vec<CapabilityMatrixRow>,
}

impl CapabilityMatrix {
    /// Add a row.
    pub fn push(&mut self, row: CapabilityMatrixRow) {
        self.rows.push(row);
    }

    /// The matrix as a Markdown table, the form `Prompt-Caching.md` records.
    pub fn to_markdown(&self) -> String {
        let mut out = String::from(
            "| Agent | Version | Mechanism | Prefix | First divergence | Parent key | Fork key |\n\
             | ----- | ------- | --------- | ------ | ---------------- | ---------- | -------- |\n",
        );
        for row in &self.rows {
            let report = &row.report;
            let divergence = report
                .divergence
                .as_ref()
                .map(|d| format!("`{}` byte {}", d.part, d.byte_offset))
                .unwrap_or_else(|| "—".to_string());
            let key = |key: &Option<String>| key.clone().unwrap_or_else(|| "—".to_string());
            out.push_str(&format!(
                "| {} | {} | `{}` | {} | {} | {} | {} |\n",
                row.agent,
                row.agent_version,
                row.mechanism,
                if report.parent_prefix_reproduced {
                    "match"
                } else {
                    "diverges"
                },
                divergence,
                key(&report.parent_prompt_cache_key),
                key(&report.fork_prompt_cache_key),
            ));
        }
        out
    }
}

/// The Gemini body of a request: the Cloud Code envelope's `request`, or the
/// body itself when it is not enveloped.
fn gemini_body(body: &Value) -> &Value {
    match body.get("request") {
        Some(inner) if inner.get("contents").is_some() => inner,
        _ => body,
    }
}

fn prompt_cache_key(body: &Value) -> Option<String> {
    body.get("prompt_cache_key").and_then(Value::as_str).map(str::to_string)
}

fn first_difference(left: &str, right: &str) -> usize {
    left.bytes().zip(right.bytes()).take_while(|(a, b)| a == b).count()
}

fn excerpt(text: &str, at: usize) -> String {
    let start = at.saturating_sub(40);
    let end = (start + 160).min(text.len());
    String::from_utf8_lossy(&text.as_bytes()[start.min(text.len())..end]).into_owned()
}

fn strip_cache_control(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, _)| key.as_str() != "cache_control")
                .map(|(key, value)| (key.clone(), strip_cache_control(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(strip_cache_control).collect()),
        other => other.clone(),
    }
}

/// Serialise with object keys sorted, so key order never reads as a
/// difference.
fn canonical(value: &Value) -> String {
    fn sort(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut entries: Vec<_> = map.iter().collect();
                entries.sort_by(|a, b| a.0.cmp(b.0));
                Value::Object(entries.into_iter().map(|(k, v)| (k.clone(), sort(v))).collect())
            }
            Value::Array(items) => Value::Array(items.iter().map(sort).collect()),
            other => other.clone(),
        }
    }
    sort(value).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn anthropic(messages: Value) -> Value {
        json!({"tools": [{"name": "Read"}], "system": [{"type": "text", "text": "sys"}],
               "messages": messages, "metadata": {"user_id": "changes"}})
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_fork_that_extends_the_parent_matches_despite_moved_breakpoints() {
        let parent = anthropic(json!([
            {"role": "user", "content": [{"type": "text", "text": "T1", "cache_control": {"type": "ephemeral"}}]}
        ]));
        let fork = anthropic(json!([
            {"role": "user", "content": [{"type": "text", "text": "T1"}]},
            {"role": "assistant", "content": [{"type": "text", "text": "A1"}]},
            {"role": "user", "content": [{"type": "text", "text": "Q?", "cache_control": {"type": "ephemeral"}}]}
        ]));
        let report = compare_fork_prefix(WireFormat::AnthropicMessages, &parent, "A1", "Q?", &fork);
        assert!(report.parent_prefix_reproduced, "{report:#?}");
        assert!(report.carries_parent_response && report.ends_with_question);
        assert!(report.cache_eligible());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_changed_tool_set_diverges_at_tools() {
        let parent = json!({"tools": [{"name": "a"}, {"name": "get_goal"}], "input": [], "prompt_cache_key": "p"});
        let fork = json!({"tools": [{"name": "a"}], "input": [], "prompt_cache_key": "f"});
        let report = compare_fork_prefix(WireFormat::OpenAiResponses, &parent, "x", "y", &fork);
        let divergence = report.divergence.clone().expect("diverges");
        assert_eq!(divergence.part, "tools");
        assert_eq!(divergence.byte_offset, r#"[{"name":"a"}"#.len());
        assert!(!report.cache_eligible());
        assert_eq!(report.parent_prompt_cache_key.as_deref(), Some("p"));
        assert_eq!(report.fork_prompt_cache_key.as_deref(), Some("f"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_matching_prefix_under_another_cache_key_is_not_cache_eligible() {
        let parent = json!({"tools": [], "input": [{"t": 1}], "prompt_cache_key": "parent"});
        let fork = json!({"tools": [], "input": [{"t": 1}, {"a": "A"}, {"q": "Q"}], "prompt_cache_key": "fork"});
        let report = compare_fork_prefix(WireFormat::OpenAiResponses, &parent, "A", "Q", &fork);
        assert!(report.parent_prefix_reproduced);
        assert!(!report.cache_eligible());
        let mut matrix = CapabilityMatrix::default();
        matrix.push(CapabilityMatrixRow {
            agent: "codex".into(),
            agent_version: "0.154.0".into(),
            mechanism: "codex_exec_fork".into(),
            expected_prefix_match: true,
            report,
        });
        let table = matrix.to_markdown();
        assert!(
            table.contains("| codex | 0.154.0 | `codex_exec_fork` | match | — | parent | fork |")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn wire_format_is_detected_from_path_then_body() {
        assert_eq!(
            WireFormat::detect(Some("/v1/responses"), &json!({})),
            WireFormat::OpenAiResponses
        );
        assert_eq!(
            WireFormat::detect(Some("/v1/messages"), &json!({})),
            WireFormat::AnthropicMessages
        );
        assert_eq!(
            WireFormat::detect(Some("/v1/chat/completions"), &json!({})),
            WireFormat::OpenAiChat
        );
        assert_eq!(
            WireFormat::detect(None, &json!({"input": []})),
            WireFormat::OpenAiResponses
        );
        assert_eq!(
            WireFormat::detect(
                Some("/v1internal:streamGenerateContent?alt=sse"),
                &json!({})
            ),
            WireFormat::Gemini
        );
        assert_eq!(
            WireFormat::detect(None, &json!({"request": {"contents": []}})),
            WireFormat::Gemini
        );
    }

    /// An Antigravity request in its Cloud Code envelope: the envelope's ids
    /// are ignored, and a conversation id written into the system instruction
    /// (as agy 1.5.5 does) is a divergence there, before tools and contents.
    fn agy_request(conversation: &str, contents: Value) -> Value {
        json!({
            "requestId": format!("agent/{conversation}/1"),
            "request": {
                "sessionId": "same-for-every-conversation",
                "systemInstruction": {"parts": [{"text": format!("Be helpful.\nConversation ID: {conversation}")}]},
                "tools": [{"functionDeclarations": [{"name": "view_file"}]}],
                "contents": contents,
            }
        })
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_gemini_fork_with_its_own_conversation_id_diverges_at_the_system_instruction() {
        let history = json!([
            {"role": "user", "parts": [{"text": "PARENT-TURN-1"}]},
        ]);
        let parent = agy_request("parent-id", history.clone());
        let mut fork_contents = history.as_array().cloned().unwrap_or_default();
        fork_contents.push(json!({"role": "model", "parts": [{"text": "PARENT-ANSWER-1"}]}));
        fork_contents.push(json!({"role": "user", "parts": [{"text": "FORK-QUESTION"}]}));

        let same = compare_fork_prefix(
            WireFormat::Gemini,
            &parent,
            "PARENT-ANSWER-1",
            "FORK-QUESTION",
            &agy_request("parent-id", json!(fork_contents.clone())),
        );
        assert!(
            same.parent_prefix_reproduced && same.carries_parent_response,
            "{same:#?}"
        );

        let forked = compare_fork_prefix(
            WireFormat::Gemini,
            &parent,
            "PARENT-ANSWER-1",
            "FORK-QUESTION",
            &agy_request("fork-id", json!(fork_contents)),
        );
        assert!(!forked.parent_prefix_reproduced);
        assert_eq!(
            forked.divergence.map(|d| d.part).as_deref(),
            Some("systemInstruction")
        );
    }
}
