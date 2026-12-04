// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Switch Account in the account popup (`specs/Session-Viewer-Status-Bar.md`
//! SVSB-AREQ7 and § Account popup, "The confirmation";
//! `specs/Credentials-Management.md` ACCP-AREQ3; `specs/TUI-PRD.md` TPK-AREQ5;
//! `specs/REST-Service/API.md` § Switch Session Account; `specs/LLM-Request-Capture.md`
//! LRC-AREQ4, the breakdown's cost if cold).
//!
//! Layer: the real `SwitchableSession` the live recorder builds
//! (`SwitchableSession::for_live_recording`), in both of its views (the native
//! live recorder and the Agent Activity view), driven through its real key and
//! mouse routers (a click on the runway segment, on the popup's button, on a
//! picker row, on Confirm and Back) and drawn on ratatui's `TestBackend`. The
//! account data is read, and the switch sent, through the production source
//! (`RestAccountSource`, the real `RestClient`) over real HTTP from a hub on a
//! loopback port.
//!
//! # Stand-ins, and why
//!
//! - **The hub** is a small axum router that serves `GET
//!   /api/v1/account-limits` and `GET /api/v1/account-picker` from JSON
//!   written in this file and **records every `POST
//!   /api/v1/sessions/{id}/account-switch` it receives** (its body), answering
//!   with the status and body the case sets. The endpoint itself (the
//!   proxy's switch, the refusals, the strategies) is covered by M7 part 1's
//!   integration test (`crates/ah-rest-server/tests/account_switch_hub.rs`);
//!   what is under test here is what the viewer sends and shows, which needs
//!   the requests it made to be readable from outside the code under test and
//!   each refusal to be served on demand.
//! - **The context breakdown source** is a stub (`StubBreakdown`) that answers
//!   with a `ContextBreakdown` written in this file after a gate the test
//!   opens, so the `counting…` state lasts as long as the case needs. The
//!   endpoint and the viewer's ask are covered by
//!   `crates/ah-tui/tests/context_breakdown_endpoint.rs` and the hub's
//!   breakdown route by its own tests; the production hub source lives in
//!   `ah-cli` and cannot be linked here.
//! - **The terminal** is a `TestBackend` instead of a TTY, and **the terminal
//!   mode switch** is `NoSwitch` (the live recorder never changes modes).
//! - **The clock** is pinned (`SessionUsage::pin_now_ms`), so the countdowns do
//!   not move between frames; the served times are written relative to it.
//!
//! # Vacuity guards
//!
//! The hub's request log is read before Confirm in every case that chooses an
//! item (it is empty: nothing is sent before Confirm), the expected popup and
//! dialog rows are literals written here from the spec's layout rules and the
//! served fixture, and the cost literal is worked out in this file from the
//! fixture's breakdown answer (`cost_if_cold_micro_usd`), never read back from
//! the code under test. Every case asserts the popup's or the dialog's title
//! in the frame it reads, so a frame without them cannot pass. The negative
//! controls recorded in the milestone mutate the viewer (the confirm step,
//! the strategy field, the expiry) and fail these tests.
//!
//! # Forced changes to existing tests
//!
//! The account popup gained the Switch Account button as its first row, so
//! `status_row_account.rs`'s expectations of the popup's rows (and the scroll
//! positions that depend on the row count) include it; they assert nothing else
//! differently. Its `RestAccountSource` is used unchanged.

#![cfg(unix)]

use std::cell::RefCell;
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_recorder::TerminalState;
use ah_rest_api_contract::{
    ContextBreakdown, ContextBreakdownCache, ContextBreakdownCacheLifetime,
    ContextBreakdownCounting, ContextBreakdownCountingMethod, ContextBreakdownCountingReason,
    ContextBreakdownFilesOmitted, ContextBreakdownOtherToolResults, ContextBreakdownPart,
    ContextBreakdownPartKind, ContextBreakdownPriceBasis, ContextBreakdownTokens,
    ContextBreakdownWindow, SessionEvent, SessionLlmUsageEvent, TokenUsage,
};
use ah_tui::live_mouse::{AgentMouseEncoding, AgentMouseMode, AgentMouseTracking};
use ah_tui::settings::Settings;
use ah_tui::switchable::{
    ActiveUi, LiveKeyOutcome, LiveMouseOutcome, SwitchableSession, TerminalModeSwitch,
};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view::status_bar::{Gutter, GutterSetting, StatusBarLayout};
use ah_tui::view::status_popup::StatusPopupKind;
use ah_tui::view_model::account_popup::RestAccountSource;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::context_endpoint::{
    ContextAsk, ContextBreakdownSource, ContextEndpointError,
};
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use axum::body::Bytes;
use axum::extract::{RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::future::BoxFuture;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::layout::Rect;
use serde_json::{Value, json};
use tokio::net::TcpListener;

// ---------------------------------------------------------------------------
// The hub
// ---------------------------------------------------------------------------

/// A fixed "now": 2026-11-10 12:00:00 UTC. Every served time is relative to it.
const NOW_MS: u64 = 1_794_312_000_000;
const MINUTE_MS: i64 = 60_000;

/// The session the viewer switches.
const SESSION: &str = "ses-account-switch";

/// The hub the viewer reads and switches through: what it serves and what it
/// was sent.
struct Hub {
    limits: Mutex<Value>,
    picker: Mutex<Value>,
    /// How many `GET /api/v1/account-limits` it answered.
    limit_gets: AtomicUsize,
    /// The query of every `GET /api/v1/account-picker` it answered.
    picker_queries: Mutex<Vec<String>>,
    /// The body of every `POST .../account-switch` it received.
    switches: Mutex<Vec<Value>>,
    /// What it answers a switch with.
    switch_answer: Mutex<(u16, Value)>,
}

impl Hub {
    fn limit_gets(&self) -> usize {
        self.limit_gets.load(Ordering::SeqCst)
    }

    fn switches(&self) -> Vec<Value> {
        self.switches.lock().unwrap().clone()
    }

    fn answer_switch(&self, status: u16, body: Value) {
        *self.switch_answer.lock().unwrap() = (status, body);
    }

    fn pin(&self) {
        self.picker.lock().unwrap()["pinned"] = json!(true);
    }
}

async fn serve_limits(State(hub): State<Arc<Hub>>) -> Response {
    hub.limit_gets.fetch_add(1, Ordering::SeqCst);
    Json(hub.limits.lock().unwrap().clone()).into_response()
}

async fn serve_picker(State(hub): State<Arc<Hub>>, RawQuery(query): RawQuery) -> Response {
    hub.picker_queries.lock().unwrap().push(query.unwrap_or_default());
    Json(hub.picker.lock().unwrap().clone()).into_response()
}

async fn serve_switch(State(hub): State<Arc<Hub>>, body: Bytes) -> Response {
    let sent = serde_json::from_slice(&body).unwrap_or(Value::Null);
    hub.switches.lock().unwrap().push(sent);
    let (status, body) = hub.switch_answer.lock().unwrap().clone();
    (StatusCode::from_u16(status).expect("a status"), Json(body)).into_response()
}

fn window(kind: &str, used: f64, reset_in_min: i64) -> Value {
    json!({
        "window_kind": kind,
        "scope": "",
        "label": null,
        "used_percent": used,
        "used": null,
        "limit_value": null,
        "unit": null,
        "status": "ok",
        "reset_at_ms": NOW_MS as i64 + reset_in_min * MINUTE_MS,
        "window_seconds": null,
        "observed_at_ms": NOW_MS,
        "freshness": "fresh",
        "source": "proxy_header",
        "source_detail": null,
        "device_id": "laptop",
    })
}

/// The session's account `work-api`, whose 5-hour window exhausts in 100
/// minutes (`⟳ 1h40m`), and the other account the hub lists.
fn served_limits() -> Value {
    let account = |name: &str| {
        json!({
            "account_id": format!("claude:{name}"),
            "agent": "claude",
            "name": name,
            "limit_provider": "anthropic",
            "plan_tier": "max_20x",
            "signed_in": "signed_in",
            "availability": {"state": "now", "available_at_ms": null, "reason": null, "stale": false},
            "windows": [window("rolling_5h", 62.0, 160), window("weekly", 31.0, 4560)],
            "credentials": [],
            "collectors": [],
            "no_limit_source": false,
            "runway": {
                "rolling_5h": {
                    "state": "exhausts_at",
                    "at_ms": NOW_MS as i64 + 100 * MINUTE_MS,
                    "rate_pct_per_hour": 22.8
                },
                "weekly": {"state": "not_before_reset", "at_ms": null, "rate_pct_per_hour": 1.2},
                "binding": "rolling_5h"
            },
        })
    };
    json!({ "now_ms": NOW_MS, "accounts": [account("work-api"), account("backup")] })
}

/// What `GET /api/v1/account-picker?agent=claude&sessionId=…` serves: the
/// three Auto entries, then the session's own account (disabled), one it could
/// move to, one that is limited and one the policy denies.
fn served_picker() -> Value {
    json!({
        "agent": "claude",
        "pinned": false,
        "strategies": [
            {
                "name": "balanced",
                "title": "Balanced (default)",
                "description": "Prefers preferred accounts, then weighs load, health and usage windows",
                "default": true
            },
            {
                "name": "highest-limit",
                "title": "Highest limit",
                "description": "The account with the most headroom first",
                "default": false
            },
            {
                "name": "round-robin",
                "title": "Round robin",
                "description": "The least recently used account first",
                "default": false
            }
        ],
        "accounts": [
            {
                "account": "work-api",
                "plan": "Claude Max 20x",
                "authMode": "subscription",
                "current": true,
                "headroom": {"window": "5h", "remainingFraction": 0.38},
                "resetsAtMs": NOW_MS as i64 + 160 * MINUTE_MS,
                "disabled": {"reason": "current", "message": "this session's account now"}
            },
            {
                "account": "backup",
                "plan": "Claude Pro",
                "authMode": "subscription",
                "current": false,
                "headroom": {"window": "5h", "remainingFraction": 0.64},
                "resetsAtMs": NOW_MS as i64 + 65 * MINUTE_MS,
                "disabled": null
            },
            {
                "account": "spare",
                "plan": "Claude Max 5x",
                "authMode": "subscription",
                "current": false,
                "headroom": {"window": "weekly", "remainingFraction": 0.0},
                "resetsAtMs": NOW_MS as i64 + 3000 * MINUTE_MS,
                "disabled": {"reason": "limited", "message": "weekly limit, resets in 2d 1h",
                              "untilMs": NOW_MS as i64 + 3000 * MINUTE_MS}
            },
            {
                "account": "client-b",
                "plan": null,
                "authMode": "api_key",
                "current": false,
                "headroom": null,
                "resetsAtMs": null,
                "disabled": {"reason": "policy", "message": "the repository policy does not permit it"}
            }
        ]
    })
}

async fn start_hub() -> (Arc<Hub>, SocketAddr) {
    let hub = Arc::new(Hub {
        limits: Mutex::new(served_limits()),
        picker: Mutex::new(served_picker()),
        limit_gets: AtomicUsize::new(0),
        picker_queries: Mutex::new(Vec::new()),
        switches: Mutex::new(Vec::new()),
        switch_answer: Mutex::new((
            200,
            json!({"previous_account": "work-api", "account": "backup"}),
        )),
    });
    let app = Router::new()
        .route("/api/v1/account-limits", get(serve_limits))
        .route("/api/v1/account-picker", get(serve_picker))
        .route(
            &format!("/api/v1/sessions/{SESSION}/account-switch"),
            post(serve_switch),
        )
        .with_state(Arc::clone(&hub));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("address");
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    (hub, addr)
}

// ---------------------------------------------------------------------------
// The context breakdown the confirmation prices the switch with
// ---------------------------------------------------------------------------

/// The cost if cold of the fixture's breakdown, in millionths of a dollar.
const COST_IF_COLD_MICRO_USD: u64 = 79_240;

/// The request the breakdown describes: the session's one main request.
const REQUEST_ID: &str = "req-1";

/// The breakdown the hub serves: its cache lifetime has passed when `expired`,
/// and it carries a cost if cold when `cost`.
fn breakdown(expired: bool, cost: bool) -> ContextBreakdown {
    let part = |kind, tokens| ContextBreakdownPart {
        kind,
        tokens,
        estimated: false,
    };
    ContextBreakdown {
        session_id: SESSION.into(),
        request_id: REQUEST_ID.into(),
        model: "claude-opus-5-5".into(),
        answered_at_ms: NOW_MS,
        computed_at_ms: NOW_MS,
        window: ContextBreakdownWindow {
            tokens: 200_000,
            source: "catalog".into(),
        },
        prompt: ContextBreakdownTokens { tokens: 10 },
        output: ContextBreakdownTokens { tokens: 5 },
        counting: ContextBreakdownCounting {
            method: ContextBreakdownCountingMethod::Tiktoken,
            estimated: false,
            reason: ContextBreakdownCountingReason::Ok,
            scale: 1.0,
        },
        parts: vec![
            part(ContextBreakdownPartKind::System, 4),
            part(ContextBreakdownPartKind::Tools, 3),
            part(ContextBreakdownPartKind::Memory, 1),
            part(ContextBreakdownPartKind::Messages, 2),
        ],
        tool_sets: Vec::new(),
        files: Vec::new(),
        files_omitted: ContextBreakdownFilesOmitted {
            count: 0,
            tokens: 0,
        },
        other_tool_results: ContextBreakdownOtherToolResults {
            tokens: 0,
            count: 0,
        },
        largest_items: Vec::new(),
        cache: ContextBreakdownCache {
            read_tokens: 0,
            write5m_tokens: 10,
            write1h_tokens: 0,
            write_default_tokens: 0,
            uncached_tokens: 0,
            lifetime: ContextBreakdownCacheLifetime::FiveMinutes,
            expires_in_ms: Some(if expired { 0 } else { 240_000 }),
            expired,
        },
        cost_if_cold_micro_usd: cost.then_some(COST_IF_COLD_MICRO_USD),
        price_basis: cost.then(|| ContextBreakdownPriceBasis {
            table_version: "2026-11-05".into(),
            model: "claude-opus-5-5".into(),
        }),
    }
}

/// What the breakdown source answers with.
#[derive(Clone)]
enum Reply {
    Answer(Box<ContextBreakdown>),
    /// The endpoint refuses (a proxy that is not there).
    Refused,
}

/// The breakdown endpoint's stand-in: it answers with its reply once its gate
/// is open, and counts the asks.
struct StubBreakdown {
    reply: Reply,
    open: Mutex<bool>,
    gate: tokio::sync::Notify,
    asks: AtomicUsize,
}

impl StubBreakdown {
    /// A source whose answer is held back while `held`.
    fn new(reply: Reply, held: bool) -> Arc<Self> {
        Arc::new(Self {
            reply,
            open: Mutex::new(!held),
            gate: tokio::sync::Notify::new(),
            asks: AtomicUsize::new(0),
        })
    }

    fn release(&self) {
        *self.open.lock().unwrap() = true;
        self.gate.notify_waiters();
    }

    fn asks(&self) -> usize {
        self.asks.load(Ordering::SeqCst)
    }
}

/// The source the session holds: a clone of the stub's handle.
struct SharedStub(Arc<StubBreakdown>);

impl ContextBreakdownSource for SharedStub {
    fn fetch(
        &self,
        _ask: ContextAsk,
    ) -> BoxFuture<'static, Result<ContextBreakdown, ContextEndpointError>> {
        let stub = Arc::clone(&self.0);
        stub.asks.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            loop {
                let notified = stub.gate.notified();
                if *stub.open.lock().unwrap() {
                    break;
                }
                notified.await;
            }
            match &stub.reply {
                Reply::Answer(answer) => Ok((**answer).clone()),
                Reply::Refused => Err(ContextEndpointError::NotAvailable),
            }
        })
    }
}

// ---------------------------------------------------------------------------
// The session
// ---------------------------------------------------------------------------

/// The live recorder never changes terminal modes.
struct NoSwitch;

impl TerminalModeSwitch for NoSwitch {
    fn set_alternate_screen(&mut self, _on: bool) -> io::Result<()> {
        Ok(())
    }
    fn set_mouse_capture(&mut self, _on: bool) -> io::Result<()> {
        Ok(())
    }
    fn set_bracketed_paste(&mut self, _on: bool) -> io::Result<()> {
        Ok(())
    }
}

/// What the agent asks of the mouse: any motion, SGR, so any event the
/// recorder passed on would be forwarded.
const TRACKING: AgentMouseTracking = AgentMouseTracking {
    mode: AgentMouseMode::AnyMotion,
    encoding: AgentMouseEncoding::Sgr,
};

/// The screen's height: tall enough for the whole popup above the status row
/// and for the picker's dialog.
const HEIGHT: u16 = 30;
/// The most columns any case draws.
const MAX_WIDTH: u16 = 120;

fn make_native(settings: &Settings, mode: SessionViewerMode) -> SessionViewerViewModel {
    use ah_core::WorkspaceFilesEnumerator;
    use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};

    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(ah_repo::VcsRepo::new(PathBuf::from(".")).unwrap());
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
    let workspace_terms: Arc<dyn ah_core::WorkspaceTermsEnumerator> = Arc::new(
        ah_core::DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let deps = Arc::new(AutocompleteDependencies {
        workspace_files,
        workspace_workflows,
        workspace_terms,
        settings: settings.clone(),
    });
    let task_entry = SessionViewerViewModel::build_task_entry_view_model(
        &deps,
        "account-switch-picker",
        None,
        &Theme::default(),
    );
    SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(TerminalState::new_with_scrollback(
            HEIGHT, MAX_WIDTH, 1_000,
        ))),
        MAX_WIDTH,
        HEIGHT,
        deps,
        mode,
        Theme::default(),
    )
}

/// The wire record of one tiny Anthropic request that `work-api` served.
fn usage_event(completed: u64) -> SessionEvent {
    SessionEvent::LlmUsage(SessionLlmUsageEvent {
        request_id: REQUEST_ID.as_bytes().to_vec(),
        role: b"main".to_vec(),
        model: b"claude-opus-5-5".to_vec(),
        usage: Some(Arc::new(TokenUsage {
            input_tokens: Some(10),
            cache_read_input_tokens: Some(0),
            cache_creation_input_tokens: Some(0),
            cache_creation_ephemeral_5m_input_tokens: Some(0),
            cache_creation_ephemeral_1h_input_tokens: Some(0),
            output_tokens: Some(5),
            ..TokenUsage::default()
        })),
        source: b"remote-proxy".to_vec(),
        account: Some(b"work-api".to_vec()),
        started_at_ms: completed - 2_000,
        completed_at_ms: completed,
        ..Default::default()
    })
}

/// A live recorder session reading its account data, sending its switch and
/// asking its context breakdown as the production wiring does, with a fixed
/// gutter of 2 at both ends (a Claude Code session's). Its template names the
/// runway, which no default template does since SVSB-AREQ17 (M16): the
/// default row's widgets with `{runway}` after the spending rate.
fn live_session(addr: SocketAddr, breakdown: &Arc<StubBreakdown>) -> SwitchableSession {
    let settings = Settings {
        status_bar_layout: StatusBarLayout {
            template: Some(
                "{leader} {new} {help} {tools} {switch} {acp} {spacer} {model} {cost} \
                 {cost-rate} {runway} {context} {halts} {changes}"
                    .to_string(),
            ),
            ..StatusBarLayout::default()
        },
        status_bar_gutter: Some(GutterSetting::Fixed(Gutter::both(2))),
        ..Settings::default()
    };
    let activity = AgentSessionViewModel::new(
        "account-switch-picker",
        Vec::new(),
        20,
        settings.clone(),
        None,
        Theme::default(),
    );
    let mut session = SwitchableSession::for_live_recording(
        make_native(&settings, SessionViewerMode::LiveRecording),
        activity,
        TerminalConfig {
            alternate_screen: false,
            mouse_capture: false,
            bracketed_paste: true,
            ..TerminalConfig::minimal()
        },
        settings,
        Theme::default(),
        Some("Claude".to_string()),
    );
    session.set_status_row_agent(Some(ah_domain_types::AgentSoftware::Claude));
    session.activity_mut().session_usage_mut().pin_now_ms(Some(NOW_MS));
    session.feed_contract_session_event(usage_event(NOW_MS - 20 * 60_000));
    let client = ah_rest_client::RestClient::from_url(
        &format!("http://{addr}"),
        ah_rest_client::AuthConfig::default(),
    )
    .expect("client");
    session.set_account_source(RestAccountSource::new(client, SESSION));
    session
        .activity_mut()
        .session_usage_mut()
        .account_mut()
        .set_poll_interval(Duration::from_millis(50));
    session.set_context_source(Arc::new(SharedStub(Arc::clone(breakdown))));
    session
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// A key through the live router; the bytes the agent's PTY would receive.
fn press(session: &mut SwitchableSession, key: KeyEvent, agent: &mut Vec<u8>) {
    if let LiveKeyOutcome::Forward(bytes) =
        session.handle_live_key(key, false, &mut NoSwitch).expect("key")
    {
        agent.extend_from_slice(&bytes);
    }
}

/// Type `text` into the open picker's filter.
fn type_text(session: &mut SwitchableSession, text: &str, agent: &mut Vec<u8>) {
    for c in text.chars() {
        press(session, key(KeyCode::Char(c)), agent);
    }
}

fn click(session: &mut SwitchableSession, column: u16, row: u16, agent: &mut Vec<u8>) {
    let event = MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    };
    if let LiveMouseOutcome::Forward(bytes) =
        session.handle_live_mouse(event, TRACKING, &mut NoSwitch).expect("mouse")
    {
        agent.extend_from_slice(&bytes);
    }
}

fn draw(session: &mut SwitchableSession, width: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, HEIGHT)).expect("terminal");
    session.render(&mut terminal).expect("render");
    terminal.backend().buffer().clone()
}

fn cells(buffer: &Buffer, x: u16, y: u16, width: u16) -> String {
    (x..x + width).map(|x| buffer[(x, y)].symbol()).collect()
}

fn row_text(buffer: &Buffer, y: u16) -> String {
    cells(buffer, 0, y, buffer.area.width)
}

/// The popup's content rows as the shared popup draws a figure: the label at
/// the left, the value at the right, 60 columns wide.
fn figure(label: &str, value: &str) -> String {
    let used = label.chars().count() + value.chars().count();
    format!("{label}{}{value}", " ".repeat(60 - used))
}

/// The text of the open popup's shown content rows, trimmed.
fn body_lines(session: &SwitchableSession, buffer: &Buffer) -> Vec<String> {
    let layout = session
        .status_popup()
        .and_then(|popup| popup.layout())
        .expect("a laid-out popup");
    let body = layout.body.expect("a content box");
    (body.y..body.y + layout.shown_rows as u16)
        .map(|y| cells(buffer, body.x, y, body.width).trim_end().to_string())
        .collect()
}

/// The popup's title is drawn in its top border: the vacuity guard of every
/// popup case.
fn assert_account_popup(session: &SwitchableSession, buffer: &Buffer) {
    let popup = session.status_popup().expect("a popup is open");
    assert_eq!(popup.kind(), &StatusPopupKind::Account);
    let rect = popup.layout().expect("drawn").rect;
    assert_eq!(cells(buffer, rect.x + 1, rect.y, 9), " Account ");
}

/// The rows the popup shows for the served fixture, the Switch Account button
/// first: the active account, its plan as the picker words it, each window
/// with utilization, reset, burn rate and runway, and the one alternate that
/// can be chosen.
fn popup_rows(button_reason: Option<&str>) -> Vec<String> {
    let button = match button_reason {
        None => "[ Switch Account ]".to_string(),
        Some(reason) => figure("[ Switch Account ]", reason),
    };
    let mut rows = vec![
        button,
        "work-api".to_string(),
        figure("Plan", "Claude Max 20x"),
        "5-hour window".to_string(),
        figure("Used", "62%"),
        figure("Resets in", "2h40m"),
        figure("Burn rate", "22.8%/h"),
        figure("Runway", "1h40m"),
        "Weekly window".to_string(),
        figure("Used", "31%"),
        figure("Resets in", "3d4h"),
        figure("Burn rate", "1.2%/h"),
        figure("Runway", "not before the reset"),
        "Alternates".to_string(),
    ];
    match button_reason {
        None => rows.push(figure(
            "backup \u{b7} Claude Pro",
            "64% left (5h) \u{b7} resets in 1h 5m",
        )),
        Some(_) => rows.push("launched with a named account: the proxy picks no alternate".into()),
    }
    rows
}

/// The columns of `text` in `row`.
fn column_of(row: &str, text: &str) -> Option<u16> {
    let chars: Vec<char> = row.chars().collect();
    let wanted: Vec<char> = text.chars().collect();
    chars
        .windows(wanted.len())
        .position(|window| window == wanted.as_slice())
        .map(|start| start as u16)
}

/// The picker's dialog as the frame draws it: its rectangle and its rows, the
/// border included; `None` while no dialog is on screen. The dialog is found
/// by its rounded top border and the title in it, which no other drawing of
/// the session has.
struct Dialog {
    rect: Rect,
    rows: Vec<String>,
}

fn dialog(buffer: &Buffer) -> Option<Dialog> {
    let width = buffer.area.width;
    for y in 0..buffer.area.height {
        let row = row_text(buffer, y);
        let Some(x0) = column_of(&row, "\u{256d}\u{2524}") else {
            continue;
        };
        let x1 = (x0 + 1..width).find(|x| buffer[(*x, y)].symbol() == "\u{256e}")?;
        let y1 = (y + 1..buffer.area.height).find(|y| buffer[(x0, *y)].symbol() == "\u{2570}")?;
        let rect = Rect::new(x0, y, x1 - x0 + 1, y1 - y + 1);
        let rows = (y..=y1).map(|y| cells(buffer, x0, y, rect.width)).collect();
        return Some(Dialog { rect, rows });
    }
    None
}

impl Dialog {
    /// The dialog's rows with the border and the padding removed and the
    /// trailing blanks trimmed: what the operator reads.
    fn text(&self) -> Vec<String> {
        let inner = self.rows.len().saturating_sub(1);
        self.rows[1..inner]
            .iter()
            .map(|row| {
                let chars: Vec<char> = row.chars().collect();
                chars[2..chars.len() - 2].iter().collect::<String>().trim_end().to_string()
            })
            .collect()
    }

    /// The screen position of the first cell of `text` in the dialog.
    fn position_of(&self, text: &str) -> Option<(u16, u16)> {
        self.rows.iter().enumerate().find_map(|(index, row)| {
            column_of(row, text).map(|column| (self.rect.x + column, self.rect.y + index as u16))
        })
    }
}

/// Tick the viewer's clock and draw until `done` holds of the frame, or fail.
async fn draw_until(
    session: &mut SwitchableSession,
    width: u16,
    what: &str,
    done: impl Fn(&SwitchableSession, &Buffer) -> bool,
) -> Buffer {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        session.tick_account();
        let buffer = draw(session, width);
        if done(session, &buffer) {
            return buffer;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "never saw {what}; the last frame's dialog:\n{}",
            dialog(&buffer).map_or_else(|| "none".to_string(), |dialog| dialog.rows.join("\n"))
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A session with the runway on its row, over the hub at `addr`, in the view
/// the case names.
async fn session_on(
    addr: SocketAddr,
    breakdown: &Arc<StubBreakdown>,
    activity: bool,
) -> SwitchableSession {
    let mut session = live_session(addr, breakdown);
    if activity {
        session.set_active(ActiveUi::Activity, &mut NoSwitch).expect("switch");
    }
    draw_until(
        &mut session,
        MAX_WIDTH,
        "the runway segment",
        |_, buffer| row_text(buffer, HEIGHT - 1).contains("\u{27f3} 1h40m"),
    )
    .await;
    session
}

/// Click the runway segment, as the operator does, and wait for the popup to
/// show the alternates the hub served.
async fn open_popup(session: &mut SwitchableSession, width: u16) -> Buffer {
    let mut agent = Vec::new();
    let row = row_text(&draw(session, width), HEIGHT - 1);
    let column = column_of(&row, "\u{27f3} 1h40m").expect("the segment");
    click(session, column + 2, HEIGHT - 1, &mut agent);
    assert!(session.account_popup_open());
    assert!(agent.is_empty(), "nothing reached the agent: {agent:?}");
    draw_until(session, width, "the alternates", |session, buffer| {
        session.status_popup().and_then(|popup| popup.layout()).is_some()
            && body_lines(session, buffer).iter().any(|line| line.contains("backup"))
    })
    .await
}

/// Click the popup's Switch Account button where it is drawn, and wait for
/// the picker's dialog.
async fn press_button(session: &mut SwitchableSession, width: u16) -> Dialog {
    let buffer = draw(session, width);
    let layout = session.status_popup().and_then(|p| p.layout()).expect("layout");
    let body = layout.body.expect("a body");
    let row = row_text(&buffer, body.y);
    assert!(row.contains("[ Switch Account ]"), "{row:?}");
    let column = column_of(&row, "[ Switch Account ]").expect("the button");
    let mut agent = Vec::new();
    click(session, column + 3, body.y, &mut agent);
    assert!(agent.is_empty());
    assert!(session.account_switch_open(), "the picker opened");
    let buffer = draw_until(session, width, "the picker", |_, buffer| {
        dialog(buffer).is_some()
    })
    .await;
    dialog(&buffer).expect("a dialog")
}

/// Click the first cell of `text` inside the dialog.
fn click_in_dialog(session: &mut SwitchableSession, width: u16, text: &str) {
    let dialog = dialog(&draw(session, width)).expect("a dialog");
    let (x, y) = dialog
        .position_of(text)
        .unwrap_or_else(|| panic!("{text:?} in {:?}", dialog.rows));
    click(session, x, y, &mut Vec::new());
}

/// Draw until the dialog's text satisfies `done`.
async fn dialog_until(
    session: &mut SwitchableSession,
    width: u16,
    what: &str,
    done: impl Fn(&[String]) -> bool,
) -> Dialog {
    let buffer = draw_until(session, width, what, |_, buffer| {
        dialog(buffer).is_some_and(|dialog| done(&dialog.text()))
    })
    .await;
    dialog(&buffer).expect("a dialog")
}

/// The cost literal worked out from the fixture's breakdown answer: the
/// API-equivalent figure in dollars to four places below a dollar.
fn cost_literal(answer: &ContextBreakdown) -> String {
    let dollars = answer.cost_if_cold_micro_usd.expect("a cost") as f64 / 1_000_000.0;
    assert!(dollars < 1.0, "the fixture's cost is below a dollar");
    format!("~${dollars:.4}")
}

/// The dialog's width and height: the modal's widest width (70) and its
/// 20 rows on a screen at least 24 rows tall and 74 columns wide
/// (`MODAL_MAX_WIDTH`, `MODAL_MAX_HEIGHT` of `view/picker.rs`).
const DIALOG_WIDTH: u16 = 70;
const DIALOG_HEIGHT: u16 = 20;

/// The rule under the filter box, as an inner row.
const RULE: &str = "\u{2500}";

/// The 20 rows of the dialog the picker draws: its rounded border with the
/// title `Account · claude` in the top one, one blank column of padding on each
/// side, `head` the rows from the top (a row that is `RULE` is the rule
/// across), `tail` the rows to the bottom, blank rows between.
fn dialog_rows(head: &[&str], tail: &[&str]) -> Vec<String> {
    let inner = usize::from(DIALOG_HEIGHT) - 2;
    assert!(head.len() + tail.len() <= inner, "the rows fit the dialog");
    let content = usize::from(DIALOG_WIDTH) - 4;
    let row = |text: &str| {
        let text = if text == RULE {
            RULE.repeat(content)
        } else {
            text.to_string()
        };
        let used = text.chars().count();
        assert!(used <= content, "{text:?} fits the dialog");
        format!("\u{2502} {text}{} \u{2502}", " ".repeat(content - used))
    };
    let title = "\u{2524} Account \u{b7} claude \u{251c}";
    let mut rows = vec![format!(
        "\u{256d}{title}{}\u{256e}",
        "\u{2500}".repeat(usize::from(DIALOG_WIDTH) - 2 - title.chars().count())
    )];
    rows.extend(head.iter().map(|text| row(text)));
    rows.extend((0..inner - head.len() - tail.len()).map(|_| row("")));
    rows.extend(tail.iter().map(|text| row(text)));
    rows.push(format!(
        "\u{2570}{}\u{256f}",
        "\u{2500}".repeat(usize::from(DIALOG_WIDTH) - 2)
    ));
    rows
}

/// `text` centred in the dialog's 66 content columns (the footer draws the
/// extra column of an odd remainder on the left).
fn centred(text: &str) -> String {
    let width = usize::from(DIALOG_WIDTH) - 4;
    format!(
        "{}{text}",
        " ".repeat((width - text.chars().count()).div_ceil(2))
    )
}

/// The picker's list for the served fixture, as the dialog draws it: the
/// filter box (`filter_row`), its rule, then `items`, then the hints. The
/// items are the served ones in the served order (the Auto entries, then the
/// accounts); a disabled one has its reason after it.
fn list_rows(filter_row: &str, items: &[&str]) -> Vec<String> {
    let mut head = vec!["", filter_row, RULE];
    head.extend_from_slice(items);
    let hints = centred("\u{2191}/\u{2193} Navigate  Enter Select  Esc Cancel");
    dialog_rows(&head, &["", &hints])
}

/// The unfiltered list of the fixture.
fn full_list_rows() -> Vec<String> {
    list_rows(
        "Type to search accounts...",
        &[
            "Auto \u{b7} Balanced (default) \u{b7} Prefers preferred accounts, then weig\u{2026}",
            "Auto \u{b7} Highest limit \u{b7} The account with the most headroom first",
            "Auto \u{b7} Round robin \u{b7} The least recently used account first",
            "work-api \u{b7} Claude Max 20x \u{b7} 5h 38% left \u{b7} resets in 2h 40m  this \u{2026}",
            "backup \u{b7} Claude Pro \u{b7} 5h 64% left \u{b7} resets in 1h 5m",
            "spare \u{b7} Claude Max 5x \u{b7} weekly 0% left  weekly limit, resets in 2\u{2026}",
            "client-b \u{b7} no reading  the repository policy does not permit it",
        ],
    )
}

/// The confirmation of the choice `chosen` (the item's label, with the
/// filter echoed above it) with the `text` lines under it, as the dialog draws
/// it: the filter, the rule, the item's name, a blank row, the text, then
/// Confirm and Back above the hints.
fn confirm_rows(filter: &str, chosen: &str, text: &[&str]) -> Vec<String> {
    let mut head = vec!["", filter, RULE, chosen, ""];
    head.extend_from_slice(text);
    let hints = centred("Enter Confirm  Esc Back");
    dialog_rows(&head, &[" Confirm    Back", "", &hints])
}

/// The cost line of each of the four forms, as the dialog wraps it at 66
/// columns (§ Account popup, "The confirmation").
const COUNTING: &[&str] = &["The next request rewrites the cached prefix: counting\u{2026}"];
const NOT_KNOWN: &[&str] = &["The next request rewrites the cached prefix: cost not known"];
const EXPIRED: &[&str] = &[
    "The next request rewrites the cached prefix: the cache has",
    "expired: no extra cost",
];

/// The warm form with the figure `cost` (`~$0.0792`).
fn warm(cost: &str) -> Vec<String> {
    vec![
        format!("The next request rewrites the cached prefix: about {cost} if the"),
        "cache is warm".to_string(),
    ]
}

// ---------------------------------------------------------------------------
// The cases
// ---------------------------------------------------------------------------

/// A hub, a breakdown source and a session over them, in the view the case
/// names.
async fn case(
    activity: bool,
    reply: Reply,
    held: bool,
) -> (Arc<Hub>, Arc<StubBreakdown>, SwitchableSession) {
    let (hub, addr) = start_hub().await;
    let stub = StubBreakdown::new(reply, held);
    let session = session_on(addr, &stub, activity).await;
    (hub, stub, session)
}

/// The usual breakdown: a warm cache with a cost if cold.
fn warm_reply() -> Reply {
    Reply::Answer(Box::new(breakdown(false, true)))
}

/// Draw until the hub has received `count` switches, and return them.
async fn requests_until(
    session: &mut SwitchableSession,
    hub: &Hub,
    width: u16,
    count: usize,
) -> Vec<Value> {
    draw_until(session, width, "the switch request", |_, _| {
        hub.switches().len() >= count
    })
    .await;
    hub.switches()
}

/// The Switch Account popup, the picker and each form of the confirmation, at
/// 80 and 120 columns, in exact rows (SVSB-AREQ7, § Account popup, "The
/// confirmation"; TPK-AREQ5).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_popup_the_picker_and_each_confirmation_form_at_80_and_120_columns() {
    let warm_answer = breakdown(false, true);
    let cost = cost_literal(&warm_answer);
    assert_eq!(
        cost, "~$0.0792",
        "the fixture's cost: 79,240 millionths of a dollar"
    );
    let no_cost_reply = Reply::Answer(Box::new(breakdown(false, false)));
    // The four forms, and a fifth way to the third: an answer with no cost.
    let forms: Vec<(&str, Reply, bool, Vec<String>)> = vec![
        ("warm", warm_reply(), false, warm(&cost)),
        (
            "counting",
            warm_reply(),
            true,
            COUNTING.iter().map(|line| line.to_string()).collect(),
        ),
        (
            "not known: the endpoint refuses",
            Reply::Refused,
            false,
            NOT_KNOWN.iter().map(|line| line.to_string()).collect(),
        ),
        (
            "not known: an answer without a cost",
            no_cost_reply,
            false,
            NOT_KNOWN.iter().map(|line| line.to_string()).collect(),
        ),
        (
            "expired",
            // The expired answer carries a cost, so a figure on screen would
            // be the code's doing.
            Reply::Answer(Box::new(breakdown(true, true))),
            false,
            EXPIRED.iter().map(|line| line.to_string()).collect(),
        ),
    ];
    for width in [80u16, 120] {
        // The popup and the picker.
        let (hub, stub, mut session) = case(false, warm_reply(), false).await;
        let buffer = open_popup(&mut session, width).await;
        assert_account_popup(&session, &buffer);
        assert_eq!(
            body_lines(&session, &buffer),
            popup_rows(None),
            "popup at {width}"
        );
        let mut agent = Vec::new();
        press(&mut session, key(KeyCode::Enter), &mut agent);
        assert!(session.account_switch_open(), "Enter presses the button");
        let buffer = draw_until(&mut session, width, "the list", |_, buffer| {
            dialog(buffer).is_some_and(|dialog| dialog.rows == full_list_rows())
        })
        .await;
        let listed = dialog(&buffer).expect("a dialog");
        assert_eq!(
            listed.rect,
            Rect::new(
                (width - DIALOG_WIDTH) / 2,
                (HEIGHT - DIALOG_HEIGHT) / 2,
                70,
                20
            ),
            "the dialog is centred at {width}"
        );
        assert_eq!(listed.rows, full_list_rows(), "picker at {width}");
        assert!(agent.is_empty() && hub.switches().is_empty());
        assert_eq!(
            stub.asks(),
            1,
            "the picker asked for the breakdown whose cost it states"
        );

        for (name, reply, held, text) in &forms {
            let (hub, stub, mut session) = case(false, reply.clone(), *held).await;
            open_popup(&mut session, width).await;
            press_button(&mut session, width).await;
            let mut agent = Vec::new();
            type_text(&mut session, "backup", &mut agent);
            press(&mut session, key(KeyCode::Enter), &mut agent);
            let lines: Vec<&str> = text.iter().map(String::as_str).collect();
            let expected = {
                let mut text_lines = vec!["Switch to backup"];
                text_lines.extend(lines.iter().copied());
                confirm_rows("backup", "backup", &text_lines)
            };
            let what = format!("the {name} form, expected:\n{}\nbut", expected.join("\n"));
            let buffer = draw_until(&mut session, width, &what, |_, buffer| {
                dialog(buffer).is_some_and(|dialog| dialog.rows == expected)
            })
            .await;
            let confirmation = dialog(&buffer).expect("a dialog");
            assert_eq!(confirmation.rows, expected, "{name} at {width}");
            assert!(agent.is_empty(), "{name}: nothing reached the agent");
            assert!(
                hub.switches().is_empty(),
                "{name} at {width}: nothing is sent before Confirm"
            );
            let expect_dollars = *name == "warm";
            assert_eq!(
                confirmation.rows.join("\n").contains('$'),
                expect_dollars,
                "{name}: a dollar figure only in the warm form"
            );
            assert_eq!(stub.asks(), 1, "{name}");
            if *held {
                // The answer arrives while the confirmation shows: the
                // counting line becomes the figure, in place.
                stub.release();
                let expected = {
                    let warm_lines = warm(&cost);
                    let mut text_lines = vec!["Switch to backup"];
                    text_lines.extend(warm_lines.iter().map(String::as_str));
                    confirm_rows("backup", "backup", &text_lines)
                };
                draw_until(&mut session, width, "the figure", |_, buffer| {
                    dialog(buffer).is_some_and(|dialog| dialog.rows == expected)
                })
                .await;
                assert!(hub.switches().is_empty());
            }
        }
    }
}

/// Back returns to the list with its filter and highlight; nothing is sent
/// before Confirm; `Esc` on the confirmation is Back and `Esc` again closes
/// (TPK-AREQ5); a click on Back is Back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn back_keeps_the_filter_and_highlight_and_nothing_is_sent_before_confirm() {
    let (hub, _stub, mut session) = case(false, warm_reply(), false).await;
    let width = MAX_WIDTH;
    open_popup(&mut session, width).await;
    let mut agent = Vec::new();
    press_button(&mut session, width).await;
    // "ba" matches the Balanced entry and `backup`, in that order.
    type_text(&mut session, "ba", &mut agent);
    press(&mut session, key(KeyCode::Down), &mut agent);
    let list = draw(&mut session, width);
    let list = dialog(&list).expect("a dialog");
    let listed: Vec<String> = list.text();
    assert!(
        listed[3].starts_with("Auto \u{b7} Balanced (default)"),
        "{listed:?}"
    );
    assert!(listed[4].starts_with("backup"), "{listed:?}");
    let picker = session.account_switch().expect("a flow").picker();
    assert_eq!((picker.filter(), picker.highlight()), ("ba", 1));
    assert_eq!(
        picker.highlighted_item().map(|item| item.label.as_str()),
        Some("backup")
    );

    for how in ["Esc", "click on Back"] {
        // Choosing shows the confirmation of the highlighted item; nothing
        // has been sent.
        press(&mut session, key(KeyCode::Enter), &mut agent);
        let buffer = draw(&mut session, width);
        let confirmation = dialog(&buffer).expect("a dialog");
        assert!(
            session.account_switch().expect("a flow").picker().is_confirming(),
            "{how}"
        );
        assert!(
            confirmation.text().iter().any(|line| line == "Switch to backup"),
            "{how}: {:?}",
            confirmation.text()
        );
        assert!(hub.switches().is_empty(), "{how}: nothing before Confirm");
        match how {
            "Esc" => press(&mut session, key(KeyCode::Esc), &mut agent),
            _ => click_in_dialog(&mut session, width, " Back "),
        }
        let buffer = draw(&mut session, width);
        let back = dialog(&buffer).expect("a dialog");
        let picker = session.account_switch().expect("still open").picker();
        assert!(!picker.is_confirming(), "{how}: back on the list");
        assert_eq!(
            (picker.filter(), picker.highlight()),
            ("ba", 1),
            "{how}: as it was"
        );
        assert_eq!(back.text(), listed, "{how}: the same list");
        assert!(hub.switches().is_empty(), "{how}: Back sends nothing");
    }

    // Esc on the confirmation is Back, and Esc again closes the picker; the
    // popup stays, and nothing was ever sent.
    press(&mut session, key(KeyCode::Enter), &mut agent);
    press(&mut session, key(KeyCode::Esc), &mut agent);
    assert!(session.account_switch_open(), "the first Esc is Back");
    press(&mut session, key(KeyCode::Esc), &mut agent);
    assert!(!session.account_switch_open(), "the second Esc closes");
    assert!(session.account_popup_open(), "the popup is still open");
    assert!(agent.is_empty(), "nothing reached the agent: {agent:?}");
    draw_until(&mut session, width, "the popup", |session, buffer| {
        dialog(buffer).is_none() && body_lines(session, buffer) == popup_rows(None)
    })
    .await;
    assert!(hub.switches().is_empty(), "no request was ever recorded");

    // Esc on the list closes it too, again with nothing sent.
    press(&mut session, key(KeyCode::Enter), &mut agent);
    assert!(session.account_switch_open());
    press(&mut session, key(KeyCode::Esc), &mut agent);
    assert!(!session.account_switch_open());
    assert!(hub.switches().is_empty());
}

/// Confirm sends the request with `target_account` for an account and
/// `strategy` for an Auto entry, in the native live recorder and the Agent
/// Activity view; the answer is shown in the popup and the runway is asked
/// again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn confirming_sends_target_account_for_an_account_and_strategy_for_an_auto_entry() {
    // (the filter that finds the item, the target line, the request body)
    let cases = [
        (
            "backup",
            "Switch to backup",
            json!({"target_account": "backup"}),
        ),
        (
            "Balanced",
            "Switch to the account Balanced (default) picks",
            json!({"strategy": "balanced"}),
        ),
        (
            "Highest",
            "Switch to the account Highest limit picks",
            json!({"strategy": "highest-limit"}),
        ),
        (
            "Round",
            "Switch to the account Round robin picks",
            json!({"strategy": "round-robin"}),
        ),
    ];
    for activity in [false, true] {
        for (index, (filter, target, body)) in cases.iter().enumerate() {
            let case_name = format!("activity={activity} {filter}");
            let (hub, _stub, mut session) = case(activity, warm_reply(), false).await;
            let width = MAX_WIDTH;
            open_popup(&mut session, width).await;
            press_button(&mut session, width).await;
            let mut agent = Vec::new();
            type_text(&mut session, filter, &mut agent);
            press(&mut session, key(KeyCode::Enter), &mut agent);
            let confirmation = dialog_until(&mut session, width, "the confirmation", |text| {
                text.iter().any(|line| line.contains("about ~$0.0792"))
            })
            .await;
            assert!(
                confirmation.text().iter().any(|line| line == target),
                "{case_name}: {:?}",
                confirmation.text()
            );
            assert!(
                hub.switches().is_empty(),
                "{case_name}: nothing before Confirm"
            );
            let limits_before = hub.limit_gets();
            // Confirm by the keyboard in one case and by a click in the next.
            if index % 2 == 0 {
                press(&mut session, key(KeyCode::Enter), &mut agent);
            } else {
                click_in_dialog(&mut session, width, " Confirm ");
            }
            let sent = requests_until(&mut session, &hub, width, 1).await;
            assert_eq!(sent, vec![body.clone()], "{case_name}: the one request");
            if body.get("strategy").is_some() {
                assert!(
                    sent[0].get("target_account").is_none(),
                    "{case_name}: an Auto entry never names a target"
                );
            }
            assert!(agent.is_empty(), "{case_name}: nothing reached the agent");
            assert!(
                !session.account_switch_open(),
                "{case_name}: the picker closed"
            );
            // The answer is in the popup, the session stays shown on its
            // account until its next request, and the hub is asked again.
            let buffer = draw_until(&mut session, width, "the answer", |session, buffer| {
                body_lines(session, buffer)
                    .get(1)
                    .is_some_and(|line| line == "Switched to backup: the next request uses it")
                    && hub.limit_gets() > limits_before
            })
            .await;
            assert_account_popup(&session, &buffer);
            let lines = body_lines(&session, &buffer);
            assert_eq!(lines[0], "[ Switch Account ]", "{case_name}");
            assert_eq!(lines[2], "work-api", "{case_name}: still its account");
        }
    }
}

/// The operator may confirm while the cost is still being counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_operator_may_confirm_while_the_breakdown_is_counting() {
    let (hub, stub, mut session) = case(false, warm_reply(), true).await;
    let width = MAX_WIDTH;
    open_popup(&mut session, width).await;
    press_button(&mut session, width).await;
    let mut agent = Vec::new();
    type_text(&mut session, "backup", &mut agent);
    press(&mut session, key(KeyCode::Enter), &mut agent);
    let confirmation = dialog_until(&mut session, width, "counting", |text| {
        text.iter().any(|line| line.ends_with("counting\u{2026}"))
    })
    .await;
    assert!(confirmation.text().iter().any(|line| line == "Switch to backup"));
    assert!(hub.switches().is_empty());
    press(&mut session, key(KeyCode::Enter), &mut agent);
    let sent = requests_until(&mut session, &hub, width, 1).await;
    assert_eq!(sent, vec![json!({"target_account": "backup"})]);
    stub.release();
}

/// A refusal is shown in words in the popup, and the session stays on its
/// account (SVSB-AREQ7: `pinned`, `no_alternate`, `target_not_permitted`, and
/// the other answers of the endpoint).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refusal_is_shown_in_words_and_the_session_stays_on_its_account() {
    let refusals: Vec<(u16, Value, &str)> = vec![
        (
            409,
            json!({"reason": "pinned", "message": "never switched"}),
            "the session was launched with a named account",
        ),
        (
            409,
            json!({"reason": "no_alternate", "message": "none"}),
            "no other account is permitted and not limited",
        ),
        (
            409,
            json!({"reason": "target_not_permitted", "message": "no"}),
            "that account cannot be used now",
        ),
        (
            400,
            json!({"error": "unknown_strategy", "message": "no such", "strategies": ["balanced"]}),
            "the proxy host does not serve that strategy",
        ),
        (
            400,
            json!({"error": "invalid_request", "message": "bad"}),
            "the hub refused the request",
        ),
        (
            503,
            json!({"error": "holder_unreachable", "message": "no proxy"}),
            "no proxy is serving this session",
        ),
        (
            504,
            json!({"error": "holder_timeout", "message": "slow"}),
            "the proxy did not answer in time",
        ),
    ];
    for (index, (status, body, words)) in refusals.into_iter().enumerate() {
        let activity = index % 2 == 1;
        let case_name = format!("{status} {words}");
        let (hub, _stub, mut session) = case(activity, warm_reply(), false).await;
        hub.answer_switch(status, body);
        let width = MAX_WIDTH;
        open_popup(&mut session, width).await;
        press_button(&mut session, width).await;
        let mut agent = Vec::new();
        type_text(&mut session, "backup", &mut agent);
        press(&mut session, key(KeyCode::Enter), &mut agent);
        assert!(
            hub.switches().is_empty(),
            "{case_name}: nothing before Confirm"
        );
        press(&mut session, key(KeyCode::Enter), &mut agent);
        let sent = requests_until(&mut session, &hub, width, 1).await;
        assert_eq!(
            sent,
            vec![json!({"target_account": "backup"})],
            "{case_name}"
        );
        let buffer = draw_until(&mut session, width, "the refusal", |session, buffer| {
            body_lines(session, buffer)
                .get(1)
                .is_some_and(|line| line.starts_with("Not switched"))
        })
        .await;
        assert_account_popup(&session, &buffer);
        let lines = body_lines(&session, &buffer);
        assert_eq!(
            lines[..4],
            [
                "[ Switch Account ]".to_string(),
                format!("Not switched: {words}"),
                "The session stays on its account".to_string(),
                "work-api".to_string(),
            ],
            "{case_name}"
        );
        // The rows below are the account's, unchanged.
        assert_eq!(lines[4..], popup_rows(None)[2..], "{case_name}");
        assert!(!session.account_switch_open(), "{case_name}");
        assert_eq!(
            hub.switches().len(),
            1,
            "{case_name}: one request, no retry"
        );
    }
}

/// A session launched with a named account (`pinned`) shows the button
/// disabled with its reason, and neither a click nor `Enter` opens the picker.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pinned_session_shows_the_button_disabled_with_its_reason() {
    for width in [80u16, 120] {
        for activity in [false, true] {
            let (hub, addr) = start_hub().await;
            hub.pin();
            let stub = StubBreakdown::new(warm_reply(), false);
            let mut session = session_on(addr, &stub, activity).await;
            let mut agent = Vec::new();
            let row = row_text(&draw(&mut session, width), HEIGHT - 1);
            let column = column_of(&row, "\u{27f3} 1h40m").expect("the segment");
            click(&mut session, column + 2, HEIGHT - 1, &mut agent);
            let buffer = draw_until(
                &mut session,
                width,
                "the pinned popup",
                |session, buffer| {
                    session.status_popup().and_then(|popup| popup.layout()).is_some()
                        && body_lines(session, buffer)
                            .iter()
                            .any(|line| line.contains("named account"))
                },
            )
            .await;
            assert_account_popup(&session, &buffer);
            assert_eq!(
                body_lines(&session, &buffer),
                popup_rows(Some("pinned")),
                "pinned at {width}, activity={activity}"
            );
            assert!(
                hub.picker_queries.lock().unwrap().iter().any(|q| q.contains(SESSION)),
                "the pinned flag came from the picker's answer for the session"
            );
            // Enter and a click on the disabled button open nothing.
            press(&mut session, key(KeyCode::Enter), &mut agent);
            assert!(
                !session.account_switch_open(),
                "Enter on the disabled button"
            );
            let layout = session.status_popup().and_then(|p| p.layout()).expect("layout");
            let body = layout.body.expect("a body");
            click(&mut session, body.x + 2, body.y, &mut agent);
            assert!(
                !session.account_switch_open(),
                "a click on the disabled button"
            );
            assert!(session.account_popup_open(), "the popup stays open");
            let buffer = draw(&mut session, width);
            assert!(dialog(&buffer).is_none(), "no picker is drawn");
            assert!(hub.switches().is_empty());
            assert!(agent.is_empty());
        }
    }
}

/// While the picker is open it takes every key and every click: a click
/// outside it does nothing (the popup does not close), and a paste is dropped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_picker_takes_every_key_and_click_while_it_is_open() {
    let (hub, _stub, mut session) = case(false, warm_reply(), false).await;
    let width = MAX_WIDTH;
    open_popup(&mut session, width).await;
    press_button(&mut session, width).await;
    let mut agent = Vec::new();
    // The leader opens no leader mode; a letter filters the list.
    press(
        &mut session,
        KeyEvent::new(KeyCode::Char('6'), KeyModifiers::CONTROL),
        &mut agent,
    );
    assert!(!session.leader_pending());
    type_text(&mut session, "x", &mut agent);
    assert_eq!(
        session.account_switch().expect("a flow").picker().filter(),
        "x"
    );
    assert!(
        session.handle_live_paste("pasted text"),
        "a paste is dropped"
    );
    assert_eq!(
        session.account_switch().expect("a flow").picker().filter(),
        "x"
    );
    // A click outside the dialog and the popup does nothing.
    click(&mut session, 0, 0, &mut agent);
    assert!(session.account_switch_open() && session.account_popup_open());
    assert!(agent.is_empty(), "nothing reached the agent: {agent:?}");
    assert!(hub.switches().is_empty());
}

/// The native post-record viewer of a session that is still live is the same
/// `SwitchableSession` without the leader: its template names the runway, a
/// click on it opens the popup, and the button, the picker, the confirmation
/// and the request are the live recorder's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_post_record_viewer_of_a_live_session_has_the_button_too() {
    let (hub, addr) = start_hub().await;
    let stub = StubBreakdown::new(warm_reply(), false);
    let settings = Settings {
        status_bar_layout: StatusBarLayout {
            template_post_record: Some("{runway} {spacer} {context}".to_string()),
            ..StatusBarLayout::default()
        },
        status_bar_gutter: Some(GutterSetting::Fixed(Gutter::both(2))),
        ..Settings::default()
    };
    let activity = AgentSessionViewModel::new(
        "account-switch-picker",
        Vec::new(),
        20,
        settings.clone(),
        None,
        Theme::default(),
    );
    let config = TerminalConfig {
        alternate_screen: false,
        mouse_capture: false,
        bracketed_paste: true,
        ..TerminalConfig::minimal()
    };
    let native = make_native(&settings, SessionViewerMode::SessionReview);
    let mut session = SwitchableSession::new(
        ActiveUi::Native,
        native,
        activity,
        config.clone(),
        config,
        settings,
        Theme::default(),
        true,
    );
    session.activity_mut().session_usage_mut().pin_now_ms(Some(NOW_MS));
    session.feed_contract_session_event(usage_event(NOW_MS - 20 * 60_000));
    let client = ah_rest_client::RestClient::from_url(
        &format!("http://{addr}"),
        ah_rest_client::AuthConfig::default(),
    )
    .expect("client");
    session.set_account_source(RestAccountSource::new(client, SESSION));
    // The first poll is drawn within the poll interval (RA-M11): a test's
    // short interval puts it within moments.
    session
        .activity_mut()
        .session_usage_mut()
        .account_mut()
        .set_poll_interval(Duration::from_millis(50));
    session.set_context_source(Arc::new(SharedStub(Arc::clone(&stub))));
    draw_until(
        &mut session,
        MAX_WIDTH,
        "the runway segment",
        |_, buffer| row_text(buffer, HEIGHT - 1).contains("\u{27f3} 1h40m"),
    )
    .await;
    let buffer = open_popup(&mut session, MAX_WIDTH).await;
    assert_account_popup(&session, &buffer);
    assert_eq!(body_lines(&session, &buffer), popup_rows(None));
    press_button(&mut session, MAX_WIDTH).await;
    let mut agent = Vec::new();
    type_text(&mut session, "Round", &mut agent);
    press(&mut session, key(KeyCode::Enter), &mut agent);
    dialog_until(&mut session, MAX_WIDTH, "the confirmation", |text| {
        text.iter().any(|line| line == "Switch to the account Round robin picks")
    })
    .await;
    assert!(hub.switches().is_empty(), "nothing before Confirm");
    press(&mut session, key(KeyCode::Enter), &mut agent);
    let sent = requests_until(&mut session, &hub, MAX_WIDTH, 1).await;
    assert_eq!(sent, vec![json!({"strategy": "round-robin"})]);
}

/// A granted popup the server sends this viewer (M9h, the `viewed` path,
/// `specs/Intents.md` § Where the layer runs) opens the popup it names on the
/// session the viewer shows.
#[tokio::test(flavor = "multi_thread")]
async fn a_viewer_intent_opens_the_popup_it_names() {
    let (_hub, addr) = start_hub().await;
    let stub = StubBreakdown::new(Reply::Answer(Box::new(breakdown(false, true))), false);
    let mut session = live_session(addr, &stub);
    session.apply_viewer_intent(ah_core::dashboard_wire::ViewerIntent::Popup {
        popup: ah_core::dashboard_wire::ViewerPopup::Cost,
    });
    assert_eq!(
        session.status_popup().expect("the cost popup is open").kind(),
        &StatusPopupKind::Cost
    );
}

/// M9e, delivery to a viewer: an account switch the daemon delivers to this
/// viewer opens Switch Account's confirmation with its account preselected
/// (`specs/Intents.md` § Delivery; `specs/Handling-AH-URL-Scheme.md` § Intent
/// delivery to session viewers), and nothing is sent before Confirm.
#[tokio::test(flavor = "multi_thread")]
async fn a_switch_account_intent_opens_the_confirmation_with_its_account_preselected() {
    let (hub, _stub, mut session) = case(false, warm_reply(), false).await;
    let width = MAX_WIDTH;
    session.apply_viewer_intent(ah_core::dashboard_wire::ViewerIntent::SwitchAccount {
        to: Some("backup".to_string()),
    });
    assert!(session.account_popup_open(), "the account popup opened");
    let confirmation = dialog_until(&mut session, width, "the confirmation", |text| {
        text.iter().any(|line| line == "Switch to backup")
    })
    .await;
    assert!(
        confirmation.text().iter().any(|line| line == "Switch to backup"),
        "{:?}",
        confirmation.text()
    );
    assert!(hub.switches().is_empty(), "nothing is sent before Confirm");
}

/// The negative of the case above: an account switch naming an account the
/// picker does not list opens the list, not a confirmation, and sends nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_switch_account_intent_naming_an_unknown_account_opens_the_list() {
    let (hub, _stub, mut session) = case(false, warm_reply(), false).await;
    let width = MAX_WIDTH;
    session.apply_viewer_intent(ah_core::dashboard_wire::ViewerIntent::SwitchAccount {
        to: Some("no-such-account".to_string()),
    });
    let list = dialog_until(&mut session, width, "the list", |text| {
        text.iter().any(|line| line.contains("backup"))
    })
    .await;
    assert!(
        !list.text().iter().any(|line| line.starts_with("Switch to")),
        "no confirmation for an account the picker does not list: {:?}",
        list.text()
    );
    assert!(hub.switches().is_empty(), "nothing is sent");
}
