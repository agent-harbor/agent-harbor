// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of the live usage records (LRC-AREQ1). No mocks: the inputs
//! are request and response shapes as Claude Code and Codex send and receive
//! them.

use super::*;
use serde_json::json;

fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

fn main_body() -> Value {
    json!({
        "model": "claude-sonnet-4-5",
        "system": [{"type": "text", "text": "You are Claude Code, Anthropic's official CLI for Claude."}],
        "tools": [{"name": "Bash", "input_schema": {"type": "object"}}],
        "messages": [{"role": "user", "content": "fix the bug"}]
    })
}

#[test]
fn claude_codes_own_request_class_decides_the_role() {
    let body = main_body();
    for (class, role) in [
        ("main", RequestRole::Main),
        ("subagent", RequestRole::Subagent),
        ("workflow", RequestRole::Subagent),
        ("compaction", RequestRole::Compaction),
        ("auxiliary", RequestRole::Auxiliary),
        ("side_reply", RequestRole::Auxiliary),
    ] {
        assert_eq!(
            classify_request_role(
                &headers(&[(CLAUDE_REQUEST_CLASS_HEADER, class)]),
                "/v1/messages",
                Some(&body)
            ),
            role,
            "{class}"
        );
    }
    // An unknown class falls through to the request itself.
    assert_eq!(
        classify_request_role(
            &headers(&[(CLAUDE_REQUEST_CLASS_HEADER, "brand_new")]),
            "/v1/messages",
            Some(&body)
        ),
        RequestRole::Main
    );
}

#[test]
fn without_hint_headers_the_request_decides_the_role() {
    let path = "/v1/messages";
    assert_eq!(
        classify_request_role(&[], path, Some(&main_body())),
        RequestRole::Main
    );
    // A sub-agent context's id header.
    assert_eq!(
        classify_request_role(
            &headers(&[(CLAUDE_AGENT_ID_HEADER, "a1b2")]),
            path,
            Some(&main_body())
        ),
        RequestRole::Subagent
    );
    // Claude Code's compaction: its summary prompt in the last user message,
    // even with tools and a sub-agent header absent.
    let mut compaction = main_body();
    compaction["messages"] = json!([
        {"role": "user", "content": "fix the bug"},
        {"role": "assistant", "content": "done"},
        {"role": "user", "content": [{"type": "text", "text": format!("{CLAUDE_SUMMARY_PROMPT}, paying attention to...")}]}
    ]);
    assert_eq!(
        classify_request_role(&[], path, Some(&compaction)),
        RequestRole::Compaction
    );
    // Claude Code's client headers name it, but its main turn stays main.
    let claude = headers(&[
        ("user-agent", "claude-cli/2.1.322 (external, cli)"),
        ("x-app", "cli"),
    ]);
    assert_eq!(
        classify_request_role(&claude, path, Some(&main_body())),
        RequestRole::Main
    );
    // A tool-less Claude Code request is not auxiliary by that alone: the
    // side-call catalogue decides (LRC-AREQ1). A title with no catalogued
    // text, from a version the catalogue does not list, stays main; the
    // captured title is auxiliary in side_calls_tests.
    let title = json!({"model": "claude-haiku-4-5", "max_tokens": 64,
        "system": "Summarize this coding conversation in under 50 characters",
        "messages": [{"role": "user", "content": "fix the bug"}]});
    assert_eq!(
        classify_request_role(&claude, path, Some(&title)),
        RequestRole::Main
    );
    assert_eq!(
        classify_request_role(&headers(&[("x-app", "cli")]), path, Some(&main_body())),
        RequestRole::Main
    );
}

/// An agent whose main turns offer no tools (aider) keeps them `main`: only
/// a request its agent labels, or one the side-call catalogue matches, is
/// auxiliary (LRC-AREQ1 defines auxiliary calls by purpose). The aider capture
/// is not in this environment, so the real tool-less no-entry control is the
/// Codex main turn in `side_calls_tests`; this test is a synthetic shape.
#[test]
fn a_tool_less_agents_main_turns_stay_main() {
    let path = "/v1/chat/completions";
    let aider_turn = json!({"model": "gpt-4o", "stream": true, "messages": [
        {"role": "system", "content": "Act as an expert software developer."},
        {"role": "user", "content": "add a --verbose flag"}]});
    let aider = headers(&[("user-agent", "litellm/1.74.0")]);
    assert_eq!(
        classify_request_role(&aider, path, Some(&aider_turn)),
        RequestRole::Main
    );
    assert_eq!(
        classify_request_role(&[], "/v1/messages", None),
        RequestRole::Main
    );
    // ... while an agent's own auxiliary label still wins.
    assert_eq!(
        classify_request_role(
            &headers(&[(CLAUDE_REQUEST_CLASS_HEADER, "auxiliary")]),
            path,
            Some(&aider_turn)
        ),
        RequestRole::Auxiliary
    );
}

#[test]
fn codex_subagent_header_and_remote_compaction_decide_the_role() {
    let body = json!({"model": "gpt-5.5", "tools": [{"type": "function", "name": "shell"}],
        "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hi"}]}]});
    for (value, role) in [
        ("compact", RequestRole::Compaction),
        ("review", RequestRole::Subagent),
        ("thread_spawn", RequestRole::Subagent),
        ("collab_spawn", RequestRole::Subagent),
        ("memory_consolidation", RequestRole::Auxiliary),
        ("guardian", RequestRole::Auxiliary),
    ] {
        assert_eq!(
            classify_request_role(
                &headers(&[(CODEX_SUBAGENT_HEADER, value)]),
                "/v1/responses",
                Some(&body)
            ),
            role,
            "{value}"
        );
    }
    assert_eq!(
        classify_request_role(&[], "/v1/responses/compact", Some(&body)),
        RequestRole::Compaction
    );
    let mut trigger = body.clone();
    trigger["input"]
        .as_array_mut()
        .expect("input")
        .push(json!({"type": "compaction_trigger"}));
    assert_eq!(
        classify_request_role(&[], "/v1/responses", Some(&trigger)),
        RequestRole::Compaction
    );
    assert_eq!(
        classify_request_role(&[], "/v1/responses", Some(&body)),
        RequestRole::Main
    );
}

#[test]
fn request_id_prefers_the_header_then_the_message_id() {
    assert_eq!(
        provider_request_id(&headers(&[("Request-Id", "req_011")]), b"{}").as_deref(),
        Some("req_011")
    );
    assert_eq!(
        provider_request_id(&headers(&[("x-request-id", "req-oa")]), b"{}").as_deref(),
        Some("req-oa")
    );
    let stream = b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_01\",\"usage\":{\"input_tokens\":3}}}\n\n";
    assert_eq!(provider_request_id(&[], stream).as_deref(), Some("msg_01"));
    assert_eq!(
        provider_request_id(&[], br#"{"id":"resp_1"}"#).as_deref(),
        Some("resp_1")
    );
    assert_eq!(provider_request_id(&[], b"not json"), None);
}

#[test]
fn window_headers_keep_only_the_usage_windows() {
    let map = window_headers(&headers(&[
        ("Anthropic-Ratelimit-Unified-5h-Utilization", "0.25"),
        ("x-codex-primary-used-percent", "12"),
        ("content-type", "text/event-stream"),
    ]))
    .expect("windows");
    assert_eq!(map.len(), 2);
    assert_eq!(map["anthropic-ratelimit-unified-5h-utilization"], "0.25");
    assert_eq!(map["x-codex-primary-used-percent"], "12");
    assert!(window_headers(&headers(&[("content-type", "x")])).is_none());
}

fn sse(events: &[Value]) -> Vec<u8> {
    events
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap_or("")
            )
        })
        .collect::<String>()
        .into_bytes()
}

#[test]
fn a_complete_stream_is_the_providers_usage_and_a_cut_one_is_estimated() {
    let start = json!({"type": "message_start", "message": {"id": "msg_1", "usage": {
        "input_tokens": 10, "cache_read_input_tokens": 1000, "cache_creation_input_tokens": 50,
        "output_tokens": 1}}});
    let delta = json!({"type": "content_block_delta", "index": 0,
        "delta": {"type": "text_delta", "text": "0123456789abcdef0123"}});
    let tool = json!({"type": "content_block_delta", "index": 1,
        "delta": {"type": "input_json_delta", "partial_json": "{\"cmd\":\"ls\"}"}});
    let end = json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
        "usage": {"output_tokens": 42}});

    let (usage, estimated) =
        stream_usage(&sse(&[start.clone(), delta.clone(), end])).expect("complete");
    assert!(!estimated);
    assert_eq!(usage["output_tokens"], 42);
    assert_eq!(usage["cache_read_input_tokens"], 1000);

    // Cut after the deltas: message_start's counts, output from the 20 + 12
    // streamed characters (⌈32 / 4⌉ = 8).
    let (usage, estimated) = stream_usage(&sse(&[start.clone(), delta, tool])).expect("cut");
    assert!(estimated);
    assert_eq!(usage["input_tokens"], 10);
    assert_eq!(usage["cache_read_input_tokens"], 1000);
    assert_eq!(usage["output_tokens"], 8);

    // Cut before any text: message_start's own output count stands.
    let (usage, estimated) = stream_usage(&sse(&[start])).expect("cut at start");
    assert!(estimated);
    assert_eq!(usage["output_tokens"], 1);

    // Not an Anthropic stream.
    assert!(stream_usage(br#"{"usage":{"input_tokens":1}}"#).is_none());
}
