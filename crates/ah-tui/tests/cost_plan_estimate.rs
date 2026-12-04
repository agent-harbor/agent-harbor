// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A subscription request's real cost in the session viewer is its account's
//! plan cost (operator decision of 2026-11-23, milestone M6b):
//! `specs/Credentials-Management.md` § Plan cost ("Real cost of a
//! subscription request"), `specs/Session-Viewer-Status-Bar.md` § Segments
//! (`≈$`, `~$`) and § Cost popup (the estimate's state and interval),
//! `specs/LLM-Request-Capture.md` LRC-AREQ2.
//!
//! Layer: the real `SwitchableSession` the live recorder builds, fed the wire
//! usage records the recorder feeds (`SessionLlmUsageEvent`, source
//! `remote-proxy`, the plan's window headers, the serving account named by
//! its registry name), reading the hub through the production source
//! (`RestAccountSource`, the real `RestClient`) over real HTTP, drawn on
//! ratatui's `TestBackend`; the popup's rows are read from the real
//! `CostPopupViewModel` the popup draws.
//!
//! # Stand-ins, and why
//!
//! - **The hub** is a small axum router on a loopback port that serves
//!   `GET /api/v1/account-limits` and `GET /api/v1/account-limits/plan-worth`
//!   from values written in this file, the listing built from the wire type
//!   itself (`ah_rest_api_contract::PlanWorthRow`). The real hub computes the
//!   listing (`ah_rest_server::account_limits::plan_worth`, with its own tests
//!   of every series and state); what is under test here is that the viewer
//!   prices each request with *what is served*, which needs a `K`, an
//!   interval and a state chosen by the test and known in advance, in each of
//!   the three states.
//! - **The terminal** is a `TestBackend` instead of a TTY, and **the clock**
//!   is pinned (`SessionUsage::pin_now_ms`).
//!
//! # Vacuity guards
//!
//! Every expected dollar figure is computed in this file from the published
//! rate (Claude Opus 5.5 output, $20 per million tokens, the price table's
//! row) and the served `K`, never read back from the code under test. Each
//! case first asserts the row before the listing arrives (`~$`, the
//! API-equivalent standing in), so a viewer that never asked for the listing
//! fails, and the hub counts the listings it served.

#![cfg(unix)]

use std::cell::RefCell;
use std::io::{self, Write as _};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_recorder::TerminalState;
use ah_rest_api_contract::{
    PlanWorthList, PlanWorthRow, SessionEvent, SessionLlmUsageEvent, TokenUsage,
};
use ah_tui::settings::Settings;
use ah_tui::switchable::SwitchableSession;
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view::status_bar::{Gutter, GutterSetting};
use ah_tui::view_model::account_popup::RestAccountSource;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::context_breakdown::format_usd;
use ah_tui::view_model::cost_popup::CostPopupViewModel;
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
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

/// A fixed "now": 2026-11-10 12:00:00 UTC.
const NOW_MS: u64 = 1_794_312_000_000;
const SESSION: &str = "ses-plan-estimate";

/// Claude Max's price per weekly window: $100 a month over 30.45 / 7 weeks.
fn max_price_per_week() -> f64 {
    100.0 / (30.45 / 7.0)
}

/// The API-equivalent cost of the fixture's request: 1,000,000 output
/// tokens of Claude Opus 5.5 at $20 per million.
const REQUEST_API_USD: f64 = 20.0;

#[derive(Default)]
struct Hub {
    plan_worth: Mutex<Value>,
    plan_worth_gets: AtomicUsize,
}

async fn serve_limits() -> Response {
    let account = |name: &str, tier: &str| {
        json!({
            "account_id": format!("claude:{name}"),
            "agent": "claude",
            "name": name,
            "limit_provider": "anthropic",
            "plan_tier": tier,
            "signed_in": "signed_in",
            "availability": {"state": "now", "available_at_ms": null, "reason": null, "stale": false},
            "windows": [],
            "credentials": [],
            "collectors": [],
            "no_limit_source": false,
        })
    };
    Json(json!({
        "now_ms": NOW_MS,
        "accounts": [account("work", "max"), account("team", "team")],
    }))
    .into_response()
}

async fn serve_plan_worth(State(hub): State<Arc<Hub>>) -> Response {
    hub.plan_worth_gets.fetch_add(1, Ordering::SeqCst);
    Json(hub.plan_worth.lock().unwrap().clone()).into_response()
}

/// A hub serving `rows` as the plan-worth listing.
async fn start_hub(rows: Vec<PlanWorthRow>) -> (Arc<Hub>, SocketAddr) {
    let hub = Arc::new(Hub::default());
    *hub.plan_worth.lock().unwrap() = serde_json::to_value(PlanWorthList {
        now_ms: NOW_MS as i64,
        rows,
    })
    .expect("listing");
    let app = Router::new()
        .route("/api/v1/account-limits", get(serve_limits))
        .route("/api/v1/account-limits/plan-worth", get(serve_plan_worth))
        .with_state(Arc::clone(&hub));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("address");
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    (hub, addr)
}

/// The Opus series of `claude:work`'s Claude Max plan (a bare `max`, so an
/// assumed tier) in `state`, with `K` and its 90% interval.
fn opus_row(state: &str, k_usd: f64, interval: (f64, f64)) -> PlanWorthRow {
    PlanWorthRow {
        account_id: "claude:work".into(),
        account_name: "work".into(),
        provider: "anthropic".into(),
        plan: "claude-max".into(),
        assumed_tier: true,
        mapping_source: "operator decision, 2026-11-15".into(),
        model_class: "opus".into(),
        mode: "standard".into(),
        window: "weekly".into(),
        plan_price_usd_month: 100.0,
        k_usd,
        k_interval_90_usd: interval,
        state: state.into(),
        unrescaled: state == "prior",
        prior_derived: false,
        observations: if state == "prior" { 0 } else { 30 },
        worth_month_usd: k_usd * 30.45 / 7.0,
        worth_per_dollar: Some(k_usd * 30.45 / 7.0 / 100.0),
    }
}

// ---------------------------------------------------------------------------
// The session
// ---------------------------------------------------------------------------

const HEIGHT: u16 = 12;
const WIDTH: u16 = 160;

fn make_native(settings: &Settings) -> SessionViewerViewModel {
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
        "cost-plan-estimate",
        None,
        &Theme::default(),
    );
    SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(TerminalState::new_with_scrollback(
            HEIGHT, WIDTH, 1_000,
        ))),
        WIDTH,
        HEIGHT,
        deps,
        SessionViewerMode::LiveRecording,
        Theme::default(),
    )
}

/// The wire record of one Claude Opus 5.5 request that `account` (a
/// registry name) served on its subscription plan: 1,000,000 output tokens
/// ($20 API-equivalent), with the plan's weekly window header, completed
/// twenty minutes before `NOW_MS`.
fn plan_request(id: &str, account: &str) -> SessionEvent {
    let completed = NOW_MS - 20 * 60_000;
    SessionEvent::LlmUsage(SessionLlmUsageEvent {
        request_id: id.as_bytes().to_vec(),
        role: b"main".to_vec(),
        model: b"claude-opus-5-5".to_vec(),
        usage: Some(Arc::new(TokenUsage {
            input_tokens: Some(0),
            cache_read_input_tokens: Some(0),
            cache_creation_input_tokens: Some(0),
            output_tokens: Some(1_000_000),
            ..TokenUsage::default()
        })),
        source: b"remote-proxy".to_vec(),
        account: Some(account.as_bytes().to_vec()),
        window_headers: Some(br#"{"anthropic-ratelimit-unified-7d-utilization":"0.2"}"#.to_vec()),
        started_at_ms: completed - 2_000,
        completed_at_ms: completed,
        ..Default::default()
    })
}

/// A live recorder session reading the hub at `addr`, fed `records`.
fn live_session(addr: SocketAddr, records: &[SessionEvent]) -> SwitchableSession {
    let settings = Settings {
        status_bar_gutter: Some(GutterSetting::Fixed(Gutter::both(2))),
        ..Settings::default()
    };
    let activity = AgentSessionViewModel::new(
        "cost-plan-estimate",
        Vec::new(),
        20,
        settings.clone(),
        None,
        Theme::default(),
    );
    let mut session = SwitchableSession::for_live_recording(
        make_native(&settings),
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
    for record in records {
        session.feed_contract_session_event(record.clone());
    }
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
    session
}

fn status_row(session: &mut SwitchableSession) -> String {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    session.render(&mut terminal).expect("render");
    let buffer = terminal.backend().buffer();
    (0..WIDTH).map(|x| buffer[(x, HEIGHT - 1)].symbol()).collect()
}

/// Tick the viewer's clock and draw until the status row satisfies `done`.
async fn row_until(session: &mut SwitchableSession, done: impl Fn(&str) -> bool) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        session.tick_account();
        let row = status_row(session);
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

/// The popup's rows as `label value` lines, spaces collapsed.
fn popup_lines(session: &SwitchableSession) -> Vec<String> {
    let popup = CostPopupViewModel::from_usage(session.activity().session_usage());
    popup
        .rows
        .iter()
        .chain(popup.rows_after_history.iter())
        .map(|row| {
            format!("{} {}", row.label, row.value)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

fn has(lines: &[String], text: &str) -> bool {
    lines.iter().any(|line| line.contains(text))
}

/// The plan cost of the fixture's request at `K`.
fn plan_cost(k_usd: f64) -> f64 {
    REQUEST_API_USD / k_usd * max_price_per_week()
}

// ---------------------------------------------------------------------------
// Cases
// ---------------------------------------------------------------------------

/// A request on a priced plan: before the listing arrives the row shows the
/// API-equivalent figure as `~$20.00`; once the hub served Claude Max's prior
/// it shows the plan cost as `≈$`, and the popup states the estimate as
/// `assumed`, `unrescaled` and an `assumed tier`, with `K`'s interval and the
/// figure's.
#[tokio::test(flavor = "current_thread")]
async fn a_priced_plan_request_shows_its_plan_cost_as_an_estimate() {
    let mut log = TestLog::new("a_priced_plan_request_shows_its_plan_cost_as_an_estimate");
    let (hub, addr) = start_hub(vec![opus_row("prior", 775.0, (520.0, 1316.0))]).await;
    let mut session = live_session(addr, &[plan_request("req-1", "work")]);

    let before = status_row(&mut session);
    log.line(format!("before: {before}"));
    assert!(
        before.contains(&format!("~{}", format_usd(REQUEST_API_USD))),
        "{before}"
    );

    let expected = format_usd(plan_cost(775.0));
    let row = row_until(&mut session, |row| row.contains('\u{2248}')).await;
    log.line(format!("after: {row}"));
    assert!(row.contains(&format!("\u{2248}{expected}")), "{row}");
    assert!(!row.contains('~'), "{row}");
    assert!(hub.plan_worth_gets.load(Ordering::SeqCst) >= 1);

    let lines = popup_lines(&session);
    for line in &lines {
        log.line(line);
    }
    assert!(
        has(&lines, &format!("Real cost \u{2248}{expected}")),
        "{lines:?}"
    );
    assert!(
        has(&lines, "subscription: plan cost estimated (1 request)"),
        "{lines:?}"
    );
    assert!(
        has(&lines, "work opus: assumed, unrescaled, assumed tier")
            || has(
                &lines,
                "claude:work opus: assumed, unrescaled, assumed tier"
            ),
        "{lines:?}"
    );
    assert!(
        has(&lines, "K $775.00/week, 90% $520.00-$1,316.00"),
        "{lines:?}"
    );
    let (low, high) = (plan_cost(1316.0), plan_cost(520.0));
    assert!(
        has(
            &lines,
            &format!("90% interval: {}-{}", format_usd(low), format_usd(high))
        ),
        "{lines:?}"
    );
    assert!(!has(&lines, "~: API-equivalent"), "{lines:?}");
    assert!(has(
        &lines,
        &format!("API-equivalent cost {}", format_usd(REQUEST_API_USD))
    ));
}

/// The popup states a `blended` and a `measured` estimate by name, with its
/// interval, and neither is `unrescaled`; the row's figure follows the served
/// `K`.
#[tokio::test(flavor = "current_thread")]
async fn the_popup_states_blended_and_measured_estimates_with_their_intervals() {
    let mut log = TestLog::new("the_popup_states_blended_and_measured_estimates");
    for (state, k, interval) in [
        ("blended", 600.0, (450.0, 800.0)),
        ("measured", 400.0, (380.0, 420.0)),
    ] {
        let (_hub, addr) = start_hub(vec![opus_row(state, k, interval)]).await;
        let mut session = live_session(addr, &[plan_request("req-1", "work")]);
        let expected = format_usd(plan_cost(k));
        let row = row_until(&mut session, |row| row.contains('\u{2248}')).await;
        log.line(format!("{state}: {row}"));
        assert!(
            row.contains(&format!("\u{2248}{expected}")),
            "{state}: {row}"
        );
        let lines = popup_lines(&session);
        for line in &lines {
            log.line(line);
        }
        assert!(
            has(&lines, &format!("opus: {state}, assumed tier")),
            "{state}: {lines:?}"
        );
        assert!(!has(&lines, "unrescaled"), "{state}: {lines:?}");
        assert!(
            has(
                &lines,
                &format!(
                    "K {}/week, 90% {}-{}",
                    format_usd(k),
                    format_usd(interval.0),
                    format_usd(interval.1)
                )
            ),
            "{state}: {lines:?}"
        );
    }
}

/// A subscription request of an account with no priced plan keeps `~$`: the
/// hub's listing has no series for it, so its API-equivalent cost stands in,
/// even after the listing arrived; with a priced request beside it the figure
/// is `~` (it wins over `≈`) and the popup still states the priced estimate.
#[tokio::test(flavor = "current_thread")]
async fn a_request_with_no_priced_plan_keeps_its_api_equivalent_marked_approximate() {
    let mut log = TestLog::new("a_request_with_no_priced_plan_keeps_its_api_equivalent");
    let (hub, addr) = start_hub(vec![opus_row("prior", 775.0, (520.0, 1316.0))]).await;
    let mut session = live_session(addr, &[plan_request("req-team", "team")]);
    // Wait for the listing to arrive, then for one more tick.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while hub.plan_worth_gets.load(Ordering::SeqCst) == 0 {
        session.tick_account();
        assert!(
            tokio::time::Instant::now() < deadline,
            "the listing was never asked"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    session.tick_account();
    let row = status_row(&mut session);
    log.line(format!("team only: {row}"));
    assert!(
        row.contains(&format!("~{}", format_usd(REQUEST_API_USD))),
        "{row}"
    );
    assert!(!row.contains('\u{2248}'), "{row}");

    session.feed_contract_session_event(plan_request("req-work", "work"));
    let both = format_usd(REQUEST_API_USD + plan_cost(775.0));
    let row = row_until(&mut session, |row| row.contains(&both)).await;
    log.line(format!("both: {row}"));
    assert!(row.contains(&format!("~{both}")), "{row}");
    let lines = popup_lines(&session);
    assert!(
        has(&lines, "subscription: no plan cost yet (1 request)"),
        "{lines:?}"
    );
    assert!(
        has(&lines, "subscription: plan cost estimated (1 request)"),
        "{lines:?}"
    );
    assert!(
        has(&lines, "opus: assumed, unrescaled, assumed tier"),
        "{lines:?}"
    );
    assert!(
        has(&lines, "~: API-equivalent where no real cost is known"),
        "{lines:?}"
    );
}
