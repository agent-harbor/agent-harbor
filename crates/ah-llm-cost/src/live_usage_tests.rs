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

/// Codex's TUI title call, captured from Codex 0.154.0's interactive TUI
/// (gpu-server-002, 2026-12-06): its only mark is the `thread_source` of its
/// `x-codex-turn-metadata` header, `system`. It sends no
/// `x-openai-subagent`, and its own `session-id`.
const CODEX_0154_TITLE_METADATA: &str = r#"{"installation_id":"0b85cb47-42be-4c41-827e-d84c5eefb252","session_id":"01a24a75-7908-7c83-99ca-90fd5a2a5119","thread_id":"01a24a75-7908-7c83-99ca-90fd5a2a5119","agent_name":"/root","turn_id":"01a24a75-7944-71b0-8382-db43f99f8eea","window_id":"01a24a75-7908-7c83-99ca-90fd5a2a5119:0","window_number":0,"context_window_id":"01a24a75-7908-7c83-99ca-910b56203ff3","request_kind":"turn","root_turn_id":"01a24a75-7944-71b0-8382-db43f99f8eea","thread_source":"system","sandbox":"seccomp","sandbox_mode":"read-only","auto_review_enabled":false,"node_repl_auto_review_required":false,"node_repl_disabled":false,"turn_started_at_unix_ms":1796545542472}"#;
/// The main turn of the same 0.154.0 session: `thread_source` `user`.
const CODEX_0154_MAIN_METADATA: &str = r#"{"installation_id":"0b85cb47-42be-4c41-827e-d84c5eefb252","session_id":"01a24a75-76fb-7571-bd1e-76205e31833c","thread_id":"01a24a75-76fb-7571-bd1e-76205e31833c","agent_name":"/root","turn_id":"01a24a75-77fc-7b01-b1b9-2b063aaa8db3","window_id":"01a24a75-76fb-7571-bd1e-76205e31833c:0","window_number":0,"context_window_id":"01a24a75-76fb-7571-bd1e-7633de37992f","request_kind":"turn","root_turn_id":"01a24a75-77fc-7b01-b1b9-2b063aaa8db3","thread_source":"user","sandbox":"none","sandbox_mode":"danger-full-access","auto_review_enabled":false,"node_repl_auto_review_required":false,"node_repl_disabled":false,"turn_started_at_unix_ms":1796545542157}"#;
/// Codex 0.167.1's TUI title call, captured the same way: `thread_source`
/// `thread_title`.
const CODEX_0167_TITLE_METADATA: &str = r#"{"installation_id":"b94b53df-dada-44d2-bc0a-0cabc33ef364","session_id":"01a24a75-f60c-74a2-9a79-c48bd21cb14e","thread_id":"01a24a75-f60c-74a2-9a79-c48bd21cb14e","agent_name":"/root","turn_id":"01a24a75-f63f-7380-b275-ddce50f4fd74","window_id":"01a24a75-f60c-74a2-9a79-c48bd21cb14e:0","window_number":0,"context_window_id":"01a24a75-f616-7d20-af5e-bd7b7a9d9ddf","request_kind":"turn","history_initialization":"new","root_turn_id":"01a24a75-f63f-7380-b275-ddce50f4fd74","thread_source":"thread_title","sandbox":"seccomp","sandbox_mode":"read-only","auto_review_enabled":false,"node_repl_auto_review_required":false,"node_repl_disabled":false,"turn_started_at_unix_ms":1796545574465,"analytics_enabled":true,"model":"gpt-5.1-codex"}"#;
/// The main turn of the same 0.167.1 session.
const CODEX_0167_MAIN_METADATA: &str = r#"{"installation_id":"b94b53df-dada-44d2-bc0a-0cabc33ef364","session_id":"01a24a75-f3e9-75e0-b5da-52241d43dc87","thread_id":"01a24a75-f3e9-75e0-b5da-52241d43dc87","agent_name":"/root","turn_id":"01a24a75-f507-7973-8f19-92c29f3aeb9c","window_id":"01a24a75-f3e9-75e0-b5da-52241d43dc87:0","window_number":0,"context_window_id":"01a24a75-f424-7772-975f-278a89b22f64","request_kind":"turn","history_initialization":"new","root_turn_id":"01a24a75-f507-7973-8f19-92c29f3aeb9c","thread_source":"user","turn_trigger":"user","sandbox":"none","sandbox_mode":"danger-full-access","auto_review_enabled":false,"node_repl_auto_review_required":false,"node_repl_disabled":false,"turn_started_at_unix_ms":1796545574171,"analytics_enabled":true,"model":"gpt-5.1-codex"}"#;

/// The role a Codex request has by its `x-codex-turn-metadata` alone, with
/// its user agent and no body: the way the held overload sequence asks
/// (`llm_api_proxy::overload_sequence::takes_part`).
fn codex_role(version: &str, metadata: &str) -> RequestRole {
    let agent = format!("codex-tui/{version} (NixOS 26.5.0; x86_64)");
    classify_request_role(
        &headers(&[
            ("user-agent", agent.as_str()),
            (CODEX_TURN_METADATA_HEADER, metadata),
        ]),
        "",
        None,
    )
}

/// Codex marks the threads that are not the session's conversation in the
/// `thread_source` of its `x-codex-turn-metadata` header, and nowhere else
/// for some of them: its TUI's title call (`system` on 0.154.0,
/// `thread_title` on 0.167.1) carries no `x-openai-subagent`. A `user`
/// thread, an `automation` thread (Codex's own analytics count it as a
/// user's), and a request without the header or with one that is not JSON
/// are decided by the rules after it.
#[test]
fn codex_turn_metadata_thread_source_decides_the_role() {
    assert_eq!(
        codex_role("0.154.0", CODEX_0154_TITLE_METADATA),
        RequestRole::Auxiliary,
        "0.154.0's title call"
    );
    assert_eq!(
        codex_role("0.167.1", CODEX_0167_TITLE_METADATA),
        RequestRole::Auxiliary,
        "0.167.1's title call"
    );
    assert_eq!(
        codex_role("0.154.0", CODEX_0154_MAIN_METADATA),
        RequestRole::Main
    );
    assert_eq!(
        codex_role("0.167.1", CODEX_0167_MAIN_METADATA),
        RequestRole::Main
    );
    for (source, role) in [
        ("user", RequestRole::Main),
        ("automation", RequestRole::Main),
        ("subagent", RequestRole::Subagent),
        ("guardian_review", RequestRole::Auxiliary),
        ("memory_consolidation", RequestRole::Auxiliary),
        ("thread_title", RequestRole::Auxiliary),
        ("system", RequestRole::Auxiliary),
        ("tui_side_chat", RequestRole::Auxiliary),
        ("ambient_suggestions", RequestRole::Auxiliary),
        ("thread_sample", RequestRole::Auxiliary),
        ("a_feature_a_later_codex_adds", RequestRole::Auxiliary),
    ] {
        let metadata = json!({"request_kind": "turn", "thread_source": source}).to_string();
        assert_eq!(codex_role("0.167.1", &metadata), role, "{source}");
    }
    for metadata in [
        r#"{"request_kind":"turn"}"#,
        r#"{"thread_source":null}"#,
        r#"{"thread_source":7}"#,
        "not json",
        "",
    ] {
        assert_eq!(
            codex_role("0.167.1", metadata),
            RequestRole::Main,
            "{metadata:?}"
        );
    }
    // The main thread's compaction is still decided by its body, and Codex's
    // own sub-agent header still comes first.
    let compaction = json!({"input": [{"type": "compaction_trigger"}]});
    assert_eq!(
        classify_request_role(
            &headers(&[(CODEX_TURN_METADATA_HEADER, CODEX_0167_MAIN_METADATA)]),
            "/v1/responses",
            Some(&compaction)
        ),
        RequestRole::Compaction
    );
    assert_eq!(
        classify_request_role(
            &headers(&[
                (CODEX_SUBAGENT_HEADER, "compact"),
                (CODEX_TURN_METADATA_HEADER, CODEX_0167_TITLE_METADATA),
            ]),
            "",
            None
        ),
        RequestRole::Compaction
    );
}

/// [`ROLE_HEADERS`] is every header the classifier reads: a request
/// reduced to them has the role the whole request has, for each kind of
/// mark the agents send.
#[test]
fn the_role_headers_alone_decide_the_role() {
    let marked = [
        headers(&[(CLAUDE_REQUEST_CLASS_HEADER, "auxiliary")]),
        headers(&[(CLAUDE_AGENT_ID_HEADER, "a50d7ee7e88a6a0db")]),
        headers(&[(CODEX_SUBAGENT_HEADER, "review")]),
        headers(&[(CODEX_TURN_METADATA_HEADER, CODEX_0154_TITLE_METADATA)]),
        headers(&[(CODEX_TURN_METADATA_HEADER, CODEX_0167_TITLE_METADATA)]),
    ];
    let noise = headers(&[
        ("authorization", "Bearer sk-not-a-role"),
        ("content-type", "application/json"),
    ]);
    for marks in marked {
        let mut whole = noise.clone();
        whole.extend(marks.iter().cloned());
        let reduced: Vec<(String, String)> = whole
            .iter()
            .filter(|(name, _)| ROLE_HEADERS.iter().any(|kept| name.eq_ignore_ascii_case(kept)))
            .cloned()
            .collect();
        assert_eq!(reduced, marks, "only the marks are kept");
        let role = classify_request_role(&whole, "", None);
        assert_ne!(role, RequestRole::Main, "{marks:?}");
        assert_eq!(classify_request_role(&reduced, "", None), role, "{marks:?}");
    }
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

/// `SessionLlmUsageEvent::source` spellings: every source reads back as
/// itself (a local capture stays a proxy's record), and an unknown spelling
/// reads as the least trusted source, a transcript's, never as a proxy's.
#[test]
fn usage_sources_round_trip_their_wire_spelling_and_an_unknown_one_is_a_transcript() {
    for source in [
        UsageSource::LocalProxy,
        UsageSource::RemoteProxy,
        UsageSource::Transcript,
        UsageSource::Gap,
    ] {
        assert_eq!(
            UsageSource::from_wire(source.as_str()),
            source,
            "{source:?}"
        );
    }
    assert!(UsageSource::from_wire("local-proxy").is_proxy());
    assert!(UsageSource::from_wire("remote-proxy").is_proxy());
    let unknown = UsageSource::from_wire("browser-extension");
    assert_eq!(unknown, UsageSource::Transcript);
    assert!(!unknown.is_proxy());
}

/// The ledger is empty until it counts a request (`UsageLedger::is_empty`).
/// A gap marker counts none (`UsageSource::Gap`), so a ledger holding only
/// one is still empty while its figures are partial. A request's record makes
/// it non-empty, and it is counted once however often it is delivered
/// (LRC-AREQ1).
#[test]
fn a_ledger_is_empty_until_it_counts_a_request_and_a_gap_marker_counts_none() {
    let mut ledger = UsageLedger::new();
    assert!(ledger.is_empty());
    assert_eq!(ledger.len(), 0);

    // The hub's gap marker: records of the session may have been lost.
    let gap = ah_domain_types::LlmUsageRecord {
        source: "gap".to_string(),
        session_id: Some("01JF8ZQ4V6X2T9K3M5N7P1R3S5".to_string()),
        ..Default::default()
    };
    assert_eq!(ledger.ingest(UsageRecord::from(&gap)), Ingested::Gap);
    assert!(ledger.is_empty(), "a gap marker counts no request");
    assert_eq!(ledger.len(), 0);
    assert!(ledger.figures_partial());

    // The remote proxy's record of one Claude Code turn, delivered twice.
    let turn = ah_domain_types::LlmUsageRecord {
        request_id: "req_011CVsBhTq1sWj3dPDpGZ9Qy".to_string(),
        role: "main".to_string(),
        model: "claude-sonnet-4-5".to_string(),
        usage: Some(crate::normalize_usage(
            crate::UsageDialect::AnthropicMessages,
            &json!({"input_tokens": 3, "cache_read_input_tokens": 21000,
                    "cache_creation_input_tokens": 480, "output_tokens": 95}),
            ah_domain_types::TokenUsageSource::ProxyResponse,
        )),
        source: "remote-proxy".to_string(),
        account: Some("work-api".to_string()),
        provider_host: Some("api.anthropic.com".to_string()),
        started_at_ms: 1_796_947_200_000,
        completed_at_ms: 1_796_947_204_200,
        ..Default::default()
    };
    assert_eq!(ledger.ingest(UsageRecord::from(&turn)), Ingested::New);
    assert_eq!(ledger.ingest(UsageRecord::from(&turn)), Ingested::Duplicate);
    assert!(!ledger.is_empty());
    assert_eq!(ledger.len(), 1);
}
