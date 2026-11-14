// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The terminal LLM traffic view, rendered with ratatui's `TestBackend`
//! (`specs/Testing-TUI-with-Ratatui-TestBackend.md`).
//!
//! No mock objects: the view reads a [`ViewTrafficSource`] over real session
//! events (`LlmTraffic` chunks and `LlmRequest`s, as the recorder writes them)
//! carrying mock-LLM bodies written here. The planted "secret" is a fabricated
//! string in a format the redaction detectors recognise.

use std::sync::Arc;

use ah_llm_traffic::{TrafficLinks, TrafficUpdate, TrafficView};
use ah_rest_api_contract::{
    LlmTrafficHead, SessionEvent, SessionLlmRequestCapture, SessionLlmRequestEvent,
    SessionLlmTrafficEvent,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::app::{AppCommand, Focus, Tab, TrafficApp};
use super::*;

const FAKE_ANTHROPIC_KEY: &str = "sk-ant-api03-Zk7Qp2Lm9Xr4Tn8Vb6Wc1Yd3Fg5Hj0As";
const T0: u64 = 1_762_246_800_000;

fn utc() -> chrono::FixedOffset {
    chrono::FixedOffset::east_opt(0).expect("utc")
}

fn chunk(id: &str, part: &str, head: &LlmTrafficHead, body: String) -> SessionEvent {
    SessionEvent::LlmTraffic(SessionLlmTrafficEvent {
        exchange_id: id.as_bytes().to_vec(),
        part: part.as_bytes().to_vec(),
        chunk_index: 0,
        chunk_count: 1,
        head: serde_json::to_vec(head).expect("head"),
        body: body.into_bytes(),
        timestamp: T0 / 1000,
    })
}

/// One Anthropic exchange: `messages` in, a stream of `blocks` out.
fn exchange(
    id: &str,
    start: u64,
    system: &str,
    messages: serde_json::Value,
    blocks: Vec<serde_json::Value>,
) -> Vec<SessionEvent> {
    let head = LlmTrafficHead {
        transport: "http".to_string(),
        method: "POST".to_string(),
        host: "api.anthropic.com".to_string(),
        path: "/v1/messages".to_string(),
        inference: true,
        started_at_ms: Some(T0 + start),
        responded_at_ms: Some(T0 + start + 50),
        ended_at_ms: Some(T0 + start + 300),
        ..LlmTrafficHead::default()
    };
    let request = serde_json::json!({
        "model": "claude-sonnet-x", "max_tokens": 64, "stream": true,
        "system": system, "messages": messages,
        "tools": [{"name": "Task", "description": "launch a sub-agent"}],
    });
    let mut events = vec![
        serde_json::json!({"type":"message_start","message":{"id":format!("msg_{id}"),"usage":{"input_tokens":12}}}),
    ];
    for (index, block) in blocks.iter().enumerate() {
        // A real stream opens a block empty (text "", tool input {}) and fills
        // it with deltas.
        let mut start = block.clone();
        if block["type"] == "text" {
            start["text"] = serde_json::json!("");
        } else if block["type"] == "tool_use" {
            start["input"] = serde_json::json!({});
        }
        events.push(
            serde_json::json!({"type":"content_block_start","index":index,"content_block":start}),
        );
        if block["type"] == "text" {
            events.push(serde_json::json!({"type":"content_block_delta","index":index,"delta":{"type":"text_delta","text":block["text"]}}));
        } else if block["type"] == "tool_use" {
            events.push(serde_json::json!({"type":"content_block_delta","index":index,"delta":{"type":"input_json_delta","partial_json":block["input"].to_string()}}));
        }
    }
    events.push(serde_json::json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}));
    let response: String = events.iter().map(|event| format!("data: {event}\n\n")).collect();
    vec![
        chunk(id, "request", &head, request.to_string()),
        chunk(
            id,
            "response",
            &LlmTrafficHead {
                status: Some(200),
                ..head.clone()
            },
            response,
        ),
        SessionEvent::LlmRequest(SessionLlmRequestEvent {
            model: b"claude-sonnet-x".to_vec(),
            message_count: 1,
            response_summary: Vec::new(),
            has_tool_calls: false,
            usage: None,
            serving_credential_account: None,
            is_session_tied: true,
            timestamp: T0 / 1000,
            capture: Some(Arc::new(SessionLlmRequestCapture {
                exchange_id: Some(id.as_bytes().to_vec()),
                ..SessionLlmRequestCapture::default()
            })),
        }),
    ]
}

/// A main thread that launches a sub-agent through `Task` and continues
/// after its answer.
fn session_events() -> Vec<SessionEvent> {
    let prompt = "Search the repo for the parser";
    let mut events = exchange(
        "x-m1",
        0,
        "You are the main agent.",
        serde_json::json!([{"role":"user","content":"Fix the parser"}]),
        vec![
            serde_json::json!({"type":"tool_use","id":"toolu_1","name":"Task","input":{"prompt":prompt}}),
        ],
    );
    events.extend(exchange(
        "x-s1",
        400,
        "You are a sub-agent.",
        serde_json::json!([{"role":"user","content":prompt}]),
        vec![
            serde_json::json!({"type":"text","text":format!("found it; key {FAKE_ANTHROPIC_KEY}")}),
        ],
    ));
    events.extend(exchange(
        "x-m2",
        900,
        "You are the main agent.",
        serde_json::json!([
            {"role":"user","content":"Fix the parser"},
            {"role":"assistant","content":[{"type":"tool_use","id":"toolu_1","name":"Task","input":{"prompt":prompt}}]},
            {"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"found it"}]}]),
        vec![serde_json::json!({"type":"text","text":"Parser fixed."})],
    ));
    events
}

fn source() -> ViewTrafficSource {
    let links = TrafficLinks {
        web: Some("http://127.0.0.1:1/traffic/sess".to_string()),
        timeline: Some("http://127.0.0.1:1/tasks/sess".to_string()),
    };
    ViewTrafficSource::new(
        "sess",
        TrafficView::from_event_list(&session_events()),
        links,
    )
}

fn app_and_source() -> (TrafficApp, ViewTrafficSource) {
    let mut source = source();
    let app = TrafficApp::new(source.load().expect("load"), false, utc());
    (app, source)
}

fn screen(app: &TrafficApp, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    terminal.draw(|frame| render::draw(frame, app)).expect("draw");
    let buffer = terminal.backend().buffer().clone();
    let mut out = String::new();
    for y in 0..buffer.area.height {
        for x in 0..buffer.area.width {
            out.push_str(buffer[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[test]
fn llm_traffic_tui_draws_lanes_fork_and_join() {
    let (mut app, mut source) = app_and_source();
    // Select the first exchange so the fork row is the one under the cursor.
    app.handle_key(key(KeyCode::Char('g')));
    service(&mut app, &mut source);
    let text = screen(&app, 160, 20);
    assert!(text.contains("LLM traffic"), "{text}");
    assert!(text.contains("3/3 exchanges"), "{text}");
    assert!(text.contains("main"), "{text}");
    assert!(text.contains("sub-agent 1"), "{text}");
    assert!(
        text.contains("09:00:00.000"),
        "times in the app's offset: {text}"
    );
    let rows: Vec<&str> = text.lines().filter(|line| line.contains("claude-sonnet-x")).collect();
    assert_eq!(rows.len(), 3, "{text}");
    assert!(rows[0].contains("●╮"), "the fork row: {}", rows[0]);
    assert!(rows[1].contains("│●"), "the sub-agent row: {}", rows[1]);
    assert!(rows[2].contains("●╯"), "the join row: {}", rows[2]);
    assert!(rows[0].contains("[Task]"), "{}", rows[0]);
    assert!(
        text.contains("▸ System prompt"),
        "the system prompt starts collapsed: {text}"
    );
    assert!(text.contains("▸ Tools (1)"), "{text}");
}

#[test]
fn llm_traffic_tui_space_expands_a_section_and_tabs_switch() {
    let (mut app, mut source) = app_and_source();
    service(&mut app, &mut source);
    assert_eq!(
        app.selected.as_deref(),
        Some("x-m2"),
        "the newest is selected"
    );
    app.handle_key(key(KeyCode::Enter));
    assert_eq!(app.focus, Focus::Detail);
    assert!(!screen(&app, 160, 30).contains("You are the main agent."));
    app.handle_key(key(KeyCode::Char(' ')));
    let text = screen(&app, 160, 30);
    assert!(text.contains("▾ System prompt"), "{text}");
    assert!(text.contains("You are the main agent."), "{text}");
    assert!(text.contains("▸ 1 earlier messages"), "{text}");
    assert!(text.contains("Parser fixed."), "{text}");

    app.handle_key(key(KeyCode::Char('2')));
    assert_eq!(app.tab, Tab::Request);
    assert!(screen(&app, 160, 30).contains("\"max_tokens\": 64"));
    app.handle_key(key(KeyCode::Char('4')));
    let text = screen(&app, 160, 30);
    assert!(text.contains("duration   300ms"), "{text}");
    assert!(
        text.contains("tasks/sess?at=1762246800900"),
        "the timeline link: {text}"
    );
    app.handle_key(key(KeyCode::Esc));
    assert_eq!(app.focus, Focus::List);
}

#[test]
fn llm_traffic_tui_search_threads_and_open() {
    let (mut app, mut source) = app_and_source();
    app.handle_key(key(KeyCode::Char('/')));
    for ch in "PARSER FIXED".chars() {
        app.handle_key(key(KeyCode::Char(ch)));
    }
    let command = app.handle_key(key(KeyCode::Enter)).expect("a search");
    assert_eq!(command, AppCommand::Search("PARSER FIXED".to_string()));
    let opened = std::cell::RefCell::new(Vec::new());
    let open = |url: &str| {
        opened.borrow_mut().push(url.to_string());
        Ok(())
    };
    assert!(execute(&mut app, &mut source, command, &open));
    let ids: Vec<String> = app.visible().iter().map(|summary| summary.id.clone()).collect();
    assert_eq!(ids, ["x-m2"], "the search reads the bodies");
    // Clearing the search shows everything again.
    app.handle_key(key(KeyCode::Char('/')));
    for _ in 0.."PARSER FIXED".len() {
        app.handle_key(key(KeyCode::Backspace));
    }
    assert_eq!(app.handle_key(key(KeyCode::Enter)), None);
    assert_eq!(app.visible().len(), 3);

    app.handle_key(key(KeyCode::Char('t')));
    assert_eq!(app.visible().len(), 2, "the main thread only");
    app.handle_key(key(KeyCode::Char('t')));
    assert_eq!(app.visible().len(), 1, "the sub-agent only");
    app.handle_key(key(KeyCode::Char('t')));
    assert_eq!(app.visible().len(), 3, "all threads again");

    app.handle_key(key(KeyCode::Char('G')));
    let command = app.handle_key(key(KeyCode::Char('o'))).expect("open");
    assert!(execute(&mut app, &mut source, command, &open));
    assert_eq!(
        opened.borrow().as_slice(),
        ["http://127.0.0.1:1/tasks/sess?at=1762246800900"]
    );
    assert_eq!(
        app.handle_key(key(KeyCode::Char('q'))),
        Some(AppCommand::Quit)
    );
    assert!(!execute(&mut app, &mut source, AppCommand::Quit, &open));
}

#[test]
fn llm_traffic_tui_never_shows_a_planted_credential() {
    let (mut app, mut source) = app_and_source();
    for id in ["x-m1", "x-s1", "x-m2"] {
        app.selected = Some(id.to_string());
        service(&mut app, &mut source);
        for tab in ['1', '2', '3', '4'] {
            app.handle_key(key(KeyCode::Char(tab)));
            let text = screen(&app, 400, 60);
            assert!(!text.contains(FAKE_ANTHROPIC_KEY), "{id} tab {tab}: {text}");
        }
    }
    let list = source.load().expect("load");
    assert!(!render_list_text(&list, utc()).contains(FAKE_ANTHROPIC_KEY));
}

#[test]
fn llm_traffic_tui_follows_live_updates_and_notes_missing_capture() {
    let metadata_only = vec![SessionEvent::LlmRequest(SessionLlmRequestEvent {
        model: b"claude-haiku-x".to_vec(),
        message_count: 2,
        response_summary: b"a title".to_vec(),
        has_tool_calls: false,
        usage: None,
        serving_credential_account: None,
        is_session_tied: true,
        timestamp: T0 / 1000,
        capture: None,
    })];
    let mut view = TrafficView::from_event_list(&metadata_only);
    let list = view.list(
        "sess",
        &ah_llm_traffic::TrafficFilter::everything(),
        TrafficLinks::default(),
    );
    let mut app = TrafficApp::new(list, true, utc());
    assert!(app.follow);
    let text = screen(&app, 160, 12);
    assert!(text.contains("metadata only"), "{text}");
    assert!(text.contains("claude-haiku-x"), "{text}");

    let mut live = TrafficView::from_event_list(&session_events());
    let newest = live.summaries().pop().expect("an exchange");
    app.apply(vec![
        TrafficUpdate::Threads(live.threads().to_vec()),
        TrafficUpdate::Exchange(Box::new(newest.clone())),
    ]);
    assert_eq!(
        app.selected.as_deref(),
        Some(newest.id.as_str()),
        "follow selects the newest"
    );
    app.handle_key(key(KeyCode::Char('k')));
    assert!(!app.follow, "moving off the newest stops following");
}

#[test]
fn llm_traffic_tui_list_text() {
    let list = source().load().expect("load");
    let text = render_list_text(&list, utc());
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    assert!(lines[0].starts_with("09:00:00.000 main"), "{text}");
    assert!(
        lines[0].contains("→ Task") && lines[0].ends_with("[x-m1]"),
        "{text}"
    );
    assert!(lines[1].contains("sub-agent 1"), "{text}");
}

#[test]
fn llm_traffic_tui_a_live_exchange_after_a_search_is_matched_on_its_summary() {
    let (mut app, mut source) = app_and_source();
    app.filter.q = Some("parser fixed".to_string());
    let open = |_: &str| Ok(());
    assert!(execute(
        &mut app,
        &mut source,
        AppCommand::Search("parser fixed".to_string()),
        &open
    ));
    assert_eq!(app.visible().len(), 1);
    let mut late = app.all[0].clone();
    late.id = "x-late".to_string();
    late.preview = "Parser fixed again.".to_string();
    late.started_at_ms = late.started_at_ms.map(|ms| ms + 10_000);
    app.apply(vec![TrafficUpdate::Exchange(Box::new(late))]);
    let ids: Vec<&str> = app.visible().iter().map(|summary| summary.id.as_str()).collect();
    assert_eq!(
        ids,
        ["x-m2", "x-late"],
        "the late exchange matches on its summary"
    );
}

/// A recording whose terminal printed one line before the session's last
/// exchange started (at `T0 + 900`) and one line after it.
fn write_terminal_recording(path: &std::path::Path) {
    use ah_recorder::format::{RecData, RecResize, Record};
    use ah_recorder::writer::{AhrWriter, WriterConfig};
    let ns = |ms: u64| ms * 1_000_000;
    let config = WriterConfig::default().with_max_block_size(1024 * 1024).with_brotli_quality(0);
    let mut writer = AhrWriter::create(path, config).expect("create the recording");
    writer
        .append_record(Record::Resize(RecResize::new(ns(T0), 60, 6)))
        .expect("resize");
    let before = b"$ cargo build -- the parser compiles\r\n".to_vec();
    let before_len = before.len() as u64;
    writer
        .append_record(Record::Data(RecData::new(ns(T0 + 100), 0, before)))
        .expect("before");
    writer
        .append_record(Record::Data(RecData::new(
            ns(T0 + 2_000),
            before_len,
            b"$ cargo test -- printed later\r\n".to_vec(),
        )))
        .expect("after");
    writer.finalize().expect("finalize");
}

#[test]
fn llm_traffic_tui_terminal_tab_shows_the_recording_at_the_exchange() {
    let dir = tempfile::tempdir().expect("dir");
    let recording = dir.path().join("session.ahr");
    write_terminal_recording(&recording);
    let mut source = ViewTrafficSource::new(
        "sess",
        TrafficView::from_event_list(&session_events()),
        TrafficLinks::default(),
    )
    .with_recording(recording);
    let mut app = TrafficApp::new(source.load().expect("load"), false, utc());
    assert_eq!(app.selected.as_deref(), Some("x-m2"), "starts at T0 + 900");
    app.handle_key(key(KeyCode::Char('5')));
    assert_eq!(app.tab, Tab::Terminal);
    service(&mut app, &mut source);
    let text = screen(&app, 160, 20);
    assert!(text.contains("the parser compiles"), "{text}");
    assert!(!text.contains("printed later"), "{text}");
    assert!(text.contains("terminal at 09:00:00.900"), "{text}");
}

#[test]
fn llm_traffic_tui_terminal_tab_without_a_recording_says_so() {
    let (mut app, mut source) = app_and_source();
    app.handle_key(key(KeyCode::Char('5')));
    service(&mut app, &mut source);
    let text = screen(&app, 160, 20);
    assert!(text.contains("no terminal recording"), "{text}");
}

#[test]
fn llm_traffic_tui_terminal_tab_scrolls_from_the_bottom_and_rereads() {
    let dir = tempfile::tempdir().expect("dir");
    let recording = dir.path().join("session.ahr");
    write_terminal_recording(&recording);
    let mut source = ViewTrafficSource::new(
        "sess",
        TrafficView::from_event_list(&session_events()),
        TrafficLinks::default(),
    )
    .with_recording(recording);
    let mut app = TrafficApp::new(source.load().expect("load"), false, utc());
    app.handle_key(key(KeyCode::Char('5')));
    service(&mut app, &mut source);
    app.handle_key(key(KeyCode::Enter));
    app.handle_key(key(KeyCode::Char('k')));
    assert_eq!(app.scroll, 1, "up moves toward older lines");
    app.handle_key(key(KeyCode::Char('j')));
    app.handle_key(key(KeyCode::Char('j')));
    assert_eq!(app.scroll, 0, "down stops at the newest line");
    for _ in 0..50 {
        app.handle_key(key(KeyCode::Char('k')));
    }
    let text = screen(&app, 160, 20);
    assert!(
        text.contains("the parser compiles"),
        "scrolling past the top still shows lines: {text}"
    );

    let id = app.selected.clone().expect("selected");
    app.handle_key(key(KeyCode::Char('r')));
    assert!(
        !app.terminals.contains_key(&id),
        "r drops the cached terminal"
    );
    service(&mut app, &mut source);
    assert!(
        matches!(app.terminals.get(&id), Some(Ok(_))),
        "and it is read again"
    );
}
