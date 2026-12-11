// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The status row's runway segment and the account popup
//! (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ7, § Account popup, § Leader
//! mode, § Click targets and mouse; `specs/Account-Limits-Dashboard.md`
//! AL-AREQ13; `specs/ah-agent-record.md` §6.0.5 LRK-AREQ2, the `a` follower).
//!
//! Layer: the real `SwitchableSession` the live recorder builds
//! (`SwitchableSession::for_live_recording`), driven through its real key and
//! mouse routers and drawn on ratatui's `TestBackend`, reading the account
//! data through the production source (`RestAccountSource`, the real
//! `RestClient`) over real HTTP from a hub on a loopback port.
//!
//! # Stand-ins, and why
//!
//! - **The hub** is a small axum router that serves `GET
//!   /api/v1/account-limits` and `GET /api/v1/account-picker` from JSON
//!   written in this file. The real hub computes the runway it serves
//!   (`crates/ah-account-limits/src/runway.rs`, with its own unit tests and
//!   `e2e_al_areq13_the_list_carries_the_fleets_runway`); what is under test
//!   here is that the viewer renders *what is served* and computes nothing,
//!   which needs served values chosen by the test, known in advance, in every
//!   state of the runway (binding, idle, limited, none). The router records
//!   every request it answers, so the tests read what the viewer asked from
//!   outside the code under test.
//! - **The terminal** is a `TestBackend` instead of a TTY, and **the terminal
//!   mode switch** is `NoSwitch` (the live recorder never changes modes).
//! - **The clock** is pinned (`SessionUsage::pin_now_ms`) so the countdown does
//!   not move between frames; the served times are written relative to it.
//!
//! The session's usage records are the wire records the recorder feeds
//! (`SessionLlmUsageEvent`, source `remote-proxy`, the serving account named),
//! so the session's account is found the way the live view finds it.
//!
//! # Vacuity guards
//!
//! Every row asserted is worked out in this file from the served fixture and
//! the spec's layout rules (gutter, `•` separators, docked widgets, the
//! narrowing order), never read back from the code under test; every popup
//! case asserts the title `Account` in the frame it reads, and the hub's
//! request log (a vacuous run, where nothing was asked, has no rows). The
//! negative controls recorded in the milestone mutate the viewer (the
//! binding window, the anchor, the follower's place) and fail these tests.
//!
//! # Forced changes to existing tests
//!
//! `src/live_keys.rs`'s unit tests and the `f10_closes_the_session...` test in
//! `src/record.rs` build `LiveCommandAvailability`, which gained the
//! `account_popup` field; they set it and assert no other thing differently.
//!
//! M7b gave the popup the Switch Account button as its first row, so this
//! file's expectations of the popup's rows carry that row and nothing else
//! changed: `binding_popup_rows` and the four-row expectation of the leader
//! test start with `[ Switch Account ]`; the popup's height is 15 rows plus
//! the border (was 14); the scroll test's last window starts at row 6 (was
//! 5: one row more to scroll past); the failed-refresh test reads the
//! account's name from the second row.

#![cfg(unix)]

use std::cell::RefCell;
use std::io::{self, Write as _};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_recorder::TerminalState;
use ah_rest_api_contract::{SessionEvent, SessionLlmUsageEvent, TokenUsage};
use ah_tui::live_mouse::{AgentMouseEncoding, AgentMouseMode, AgentMouseTracking};
use ah_tui::settings::Settings;
use ah_tui::switchable::{
    ActiveUi, LiveKeyOutcome, LiveMouseOutcome, SwitchableSession, TerminalModeSwitch,
};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view::status_bar::{Gutter, GutterSetting, StatusBarLayout};
use ah_tui::view::status_popup::{MORE_ABOVE_MARKER, MORE_BELOW_MARKER, StatusPopupKind};
use ah_tui::view_model::account_popup::RestAccountSource;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use axum::extract::{RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use serde_json::{Value, json};
use tokio::net::TcpListener;

// ---------------------------------------------------------------------------
// Logging (AGENTS.md "Test writing guidelines")
// ---------------------------------------------------------------------------

/// A per-test log file; on a panic its path and size are printed.
struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah_tui_test_logs");
        std::fs::create_dir_all(&dir).expect("create log dir");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create log");
        Self { file, path }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let _ = self.file.flush();
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(io::stderr(), "log: {} ({size} bytes)", self.path.display());
        }
    }
}

// ---------------------------------------------------------------------------
// The hub
// ---------------------------------------------------------------------------

/// A fixed "now": 2026-11-10 12:00:00 UTC. Every served time is relative to it.
const NOW_MS: u64 = 1_794_312_000_000;
const MINUTE_MS: i64 = 60_000;

/// The session the viewer asks the alternates for.
const SESSION: &str = "ses-account-popup";

/// The hub the viewer reads: what it serves and what it was asked.
#[derive(Default)]
struct Hub {
    limits: Mutex<Value>,
    picker: Mutex<Value>,
    /// How many `GET /api/v1/account-limits` it answered.
    limit_gets: AtomicUsize,
    /// The query of every `GET /api/v1/account-picker` it answered.
    picker_queries: Mutex<Vec<String>>,
    /// Answer `503` to everything.
    down: AtomicBool,
}

impl Hub {
    fn serve_limits(&self, accounts: Vec<Value>) {
        *self.limits.lock().unwrap() = json!({ "now_ms": NOW_MS, "accounts": accounts });
    }

    fn serve_picker(&self, accounts: Vec<Value>) {
        *self.picker.lock().unwrap() = json!({
            "agent": "claude",
            "pinned": false,
            "strategies": [],
            "accounts": accounts,
        });
    }

    fn limit_gets(&self) -> usize {
        self.limit_gets.load(Ordering::SeqCst)
    }

    fn picker_queries(&self) -> Vec<String> {
        self.picker_queries.lock().unwrap().clone()
    }
}

async fn serve_limits(State(hub): State<Arc<Hub>>) -> Response {
    hub.limit_gets.fetch_add(1, Ordering::SeqCst);
    if hub.down.load(Ordering::SeqCst) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    Json(hub.limits.lock().unwrap().clone()).into_response()
}

async fn serve_picker(State(hub): State<Arc<Hub>>, RawQuery(query): RawQuery) -> Response {
    hub.picker_queries.lock().unwrap().push(query.unwrap_or_default());
    if hub.down.load(Ordering::SeqCst) {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    Json(hub.picker.lock().unwrap().clone()).into_response()
}

async fn start_hub() -> (Arc<Hub>, SocketAddr) {
    let hub = Arc::new(Hub::default());
    let app = Router::new()
        .route("/api/v1/account-limits", get(serve_limits))
        .route("/api/v1/account-picker", get(serve_picker))
        .with_state(Arc::clone(&hub));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("address");
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    (hub, addr)
}

// ---------------------------------------------------------------------------
// What the hub serves
// ---------------------------------------------------------------------------

/// One account-wide window as `GET /api/v1/account-limits` serves it, its
/// reset `reset_in_min` minutes after `NOW_MS`.
fn window(kind: &str, used: f64, reset_in_min: Option<i64>, status: &str) -> Value {
    json!({
        "window_kind": kind,
        "scope": "",
        "label": null,
        "used_percent": used,
        "used": null,
        "limit_value": null,
        "unit": null,
        "status": status,
        "reset_at_ms": reset_in_min.map(|minutes| NOW_MS as i64 + minutes * MINUTE_MS),
        "window_seconds": null,
        "observed_at_ms": NOW_MS,
        "freshness": "fresh",
        "source": "proxy_header",
        "source_detail": null,
        "device_id": "laptop",
    })
}

/// One window's served runway.
fn runway(state: &str, at_in_min: Option<i64>, rate: Option<f64>) -> Value {
    json!({
        "state": state,
        "at_ms": at_in_min.map(|minutes| NOW_MS as i64 + minutes * MINUTE_MS),
        "rate_pct_per_hour": rate,
    })
}

/// One account of the list, with the `runway` object when given.
fn account(name: &str, windows: Vec<Value>, runway: Option<Value>) -> Value {
    let mut account = json!({
        "account_id": format!("claude:{name}"),
        "agent": "claude",
        "name": name,
        "limit_provider": "anthropic",
        "plan_tier": "max_20x",
        "signed_in": "signed_in",
        "availability": {"state": "now", "available_at_ms": null, "reason": null, "stale": false},
        "windows": windows,
        "credentials": [],
        "collectors": [],
        "no_limit_source": false,
    });
    if let Some(runway) = runway {
        account["runway"] = runway;
    }
    account
}

/// The session's account in each state of the served runway.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Served {
    /// The 5-hour window exhausts in 100 minutes: `⟳ 1h40m`.
    Binding,
    /// The 5-hour window exhausts in 25 minutes: `⟳ 25m`, in the warning color.
    UnderThirty,
    /// No window exhausts before it resets: `⟳ resets 2h`.
    ResetFirst,
    /// The 5-hour window is limited until 70 minutes from now:
    /// `⟳ resets 1h10m`, in the error color.
    Limited,
    /// A hub that serves no runway, the 5-hour window resetting in 45
    /// minutes: `⟳ resets 45m`.
    RunwayAbsent,
    /// An account with no window: no segment.
    NoWindows,
}

impl Served {
    fn account(self, name: &str) -> Value {
        match self {
            Self::Binding => account(
                name,
                vec![
                    window("rolling_5h", 62.0, Some(160), "ok"),
                    window("weekly", 31.0, Some(4560), "ok"),
                ],
                Some(json!({
                    "rolling_5h": runway("exhausts_at", Some(100), Some(22.8)),
                    "weekly": runway("not_before_reset", None, Some(1.2)),
                    "binding": "rolling_5h",
                })),
            ),
            Self::UnderThirty => account(
                name,
                vec![
                    window("rolling_5h", 80.0, Some(160), "warning"),
                    window("weekly", 31.0, Some(4560), "ok"),
                ],
                Some(json!({
                    "rolling_5h": runway("exhausts_at", Some(25), Some(48.0)),
                    "weekly": runway("not_before_reset", None, Some(1.2)),
                    "binding": "rolling_5h",
                })),
            ),
            Self::ResetFirst => account(
                name,
                vec![
                    window("rolling_5h", 12.0, Some(120), "ok"),
                    window("weekly", 31.0, Some(4560), "ok"),
                ],
                Some(json!({
                    "rolling_5h": runway("not_before_reset", None, Some(2.0)),
                    "weekly": runway("idle", None, Some(0.0)),
                    "binding": null,
                })),
            ),
            Self::Limited => account(
                name,
                vec![
                    window("rolling_5h", 100.0, Some(70), "limited"),
                    window("weekly", 31.0, Some(4560), "ok"),
                ],
                Some(json!({
                    "rolling_5h": runway("limited", Some(70), Some(0.0)),
                    "weekly": runway("not_before_reset", None, Some(1.2)),
                    "binding": null,
                })),
            ),
            Self::RunwayAbsent => {
                account(name, vec![window("rolling_5h", 12.0, Some(45), "ok")], None)
            }
            Self::NoWindows => account(name, vec![], None),
        }
    }

    /// The segment the spec's rules give for it, worked out here.
    fn segment(self) -> Option<&'static str> {
        match self {
            Self::Binding => Some("\u{27f3} 1h40m"),
            Self::UnderThirty => Some("\u{27f3} 25m"),
            Self::ResetFirst => Some("\u{27f3} resets 2h"),
            Self::Limited => Some("\u{27f3} resets 1h10m"),
            Self::RunwayAbsent => Some("\u{27f3} resets 45m"),
            Self::NoWindows => None,
        }
    }
}

/// The accounts the picker serves for the session: its own (`current`), one it
/// could move to, one that is limited and one the policy denies.
fn picker_accounts() -> Vec<Value> {
    json!([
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
    ])
    .as_array()
    .expect("array")
    .clone()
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

/// The screen's height: the status row is the last row.
const HEIGHT: u16 = 12;
const TALL: u16 = 60;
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
        "status-row-account",
        None,
        &Theme::default(),
    );
    SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(TerminalState::new_with_scrollback(
            TALL, MAX_WIDTH, 1_000,
        ))),
        MAX_WIDTH,
        TALL,
        deps,
        mode,
        Theme::default(),
    )
}

/// The wire record of one tiny Anthropic request that `account` served: the
/// session's cost reads `$0.00` and its context `0%`, so the rows around the
/// runway are known without a price table in the test.
fn usage_event(id: &str, account: &str, completed: u64) -> SessionEvent {
    SessionEvent::LlmUsage(SessionLlmUsageEvent {
        request_id: id.as_bytes().to_vec(),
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
        account: Some(account.as_bytes().to_vec()),
        started_at_ms: completed - 2_000,
        completed_at_ms: completed,
        ..Default::default()
    })
}

/// A live recorder session with a fixed gutter of 2 at both ends (a Claude
/// Code session's), reading its account data from the hub at `addr` when
/// given, whose served account is `work-api`.
fn live_session(addr: Option<SocketAddr>, layout: StatusBarLayout) -> SwitchableSession {
    let settings = Settings {
        status_bar_layout: layout,
        status_bar_gutter: Some(GutterSetting::Fixed(Gutter::both(2))),
        ..Settings::default()
    };
    let activity = AgentSessionViewModel::new(
        "status-row-account",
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
    // Twenty minutes old, so the spending rate (the last 5 minutes at most)
    // reads `$0.00/h` and the rows around the runway are known.
    session.feed_contract_session_event(usage_event("req-1", "work-api", NOW_MS - 20 * 60_000));
    if let Some(addr) = addr {
        let client = ah_rest_client::RestClient::from_url(
            &format!("http://{addr}"),
            ah_rest_client::AuthConfig::default(),
        )
        .expect("client");
        session.set_account_source(RestAccountSource::new(client, SESSION));
        // The tests drive the clock themselves, so a poll is due again
        // after a few milliseconds.
        session
            .activity_mut()
            .session_usage_mut()
            .account_mut()
            .set_poll_interval(Duration::from_millis(50));
    }
    session
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// What crossterm reports for byte 0x1E (`Ctrl+^` / `Ctrl+6`), the leader.
fn leader() -> KeyEvent {
    KeyEvent::new(KeyCode::Char('6'), KeyModifiers::CONTROL)
}

/// A key through the live router; the bytes the agent's PTY would receive.
fn press(session: &mut SwitchableSession, key: KeyEvent, agent: &mut Vec<u8>) {
    if let LiveKeyOutcome::Forward(bytes) =
        session.handle_live_key(key, false, &mut NoSwitch).expect("key")
    {
        agent.extend_from_slice(&bytes);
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

fn draw(session: &mut SwitchableSession, width: u16, height: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    session.render(&mut terminal).expect("render");
    terminal.backend().buffer().clone()
}

fn row_text(buffer: &Buffer, y: u16) -> String {
    (0..buffer.area.width).map(|x| buffer[(x, y)].symbol()).collect()
}

fn cells(buffer: &Buffer, x: u16, y: u16, width: u16) -> String {
    (x..x + width).map(|x| buffer[(x, y)].symbol()).collect()
}

/// The status row of a `width` x `height` frame.
fn status_row(session: &mut SwitchableSession, width: u16, height: u16) -> String {
    row_text(&draw(session, width, height), height - 1)
}

/// Tick the viewer's clock and draw until the status row satisfies `done`
/// (the hub's answer arrives on a task of this runtime), or fail.
async fn row_until(
    session: &mut SwitchableSession,
    width: u16,
    height: u16,
    done: impl Fn(&str) -> bool,
) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        session.tick_account();
        let row = status_row(session, width, height);
        if done(&row) {
            return row;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the row never satisfied the case: {row:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The columns of the runway segment in `row`: its first column and width.
fn segment_cells(row: &str, text: &str) -> Option<(u16, u16)> {
    let chars: Vec<char> = row.chars().collect();
    let wanted: Vec<char> = text.chars().collect();
    chars
        .windows(wanted.len())
        .position(|window| window == wanted.as_slice())
        .map(|start| (start as u16, wanted.len() as u16))
}

/// The row a `width`-column screen shows for a left group, a right group and
/// a gutter of `gutter`: the groups' widgets already joined as the spec says
/// (`•` between, two spaces between docked ones), the spacer filling the rest.
/// Every width is counted in characters (each glyph used is one column wide).
fn row_of(width: usize, gutter: usize, left: &str, right: &str) -> String {
    let used = gutter + left.chars().count() + right.chars().count() + gutter;
    assert!(
        used + 2 <= width,
        "the spacer is at least two columns: {left:?} {right:?}"
    );
    format!(
        "{}{left}{}{right}{}",
        " ".repeat(gutter),
        " ".repeat(width - used),
        " ".repeat(gutter)
    )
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
    assert_eq!(
        popup.kind(),
        &StatusPopupKind::Account,
        "the account popup is open"
    );
    let rect = popup.layout().expect("drawn").rect;
    assert_eq!(
        cells(buffer, rect.x + 1, rect.y, 9),
        " Account ",
        "the popup's title is in its top border"
    );
}

/// The fixed layout of a case: a user template that names the runway (no
/// default template does since SVSB-AREQ17, the operator's decision of
/// 2026-12-02; the widget stays available to user templates), in the three
/// groups of the native live recorder's and the Agent Activity view's
/// previous defaults.
fn default_layout() -> StatusBarLayout {
    StatusBarLayout {
        template_native_live: Some(RUNWAY_TEMPLATE.to_string()),
        template_activity: Some(RUNWAY_ACTIVITY_TEMPLATE.to_string()),
        ..StatusBarLayout::default()
    }
}

/// The Agent Activity view's template before M16, which names `{runway}`.
///
/// Its `{leader}` keeps the caption's wording of before SVSB-AREQ20 as the
/// template's text, `then key`, which a user's template may write.
const RUNWAY_ACTIVITY_TEMPLATE: &str = "{inbox} {next} {new} {help} {spacer} {model} {cost} \
                                        {cost-rate} {runway} {context} {halts} {changes} \
                                        {shared} {spacer} {tools} {switch} {acp} {leader} then key";

/// The native live recorder's template before M16, which names `{runway}`,
/// with the caption's wording of before SVSB-AREQ20 as the leader's text.
const RUNWAY_TEMPLATE: &str = "{inbox} {next} {new} {help} {spacer} {model} {cost} {cost-rate} \
                               {runway} {context} {halts} {changes} {shared} {spacer} {tools} \
                               {switch} {leader} then key";

// ---------------------------------------------------------------------------
// The runway segment
// ---------------------------------------------------------------------------

/// The model the test session's usage ledger names (`claude-opus-5-5`), as
/// the `model` widget names it (assets/model-names.json).
const MODEL: &str = "Opus 5.5";

/// One state of the native live recorder's row: the left (global
/// shortcuts), centre (indicators) and right (contextual shortcuts) groups,
/// each widget written out.
struct RowState {
    left: Vec<&'static str>,
    centre: Vec<String>,
    right: Vec<&'static str>,
}

/// The states of the native live recorder's row in [`RUNWAY_TEMPLATE`]
/// (`{inbox} {next} {new} {help} {spacer} {model} {cost} {cost-rate}
/// {runway} {context} {halts} {changes} {shared} {spacer} {tools} {switch}
/// {leader}`; the inbox, shared and tools widgets have no source), widest
/// first, as § "When the row is too narrow" narrows it (SVSB-AREQ15, the
/// default priorities): the leader caption, the halts and changes labels
/// shorten (steps 1 to 4); then New conversation (20) and All shortcuts (40)
/// drop, the caption with the last leader command; then the indicators: the
/// spending rate (50), the runway (55), the changes, the halts, the model,
/// the cost. The live row has no switch (SVSB-AREQ4), so steps 2 and
/// 6 change nothing.
fn native_row_states(runway: Option<&str>) -> Vec<RowState> {
    let mut states = Vec::new();
    let (mut new, mut help, mut rate, mut model, mut cost) = (true, true, true, true, true);
    let mut caption = "Ctrl+6 then key";
    let mut halts = Some("0 halts prevented");
    let mut changes = Some("0 changes recorded \u{b7} 0 MB");
    let mut runway = runway.map(str::to_string);
    for step in 0..=13 {
        match step {
            0 => {}
            1 => caption = "Ctrl+6 \u{2026}",
            2 => {}
            3 => {
                halts = Some("0 halts");
                changes = Some("0 changes \u{b7} 0 MB");
            }
            4 => changes = Some("0 changes"),
            5 => new = false,
            6 => {}
            7 => help = false,
            8 => rate = false,
            9 => runway = None,
            10 => changes = None,
            11 => halts = None,
            12 => model = false,
            _ => cost = false,
        }
        let mut left = Vec::new();
        if new {
            left.push("n New conversation");
        }
        if help {
            left.push("? All shortcuts");
        }
        let mut centre: Vec<String> = Vec::new();
        if model {
            centre.push(MODEL.to_string());
        }
        if cost {
            centre.push("$0.00".to_string());
        }
        if rate {
            centre.push("$0.00/h".to_string());
        }
        centre.extend(runway.clone());
        centre.push("0% ctx".to_string());
        centre.extend(halts.map(str::to_string));
        centre.extend(changes.map(str::to_string));
        let mut right: Vec<&'static str> = Vec::new();
        // The caption is shown while a leader command is (both are).
        if new || help {
            right.push(caption);
        }
        states.push(RowState {
            left,
            centre,
            right,
        });
    }
    states
}

/// The row `state` draws in `width` columns with the gutter of 2 (§ Layout,
/// SVSB-AREQ14): the left group, the centre group centred in the free room,
/// the right group right-aligned; `None` when it does not fit (each spacer
/// is at least two columns).
fn row_in_state(width: usize, state: &RowState) -> Option<String> {
    let left = state.left.join(" \u{2022} ");
    let centre = state.centre.join(" \u{2022} ");
    let right = state.right.join("  ");
    let groups = [&left, &centre, &right].iter().filter(|g| !g.is_empty()).count();
    let count = |text: &str| text.chars().count();
    let used = 2 + count(&left) + count(&centre) + count(&right) + 2;
    if used + 2 * groups.saturating_sub(1) > width {
        return None;
    }
    let free = width - used;
    let before = free / 2;
    Some(format!(
        "  {left}{}{centre}{}{right}  ",
        " ".repeat(before),
        " ".repeat(free - before)
    ))
}

/// The native live recorder's row at `width` columns: the widest state of
/// [`native_row_states`] that fits. Every figure the row names is a literal
/// here.
fn native_row(width: usize, runway: Option<&str>) -> String {
    native_row_states(runway)
        .iter()
        .find_map(|state| row_in_state(width, state))
        .unwrap_or_else(|| panic!("no state of the row fits {width} columns with {runway:?}"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_runway_segment_renders_what_the_hub_serves_at_80_and_120_columns() {
    let mut log = TestLog::new("the_runway_segment_renders_what_the_hub_serves");
    let served = [
        Served::Binding,
        Served::UnderThirty,
        Served::ResetFirst,
        Served::Limited,
        Served::RunwayAbsent,
        Served::NoWindows,
    ];
    for served in served {
        let (hub, addr) = start_hub().await;
        hub.serve_limits(vec![
            served.account("work-api"),
            Served::Binding.account("other"),
        ]);
        hub.serve_picker(picker_accounts());
        let mut session = live_session(Some(addr), default_layout());
        // The hub is asked and its answer is read before any row is judged:
        // a row without a runway must be the answer's, not the wait for it.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        while hub.limit_gets() == 0 {
            session.tick_account();
            assert!(
                tokio::time::Instant::now() < deadline,
                "{served:?}: the hub was never asked"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if let Some(text) = served.segment() {
            row_until(&mut session, 120, HEIGHT, |row| row.contains(text)).await;
        } else {
            tokio::time::sleep(Duration::from_millis(300)).await;
            session.tick_account();
        }
        for width in [120u16, 80] {
            let expected = native_row(usize::from(width), served.segment());
            let row = status_row(&mut session, width, HEIGHT);
            log.line(format!("{served:?} at {width}: {row:?}"));
            assert_eq!(row, expected, "{served:?} at {width} columns");
            // A row with the runway has the glyph, one without it has none.
            assert_eq!(
                row.contains('\u{27f3}'),
                served.segment().is_some(),
                "{served:?}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_segment_is_in_the_text_the_warning_and_the_error_colors() {
    let theme = Theme::default();
    let cases = [
        (Served::Binding, theme.text),
        (Served::UnderThirty, theme.warning),
        (Served::Limited, theme.error),
        (Served::ResetFirst, theme.text),
    ];
    for (served, color) in cases {
        let (hub, addr) = start_hub().await;
        hub.serve_limits(vec![served.account("work-api")]);
        hub.serve_picker(picker_accounts());
        let mut session = live_session(Some(addr), default_layout());
        let text = served.segment().expect("a segment");
        row_until(&mut session, 120, HEIGHT, |row| row.contains(text)).await;
        let buffer = draw(&mut session, 120, HEIGHT);
        let row = row_text(&buffer, HEIGHT - 1);
        let (column, width) = segment_cells(&row, text).expect("the segment");
        for x in column..column + width {
            assert_eq!(
                buffer[(x, HEIGHT - 1)].fg,
                color,
                "{served:?}: cell {x} of {text:?}"
            );
        }
        // The neighbouring spending rate is in the text color whatever the
        // runway's: the color is the segment's own.
        let (rate, rate_width) = segment_cells(&row, "$0.00/h").expect("the spending rate");
        for x in rate..rate + rate_width {
            assert_eq!(
                buffer[(x, HEIGHT - 1)].fg,
                theme.text,
                "{served:?}: the rate's cell {x}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_row_drops_the_runway_in_its_place_in_the_narrowing_order() {
    let (hub, addr) = start_hub().await;
    hub.serve_limits(vec![Served::Binding.account("work-api")]);
    hub.serve_picker(picker_accounts());
    let mut session = live_session(Some(addr), default_layout());
    row_until(&mut session, 120, HEIGHT, |row| {
        row.contains("\u{27f3} 1h40m")
    })
    .await;

    // From 120 columns down, every row is the widest state that fits
    // (§ "When the row is too narrow", SVSB-AREQ14): the shortcuts first,
    // then the spending rate, then the runway, then the changes.
    let runway = "\u{27f3} 1h40m";
    let mut runway_without_rate = false;
    let mut changes_without_runway = false;
    for width in (30..=120usize).rev() {
        let row = status_row(&mut session, width as u16, HEIGHT);
        assert_eq!(row, native_row(width, Some(runway)), "{width} columns");
        runway_without_rate |= row.contains(runway) && !row.contains("$0.00/h");
        changes_without_runway |= row.contains("0 changes") && !row.contains(runway);
        if row.contains(runway) {
            assert!(
                !row.contains("All shortcuts") || row.contains("$0.00/h"),
                "the shortcuts drop before the indicators: {row:?}"
            );
        }
    }
    assert!(
        runway_without_rate,
        "the spending rate drops before the runway"
    );
    assert!(
        changes_without_runway,
        "the runway drops before the changes"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relay_notice_narrows_the_row_at_80_columns_and_drops_the_runway() {
    let (hub, addr) = start_hub().await;
    hub.serve_limits(vec![Served::Binding.account("work-api")]);
    hub.serve_picker(picker_accounts());
    let mut session = live_session(Some(addr), default_layout());
    row_until(&mut session, 80, HEIGHT, |row| {
        row.contains("\u{27f3} 1h40m")
    })
    .await;
    // The relay notice takes the left edge (`⚠ <notice>`, after the gutter of
    // 2) and the row is laid out in the rest, where the shortcuts, the
    // spending rate and the runway do not fit: they are dropped, the cost and
    // `N% ctx` stay.
    let notice = "relay degraded: 120 chunks held";
    session.native_mut().relay_notice = Some(notice.to_string());
    let row = status_row(&mut session, 80, HEIGHT);
    let notice_part = format!("  \u{26a0} {notice}");
    assert!(row.starts_with(&notice_part), "{row:?}");
    let rest: String = row.chars().skip(notice_part.chars().count()).collect();
    assert!(rest.contains("$0.00 \u{2022} 0% ctx"), "{row:?}");
    assert!(
        !row.contains("$0.00/h"),
        "the spending rate is dropped: {row:?}"
    );
    assert!(!row.contains('\u{27f3}'), "the runway is dropped: {row:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_hub_means_no_runway_no_follower_and_no_popup() {
    let mut session = live_session(None, default_layout());
    let mut agent = Vec::new();
    let row = status_row(&mut session, 120, HEIGHT);
    assert_eq!(row, native_row(120, None));
    // The leader-mode row lists no `a Account`.
    press(&mut session, leader(), &mut agent);
    let leader_row = status_row(&mut session, 120, HEIGHT);
    assert!(
        leader_row.contains("c Context   $ Cost   F10 Close session"),
        "{leader_row:?}"
    );
    assert!(!leader_row.contains("Account"), "{leader_row:?}");
    // `a` after the leader opens nothing and the palette lists no entry.
    press(&mut session, key(KeyCode::Char('a')), &mut agent);
    assert!(session.status_popup().is_none());
    assert!(!session.account_popup_open());
    press(&mut session, leader(), &mut agent);
    press(&mut session, key(KeyCode::Char('h')), &mut agent);
    for c in "account".chars() {
        press(&mut session, key(KeyCode::Char(c)), &mut agent);
    }
    let buffer = draw(&mut session, 120, HEIGHT);
    let palette = (0..HEIGHT).map(|y| row_text(&buffer, y)).collect::<Vec<_>>().join("\n");
    assert!(!palette.contains("Show the session's account"), "{palette}");
    assert!(agent.is_empty(), "nothing reached the agent: {agent:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hub_that_does_not_answer_shows_no_segment_and_the_popup_says_so() {
    let (hub, addr) = start_hub().await;
    hub.down.store(true, Ordering::SeqCst);
    let mut session = live_session(Some(addr), default_layout());
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while hub.limit_gets() == 0 {
        session.tick_account();
        assert!(
            tokio::time::Instant::now() < deadline,
            "the hub was never asked"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(status_row(&mut session, 120, HEIGHT), native_row(120, None));
    let mut agent = Vec::new();
    press(&mut session, leader(), &mut agent);
    press(&mut session, key(KeyCode::Char('a')), &mut agent);
    let buffer = row_until_popup(&mut session, |lines| {
        lines.iter().any(|line| line.contains("the hub answered HTTP 503"))
    })
    .await;
    assert_account_popup(&session, &buffer);
    assert_eq!(
        body_lines(&session, &buffer),
        vec![
            "work-api".to_string(),
            "the hub answered HTTP 503".to_string()
        ]
    );
}

/// Draw the popup until its rows satisfy `done`.
async fn row_until_popup(
    session: &mut SwitchableSession,
    done: impl Fn(&[String]) -> bool,
) -> Buffer {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        session.tick_account();
        let buffer = draw(session, 120, TALL);
        if session.status_popup().and_then(|p| p.layout()).is_some() {
            let lines = body_lines(session, &buffer);
            if done(&lines) {
                return buffer;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the popup never showed the answer"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

// ---------------------------------------------------------------------------
// The popup
// ---------------------------------------------------------------------------

/// The popup's rows for the `Served::Binding` account with the picker's
/// accounts: the active account, its plan as the picker words it, each window
/// with utilization, reset, burn rate and runway, and the one alternate that
/// can be chosen (`backup`): the limited and the policy-denied accounts are
/// not alternates, and the session's own is not its own alternate.
fn binding_popup_rows() -> Vec<String> {
    vec![
        // The Switch Account button is the first row (M7b).
        "[ Switch Account ]".to_string(),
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
        figure(
            "backup \u{b7} Claude Pro",
            "64% left (5h) \u{b7} resets in 1h 5m",
        ),
    ]
}

/// A served hub with the `Binding` account and the picker's accounts, and a
/// session reading it once its segment is drawn.
async fn session_with_segment(layout: StatusBarLayout) -> (Arc<Hub>, SwitchableSession) {
    let (hub, addr) = start_hub().await;
    hub.serve_limits(vec![
        Served::Binding.account("work-api"),
        Served::Binding.account("backup"),
    ]);
    hub.serve_picker(picker_accounts());
    let mut session = live_session(Some(addr), layout);
    row_until(&mut session, 120, TALL, |row| {
        row.contains("\u{27f3} 1h40m")
    })
    .await;
    (hub, session)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_click_on_the_segment_opens_the_popup_above_it_with_the_served_rows() {
    let mut log = TestLog::new("a_click_on_the_segment_opens_the_popup");
    for activity in [false, true] {
        let (hub, mut session) = session_with_segment(default_layout()).await;
        if activity {
            session.set_active(ActiveUi::Activity, &mut NoSwitch).expect("switch");
        }
        let mut agent = Vec::new();
        // A screen tall enough for the whole content.
        let row = status_row(&mut session, 120, TALL);
        let (column, width) = segment_cells(&row, "\u{27f3} 1h40m").expect("the segment");
        log.line(format!(
            "activity={activity}: segment at {column}+{width} in {row:?}"
        ));
        click(&mut session, column + 2, TALL - 1, &mut agent);
        assert!(session.account_popup_open(), "activity={activity}");
        // Opening asked the hub: the limits again, the alternates for the
        // session of the account's agent.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        let buffer = loop {
            let buffer = draw(&mut session, 120, TALL);
            let ready = body_lines(&session, &buffer).iter().any(|l| l.contains("backup"));
            if ready || tokio::time::Instant::now() > deadline {
                break buffer;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_account_popup(&session, &buffer);
        let layout = session.status_popup().and_then(|p| p.layout()).expect("layout");
        // Placement (§ The shared status-row popup): its left edge at the
        // segment's, its bottom border on the row above the status row.
        // The segment is in the centred indicators (SVSB-AREQ14); when the
        // popup's right edge (64 columns on) would leave the screen, it
        // moves left to stay on it.
        assert_eq!(
            layout.rect.x,
            column.min(120 - 64),
            "activity={activity}: left edge at the segment's, clamped to the screen"
        );
        assert_eq!(layout.rect.width, 64);
        assert_eq!(
            layout.rect.y + layout.rect.height,
            TALL - 1,
            "above the status row"
        );
        assert_eq!(layout.rect.height, 15 + 2, "its 15 rows and the border");
        assert_eq!(
            body_lines(&session, &buffer),
            binding_popup_rows(),
            "activity={activity}"
        );
        assert_eq!(
            hub.picker_queries().last().map(String::as_str),
            Some(format!("agent=claude&sessionId={SESSION}").as_str()),
            "the alternates of the account's agent for the session"
        );
        assert!(
            hub.limit_gets() >= 2,
            "the limits were asked again on opening"
        );
        assert!(
            agent.is_empty(),
            "nothing reached the agent while the popup is open"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_popup_aligns_its_left_edge_with_the_segment_and_sits_on_the_row_above() {
    // The runway first in the row, after the gutter (2 in the native view, 1
    // in the Agent Activity view): nothing to clamp, so the popup's left edge
    // is the segment's, and its bottom border is on the row above the status
    // row.
    let template = "{runway} {spacer} {context}".to_string();
    let layout = StatusBarLayout {
        template_native_live: Some(template.clone()),
        template_activity: Some(template),
        ..StatusBarLayout::default()
    };
    for (activity, gutter) in [(false, 2u16), (true, 1u16)] {
        let (_hub, mut session) = session_with_segment(layout.clone()).await;
        if activity {
            session.set_active(ActiveUi::Activity, &mut NoSwitch).expect("switch");
        }
        let mut agent = Vec::new();
        let row = status_row(&mut session, 120, TALL);
        assert!(
            row.starts_with(&format!(
                "{}\u{27f3} 1h40m ",
                " ".repeat(usize::from(gutter))
            )),
            "{row:?}"
        );
        click(&mut session, gutter, TALL - 1, &mut agent);
        let buffer = row_until_popup(&mut session, |lines| {
            lines.iter().any(|l| l.contains("backup"))
        })
        .await;
        assert_account_popup(&session, &buffer);
        let rect = session.status_popup().and_then(|p| p.layout()).expect("layout").rect;
        assert_eq!(
            rect.x, gutter,
            "activity={activity}: the segment's left edge"
        );
        assert_eq!(
            rect.y + rect.height,
            TALL - 1,
            "activity={activity}: above the status row"
        );
        // The popup's border cells are the accent color the shared popup draws.
        assert_eq!(buffer[(rect.x, rect.y)].fg, Theme::default().accent);
        assert!(agent.is_empty());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_follower_and_the_palette_open_the_popup_in_both_views() {
    for activity in [false, true] {
        for route in ["follower", "palette"] {
            let (_hub, mut session) = session_with_segment(default_layout()).await;
            if activity {
                session.set_active(ActiveUi::Activity, &mut NoSwitch).expect("switch");
            }
            let mut agent = Vec::new();
            press(&mut session, leader(), &mut agent);
            assert!(session.leader_pending());
            if route == "follower" {
                press(&mut session, key(KeyCode::Char('a')), &mut agent);
            } else {
                press(&mut session, key(KeyCode::Char('h')), &mut agent);
                for c in "session's account".chars() {
                    press(&mut session, key(KeyCode::Char(c)), &mut agent);
                }
                press(&mut session, key(KeyCode::Enter), &mut agent);
            }
            let case = format!("activity={activity} via the {route}");
            assert!(!session.leader_pending(), "{case}: leader mode ended");
            assert!(session.account_popup_open(), "{case}");
            assert!(
                agent.is_empty(),
                "{case}: nothing reached the agent: {agent:?}"
            );
            let buffer = row_until_popup(&mut session, |lines| {
                lines.iter().any(|l| l.contains("backup"))
            })
            .await;
            assert_account_popup(&session, &buffer);
            assert_eq!(
                body_lines(&session, &buffer),
                binding_popup_rows(),
                "{case}"
            );
            // The segment is drawn, so the popup is anchored to it, as when a
            // click opened it.
            let row = row_text(&buffer, TALL - 1);
            let (column, _) = segment_cells(&row, "\u{27f3} 1h40m").expect("the segment");
            let rect = session.status_popup().and_then(|p| p.layout()).expect("layout").rect;
            assert_eq!(
                rect.x,
                column.min(120 - 64),
                "{case}: anchored to the segment, clamped"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_popup_whose_segment_is_not_drawn_opens_at_the_rows_right_end() {
    let (hub, addr) = start_hub().await;
    // No window of the account has a reset ahead: no segment, yet the hub
    // serves the account, so the popup is offered.
    hub.serve_limits(vec![Served::NoWindows.account("work-api")]);
    hub.serve_picker(picker_accounts());
    let mut session = live_session(Some(addr), default_layout());
    let mut agent = Vec::new();
    // The popup is offered with a source: the leader-mode row lists it.
    press(&mut session, leader(), &mut agent);
    let leader_row = status_row(&mut session, 120, TALL);
    assert!(
        leader_row.contains("$ Cost   a Account   F10 Close session"),
        "{leader_row:?}"
    );
    press(&mut session, key(KeyCode::Char('a')), &mut agent);
    let buffer = row_until_popup(&mut session, |lines| {
        lines.iter().any(|l| l.contains("Alternates"))
            && !lines.iter().any(|l| l.contains("checking"))
    })
    .await;
    assert_account_popup(&session, &buffer);
    let rect = session.status_popup().and_then(|p| p.layout()).expect("layout").rect;
    assert_eq!(rect.x, 120 - 64, "the row's right end");
    assert_eq!(
        body_lines(&session, &buffer),
        vec![
            "[ Switch Account ]".to_string(),
            "work-api".to_string(),
            figure("Plan", "Claude Max 20x"),
            "Alternates".to_string(),
            figure(
                "backup \u{b7} Claude Pro",
                "64% left (5h) \u{b7} resets in 1h 5m"
            ),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_popup_scrolls_closes_and_takes_every_key() {
    let (_hub, mut session) = session_with_segment(default_layout()).await;
    let mut agent = Vec::new();
    // A 12-row screen shows 9 of the 15 content rows (11 rows above the
    // status row, less the two borders).
    let row = status_row(&mut session, 120, HEIGHT);
    let (column, _) = segment_cells(&row, "\u{27f3} 1h40m").expect("the segment");
    click(&mut session, column, HEIGHT - 1, &mut agent);
    let buffer = {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let buffer = draw(&mut session, 120, HEIGHT);
            // The plan reads as the picker words it once the alternates came.
            if body_lines(&session, &buffer).iter().any(|l| l.contains("Claude Max 20x")) {
                break buffer;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the popup never drew"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    assert_account_popup(&session, &buffer);
    let rect = session.status_popup().and_then(|p| p.layout()).expect("layout").rect;
    let marks = |buffer: &Buffer| {
        (
            buffer[(rect.x + rect.width - 2, rect.y)].symbol() == MORE_ABOVE_MARKER,
            buffer[(rect.x + rect.width - 2, rect.y + rect.height - 1)].symbol()
                == MORE_BELOW_MARKER,
        )
    };
    let all = binding_popup_rows();
    assert_eq!(body_lines(&session, &buffer), all[..9].to_vec());
    assert_eq!(
        marks(&buffer),
        (false, true),
        "↓ only: rows are hidden below"
    );
    // Down scrolls a row, End shows the last, Home the first, PgDn a page.
    press(&mut session, key(KeyCode::Down), &mut agent);
    let buffer = draw(&mut session, 120, HEIGHT);
    assert_eq!(body_lines(&session, &buffer), all[1..10].to_vec());
    assert_eq!(marks(&buffer), (true, true));
    press(&mut session, key(KeyCode::End), &mut agent);
    let buffer = draw(&mut session, 120, HEIGHT);
    assert_eq!(body_lines(&session, &buffer), all[6..].to_vec());
    assert_eq!(
        marks(&buffer),
        (true, false),
        "↑ only: the last row is in view"
    );
    press(&mut session, key(KeyCode::Home), &mut agent);
    let buffer = draw(&mut session, 120, HEIGHT);
    assert_eq!(body_lines(&session, &buffer), all[..9].to_vec());
    press(&mut session, key(KeyCode::PageDown), &mut agent);
    let buffer = draw(&mut session, 120, HEIGHT);
    assert_eq!(body_lines(&session, &buffer), all[6..].to_vec());
    // The popup takes every key: the leader enters no leader mode, a letter
    // reaches no agent.
    press(&mut session, leader(), &mut agent);
    press(&mut session, key(KeyCode::Char('x')), &mut agent);
    assert!(!session.leader_pending());
    assert!(agent.is_empty(), "{agent:?}");
    // Esc closes it.
    press(&mut session, key(KeyCode::Esc), &mut agent);
    assert!(session.status_popup().is_none());
    // A click outside closes it and opens nothing else.
    click(&mut session, column, HEIGHT - 1, &mut agent);
    assert!(session.account_popup_open());
    click(&mut session, 0, 0, &mut agent);
    assert!(session.status_popup().is_none());
    assert!(agent.is_empty(), "no click reached the agent: {agent:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_leader_mode_row_lists_the_follower_after_cost() {
    let (_hub, mut session) = session_with_segment(default_layout()).await;
    let mut agent = Vec::new();
    press(&mut session, leader(), &mut agent);
    let row = status_row(&mut session, 120, HEIGHT);
    // § The version item: the item (this session was given no version, so
    // `Agent Harbor unknown`) is laid out first, its last column the one
    // before the right gutter; the followers fill the columns from the left
    // gutter (2) to three columns before it, separated by three columns, in
    // the spec's order, cut from the right at whole items. In 120 columns
    // that is 116 less the item's 20 and 3 = 93 for the followers, which hold
    // everything through `F10 Close session` (90 columns); `F6 Views` would
    // make 101.
    let followers = [
        "h All commands",
        "Tab Switch to AH TUI",
        "c Context",
        "$ Cost",
        "a Account",
        "F10 Close session",
    ]
    .join("   ");
    assert_eq!(followers.chars().count(), 90);
    let expected = row_of(120, 2, &followers, "Agent Harbor unknown");
    assert_eq!(row, expected);
    // At 160 columns every follower fits (133 columns of them, 156 less the
    // item and its gap leaves 133), `Esc Cancel` last.
    let wide = status_row(&mut session, 160, HEIGHT);
    let all = [
        "h All commands",
        "Tab Switch to AH TUI",
        "c Context",
        "$ Cost",
        "a Account",
        "F10 Close session",
        "F6 Views",
        "PgUp/PgDn Scroll",
        "Esc Cancel",
    ]
    .join("   ");
    assert_eq!(wide, row_of(160, 2, &all, "Agent Harbor unknown"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_countdown_follows_the_clock_and_the_hub_is_asked_again() {
    let (hub, mut session) = session_with_segment(default_layout()).await;
    assert_eq!(
        status_row(&mut session, 120, HEIGHT),
        native_row(120, Some("\u{27f3} 1h40m"))
    );
    // 75 minutes later the same served runway has 25 minutes left, in the
    // warning color: the viewer counts down against the absolute instant the
    // hub named and computes no rate.
    session
        .activity_mut()
        .session_usage_mut()
        .pin_now_ms(Some(NOW_MS + 75 * 60_000));
    let buffer = draw(&mut session, 120, HEIGHT);
    let row = row_text(&buffer, HEIGHT - 1);
    assert_eq!(row, native_row(120, Some("\u{27f3} 25m")));
    let (column, _) = segment_cells(&row, "\u{27f3} 25m").expect("segment");
    assert_eq!(buffer[(column, HEIGHT - 1)].fg, Theme::default().warning);
    // The hub is asked again after the poll interval, and what it serves
    // now is what the row shows: another device's session joined the
    // account, so its runway is shorter.
    let asked = hub.limit_gets();
    let mut shorter = Served::Binding.account("work-api");
    shorter["runway"]["rolling_5h"] = runway("exhausts_at", Some(130), Some(40.0));
    hub.serve_limits(vec![shorter]);
    let row = row_until(&mut session, 120, HEIGHT, |row| {
        row.contains("\u{27f3} 55m")
    })
    .await;
    assert_eq!(row, native_row(120, Some("\u{27f3} 55m")));
    assert!(hub.limit_gets() > asked, "the hub was polled again");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_row_follows_the_session_to_the_account_its_next_request_names() {
    let (hub, mut session) = session_with_segment(default_layout()).await;
    let mut backup = Served::ResetFirst.account("backup");
    backup["plan_tier"] = json!("pro");
    hub.serve_limits(vec![Served::Binding.account("work-api"), backup]);
    // The proxy switched the session: its next request was served by
    // `backup`, whose served runway has no binding window.
    session.feed_contract_session_event(usage_event("req-2", "backup", NOW_MS - 19 * 60_000));
    let row = row_until(&mut session, 120, HEIGHT, |row| {
        row.contains("\u{27f3} resets 2h")
    })
    .await;
    assert_eq!(row, native_row(120, Some("\u{27f3} resets 2h")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hub_that_stops_answering_keeps_the_last_answer() {
    let (hub, mut session) = session_with_segment(default_layout()).await;
    hub.down.store(true, Ordering::SeqCst);
    let asked = hub.limit_gets();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while hub.limit_gets() == asked {
        session.tick_account();
        assert!(
            tokio::time::Instant::now() < deadline,
            "the hub was never asked again"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    session.tick_account();
    assert_eq!(
        status_row(&mut session, 120, HEIGHT),
        native_row(120, Some("\u{27f3} 1h40m"))
    );
    // The popup says the hub did not answer, above the last answer's rows.
    let mut agent = Vec::new();
    press(&mut session, leader(), &mut agent);
    press(&mut session, key(KeyCode::Char('a')), &mut agent);
    let buffer = row_until_popup(&mut session, |lines| {
        lines.iter().any(|l| l.contains("showing the last answer"))
    })
    .await;
    let lines = body_lines(&session, &buffer);
    assert_eq!(lines[1], "work-api");
    assert!(lines.contains(&"the hub answered HTTP 503; showing the last answer".to_string()));
    assert!(lines.contains(&figure("Used", "62%")), "{lines:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_session_launched_with_a_named_account_lists_no_alternate() {
    let (hub, addr) = start_hub().await;
    hub.serve_limits(vec![Served::Binding.account("work-api")]);
    hub.serve_picker(picker_accounts());
    hub.picker.lock().unwrap()["pinned"] = json!(true);
    let mut session = live_session(Some(addr), default_layout());
    let mut agent = Vec::new();
    press(&mut session, leader(), &mut agent);
    press(&mut session, key(KeyCode::Char('a')), &mut agent);
    let buffer = row_until_popup(&mut session, |lines| {
        lines.last().is_some_and(|l| l.contains("picks no alternate"))
    })
    .await;
    let lines = body_lines(&session, &buffer);
    assert_eq!(
        &lines[lines.len() - 2..],
        &[
            "Alternates",
            "launched with a named account: the proxy picks no alternate"
        ]
    );
    assert!(!lines.iter().any(|l| l.contains("backup")), "{lines:?}");
}

/// The native post-record viewer is the same `SwitchableSession` without the
/// leader: its default template names no runway, but a template that does
/// draws it while the hub serves the account, and a click on it opens the
/// popup (§ Click targets and mouse: "its popups open from the segments").
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_post_record_viewer_draws_the_runway_a_template_names_and_opens_the_popup() {
    let (hub, addr) = start_hub().await;
    hub.serve_limits(vec![Served::Binding.account("work-api")]);
    hub.serve_picker(picker_accounts());
    let settings = Settings {
        status_bar_layout: StatusBarLayout {
            template_post_record: Some("{runway} {spacer} {context}".to_string()),
            ..StatusBarLayout::default()
        },
        status_bar_gutter: Some(GutterSetting::Fixed(Gutter::both(2))),
        ..Settings::default()
    };
    let activity = AgentSessionViewModel::new(
        "status-row-account",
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
    session.feed_contract_session_event(usage_event("req-1", "work-api", NOW_MS - 20 * 60_000));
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
    let row = row_until(&mut session, 120, TALL, |row| {
        row.contains("\u{27f3} 1h40m")
    })
    .await;
    assert_eq!(row, row_of(120, 2, "\u{27f3} 1h40m", "0% ctx"));
    let mut agent = Vec::new();
    click(&mut session, 3, TALL - 1, &mut agent);
    let buffer = row_until_popup(&mut session, |lines| {
        lines.iter().any(|l| l.contains("backup"))
    })
    .await;
    assert_account_popup(&session, &buffer);
    assert_eq!(body_lines(&session, &buffer), binding_popup_rows());
}

/// SVSB-AREQ17 (M16): no default template names the runway; a user template
/// that names it shows it, and one that omits it omits the segment.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_default_template_names_the_runway_and_a_template_that_omits_it_omits_the_segment() {
    use ah_tui::view::status_bar::{StatusTemplate, StatusView, TemplateEntry};
    for view in [
        StatusView::NativeLive,
        StatusView::PostRecord,
        StatusView::Activity,
    ] {
        let template = StatusTemplate::default_for(view);
        let names: Vec<&str> = template.entries().iter().map(TemplateEntry::name).collect();
        assert!(!names.contains(&"runway"), "{view:?}: {names:?}");
        assert!(names.contains(&"cost-rate"), "{view:?}: the vacuity guard");
    }
    // A template that omits the widget omits the segment (SVSB-AREQ8).
    let (hub, addr) = start_hub().await;
    hub.serve_limits(vec![Served::Binding.account("work-api")]);
    hub.serve_picker(picker_accounts());
    let layout = StatusBarLayout {
        template_native_live: Some("{halts} {spacer} {context}".to_string()),
        ..StatusBarLayout::default()
    };
    let mut session = live_session(Some(addr), layout);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while hub.limit_gets() == 0 {
        session.tick_account();
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        status_row(&mut session, 80, HEIGHT),
        row_of(80, 2, "0 halts prevented", "0% ctx")
    );
}

// ---------------------------------------------------------------------------
// The cost popup's account rows (M16, SVSB-AREQ17)
// ---------------------------------------------------------------------------

/// A figure as the cost popup draws it: its content is 52 columns wide (the
/// popup's 56 less the border and the padding).
fn cost_figure(label: &str, value: &str) -> String {
    let used = label.chars().count() + value.chars().count();
    format!("{label}{}{value}", " ".repeat(52 - used))
}

/// Open the cost popup as the operator does: the leader, then `$`.
fn open_cost_popup(session: &mut SwitchableSession, agent: &mut Vec<u8>) {
    press(session, leader(), agent);
    press(session, key(KeyCode::Char('$')), agent);
    assert!(session.cost_popup_open(), "leader $ opens the cost popup");
}

/// M16 (SVSB-AREQ17, the operator's decision of 2026-12-02): the runway
/// leaves the default row, and the cost popup names the account in use, its
/// limits and their resets in two rows right below its checkbox. With the
/// default template (no runway), the viewer still reads the account's limits
/// from the hub: `Account` reads the account that served the latest request
/// with its plan, `Limits` the 5-hour and weekly windows with their use and
/// reset. A click on `Account` opens the account popup in place of the cost
/// popup. A limited window reads `limited` in the error color. Without a hub
/// the `Account` row stands alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn m16_cost_popup_names_the_account_its_limits_and_resets() {
    let mut log = TestLog::new("m16_cost_popup_names_the_account_its_limits_and_resets");
    let short = ah_account_limits_hub::dense::short_duration;
    let (hub, addr) = start_hub().await;
    hub.serve_limits(vec![Served::Binding.account("work-api")]);
    hub.serve_picker(picker_accounts());
    let mut session = live_session(Some(addr), StatusBarLayout::default());
    let mut agent = Vec::new();
    // The default row names no runway (SVSB-AREQ17).
    let row = status_row(&mut session, 120, HEIGHT);
    assert!(!row.contains('\u{27f3}'), "{row:?}");

    open_cost_popup(&mut session, &mut agent);
    let account_line = cost_figure("Account", "work-api \u{b7} max_20x");
    let limits_line = cost_figure(
        "Limits",
        &format!(
            "5h 62%, resets {} \u{b7} week 31%, resets {}",
            short(160 * MINUTE_MS),
            short(4560 * MINUTE_MS)
        ),
    );
    let buffer = row_until_popup(&mut session, |lines| {
        lines.iter().any(|line| *line == limits_line.trim_end())
    })
    .await;
    let lines = body_lines(&session, &buffer);
    log.line(format!("binding: {lines:#?}"));
    assert!(lines[0].ends_with("] Show real cost"), "{lines:#?}");
    assert_eq!(lines[1], account_line.trim_end());
    assert_eq!(lines[2], limits_line.trim_end());

    // A click on the Account row opens the account popup in its place.
    let body = session
        .status_popup()
        .and_then(|popup| popup.layout())
        .and_then(|layout| layout.body)
        .expect("the cost popup's content box");
    click(&mut session, body.x + 2, body.y + 1, &mut agent);
    assert!(
        session.account_popup_open(),
        "the Account row opens the account popup"
    );
    assert!(!session.cost_popup_open());
    press(&mut session, key(KeyCode::Esc), &mut agent);

    // A limited window: `limited`, in the error color.
    hub.serve_limits(vec![Served::Limited.account("work-api")]);
    open_cost_popup(&mut session, &mut agent);
    // Too wide for one row, each window takes its own.
    let limited_line = cost_figure(
        "Limits",
        &format!("5h limited, resets {}", short(70 * MINUTE_MS)),
    );
    let weekly_line = cost_figure("", &format!("week 31%, resets {}", short(4560 * MINUTE_MS)));
    let buffer = row_until_popup(&mut session, |lines| {
        lines.iter().any(|line| *line == limited_line.trim_end())
    })
    .await;
    let lines = body_lines(&session, &buffer);
    log.line(format!("limited: {lines:#?}"));
    assert_eq!(lines[2], limited_line.trim_end());
    assert_eq!(lines[3], weekly_line.trim_end());
    let body = session
        .status_popup()
        .and_then(|popup| popup.layout())
        .and_then(|layout| layout.body)
        .expect("the cost popup's content box");
    let limits_row = body.y + 2;
    let value_x = (body.x..body.x + body.width)
        .find(|x| buffer[(*x, limits_row)].symbol() == "5")
        .expect("the limits value");
    assert_eq!(
        buffer[(value_x, limits_row)].fg,
        Theme::default().error,
        "a limited window's value is in the error color"
    );
    press(&mut session, key(KeyCode::Esc), &mut agent);

    // Without a hub the Account row stands alone, and it opens nothing.
    let mut local = live_session(None, StatusBarLayout::default());
    let mut local_agent = Vec::new();
    open_cost_popup(&mut local, &mut local_agent);
    let buffer = draw(&mut local, 120, TALL);
    let lines = body_lines(&local, &buffer);
    log.line(format!("no hub: {lines:#?}"));
    assert_eq!(lines[1], cost_figure("Account", "work-api").trim_end());
    assert!(!lines[2].starts_with("Limits"), "{lines:#?}");
}
