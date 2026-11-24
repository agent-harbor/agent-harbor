// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The visualizer model over mock-LLM traffic (`specs/LLM-Traffic-Visualizer.md`
//! § "Tests").
//!
//! No mock objects: the inputs are real `SessionEvent`s in the shape the
//! recorder writes (`LlmTraffic` chunks with a JSON head, `LlmRequest`s linked
//! by `exchangeId`), carrying provider-shaped bodies written here. No real
//! credential is used; the "secrets" below are fabricated strings in the
//! formats the redaction detectors recognise, planted to prove they never
//! reach an output.

use std::sync::Arc;

use ah_llm_traffic::{
    ApiKind, BodiesState, ExchangeState, ThreadKind, TimingPrecision, TrafficFilter, TrafficLinks,
    TrafficUpdate, TrafficView, export,
};
use ah_rest_api_contract::{
    LlmTrafficHead, SessionEvent, SessionLlmRequestCapture, SessionLlmRequestEvent,
    SessionLlmTrafficCapReachedEvent, SessionLlmTrafficEvent,
};

/// Fabricated, detector-shaped values (not real credentials).
const FAKE_ANTHROPIC_KEY: &str = "sk-ant-api03-Zk7Qp2Lm9Xr4Tn8Vb6Wc1Yd3Fg5Hj0As";
const FAKE_BEARER: &str = "Bearer q8Zr2Lk9Wm4Xp7Tn3Vb6Yc1Df5Gh0Js";

struct Exchange<'a> {
    id: &'a str,
    path: &'a str,
    inference: bool,
    started_ms: Option<u64>,
    ended_ms: u64,
    request: String,
    response: String,
    status: u16,
    request_headers: Vec<(String, String)>,
}

fn head(exchange: &Exchange<'_>, status: Option<u16>, body: &str) -> Vec<u8> {
    let head = LlmTrafficHead {
        transport: "http".to_string(),
        method: "POST".to_string(),
        host: "api.anthropic.com".to_string(),
        path: exchange.path.to_string(),
        status,
        headers: if status.is_some() {
            vec![("content-type".to_string(), "text/event-stream".to_string())]
        } else {
            exchange.request_headers.clone()
        },
        inference: exchange.inference,
        body_bytes: body.len() as u64,
        started_at_ms: exchange.started_ms,
        responded_at_ms: exchange.started_ms.map(|started| started + 5),
        ended_at_ms: exchange.started_ms.map(|_| exchange.ended_ms),
        ..LlmTrafficHead::default()
    };
    serde_json::to_vec(&head).expect("head")
}

/// The events of one exchange: request and response chunks, then its
/// `LlmRequest` when it is an inference call.
fn events_of(exchange: &Exchange<'_>, chunk: usize) -> Vec<SessionEvent> {
    let mut events = Vec::new();
    let timestamp = exchange.ended_ms / 1000;
    for (part, status, body) in [
        ("request", None, &exchange.request),
        ("response", Some(exchange.status), &exchange.response),
    ] {
        let chunks: Vec<&str> = if body.is_empty() {
            vec![""]
        } else {
            body.as_bytes()
                .chunks(chunk)
                .map(|bytes| std::str::from_utf8(bytes).expect("ascii"))
                .collect()
        };
        for (index, text) in chunks.iter().enumerate() {
            events.push(SessionEvent::LlmTraffic(SessionLlmTrafficEvent {
                exchange_id: exchange.id.as_bytes().to_vec(),
                part: part.as_bytes().to_vec(),
                chunk_index: index as u32,
                chunk_count: chunks.len() as u32,
                head: if index == 0 {
                    head(exchange, status, body)
                } else {
                    Vec::new()
                },
                body: text.as_bytes().to_vec(),
                timestamp,
            }));
        }
    }
    if exchange.inference {
        events.push(llm_request(
            Some(exchange.id),
            "claude-sonnet-x",
            timestamp,
            true,
        ));
    }
    events
}

fn llm_request(exchange: Option<&str>, model: &str, timestamp: u64, tied: bool) -> SessionEvent {
    SessionEvent::LlmRequest(SessionLlmRequestEvent {
        model: model.as_bytes().to_vec(),
        message_count: 1,
        response_summary: b"summary".to_vec(),
        has_tool_calls: false,
        usage: None,
        serving_credential_account: Some(b"work-account".to_vec()),
        is_session_tied: tied,
        timestamp,
        capture: exchange.map(|id| {
            Arc::new(SessionLlmRequestCapture {
                exchange_id: Some(id.as_bytes().to_vec()),
                ..SessionLlmRequestCapture::default()
            })
        }),
    })
}

fn anthropic_request(system: &str, messages: serde_json::Value) -> String {
    serde_json::json!({
        "model": "claude-sonnet-x",
        "max_tokens": 1024,
        "stream": true,
        "system": [{"type": "text", "text": system}],
        "tools": [{"name": "Task", "description": "launch a sub-agent"}, {"name": "Bash"}],
        "messages": messages,
    })
    .to_string()
}

fn sse(events: &[serde_json::Value]) -> String {
    events.iter().map(|event| format!("event: x\ndata: {event}\n\n")).collect()
}

fn text_response(id: &str, text: &str) -> String {
    sse(&[
        serde_json::json!({"type":"message_start","message":{"id":id,"model":"claude-sonnet-x","usage":{"input_tokens":100,"cache_read_input_tokens":80}}}),
        serde_json::json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        serde_json::json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
        serde_json::json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":12}}),
        serde_json::json!({"type":"message_stop"}),
    ])
}

fn tool_response(id: &str, tool_id: &str, name: &str, input: serde_json::Value) -> String {
    sse(&[
        serde_json::json!({"type":"message_start","message":{"id":id,"model":"claude-sonnet-x","usage":{"input_tokens":50}}}),
        serde_json::json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":tool_id,"name":name,"input":{}}}),
        serde_json::json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":input.to_string()}}),
        serde_json::json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":9}}),
    ])
}

const MAIN_SYSTEM: &str = "You are the coding agent. Today is 2026-11-04T09:00:00Z.";
const SUB_SYSTEM: &str = "You are a search sub-agent.";
const SUB_PROMPT: &str = "Find where the login bug is";

fn base(
    id: &'static str,
    started: u64,
    ended: u64,
    request: String,
    response: String,
) -> Exchange<'static> {
    Exchange {
        id,
        path: "/v1/messages",
        inference: true,
        started_ms: Some(started),
        ended_ms: ended,
        request,
        response,
        status: 200,
        request_headers: vec![
            ("content-type".to_string(), "application/json".to_string()),
            (
                "x-api-key".to_string(),
                "[REDACTED:credential-header]".to_string(),
            ),
        ],
    }
}

/// A Claude-Code-shaped session: the main thread asks a `Task` sub-agent
/// (two turns) and continues once it answers; a one-off auxiliary call and a
/// telemetry post happen alongside.
fn session() -> Vec<SessionEvent> {
    let t0 = 1_762_246_800_000_u64;
    let user_turn = serde_json::json!([{"role":"user","content":[
        {"type":"text","text":"<system-reminder>cwd /repo</system-reminder>"},
        {"type":"text","text":"Fix the login bug"}]}]);
    let m1 = base(
        "x-m1",
        t0,
        t0 + 900,
        anthropic_request(MAIN_SYSTEM, user_turn.clone()),
        tool_response(
            "msg_m1",
            "toolu_task",
            "Task",
            serde_json::json!({"description":"search","prompt":SUB_PROMPT}),
        ),
    );
    let s1 = base(
        "x-s1",
        t0 + 1_000,
        t0 + 1_800,
        anthropic_request(
            SUB_SYSTEM,
            serde_json::json!([{"role":"user","content":SUB_PROMPT}]),
        ),
        tool_response(
            "msg_s1",
            "toolu_grep",
            "Bash",
            serde_json::json!({"command":"grep -r login"}),
        ),
    );
    let aux = base(
        "x-aux",
        t0 + 1_100,
        t0 + 1_300,
        anthropic_request(
            "Summarize the topic in 5 words.",
            serde_json::json!([{"role":"user","content":"Fix the login bug"}]),
        ),
        text_response("msg_aux", "Login bug fix"),
    );
    let s2 = base(
        "x-s2",
        t0 + 1_900,
        t0 + 2_500,
        anthropic_request(
            SUB_SYSTEM,
            serde_json::json!([
            {"role":"user","content":SUB_PROMPT},
            {"role":"assistant","content":[{"type":"tool_use","id":"toolu_grep","name":"Bash","input":{"command":"grep -r login"}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_grep","content":"auth.rs:12"}]}]),
        ),
        text_response("msg_s2", "It is in auth.rs line 12."),
    );
    let mut m2_messages = user_turn.as_array().expect("array").clone();
    m2_messages.push(serde_json::json!({"role":"assistant","content":[{"type":"tool_use","id":"toolu_task","name":"Task","input":{"prompt":SUB_PROMPT}}]}));
    m2_messages.push(serde_json::json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_task","content":"It is in auth.rs line 12."}]}));
    let m2 = base(
        "x-m2",
        t0 + 2_600,
        t0 + 3_400,
        anthropic_request(
            &MAIN_SYSTEM.replace("09:00:00", "09:00:03"),
            serde_json::Value::Array(m2_messages),
        ),
        text_response("msg_m2", "Fixed the login bug."),
    );
    let telemetry = Exchange {
        id: "x-tel",
        path: "/api/event_logging/batch",
        inference: false,
        started_ms: Some(t0 + 50),
        ended_ms: t0 + 60,
        request: "{\"events\":[]}".to_string(),
        response: "{}".to_string(),
        status: 200,
        request_headers: Vec::new(),
    };
    let mut events = Vec::new();
    // Published in completion order, as the proxy does.
    for exchange in [&telemetry, &m1, &aux, &s1, &s2, &m2] {
        events.extend(events_of(exchange, 64));
    }
    events
}

#[test]
fn llm_traffic_view_threads_fork_and_join_through_the_task_call() {
    let mut view = TrafficView::from_event_list(&session());
    assert!(view.captured());
    let summaries = view.summaries();
    assert_eq!(summaries.len(), 6);
    let order: Vec<&str> = summaries.iter().map(|summary| summary.id.as_str()).collect();
    assert_eq!(
        order,
        ["x-m1", "x-tel", "x-s1", "x-aux", "x-s2", "x-m2"],
        "time order, not completion order"
    );

    let threads = view.threads().to_vec();
    let thread =
        |label: &str| threads.iter().find(|thread| thread.label == label).cloned().expect(label);
    let main = thread("main");
    let sub = thread("sub-agent 1");
    let aux = thread("aux 1");
    let other = thread("other");
    assert_eq!(
        main.exchange_count, 2,
        "the timestamp in the system prompt is masked"
    );
    assert_eq!(
        (sub.kind, sub.lane, sub.exchange_count),
        (ThreadKind::Subagent, 1, 2)
    );
    assert!(sub.fork_exact);
    assert_eq!(sub.fork_from.as_deref(), Some("x-m1"));
    assert_eq!(sub.join_at.as_deref(), Some("x-m2"));
    assert_eq!(aux.kind, ThreadKind::Auxiliary);
    assert_eq!(aux.lane, 2, "concurrent with the sub-agent");
    assert_eq!(other.kind, ThreadKind::Other);
    assert_eq!(other.lane, 3);

    let m1 = &summaries[0];
    assert_eq!(m1.api, ApiKind::AnthropicMessages);
    assert_eq!(m1.timing_precision, TimingPrecision::Ms);
    assert_eq!(m1.duration_ms, Some(900));
    assert_eq!(m1.tool_calls[0].name, "Task");
    assert_eq!(m1.account.as_deref(), Some("work-account"));
    assert_eq!(m1.usage.input_tokens, Some(50));
    assert_eq!(m1.bodies, BodiesState::Captured);
    assert_eq!(m1.route, "api.anthropic.com/v1/messages");
    assert_eq!(summaries[5].preview, "Fixed the login bug.");
    assert_eq!(summaries[5].tool_results, 1);
}

#[test]
fn llm_traffic_view_filters_hide_other_traffic_and_search_bodies() {
    let mut view = TrafficView::from_event_list(&session());
    let default = view.filtered(&TrafficFilter::default());
    assert_eq!(
        default.len(),
        5,
        "non-inference traffic is hidden by default"
    );
    assert_eq!(view.filtered(&TrafficFilter::everything()).len(), 6);

    let grep = TrafficFilter {
        q: Some("GREP -R".to_string()),
        ..TrafficFilter::default()
    };
    let ids: Vec<String> = view.filtered(&grep).into_iter().map(|summary| summary.id).collect();
    assert_eq!(
        ids,
        ["x-s1", "x-s2"],
        "the search reads the bodies, case-insensitively"
    );

    let tool = TrafficFilter {
        tool: Some("Task".to_string()),
        ..TrafficFilter::default()
    };
    let ids: Vec<String> = view.filtered(&tool).into_iter().map(|summary| summary.id).collect();
    assert_eq!(ids, ["x-m1", "x-m2"], "called it, then answered it");

    let sub_id = view
        .threads()
        .iter()
        .find(|thread| thread.label == "sub-agent 1")
        .expect("sub")
        .id
        .clone();
    let thread = TrafficFilter {
        thread: Some(sub_id),
        ..TrafficFilter::default()
    };
    assert_eq!(view.filtered(&thread).len(), 2);
}

#[test]
fn llm_traffic_view_detail_parses_the_conversation_and_rebuilds_the_stream() {
    let mut view = TrafficView::from_event_list(&session());
    let detail = view.detail("x-s2").expect("detail");
    let conversation = detail.conversation.expect("conversation");
    assert_eq!(conversation.system[0].text.as_deref(), Some(SUB_SYSTEM));
    assert_eq!(conversation.messages.len(), 3);
    assert_eq!(conversation.tools.len(), 2);
    let response = detail.response_content.expect("response");
    assert_eq!(
        response.blocks[0].text.as_deref(),
        Some("It is in auth.rs line 12.")
    );
    assert_eq!(response.event_count, 5);
    assert!(view.detail("missing").is_none());
}

#[test]
fn llm_traffic_redaction_never_shows_a_planted_credential() {
    // A recording written before a detector existed: the stored head and
    // body still hold credentials.
    let t0 = 1_762_246_800_000_u64;
    let mut leaky = base(
        "x-leak",
        t0,
        t0 + 10,
        anthropic_request(
            "sys",
            serde_json::json!([{"role":"user","content":format!("my key is {FAKE_ANTHROPIC_KEY}")}]),
        ),
        text_response(
            "msg_l",
            &format!("Use {FAKE_ANTHROPIC_KEY} with {FAKE_BEARER}"),
        ),
    );
    leaky.request_headers = vec![
        ("authorization".to_string(), FAKE_BEARER.to_string()),
        ("x-api-key".to_string(), FAKE_ANTHROPIC_KEY.to_string()),
        ("x-trace".to_string(), FAKE_BEARER.to_string()),
    ];
    let mut view = TrafficView::from_event_list(&events_of(&leaky, 7));
    let detail = view.detail("x-leak").expect("detail");
    let list = view.list(
        "sess",
        &TrafficFilter::everything(),
        TrafficLinks::default(),
    );
    let details = view.details(&TrafficFilter::everything());
    let outputs = [
        serde_json::to_string(&list).expect("list"),
        serde_json::to_string(&detail).expect("detail"),
        export::har("sess", &details).to_string(),
        export::jsonl(&details),
    ];
    let token = FAKE_BEARER.trim_start_matches("Bearer ");
    for output in &outputs {
        assert!(
            !output.contains(FAKE_ANTHROPIC_KEY),
            "an Anthropic key survived: {output}"
        );
        assert!(!output.contains(token), "a bearer token survived: {output}");
        assert!(
            output.contains("[REDACTED"),
            "the redaction is visible: {output}"
        );
    }
    assert!(
        detail.summary.redactions >= 4,
        "{}",
        detail.summary.redactions
    );
}

#[test]
fn llm_traffic_head_timing_survives_the_recorder_redaction_pass() {
    // The recorder runs `redact_body` over the head JSON; the millisecond
    // fields must come out parseable and unchanged.
    let head = LlmTrafficHead {
        transport: "http".to_string(),
        started_at_ms: Some(1_762_246_800_123),
        responded_at_ms: Some(1_762_246_800_456),
        ended_at_ms: Some(1_762_246_801_789),
        ..LlmTrafficHead::default()
    };
    let json = serde_json::to_string(&head).expect("json");
    let redacted = ah_credentials::traffic_redaction::TrafficRedactor::new().redact_body(&json);
    let back: LlmTrafficHead = serde_json::from_str(&redacted.text).expect("parse");
    assert_eq!(back, head);
}

#[test]
fn llm_traffic_view_reports_missing_chunks_cap_and_legacy_timing() {
    let mut exchange = base(
        "x-1",
        0,
        0,
        anthropic_request(
            "s",
            serde_json::json!([{"role":"user","content":"hello there"}]),
        ),
        text_response("m", "hi"),
    );
    exchange.started_ms = None; // a recording from before the timing fields
    exchange.ended_ms = 1_762_246_802_000;
    let mut events = events_of(&exchange, 16);
    // Drop the request's second chunk.
    let dropped = events
        .iter()
        .position(|event| matches!(event, SessionEvent::LlmTraffic(chunk) if chunk.part == b"request" && chunk.chunk_index == 1))
        .expect("chunk 1");
    events.remove(dropped);
    events.push(SessionEvent::LlmTrafficCapReached(
        SessionLlmTrafficCapReachedEvent {
            captured_bytes: 10,
            max_bytes: 20,
            dropped_exchange_id: b"x-2".to_vec(),
            timestamp: 1,
        },
    ));
    let mut view = TrafficView::from_event_list(&events);
    let detail = view.detail("x-1").expect("detail");
    assert_eq!(detail.summary.state, ExchangeState::Partial);
    assert_eq!(detail.request.expect("request").missing_chunks, vec![1]);
    assert_eq!(detail.summary.timing_precision, TimingPrecision::S);
    assert_eq!(detail.summary.started_at_ms, Some(1_762_246_802_000));
    assert_eq!(view.cap_reached().expect("cap").dropped_exchange_id, "x-2");
}

#[test]
fn llm_traffic_view_lists_llm_requests_without_captured_traffic() {
    let events = vec![
        llm_request(None, "claude-sonnet-x", 1_762_246_800, true),
        llm_request(None, "claude-haiku-x", 1_762_246_801, false),
        llm_request(None, "claude-sonnet-x", 1_762_246_802, true),
    ];
    let mut view = TrafficView::from_event_list(&events);
    assert!(!view.captured());
    let summaries = view.summaries();
    assert_eq!(summaries.len(), 3);
    assert!(summaries[0].id.starts_with("llm-"), "{}", summaries[0].id);
    assert_eq!(summaries[0].bodies, BodiesState::Absent);
    assert_eq!(summaries[0].event_cursor, 1);
    assert_eq!(summaries[1].model.as_deref(), Some("claude-haiku-x"));
    assert_eq!(summaries[0].thread_id, summaries[2].thread_id);
    assert_ne!(summaries[0].thread_id, summaries[1].thread_id);
    assert_eq!(summaries[0].preview, "summary");
    let main = view
        .threads()
        .iter()
        .find(|thread| thread.kind == ThreadKind::Main)
        .expect("main");
    assert_eq!(main.exchange_count, 2);
}

#[test]
fn llm_traffic_view_push_reports_exchange_threads_and_cap_updates() {
    let events = session();
    let mut view = TrafficView::new();
    let mut exchange_updates = 0;
    let mut thread_updates = 0;
    for (index, event) in events.iter().enumerate() {
        for update in view.push(index as u64 + 1, event) {
            match update {
                TrafficUpdate::Exchange(summary) => {
                    exchange_updates += 1;
                    assert!(!summary.thread_id.is_empty());
                }
                TrafficUpdate::Threads(threads) => {
                    thread_updates += 1;
                    assert!(!threads.is_empty());
                }
                TrafficUpdate::CapReached(_) => panic!("no cap in this session"),
            }
        }
    }
    assert!(exchange_updates >= events.len(), "{exchange_updates}");
    assert!(thread_updates >= 4, "{thread_updates}");
    let mut batch = TrafficView::from_event_list(&events);
    assert_eq!(view.summaries(), batch.summaries(), "live and batch agree");
    assert_eq!(view.threads(), batch.threads());

    let cap = SessionEvent::LlmTrafficCapReached(SessionLlmTrafficCapReachedEvent {
        captured_bytes: 1,
        max_bytes: 2,
        dropped_exchange_id: b"x".to_vec(),
        timestamp: 1,
    });
    let updates = view.push(events.len() as u64 + 1, &cap);
    assert!(matches!(updates.as_slice(), [TrafficUpdate::CapReached(_)]));
    assert!(
        view.push(events.len() as u64 + 2, &cap).is_empty(),
        "the cap is reported once"
    );
}

#[test]
fn llm_traffic_exports_are_har_1_2_and_claude_trace_pairs() {
    let mut view = TrafficView::from_event_list(&session());
    let details = view.details(&TrafficFilter::default());
    let har = export::har("sess", &details);
    let log = &har["log"];
    assert_eq!(log["version"], "1.2");
    let entries = log["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 5);
    let first = &entries[0];
    assert_eq!(
        first["request"]["url"],
        "https://api.anthropic.com/v1/messages"
    );
    assert_eq!(first["startedDateTime"], "2025-11-04T09:00:00.000Z");
    assert_eq!(first["time"], 900);
    assert_eq!(first["timings"]["wait"], 5);
    assert_eq!(first["timings"]["receive"], 895);
    assert_eq!(first["_exchangeId"], "x-m1");
    assert!(
        first["request"]["postData"]["text"]
            .as_str()
            .expect("text")
            .contains("Fix the login bug")
    );
    assert_eq!(
        first["response"]["content"]["mimeType"],
        "text/event-stream"
    );

    let jsonl = export::jsonl(&details);
    let lines: Vec<serde_json::Value> = jsonl
        .lines()
        .map(|line| serde_json::from_str(line).expect("json line"))
        .collect();
    assert_eq!(lines.len(), 5);
    let pair = &lines[0];
    assert_eq!(pair["request"]["timestamp"], 1_762_246_800.0);
    assert_eq!(
        pair["request"]["body"]["model"], "claude-sonnet-x",
        "a JSON body is parsed"
    );
    assert_eq!(pair["response"]["status_code"], 200);
    assert!(
        pair["response"]["body_raw"].as_str().expect("raw").contains("message_start"),
        "a stream is raw"
    );
    assert_eq!(pair["ah"]["id"], "x-m1");
    assert!(pair["logged_at"].as_str().expect("iso").ends_with('Z'));
}

#[test]
fn llm_traffic_redaction_covers_the_request_target_and_the_llm_request_summary() {
    // A Gemini-style key in the query string, and one the metadata-only
    // `LlmRequest` summary carries.
    let t0 = 1_762_246_800_000_u64;
    let mut exchange = base(
        "x-q",
        t0,
        t0 + 10,
        anthropic_request("sys", serde_json::json!([{"role":"user","content":"hi"}])),
        text_response("msg_q", "ok"),
    );
    let path = format!("/v1beta/models/gemini-x:generateContent?alt=sse&key={FAKE_ANTHROPIC_KEY}");
    exchange.path = Box::leak(path.into_boxed_str());
    let mut events = events_of(&exchange, 64);
    events.push(SessionEvent::LlmRequest(SessionLlmRequestEvent {
        model: b"m".to_vec(),
        message_count: 1,
        response_summary: format!("the key was {FAKE_ANTHROPIC_KEY}").into_bytes(),
        has_tool_calls: false,
        usage: None,
        serving_credential_account: None,
        is_session_tied: true,
        timestamp: 1,
        capture: None,
    }));
    let mut view = TrafficView::from_event_list(&events);
    let details = view.details(&TrafficFilter::everything());
    let outputs = [
        serde_json::to_string(&view.list(
            "s",
            &TrafficFilter::everything(),
            TrafficLinks::default(),
        ))
        .expect("list"),
        serde_json::to_string(&details).expect("details"),
        export::har("s", &details).to_string(),
        export::jsonl(&details),
    ];
    for output in &outputs {
        assert!(
            !output.contains(FAKE_ANTHROPIC_KEY),
            "a key survived: {output}"
        );
    }
    let summary = view.detail("x-q").expect("x-q").summary;
    assert!(
        summary.path.contains("alt=sse&key=[REDACTED"),
        "{}",
        summary.path
    );
}

#[test]
fn llm_traffic_metadata_only_ids_are_stable_across_merges() {
    let request = llm_request(None, "claude-sonnet-x", 1_762_246_800, true);
    let other = llm_request(None, "claude-haiku-x", 1_762_246_801, false);
    let mut first = TrafficView::from_event_list(&[request.clone(), other.clone()]);
    // The same events at other positions (a history merged in another order).
    let mut second = TrafficView::from_event_list(&[other, request]);
    let ids = |view: &mut TrafficView| {
        let mut ids: Vec<String> = view.summaries().into_iter().map(|s| s.id).collect();
        ids.sort();
        ids
    };
    let first_ids = ids(&mut first);
    assert_eq!(first_ids, ids(&mut second));
    assert!(
        first_ids.iter().all(|id| id.starts_with("llm-") && id.len() == 20),
        "{first_ids:?}"
    );
}

#[test]
fn llm_traffic_an_unparsable_request_still_has_object_params() {
    // The OpenAPI document says `params` is an object; it must be one on the
    // error path too.
    for body in ["{oops", "[1, 2]"] {
        let (conversation, _) =
            ah_llm_traffic::parse::parse_request(ApiKind::AnthropicMessages, "/v1/messages", body);
        assert!(conversation.parse_error.is_some(), "{body}");
        assert!(
            conversation.params.is_object(),
            "{body}: {:?}",
            conversation.params
        );
    }
}

/// LTV-AREQ4 (the Turn tab) and the server support of the RAW LLM redesign:
/// each request's prompt delta against the previous request of its thread.
#[test]
fn llm_traffic_prompt_delta_is_what_a_request_added_since_its_threads_previous_one() {
    let mut view = TrafficView::from_event_list(&session());
    let summaries = view.summaries();
    let by_id = |id: &str| summaries.iter().find(|summary| summary.id == id).expect(id);
    // A thread's first request has no previous one.
    assert_eq!(by_id("x-m1").prompt_delta, None);
    assert_eq!(by_id("x-s1").prompt_delta, None);
    // The sub-agent's second turn grew: the echo of its call (message 1) is
    // the previous response, so what is new starts with the tool result.
    let s2 = by_id("x-s2").prompt_delta.clone().expect("a delta");
    assert_eq!(s2.previous_id, "x-s1");
    assert_eq!(s2.added_from_message, 2);
    assert!(!s2.changed_prefix);
    assert!(s2.changed.is_empty());
    assert_eq!(s2.removed_messages, 0);
    // The main thread's system prompt changed (its clock moved): the prompt
    // was rewritten, not grown, although its messages grew.
    let m2 = by_id("x-m2").prompt_delta.clone().expect("a delta");
    assert_eq!(m2.previous_id, "x-m1");
    assert!(m2.changed_prefix);
    assert_eq!(m2.changed, ["system"]);
    assert_eq!(m2.added_from_message, 2);
    // The detail carries the same delta.
    assert_eq!(
        view.detail("x-m2").expect("detail").summary.prompt_delta,
        Some(m2)
    );
    // A history that lost messages (a compaction) is rewritten too.
    let t0 = 1_762_246_900_000_u64;
    let long = serde_json::json!([
        {"role":"user","content":"one"},
        {"role":"assistant","content":"two"},
        {"role":"user","content":"three"}]);
    let compacted = serde_json::json!([{"role":"user","content":"one"},{"role":"user","content":"summary of two and three"}]);
    let mut events = Vec::new();
    for (id, at, messages) in [("c1", t0, long), ("c2", t0 + 1_000, compacted)] {
        let exchange = base(
            id,
            at,
            at + 500,
            anthropic_request(MAIN_SYSTEM, messages),
            text_response(&format!("msg_{id}"), "ok"),
        );
        events.extend(events_of(&exchange, 4096));
    }
    let mut view = TrafficView::from_event_list(&events);
    let c2 = view.detail("c2").expect("c2").summary.prompt_delta.expect("a delta");
    assert_eq!(
        (
            c2.changed_prefix,
            c2.changed.clone(),
            c2.added_from_message,
            c2.removed_messages
        ),
        (true, vec!["messages".to_string()], 1, 2)
    );
}

/// The list's cost column: the API-equivalent dollars of each exchange's
/// usage, from `ah_llm_cost`'s price table, not a WebUI price list.
#[test]
fn llm_traffic_cost_is_the_price_tables_api_equivalent() {
    let t0 = 1_762_246_800_000_u64;
    let priced = |id: &'static str, model: &str| {
        base(
            id,
            t0,
            t0 + 500,
            anthropic_request(
                MAIN_SYSTEM,
                serde_json::json!([{"role":"user","content":"hi"}]),
            )
            .replace("claude-sonnet-x", model),
            text_response(&format!("msg_{id}"), "ok").replace("claude-sonnet-x", model),
        )
    };
    let mut events = events_of(&priced("p1", "claude-sonnet-4-5"), 4096);
    events.extend(events_of(&priced("p2", "a-model-no-table-prices"), 4096));
    let mut view = TrafficView::from_event_list(&events);
    let p1 = view.detail("p1").expect("p1").summary;
    // 100 uncached input, 80 read from the cache, 12 output.
    let table = ah_llm_cost::PriceTable::builtin().expect("the built-in table");
    let tokens = ah_llm_cost::UsageBreakdown {
        uncached_input: 100,
        cache_read: 80,
        output: 12,
        ..Default::default()
    };
    let (_, expected) = table.cost("claude-sonnet-4-5", &tokens, None).expect("priced");
    let cost = p1.cost_usd.expect("a cost");
    assert!(
        (cost - expected.total()).abs() < 1e-12,
        "{cost} vs {}",
        expected.total()
    );
    assert!(cost > 0.0);
    let listed = view.summaries();
    assert_eq!(
        listed
            .iter()
            .find(|summary| summary.id == "p1")
            .and_then(|summary| summary.cost_usd),
        Some(cost)
    );
    assert_eq!(view.detail("p2").expect("p2").summary.cost_usd, None);
    assert_eq!(view.detail("p2").expect("p2").summary.cost_breakdown, None);

    // The split by category (LTV-AREQ10): tokens × rate per category, summing
    // to the cost; without the cache the read tokens cost the input rate.
    let (rates, _) = table.cost("claude-sonnet-4-5", &tokens, None).expect("priced");
    let split = p1.cost_breakdown.expect("a cost breakdown");
    assert_eq!(split.uncached_input.tokens, 100);
    assert_eq!(split.cache_read.tokens, 80);
    assert_eq!(split.cache_write.tokens, 0);
    assert_eq!(split.output.tokens, 12);
    assert_eq!(split.uncached_input.usd_per_mtok, rates.input);
    assert_eq!(split.cache_read.usd_per_mtok, rates.cache_read);
    assert!((split.cache_read.usd - 80.0 * rates.cache_read / 1e6).abs() < 1e-12);
    let sum =
        split.uncached_input.usd + split.cache_read.usd + split.cache_write.usd + split.output.usd;
    assert!((sum - cost).abs() < 1e-12, "{sum} vs {cost}");
    let without = 180.0 * rates.input / 1e6 + split.output.usd;
    assert!((split.without_cache_usd - without).abs() < 1e-12);
    assert!(split.without_cache_usd > cost, "the cache saved money");
    let wire = serde_json::to_value(&p1).expect("serializes");
    assert!(
        wire["costBreakdown"]["cacheRead"]["usdPerMtok"].is_number(),
        "{wire}"
    );
    assert!(
        wire["costBreakdown"]["withoutCacheUsd"].is_number(),
        "{wire}"
    );
}
