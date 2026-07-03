// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parser for mitmproxy dump directories produced by `mitm_dump_addon.py`.
//!
//! Each dump subdirectory represents one HTTP request/response pair with:
//! - `request.json`  — metadata (timestamp, method, host, path, headers)
//! - `request.body`  — raw request body
//! - `request.body.decoded.json` — decoded JSON request body (if applicable)
//! - `response.json` — metadata (timestamp, status, headers)
//! - `response.body` — raw response body
//! - `response.body.decoded.json` — decoded JSON response body (if applicable)
//!
//! This module parses those directories into [`ObservedEvent`] entries with
//! [`ObservedEventKind::LlmRequest`], filtering to only known LLM API hosts.

use std::path::Path;

use chrono::{DateTime, TimeZone, Utc};
use serde::Deserialize;
use tracing::warn;

use crate::observed_events::{ObservedEvent, ObservedEventKind, ObservedEventTimeline};
use crate::task_manager::{ModalityTokenUsage, TokenUsage, TokenUsagePhase, TokenUsageSource};

/// Known LLM API host suffixes used to filter mitmproxy captures.
const LLM_API_HOSTS: &[&str] = &[
    "anthropic.com",
    "openai.com",
    "googleapis.com",
    "api.groq.com",
    "api.mistral.ai",
    "api.cohere.ai",
    "api.together.xyz",
];

/// Metadata from `request.json` as written by `mitm_dump_addon.py`.
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct RequestMeta {
    timestamp_start: f64,
    method: String,
    host: String,
    path: String,
    #[serde(default)]
    headers: Vec<(String, String)>,
    #[serde(default)]
    content_length: u64,
}

/// Metadata from `response.json` as written by `mitm_dump_addon.py`.
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct ResponseMeta {
    timestamp_start: f64,
    #[serde(default)]
    timestamp_end: Option<f64>,
    status_code: u16,
    #[serde(default)]
    headers: Vec<(String, String)>,
}

/// Parse all mitmproxy dump directories in the given path into `ObservedEvent`s.
///
/// Each subdirectory represents one HTTP request/response pair.
/// Only LLM API requests (to known hosts like api.anthropic.com, api.openai.com, etc.)
/// are included in the output. Malformed entries are skipped with a warning.
pub fn parse_mitmproxy_dumps(dump_dir: &Path) -> crate::Result<Vec<ObservedEvent>> {
    let mut events = Vec::new();

    let entries = std::fs::read_dir(dump_dir).map_err(|e| {
        crate::Error::Generic(format!(
            "failed to read mitmproxy dump directory {}: {}",
            dump_dir.display(),
            e
        ))
    })?;

    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                warn!("skipping unreadable directory entry: {}", e);
                continue;
            }
        };

        let path = entry.path();
        if !path.is_dir() {
            continue;
        }

        match parse_single_dump(&path) {
            Ok(Some(event)) => events.push(event),
            Ok(None) => {} // filtered out (not an LLM API request)
            Err(e) => {
                warn!(
                    "skipping malformed mitmproxy dump {}: {}",
                    path.display(),
                    e
                );
            }
        }
    }

    // Sort by start timestamp for consistent ordering
    events.sort_by_key(|e| e.started_at);

    Ok(events)
}

/// Merge mitmproxy-captured events into an existing [`ObservedEventTimeline`].
///
/// Events are inserted and the timeline is re-sorted by start timestamp to
/// maintain chronological order.
pub fn merge_mitmproxy_events(
    timeline: &mut ObservedEventTimeline,
    mitm_events: Vec<ObservedEvent>,
) {
    for event in mitm_events {
        timeline.push_event(event);
    }
    timeline.sort_by_timestamp();
}

/// Check whether the given host belongs to a known LLM API provider.
fn is_llm_api_host(host: &str) -> bool {
    let host_lower = host.to_lowercase();
    LLM_API_HOSTS.iter().any(|suffix| host_lower.ends_with(suffix))
}

/// Convert a Unix timestamp (seconds, possibly fractional) to a `DateTime<Utc>`.
fn timestamp_to_datetime(ts: f64) -> DateTime<Utc> {
    let secs = ts as i64;
    let nanos = ((ts - secs as f64) * 1_000_000_000.0) as u32;
    Utc.timestamp_opt(secs, nanos).single().unwrap_or_else(Utc::now)
}

/// Parse a single mitmproxy dump directory into an `ObservedEvent`.
///
/// Returns `Ok(None)` if the request is not to a known LLM API host.
/// Returns `Err` if the directory is malformed (missing required files, bad JSON).
fn parse_single_dump(dir: &Path) -> crate::Result<Option<ObservedEvent>> {
    // Read request metadata
    let request_json_path = dir.join("request.json");
    let request_json = std::fs::read_to_string(&request_json_path)?;
    let req_meta: RequestMeta = serde_json::from_str(&request_json)?;

    // Filter: only LLM API hosts
    if !is_llm_api_host(&req_meta.host) {
        return Ok(None);
    }

    // Read response metadata (optional — request may not have a response yet)
    let response_json_path = dir.join("response.json");
    let resp_meta: Option<ResponseMeta> = if response_json_path.exists() {
        let response_json = std::fs::read_to_string(&response_json_path)?;
        Some(serde_json::from_str(&response_json)?)
    } else {
        None
    };

    // Try to read the decoded response body for content extraction
    let response_body = read_decoded_body(dir, "response");

    // Try to read the decoded request body (for message count)
    let request_body = read_decoded_body(dir, "request");

    // Extract fields for LlmRequest event
    let model = extract_model(&response_body);
    let (response_summary, has_tool_calls) = extract_response_summary(&response_body);
    let usage = extract_token_usage(&response_body);
    let message_count = extract_message_count(&request_body);

    // Timestamps
    let started_at = timestamp_to_datetime(req_meta.timestamp_start);
    let completed_at = resp_meta.as_ref().and_then(|r| r.timestamp_end).map(timestamp_to_datetime);

    // Build a stable ID from the directory name
    let id = dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| format!("mitm-{}", req_meta.timestamp_start));

    let kind = ObservedEventKind::LlmRequest {
        model,
        message_count,
        response_summary,
        has_tool_calls,
        usage: usage.map(Box::new),
        // The mitmproxy dump metadata does not carry the serving credentials
        // account (it is proxy-internal state, not on the wire), so this path
        // leaves it unattributed. The live notification-socket path
        // (`session_event_from_llm_api_call`) stamps it.
        serving_credential_account: None,
    };

    let event = ObservedEvent::with_timestamps(
        format!("mitm-{}", id),
        kind,
        started_at,
        completed_at,
        0, // no PTY byte offset for mitmproxy events
    );

    Ok(Some(event))
}

/// Read the decoded JSON body for a request or response.
///
/// Tries `{prefix}.body.decoded.json` first, then falls back to parsing
/// `{prefix}.body` as UTF-8 JSON.
fn read_decoded_body(dir: &Path, prefix: &str) -> Option<serde_json::Value> {
    // Try the decoded JSON file first
    let decoded_json_path = dir.join(format!("{}.body.decoded.json", prefix));
    if decoded_json_path.exists() {
        if let Ok(content) = std::fs::read_to_string(&decoded_json_path) {
            if let Ok(val) = serde_json::from_str(&content) {
                return Some(val);
            }
        }
    }

    // Fall back to parsing the raw body as JSON
    let body_path = dir.join(format!("{}.body", prefix));
    if body_path.exists() {
        if let Ok(content) = std::fs::read(&body_path) {
            if let Ok(text) = std::str::from_utf8(&content) {
                if let Ok(val) = serde_json::from_str(text) {
                    return Some(val);
                }
            }
        }
    }

    None
}

/// Extract the model name from a response body.
///
/// Supports both Anthropic (`model` at top level) and OpenAI (`model` at top level)
/// response formats.
fn extract_model(body: &Option<serde_json::Value>) -> String {
    body.as_ref()
        .and_then(|v| v.get("model"))
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string()
}

/// Extract a text summary and whether tool calls are present from the response body.
///
/// Handles both Anthropic (content array with type=text/tool_use) and OpenAI
/// (choices[0].message.content / tool_calls) formats.
fn extract_response_summary(body: &Option<serde_json::Value>) -> (String, bool) {
    let Some(body) = body.as_ref() else {
        return (String::new(), false);
    };

    // Anthropic format: { "content": [ { "type": "text", "text": "..." }, { "type": "tool_use", ... } ] }
    if let Some(content) = body.get("content").and_then(|c| c.as_array()) {
        let mut text_parts = Vec::new();
        let mut has_tool_calls = false;

        for item in content {
            match item.get("type").and_then(|t| t.as_str()) {
                Some("text") => {
                    if let Some(text) = item.get("text").and_then(|t| t.as_str()) {
                        text_parts.push(text);
                    }
                }
                Some("tool_use") => {
                    has_tool_calls = true;
                }
                _ => {}
            }
        }

        let summary = text_parts.join(" ");
        let truncated = if summary.len() > 500 {
            format!("{}...", &summary[..497])
        } else {
            summary
        };
        return (truncated, has_tool_calls);
    }

    // OpenAI format: { "choices": [ { "message": { "content": "...", "tool_calls": [...] } } ] }
    if let Some(choices) = body.get("choices").and_then(|c| c.as_array()) {
        if let Some(first) = choices.first() {
            let message = first.get("message").or_else(|| first.get("delta"));
            if let Some(msg) = message {
                let content = msg.get("content").and_then(|c| c.as_str()).unwrap_or("");
                let has_tool_calls = msg
                    .get("tool_calls")
                    .and_then(|tc| tc.as_array())
                    .is_some_and(|arr| !arr.is_empty());

                let truncated = if content.len() > 500 {
                    format!("{}...", &content[..497])
                } else {
                    content.to_string()
                };
                return (truncated, has_tool_calls);
            }
        }
    }

    (String::new(), false)
}

/// Extract the provider token-usage superset from a response body.
///
/// Provider references:
/// - OpenAI Chat/Responses usage fields:
///   https://platform.openai.com/docs/api-reference/chat/object
/// - Anthropic Messages usage fields:
///   https://docs.anthropic.com/en/api/messages
/// - Gemini `UsageMetadata` fields:
///   https://ai.google.dev/api/generate-content#UsageMetadata
fn extract_token_usage(body: &Option<serde_json::Value>) -> Option<TokenUsage> {
    let response = body.as_ref()?;
    let usage = response_usage_object(response)?;

    let mut token_usage = TokenUsage {
        source: TokenUsageSource::ProxyResponse,
        raw_provider_usage_json: serde_json::to_string(usage).ok(),
        ..TokenUsage::default()
    };

    token_usage.input_tokens = get_u64_any(
        usage,
        &["input_tokens", "prompt_tokens", "promptTokenCount"],
    );
    token_usage.output_tokens = get_u64_any(
        usage,
        &["output_tokens", "completion_tokens", "candidatesTokenCount"],
    );
    token_usage.total_tokens =
        get_u64_any(usage, &["total_tokens", "totalTokenCount"]).or_else(|| {
            token_usage
                .input_tokens
                .zip(token_usage.output_tokens)
                .map(|(input, output)| input.saturating_add(output))
        });

    token_usage.input_cached_tokens = get_nested_u64_any(
        usage,
        &[
            &["input_tokens_details", "cached_tokens"],
            &["prompt_tokens_details", "cached_tokens"],
        ],
    );
    token_usage.cache_read_input_tokens = get_u64_any(usage, &["cache_read_input_tokens"]);
    token_usage.cache_creation_input_tokens = get_u64_any(usage, &["cache_creation_input_tokens"]);
    token_usage.cache_creation_ephemeral_5m_input_tokens = get_nested_u64_any(
        usage,
        &[
            &["cache_creation", "ephemeral_5m_input_tokens"],
            &[
                "cache_creation_input_tokens_details",
                "ephemeral_5m_input_tokens",
            ],
        ],
    );
    token_usage.cache_creation_ephemeral_1h_input_tokens = get_nested_u64_any(
        usage,
        &[
            &["cache_creation", "ephemeral_1h_input_tokens"],
            &[
                "cache_creation_input_tokens_details",
                "ephemeral_1h_input_tokens",
            ],
        ],
    );
    token_usage.cached_content_tokens = get_u64_any(usage, &["cachedContentTokenCount"]);

    token_usage.input_audio_tokens = get_nested_u64_any(
        usage,
        &[
            &["input_tokens_details", "audio_tokens"],
            &["prompt_tokens_details", "audio_tokens"],
        ],
    );
    token_usage.output_audio_tokens = get_nested_u64_any(
        usage,
        &[
            &["output_tokens_details", "audio_tokens"],
            &["completion_tokens_details", "audio_tokens"],
        ],
    );
    token_usage.output_reasoning_tokens = get_nested_u64_any(
        usage,
        &[
            &["output_tokens_details", "reasoning_tokens"],
            &["completion_tokens_details", "reasoning_tokens"],
        ],
    );
    token_usage.output_thoughts_tokens = get_u64_any(usage, &["thoughtsTokenCount"]);
    token_usage.accepted_prediction_tokens = get_nested_u64_any(
        usage,
        &[&["completion_tokens_details", "accepted_prediction_tokens"]],
    );
    token_usage.rejected_prediction_tokens = get_nested_u64_any(
        usage,
        &[&["completion_tokens_details", "rejected_prediction_tokens"]],
    );
    token_usage.tool_use_prompt_tokens = get_u64_any(usage, &["toolUsePromptTokenCount"]);
    token_usage.server_web_search_requests =
        get_nested_u64_any(usage, &[&["server_tool_use", "web_search_requests"]]);

    push_modality_details(
        &mut token_usage.modality_details,
        usage,
        "promptTokensDetails",
        TokenUsagePhase::Input,
    );
    push_modality_details(
        &mut token_usage.modality_details,
        usage,
        "cacheTokensDetails",
        TokenUsagePhase::Cache,
    );
    push_modality_details(
        &mut token_usage.modality_details,
        usage,
        "candidatesTokensDetails",
        TokenUsagePhase::Output,
    );
    push_modality_details(
        &mut token_usage.modality_details,
        usage,
        "toolUsePromptTokensDetails",
        TokenUsagePhase::ToolInput,
    );

    Some(token_usage)
}

fn response_usage_object(response: &serde_json::Value) -> Option<&serde_json::Value> {
    response
        .get("usage")
        .or_else(|| response.get("usageMetadata"))
        .or_else(|| response.get("message").and_then(|message| message.get("usage")))
}

fn get_u64_any(value: &serde_json::Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|key| value.get(*key).and_then(|value| value.as_u64()))
}

fn get_nested_u64(value: &serde_json::Value, path: &[&str]) -> Option<u64> {
    let mut current = value;
    for segment in path {
        current = current.get(*segment)?;
    }
    current.as_u64()
}

fn get_nested_u64_any(value: &serde_json::Value, paths: &[&[&str]]) -> Option<u64> {
    paths.iter().find_map(|path| get_nested_u64(value, path))
}

fn push_modality_details(
    details: &mut Vec<ModalityTokenUsage>,
    usage: &serde_json::Value,
    field: &str,
    phase: TokenUsagePhase,
) {
    let Some(items) = usage.get(field).and_then(|value| value.as_array()) else {
        return;
    };

    for item in items {
        let modality = item.get("modality").and_then(|value| value.as_str()).unwrap_or("unknown");
        let tokens = item
            .get("tokenCount")
            .or_else(|| item.get("token_count"))
            .and_then(|value| value.as_u64());

        if let Some(tokens) = tokens {
            details.push(ModalityTokenUsage {
                phase,
                modality: modality.to_string(),
                tokens,
            });
        }
    }
}

/// Extract the number of messages from the request body.
///
/// Both Anthropic and OpenAI use a `messages` array in the request.
fn extract_message_count(body: &Option<serde_json::Value>) -> u32 {
    body.as_ref()
        .and_then(|v| v.get("messages"))
        .and_then(|v| v.as_array())
        .map(|arr| arr.len() as u32)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    /// Helper to create a mock mitmproxy dump directory with request/response files.
    fn create_dump_dir(
        parent: &Path,
        name: &str,
        host: &str,
        path: &str,
        request_body: Option<&serde_json::Value>,
        response_body: Option<&serde_json::Value>,
        status_code: u16,
    ) -> std::path::PathBuf {
        let dir = parent.join(name);
        fs::create_dir_all(&dir).unwrap();

        // Write request.json
        let req_meta = serde_json::json!({
            "timestamp_start": 1700000000.123,
            "method": "POST",
            "scheme": "https",
            "host": host,
            "port": 443,
            "path": path,
            "http_version": "HTTP/2.0",
            "headers": [["content-type", "application/json"], ["x-api-key", "sk-test"]],
            "content_length": 100,
            "pretty_url": format!("https://{}{}", host, path),
            "content_encoding": [],
            "decoded": false,
        });
        fs::write(
            dir.join("request.json"),
            serde_json::to_string_pretty(&req_meta).unwrap(),
        )
        .unwrap();

        // Write request body
        if let Some(body) = request_body {
            fs::write(
                dir.join("request.body"),
                serde_json::to_string(body).unwrap(),
            )
            .unwrap();
            fs::write(
                dir.join("request.body.decoded.json"),
                serde_json::to_string_pretty(body).unwrap(),
            )
            .unwrap();
        } else {
            fs::write(dir.join("request.body"), b"").unwrap();
        }

        // Write response.json
        let resp_meta = serde_json::json!({
            "timestamp_start": 1700000001.0,
            "timestamp_end": 1700000002.456,
            "status_code": status_code,
            "reason": "OK",
            "http_version": "HTTP/2.0",
            "headers": [["content-type", "application/json"]],
            "content_length": 200,
            "content_encoding": [],
            "decoded": false,
        });
        fs::write(
            dir.join("response.json"),
            serde_json::to_string_pretty(&resp_meta).unwrap(),
        )
        .unwrap();

        // Write response body
        if let Some(body) = response_body {
            fs::write(
                dir.join("response.body"),
                serde_json::to_string(body).unwrap(),
            )
            .unwrap();
            fs::write(
                dir.join("response.body.decoded.json"),
                serde_json::to_string_pretty(body).unwrap(),
            )
            .unwrap();
        } else {
            fs::write(dir.join("response.body"), b"").unwrap();
        }

        dir
    }

    #[test]
    fn test_parse_anthropic_request() {
        let tmp = TempDir::new().unwrap();

        let request_body = serde_json::json!({
            "model": "claude-sonnet-4-20250514",
            "messages": [
                {"role": "user", "content": "Hello"},
                {"role": "assistant", "content": "Hi there!"},
                {"role": "user", "content": "Help me with code"}
            ],
            "max_tokens": 4096
        });

        let response_body = serde_json::json!({
            "id": "msg_abc123",
            "type": "message",
            "model": "claude-sonnet-4-20250514",
            "content": [
                {"type": "text", "text": "I'll help you with your code."},
                {"type": "tool_use", "id": "toolu_1", "name": "read_file", "input": {"path": "src/main.rs"}}
            ],
            "usage": {
                "input_tokens": 150,
                "output_tokens": 75,
                "cache_creation_input_tokens": 20,
                "cache_read_input_tokens": 10,
                "cache_creation": {
                    "ephemeral_5m_input_tokens": 12,
                    "ephemeral_1h_input_tokens": 8
                },
                "server_tool_use": {
                    "web_search_requests": 2
                }
            }
        });

        create_dump_dir(
            tmp.path(),
            "20241115_120000_1700000000123",
            "api.anthropic.com",
            "/v1/messages",
            Some(&request_body),
            Some(&response_body),
            200,
        );

        let events = parse_mitmproxy_dumps(tmp.path()).unwrap();
        assert_eq!(events.len(), 1);

        let event = &events[0];
        assert!(event.id.starts_with("mitm-"));
        assert!(event.completed_at.is_some());

        if let ObservedEventKind::LlmRequest {
            model,
            message_count,
            response_summary,
            has_tool_calls,
            usage,
            ..
        } = &event.kind
        {
            assert_eq!(model, "claude-sonnet-4-20250514");
            assert_eq!(*message_count, 3);
            assert!(response_summary.contains("I'll help you with your code."));
            assert!(*has_tool_calls);
            let usage = usage.as_ref().expect("token usage");
            assert_eq!(usage.input_tokens, Some(150));
            assert_eq!(usage.output_tokens, Some(75));
            assert_eq!(usage.source, TokenUsageSource::ProxyResponse);
            assert_eq!(usage.total_tokens, Some(225));
            assert_eq!(usage.cache_creation_input_tokens, Some(20));
            assert_eq!(usage.cache_read_input_tokens, Some(10));
            assert_eq!(usage.cache_creation_ephemeral_5m_input_tokens, Some(12));
            assert_eq!(usage.cache_creation_ephemeral_1h_input_tokens, Some(8));
            assert_eq!(usage.server_web_search_requests, Some(2));
            assert!(usage.raw_provider_usage_json.is_some());
        } else {
            panic!("Expected LlmRequest kind");
        }
    }

    #[test]
    fn test_parse_openai_request() {
        let tmp = TempDir::new().unwrap();

        let request_body = serde_json::json!({
            "model": "gpt-4o",
            "messages": [
                {"role": "system", "content": "You are a helpful assistant."},
                {"role": "user", "content": "Write a function"}
            ]
        });

        let response_body = serde_json::json!({
            "id": "chatcmpl-abc",
            "model": "gpt-4o-2024-05-13",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "Here is the function you requested.",
                    "tool_calls": null
                },
                "finish_reason": "stop"
            }],
            "usage": {
                "prompt_tokens": 200,
                "completion_tokens": 100,
                "total_tokens": 300,
                "prompt_tokens_details": {
                    "cached_tokens": 120,
                    "audio_tokens": 5
                },
                "completion_tokens_details": {
                    "reasoning_tokens": 40,
                    "audio_tokens": 7,
                    "accepted_prediction_tokens": 8,
                    "rejected_prediction_tokens": 3
                }
            }
        });

        create_dump_dir(
            tmp.path(),
            "20241115_120100_1700000060000",
            "api.openai.com",
            "/v1/chat/completions",
            Some(&request_body),
            Some(&response_body),
            200,
        );

        let events = parse_mitmproxy_dumps(tmp.path()).unwrap();
        assert_eq!(events.len(), 1);

        if let ObservedEventKind::LlmRequest {
            model,
            message_count,
            response_summary,
            has_tool_calls,
            usage,
            ..
        } = &events[0].kind
        {
            assert_eq!(model, "gpt-4o-2024-05-13");
            assert_eq!(*message_count, 2);
            assert_eq!(response_summary, "Here is the function you requested.");
            assert!(!*has_tool_calls);
            let usage = usage.as_ref().expect("token usage");
            assert_eq!(usage.input_tokens, Some(200));
            assert_eq!(usage.output_tokens, Some(100));
            assert_eq!(usage.total_tokens, Some(300));
            assert_eq!(usage.input_cached_tokens, Some(120));
            assert_eq!(usage.input_audio_tokens, Some(5));
            assert_eq!(usage.output_reasoning_tokens, Some(40));
            assert_eq!(usage.output_audio_tokens, Some(7));
            assert_eq!(usage.accepted_prediction_tokens, Some(8));
            assert_eq!(usage.rejected_prediction_tokens, Some(3));
        } else {
            panic!("Expected LlmRequest kind");
        }
    }

    #[test]
    fn test_parse_gemini_usage_metadata() {
        let tmp = TempDir::new().unwrap();

        let request_body = serde_json::json!({
            "model": "gemini-2.5-pro",
            "contents": [{"role": "user", "parts": [{"text": "Summarize this image"}]}]
        });

        let response_body = serde_json::json!({
            "model": "gemini-2.5-pro",
            "candidates": [],
            "usageMetadata": {
                "promptTokenCount": 50,
                "candidatesTokenCount": 25,
                "totalTokenCount": 90,
                "cachedContentTokenCount": 7,
                "thoughtsTokenCount": 15,
                "toolUsePromptTokenCount": 4,
                "promptTokensDetails": [
                    {"modality": "TEXT", "tokenCount": 30},
                    {"modality": "IMAGE", "tokenCount": 20}
                ],
                "cacheTokensDetails": [
                    {"modality": "TEXT", "tokenCount": 7}
                ],
                "candidatesTokensDetails": [
                    {"modality": "TEXT", "tokenCount": 25}
                ],
                "toolUsePromptTokensDetails": [
                    {"modality": "TEXT", "tokenCount": 4}
                ]
            }
        });

        create_dump_dir(
            tmp.path(),
            "20241115_120200_1700000120000",
            "generativelanguage.googleapis.com",
            "/v1beta/models/gemini-2.5-pro:generateContent",
            Some(&request_body),
            Some(&response_body),
            200,
        );

        let events = parse_mitmproxy_dumps(tmp.path()).unwrap();
        assert_eq!(events.len(), 1);

        if let ObservedEventKind::LlmRequest { usage, .. } = &events[0].kind {
            let usage = usage.as_ref().expect("gemini usage metadata");
            assert_eq!(usage.input_tokens, Some(50));
            assert_eq!(usage.output_tokens, Some(25));
            assert_eq!(usage.total_tokens, Some(90));
            assert_eq!(usage.cached_content_tokens, Some(7));
            assert_eq!(usage.output_thoughts_tokens, Some(15));
            assert_eq!(usage.tool_use_prompt_tokens, Some(4));
            assert_eq!(usage.modality_details.len(), 5);
            assert!(usage.modality_details.iter().any(|detail| {
                detail.phase == TokenUsagePhase::Input
                    && detail.modality == "IMAGE"
                    && detail.tokens == 20
            }));
            assert!(usage.modality_details.iter().any(|detail| {
                detail.phase == TokenUsagePhase::ToolInput
                    && detail.modality == "TEXT"
                    && detail.tokens == 4
            }));
        } else {
            panic!("Expected LlmRequest kind");
        }
    }

    #[test]
    fn test_filters_non_llm_hosts() {
        let tmp = TempDir::new().unwrap();

        // LLM API request
        create_dump_dir(
            tmp.path(),
            "20241115_120000_1700000000000",
            "api.anthropic.com",
            "/v1/messages",
            None,
            Some(&serde_json::json!({"model": "claude-sonnet-4-20250514", "content": []})),
            200,
        );

        // Non-LLM request (should be filtered out)
        create_dump_dir(
            tmp.path(),
            "20241115_120001_1700000001000",
            "github.com",
            "/api/v3/repos",
            None,
            Some(&serde_json::json!({"name": "test-repo"})),
            200,
        );

        // Another non-LLM request
        create_dump_dir(
            tmp.path(),
            "20241115_120002_1700000002000",
            "registry.npmjs.org",
            "/express",
            None,
            Some(&serde_json::json!({"name": "express"})),
            200,
        );

        let events = parse_mitmproxy_dumps(tmp.path()).unwrap();
        assert_eq!(events.len(), 1, "only LLM API requests should be included");
    }

    #[test]
    fn test_skips_malformed_entries() {
        let tmp = TempDir::new().unwrap();

        // Valid entry
        create_dump_dir(
            tmp.path(),
            "20241115_120000_1700000000000",
            "api.anthropic.com",
            "/v1/messages",
            None,
            Some(&serde_json::json!({"model": "claude-sonnet-4-20250514", "content": []})),
            200,
        );

        // Malformed entry: bad JSON in request.json
        let bad_dir = tmp.path().join("20241115_120001_bad");
        fs::create_dir_all(&bad_dir).unwrap();
        fs::write(bad_dir.join("request.json"), "not valid json{{{").unwrap();

        // Malformed entry: missing request.json entirely
        let empty_dir = tmp.path().join("20241115_120002_empty");
        fs::create_dir_all(&empty_dir).unwrap();

        let events = parse_mitmproxy_dumps(tmp.path()).unwrap();
        assert_eq!(events.len(), 1, "malformed entries should be skipped");
    }

    #[test]
    fn test_merge_preserves_chronological_order() {
        use crate::observed_events::{AgentType, SessionMetadata};
        use std::path::PathBuf;

        let metadata = SessionMetadata::new("test-session".to_string(), PathBuf::from("/tmp"));
        let mut timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

        // Add existing events at t=100 and t=300
        let t100 = Utc.timestamp_opt(100, 0).unwrap();
        let t300 = Utc.timestamp_opt(300, 0).unwrap();

        timeline.push_event(ObservedEvent::with_timestamps(
            "existing-1".to_string(),
            ObservedEventKind::AgentMessage {
                content: "first".to_string(),
                is_thinking: false,
            },
            t100,
            None,
            0,
        ));
        timeline.push_event(ObservedEvent::with_timestamps(
            "existing-2".to_string(),
            ObservedEventKind::AgentMessage {
                content: "third".to_string(),
                is_thinking: false,
            },
            t300,
            None,
            0,
        ));

        // Create mitm event at t=200 (between the two existing ones)
        let t200 = Utc.timestamp_opt(200, 0).unwrap();
        let mitm_events = vec![ObservedEvent::with_timestamps(
            "mitm-middle".to_string(),
            ObservedEventKind::LlmRequest {
                model: "claude-sonnet-4-20250514".to_string(),
                message_count: 1,
                response_summary: "response".to_string(),
                has_tool_calls: false,
                usage: None,
                serving_credential_account: None,
            },
            t200,
            Some(Utc.timestamp_opt(201, 0).unwrap()),
            0,
        )];

        merge_mitmproxy_events(&mut timeline, mitm_events);

        assert_eq!(timeline.len(), 3);
        let ids: Vec<&str> = timeline.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, vec!["existing-1", "mitm-middle", "existing-2"]);
    }

    #[test]
    fn test_is_llm_api_host() {
        assert!(is_llm_api_host("api.anthropic.com"));
        assert!(is_llm_api_host("api.openai.com"));
        assert!(is_llm_api_host("generativelanguage.googleapis.com"));
        assert!(is_llm_api_host("api.groq.com"));
        assert!(is_llm_api_host("api.mistral.ai"));

        assert!(!is_llm_api_host("github.com"));
        assert!(!is_llm_api_host("registry.npmjs.org"));
        assert!(!is_llm_api_host("example.com"));
    }

    #[test]
    fn test_response_summary_truncation() {
        let long_text = "x".repeat(600);
        let body = Some(serde_json::json!({
            "content": [{"type": "text", "text": long_text}]
        }));

        let (summary, _) = extract_response_summary(&body);
        assert_eq!(summary.len(), 500); // 497 chars + "..."
        assert!(summary.ends_with("..."));
    }

    #[test]
    fn test_missing_response() {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join("20241115_120000_1700000000000");
        fs::create_dir_all(&dir).unwrap();

        // Write only request.json, no response
        let req_meta = serde_json::json!({
            "timestamp_start": 1700000000.0,
            "method": "POST",
            "host": "api.anthropic.com",
            "path": "/v1/messages",
            "headers": [],
            "content_length": 0,
        });
        fs::write(
            dir.join("request.json"),
            serde_json::to_string(&req_meta).unwrap(),
        )
        .unwrap();

        let events = parse_mitmproxy_dumps(tmp.path()).unwrap();
        assert_eq!(events.len(), 1);
        assert!(events[0].completed_at.is_none());
    }

    #[test]
    fn test_empty_dump_dir() {
        let tmp = TempDir::new().unwrap();
        let events = parse_mitmproxy_dumps(tmp.path()).unwrap();
        assert!(events.is_empty());
    }

    #[test]
    fn test_openai_tool_calls_detected() {
        let body = Some(serde_json::json!({
            "choices": [{
                "message": {
                    "content": "Let me check that file.",
                    "tool_calls": [
                        {"id": "call_1", "type": "function", "function": {"name": "read_file", "arguments": "{}"}}
                    ]
                }
            }]
        }));

        let (summary, has_tools) = extract_response_summary(&body);
        assert_eq!(summary, "Let me check that file.");
        assert!(has_tools);
    }
}
