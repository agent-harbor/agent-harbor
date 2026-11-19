// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The session cost, its spending rate and the cost popup in the session
//! viewer (`specs/LLM-Request-Capture.md` LRC-AREQ2, "Spending rate";
//! `specs/Session-Viewer-Status-Bar.md` SVSB-AREQ6, SVSB-AREQ10, § Cost
//! popup, § Configuration).
//!
//! Layer: the real `SwitchableSession` the live recorder and the post-record
//! viewer build, the real `.ahr` writer and readers for the recording views,
//! fed usage records the way the recorder's loop feeds them
//! (`feed_contract_session_event` with `SessionEvent::LlmUsage`), driven
//! through their real key and mouse routers and rendered through the real
//! renderers into a `TestBackend`. Nothing is mocked; the stand-ins are the
//! terminal (a `TestBackend` instead of a TTY), the terminal-mode switch
//! (`NoSwitch`: the live recorder never changes modes) and a temporary user
//! configuration file for the checkbox's persistence.
//!
//! The vacuity guard: every expected dollar figure is computed here from the
//! price table's rows read as plain TOML (`row_rates`), never through
//! `ah_llm_cost`'s pricing code.

use std::cell::RefCell;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use ah_llm_cost::session_cost::CostChoice;
use ah_recorder::TerminalState;
use ah_rest_api_contract::{SessionEvent, SessionLlmUsageEvent, TokenUsage};
use ah_tui::live_mouse::AgentMouseTracking;
use ah_tui::settings::Settings;
use ah_tui::switchable::{LiveKeyOutcome, SwitchableSession, TerminalModeSwitch};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::context_breakdown::{SessionUsage, format_usd};
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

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
// Fixtures
// ---------------------------------------------------------------------------

const HEIGHT: u16 = 40;
/// A fixed "now": 2026-11-10 12:00:00 UTC. The fixture's requests run in
/// the minutes before it.
const NOW_MS: u64 = 1_794_312_000_000;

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

fn make_native(settings: &Settings, mode: SessionViewerMode, width: u16) -> SessionViewerViewModel {
    use ah_core::WorkspaceFilesEnumerator;
    use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};

    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(ah_repo::VcsRepo::new(PathBuf::from(".")).unwrap());
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
    let workspace_terms: Arc<dyn ah_core::WorkspaceTermsEnumerator> = Arc::new(
        ah_core::DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let autocomplete_deps = Arc::new(AutocompleteDependencies {
        workspace_files,
        workspace_workflows,
        workspace_terms,
        settings: settings.clone(),
    });
    let task_entry = SessionViewerViewModel::build_task_entry_view_model(
        &autocomplete_deps,
        "cost-meter",
        None,
        &Theme::default(),
    );
    let terminal_state = TerminalState::new_with_scrollback(HEIGHT, width, 100_000);
    SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(terminal_state)),
        width,
        HEIGHT,
        autocomplete_deps,
        mode,
        Theme::default(),
    )
}

fn activity(settings: &Settings) -> AgentSessionViewModel {
    AgentSessionViewModel::new(
        "cost-meter",
        Vec::new(),
        20,
        settings.clone(),
        None,
        Theme::default(),
    )
}

/// The live recorder's session (`SwitchableSession::for_live_recording`) of
/// a Claude Code session, its clock pinned at [`NOW_MS`].
fn live_session(settings: Settings, width: u16) -> SwitchableSession {
    let native = make_native(&settings, SessionViewerMode::LiveRecording, width);
    let mut session = SwitchableSession::for_live_recording(
        native,
        activity(&settings),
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
    session
}

/// The post-record viewer's session (`SwitchableSession::new`), which
/// attaches no usage source of its own.
fn post_record_session() -> SwitchableSession {
    let settings = Settings::default();
    let native = make_native(&settings, SessionViewerMode::SessionReview, 160);
    let config = TerminalConfig {
        alternate_screen: false,
        mouse_capture: false,
        bracketed_paste: true,
        ..TerminalConfig::minimal()
    };
    let mut session = SwitchableSession::new(
        ah_tui::switchable::ActiveUi::Native,
        native,
        activity(&settings),
        config.clone(),
        config,
        settings,
        Theme::default(),
        true,
    );
    session.activity_mut().session_usage_mut().pin_now_ms(Some(NOW_MS));
    session
}

/// The price table's row for `model`, read as plain TOML, never through the
/// pricing code: (input, output, cache-read multiplier, 5m and 1h write
/// multipliers).
fn row_rates(model: &str) -> (f64, f64, f64, f64, f64) {
    let document: toml::Value =
        toml::from_str(include_str!("../../ah-llm-cost/data/price-table.toml")).expect("table");
    let number = |value: &toml::Value| {
        value
            .as_float()
            .or_else(|| value.as_integer().map(|i| i as f64))
            .expect("number")
    };
    for provider in document["provider"].as_array().expect("providers") {
        for row in provider.get("model").and_then(toml::Value::as_array).into_iter().flatten() {
            if row["id"].as_str() != Some(model) {
                continue;
            }
            let read =
                row.get("cache_read_multiplier").unwrap_or(&provider["cache_read_multiplier"]);
            let write = |tier: &str| {
                number(
                    row.get("cache_write_multipliers")
                        .and_then(|m| m.get(tier))
                        .unwrap_or(&provider["cache_write_multipliers"][tier]),
                )
            };
            return (
                number(&row["input"]),
                number(&row["output"]),
                number(read),
                write("5m"),
                write("1h"),
            );
        }
    }
    panic!("no price row {model}");
}

/// One request: `[input, read, write_5m, write_1h, output]` tokens.
type Tokens = [u64; 5];

fn expected_usd(model: &str, [input, read, w5, w1, output]: Tokens) -> f64 {
    let (rate_in, rate_out, read_m, w5_m, w1_m) = row_rates(model);
    (input as f64 * rate_in
        + read as f64 * rate_in * read_m
        + w5 as f64 * rate_in * w5_m
        + w1 as f64 * rate_in * w1_m
        + output as f64 * rate_out)
        / 1e6
}

/// The wire usage record of one Anthropic request (LRC-AREQ1) served by the
/// remote proxy on an API key (no plan windows), running from `started` to
/// `completed` ms.
fn usage(
    id: &str,
    role: &str,
    model: &str,
    [input, read, w5, w1, output]: Tokens,
    (started, completed): (u64, u64),
) -> SessionEvent {
    let raw = serde_json::json!({
        "input_tokens": input, "output_tokens": output, "cache_read_input_tokens": read,
        "cache_creation_input_tokens": w5 + w1,
        "cache_creation": {"ephemeral_5m_input_tokens": w5, "ephemeral_1h_input_tokens": w1},
    });
    SessionEvent::LlmUsage(SessionLlmUsageEvent {
        request_id: id.as_bytes().to_vec(),
        role: role.as_bytes().to_vec(),
        model: model.as_bytes().to_vec(),
        usage: Some(Arc::new(TokenUsage {
            input_tokens: Some(input),
            cache_read_input_tokens: Some(read),
            cache_creation_input_tokens: Some(w5 + w1),
            cache_creation_ephemeral_5m_input_tokens: Some(w5),
            cache_creation_ephemeral_1h_input_tokens: Some(w1),
            output_tokens: Some(output),
            raw_provider_usage_json: Some(serde_json::to_vec(&raw).expect("json")),
            ..TokenUsage::default()
        })),
        source: b"remote-proxy".to_vec(),
        account: Some(b"work-api".to_vec()),
        started_at_ms: started,
        completed_at_ms: completed,
        ..Default::default()
    })
}

/// A replayed session (LRC-AREQ2's _Observed_): main turns and a subagent,
/// then `/clear` (the next main request starts a small context), a
/// compaction and an auxiliary title call, then the agent crashes and is
/// restarted with `--resume`. The recording also holds the resumed agent's
/// transcript copy of a request and a retried request the proxy reported
/// twice. Returns the records in order and the sum of the distinct
/// requests' dollars, computed from the price table's rows.
fn resumed_session() -> (Vec<SessionEvent>, f64) {
    let requests: &[(&str, &str, &str, Tokens)] = &[
        (
            "req_01",
            "main",
            "claude-opus-5-5",
            [1_200, 0, 18_000, 0, 900],
        ),
        (
            "req_02",
            "subagent",
            "claude-sonnet-5-5",
            [3_000, 0, 9_000, 0, 2_000],
        ),
        (
            "req_03",
            "main",
            "claude-opus-5-5",
            [400, 18_000, 3_000, 0, 1_500],
        ),
        // `/clear`.
        (
            "req_04",
            "main",
            "claude-opus-5-5",
            [900, 0, 0, 12_000, 300],
        ),
        (
            "req_05",
            "compaction",
            "claude-opus-5-5",
            [200, 12_000, 0, 0, 4_000],
        ),
        (
            "req_06",
            "auxiliary",
            "claude-haiku-4-5",
            [600, 0, 0, 0, 20],
        ),
        // The agent crashed; `--resume` restores the conversation.
        (
            "req_07",
            "main",
            "claude-opus-5-5",
            [1_000, 0, 30_000, 0, 700],
        ),
        (
            "req_08",
            "main",
            "claude-opus-5-5",
            [300, 30_000, 2_000, 0, 1_100],
        ),
    ];
    let start = NOW_MS - 10 * 60_000;
    let mut events = Vec::new();
    let mut expected = 0.0;
    for (index, &(id, role, model, tokens)) in requests.iter().enumerate() {
        let completed = start + (index as u64 + 1) * 60_000;
        events.push(usage(
            id,
            role,
            model,
            tokens,
            (completed - 20_000, completed),
        ));
        expected += expected_usd(model, tokens);
    }
    // The resumed agent's transcript repeats req_07, and req_08 was retried.
    let SessionEvent::LlmUsage(mut transcript) = events[6].clone() else {
        unreachable!()
    };
    transcript.source = b"transcript".to_vec();
    events.push(SessionEvent::LlmUsage(transcript));
    events.push(events[7].clone());
    (events, expected)
}

fn render_rows(session: &mut SwitchableSession, width: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, HEIGHT)).expect("terminal");
    session.render(&mut terminal).expect("render");
    let buffer = terminal.backend().buffer();
    (0..HEIGHT)
        .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
        .collect()
}

fn status_row(session: &mut SwitchableSession, width: u16) -> String {
    render_rows(session, width).pop().expect("a last row")
}

/// The cost segment's text (`$12.34` or `~$12.34`) read off a row.
fn shown_cost(row: &str) -> Option<String> {
    row.split_whitespace()
        .find(|word| (word.starts_with('$') || word.starts_with("~$")) && !word.ends_with("/h"))
        .map(str::to_string)
}

/// The spending-rate segment's text (`$4.20/h`) read off a row.
fn shown_rate(row: &str) -> Option<String> {
    row.split_whitespace().find(|word| word.ends_with("/h")).map(str::to_string)
}

/// `$12.34` as dollars.
fn dollars(text: &str) -> f64 {
    text.trim_start_matches('~')
        .trim_start_matches('$')
        .trim_end_matches("/h")
        .replace(',', "")
        .parse()
        .expect("dollars")
}

fn column_of(row: &str, text: &str) -> u16 {
    let byte = row.find(text).expect("text in the row");
    row[..byte].chars().count() as u16
}

fn left_click(column: u16, row: u16) -> MouseEvent {
    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column,
        row,
        modifiers: KeyModifiers::NONE,
    }
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn shows(frame: &[String], text: &str) -> bool {
    line_of(frame, text).is_some()
}

/// The first row of `frame` that shows `text`, runs of spaces collapsed.
fn line_of(frame: &[String], text: &str) -> Option<usize> {
    let wanted = collapse(text);
    frame.iter().position(|row| collapse(row).contains(&wanted))
}

/// Write a recording the way the recorder writes one: some terminal output,
/// then `events` as `AgentEvent` records.
fn write_recording(path: &std::path::Path, events: &[SessionEvent]) {
    use ah_recorder::format::{RecAgentEvent, RecData, Record, session_event_kind_tag};
    use ah_recorder::writer::{AhrWriter, WriterConfig};
    let config = WriterConfig::default().with_brotli_quality(0);
    let mut writer = AhrWriter::create(path, config).expect("create the recording");
    writer
        .append_record(Record::Data(RecData::new(
            1,
            0,
            b"recorded output\r\n".to_vec(),
        )))
        .expect("data");
    for (index, event) in events.iter().enumerate() {
        writer
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                2 + index as u64,
                index as u32,
                session_event_kind_tag(event),
                serde_json::to_vec(event).expect("event JSON"),
            )))
            .expect("agent event");
    }
    writer.finalize().expect("finalize the recording");
}

// ---------------------------------------------------------------------------
// LRC-AREQ2: one monotone total in every view
// ---------------------------------------------------------------------------

/// LRC-AREQ2 _Observed_: a replayed session with a `/clear` and a resume
/// shows one monotone total equal to the sum of its requests. The live
/// recorder's row never shows a lower figure than before as the records
/// arrive; the post-record viewer and the `.ahr` replay viewer, reading the
/// same records from the recording, end at the same total; it is the sum of
/// the eight distinct requests, priced here from the table's rows.
#[test]
fn a_replayed_session_with_a_clear_and_a_resume_shows_one_monotone_total() {
    let mut log =
        TestLog::new("a_replayed_session_with_a_clear_and_a_resume_shows_one_monotone_total");
    let (events, expected) = resumed_session();
    log.line(format!("expected ${expected}"));

    let mut session = live_session(Settings::default(), 202);
    let mut previous = 0.0;
    for event in &events {
        session.feed_contract_session_event(event.clone());
        let row = status_row(&mut session, 202);
        log.line(format!("{row:?}"));
        let shown = dollars(&shown_cost(&row).expect("a cost segment"));
        assert!(
            shown >= previous,
            "the total decreased: {previous} -> {shown}: {row:?}"
        );
        previous = shown;
    }
    let total = session.activity().session_usage().cost().total(CostChoice::ApiEquivalent);
    assert!(
        (total.usd - expected).abs() < 1e-9,
        "{} != {expected}",
        total.usd
    );
    let row = status_row(&mut session, 202);
    assert_eq!(shown_cost(&row), Some(format_usd(expected)), "{row:?}");
    // An API-key session's real cost is exact: no `~`.
    assert!(!row.contains('~'), "{row:?}");

    // The recording views read the same total.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("session.ahr");
    write_recording(&path, &events);
    let mut post = post_record_session();
    let feed = ah_tui::record::recorded_usage_event_feed(&path).expect("records");
    for event in feed.try_iter() {
        post.feed_session_event(&event);
    }
    let row = status_row(&mut post, 160);
    log.line(format!("post-record: {row:?}"));
    assert_eq!(shown_cost(&row), Some(format_usd(expected)), "{row:?}");
    let recorded = ah_recorder::AhrReader::new(&path)
        .and_then(|mut reader| reader.read_all_events())
        .expect("read");
    let replay = ah_tui::replay::recording_usage(&recorded);
    let replayed = replay.cost().total(CostChoice::ApiEquivalent).usd;
    assert!(
        (replayed - expected).abs() < 1e-9,
        "replay viewer: {replayed}"
    );
}

/// The negative control: the same records replayed twice (a reconnecting
/// feed, a re-read recording) do not change the total.
#[test]
fn replaying_the_records_twice_does_not_change_the_total() {
    let (events, expected) = resumed_session();
    let mut session = live_session(Settings::default(), 202);
    for event in events.iter().chain(events.iter()) {
        session.feed_contract_session_event(event.clone());
    }
    let total = session.activity().session_usage().cost().total(CostChoice::ApiEquivalent);
    assert!(
        (total.usd - expected).abs() < 1e-9,
        "{} != {expected}",
        total.usd
    );
    assert_eq!(
        session.activity().session_usage().cost().requests().len(),
        8
    );
}

/// The figures of this replayed session as literals, the same ones the REST
/// server's usage summary is asserted against
/// (`crates/ah-rest-server/tests/usage_summary_fixture/mod.rs`,
/// `EXPECTED_*`), so the browser and the TUI show equal figures for equal
/// records (`specs/LLM-Request-Capture.md` LRC-AREQ2, LRC-AREQ3;
/// `specs/REST-Service/API.md` § Session Usage Summary). Like
/// `expected_usd`, the literals were computed outside the code under test:
/// from the price table's rows and the records' token fields, in exact
/// rational arithmetic, in millionths of a dollar.
#[test]
fn the_figures_equal_the_rest_servers_literals() {
    let (events, expected) = resumed_session();
    let mut session = live_session(Settings::default(), 202);
    for event in &events {
        session.feed_contract_session_event(event.clone());
    }
    let usage = session.activity().session_usage();
    let micro = |usd: f64| (usd * 1e6).round() as u64;

    // The totals (an API-key session: its real cost is exact).
    assert_eq!(micro(expected), 608_200, "the independent sum agrees");
    for choice in [CostChoice::ApiEquivalent, CostChoice::Real] {
        assert_eq!(micro(usage.cost().total(choice).usd), 608_200);
    }
    let by_role: Vec<(&str, u64)> = usage
        .cost()
        .by_role()
        .iter()
        .map(|(role, pair)| (*role, micro(pair.api_equivalent)))
        .collect();
    assert_eq!(
        by_role,
        [
            ("auxiliary", 700),
            ("compaction", 83_200),
            ("main", 475_800),
            ("subagent", 48_500)
        ]
    );
    let by_model: Vec<(&str, u64)> = usage
        .cost()
        .by_model()
        .iter()
        .map(|(model, pair)| (model.as_str(), micro(pair.api_equivalent)))
        .collect();
    assert_eq!(
        by_model,
        [
            ("claude-haiku-4-5", 700),
            ("claude-opus-5-5", 559_000),
            ("claude-sonnet-5-5", 48_500)
        ]
    );
    let kinds = usage.cost().by_kind();
    assert_eq!(
        [
            micro(kinds.uncached_input),
            micro(kinds.cache_read),
            micro(kinds.cache_write_5m),
            micro(kinds.cache_write_1h),
            micro(kinds.output)
        ],
        [22_600, 12_000, 287_500, 96_000, 190_100]
    );

    // The spending rate at NOW_MS: req_06, req_07 and req_08 are wholly inside
    // the 5-minute window, (700 + 168_000 + 39_200) over 5 minutes, per hour.
    assert_eq!(
        micro(usage.rate_per_hour(CostChoice::ApiEquivalent)),
        2_494_800
    );
    assert_eq!(micro(usage.rate_per_hour(CostChoice::Real)), 2_494_800);

    // The context: req_08, the last main request (33_400 of 1_000_000
    // tokens), across the subagent call, the `/clear` and the compaction,
    // which has 1% before it (req_04) and 3% after it (req_07).
    assert_eq!(usage.percent(), 3);
    let breakdown = usage.breakdown();
    let occupancy = breakdown.occupancy.as_ref().expect("occupancy");
    assert_eq!(
        (
            occupancy.request_id.as_str(),
            occupancy.tokens,
            occupancy.window.tokens
        ),
        ("req_08", 33_400, 1_000_000)
    );
    assert_eq!(breakdown.compactions.len(), 1);
    let compaction = &breakdown.compactions[0];
    assert_eq!(compaction.request_id, "req_05");
    assert_eq!(compaction.before.as_ref().map(|c| c.percent), Some(1));
    assert_eq!(compaction.after.as_ref().map(|c| c.percent), Some(3));
}

// ---------------------------------------------------------------------------
// The segments in the row (SVSB-AREQ6, SVSB-AREQ10, § Layout)
// ---------------------------------------------------------------------------

/// The live recorder's row at 202, 120 and 80 columns: the cost and the
/// spending rate lead the row, then `N% ctx` and the halts segment (the
/// WebUI instructions card's order), before the leader caption; the rate is the last 5 minutes' cost
/// spread over the requests' spans (here: computed from the requests that
/// overlap the window). Before any record the live row reads $0.00 and
/// $0.00/h.
#[test]
fn the_cost_and_rate_segments_render_at_80_120_and_202_columns() {
    let mut log = TestLog::new("the_cost_and_rate_segments_render_at_80_120_and_202_columns");
    let (events, expected) = resumed_session();
    for width in [202u16, 120, 80] {
        let mut session = live_session(Settings::default(), width);
        let row = status_row(&mut session, width);
        assert_eq!(shown_cost(&row).as_deref(), Some("$0.00"), "{row:?}");
        assert_eq!(shown_rate(&row).as_deref(), Some("$0.00/h"), "{row:?}");
        for event in &events {
            session.feed_contract_session_event(event.clone());
        }
        let row = status_row(&mut session, width);
        log.line(format!("{width}: {row:?}"));
        let words: Vec<&str> = row.split_whitespace().collect();
        let at = |needle: &str| words.iter().position(|word| word.contains(needle));
        let cost = at("$").expect("cost");
        assert_eq!(words[cost], format_usd(expected), "{width}: {row:?}");
        let rate = at("/h").expect("rate");
        assert_eq!(rate, cost + 2, "`$x • $y/h`: {row:?}");
        let ctx = at("ctx").expect("ctx");
        assert!(ctx > rate, "{row:?}");
        assert!(at("halts").expect("halts") > ctx, "{row:?}");
        assert!(row.starts_with("  "), "Claude Code's gutter: {row:?}");
    }
    // The rate at NOW_MS over 5 minutes: each request's cost spread over
    // its 20-second span, the part inside the window summed, per hour.
    let mut session = live_session(Settings::default(), 202);
    for event in &events {
        session.feed_contract_session_event(event.clone());
    }
    let usage = session.activity().session_usage();
    let window_from = NOW_MS - 5 * 60_000;
    let in_window: f64 = usage
        .cost()
        .requests()
        .iter()
        .map(|request| {
            let (start, end) = (request.started_at_ms, request.completed_at_ms);
            let overlap = end.min(NOW_MS).saturating_sub(start.max(window_from));
            request.api_equivalent.expect("priced") * overlap as f64 / (end - start) as f64
        })
        .sum();
    let expected_rate = in_window * 12.0;
    let row = status_row(&mut session, 202);
    assert_eq!(
        shown_rate(&row),
        Some(format!("{}/h", format_usd(expected_rate))),
        "{row:?}"
    );
}

/// § Segments "Shown when: a usage source is attached": the post-record
/// viewer of a recording without usage records shows neither segment.
#[test]
fn no_usage_source_shows_no_cost_segments() {
    let mut session = post_record_session();
    let row = status_row(&mut session, 160);
    assert!(
        shown_cost(&row).is_none() && shown_rate(&row).is_none(),
        "{row:?}"
    );
}

// ---------------------------------------------------------------------------
// The cost popup (§ Cost popup, § Popups, § Configuration)
// ---------------------------------------------------------------------------

/// A subscription request (its response carried the plan's
/// `anthropic-ratelimit-unified-*` windows) beside the API-key ones.
fn subscription_request() -> SessionEvent {
    let SessionEvent::LlmUsage(mut event) = usage(
        "req_plan",
        "main",
        "claude-opus-5-5",
        [0, 0, 0, 0, 100_000],
        (NOW_MS - 30_000, NOW_MS - 10_000),
    ) else {
        unreachable!()
    };
    event.account = Some(b"max-plan".to_vec());
    event.window_headers =
        Some(br#"{"anthropic-ratelimit-unified-5h-utilization":"0.4"}"#.to_vec());
    SessionEvent::LlmUsage(event)
}

/// SVSB-AREQ6: a click on the cost opens the popup above the row with both
/// figures, the shown one first, and the breakdowns; `Space` on the
/// **Show real cost** checkbox switches the row's figures (a subscription
/// request makes the real one `~`), a click on the checkbox switches them
/// back, and the choice is written to the user configuration as
/// `tui.status-bar.cost`, where a restarted viewer reads it. It takes every
/// key; `Esc` and a click outside close it. The spending-rate segment opens
/// it too.
#[test]
fn the_cost_popup_switches_the_figure_and_persists_it() {
    let mut log = TestLog::new("the_cost_popup_switches_the_figure_and_persists_it");
    let dir = tempfile::tempdir().expect("tempdir");
    let config = dir.path().join("config.toml");
    std::fs::write(&config, "# my settings\nlog-level = \"info\"\n").expect("config");
    let settings = Settings {
        status_bar_config_path: Some(config.clone()),
        ..Settings::default()
    };
    let mut session = live_session(settings, 202);
    let (events, expected) = resumed_session();
    for event in &events {
        session.feed_contract_session_event(event.clone());
    }
    session.feed_contract_session_event(subscription_request());
    let plan_usd = expected_usd("claude-opus-5-5", [0, 0, 0, 0, 100_000]);
    let api_total = format_usd(expected + plan_usd);
    let mut switch = NoSwitch;
    let tracking = AgentMouseTracking::default();

    // Real (the default): the plan request has no real cost yet, so `~`.
    let row = status_row(&mut session, 202);
    assert_eq!(shown_cost(&row), Some(format!("~{api_total}")), "{row:?}");
    assert!(shown_rate(&row).expect("rate").starts_with("~$"), "{row:?}");
    let column = column_of(&row, "~$");
    session
        .handle_live_mouse(left_click(column, HEIGHT - 1), tracking, &mut switch)
        .expect("click");
    assert!(session.cost_popup_open(), "the click opened the cost popup");
    let frame = render_rows(&mut session, 202);
    for line in &frame {
        log.line(line.trim_end());
    }
    assert!(shows(&frame, "[x] Show real cost"));
    assert!(shows(&frame, &format!("Real cost ~{api_total}")));
    assert!(shows(&frame, &format!("API-equivalent cost {api_total}")));
    let real_at = line_of(&frame, "Real cost ~$").expect("real");
    let api_at = line_of(&frame, "API-equivalent cost $").expect("api");
    assert!(real_at < api_at, "the shown figure first");
    for text in [
        "By model",
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "By role",
        "Main conversation",
        "Subagents",
        "Compaction",
        "Auxiliary calls",
        "By token kind",
        "Cache reads",
        "5-minute cache writes",
        "1-hour cache writes",
        "By account",
        "work-api",
        "max-plan",
        "subscription: no plan cost yet (1 request)",
        "Spending rate (last 5 min)",
    ] {
        assert!(shows(&frame, text), "the popup shows {text:?}");
    }
    // The row stays drawn below it.
    assert!(frame.last().expect("row").contains(&api_total));

    // It takes every key: none reaches the agent.
    let typed = session
        .handle_live_key(key(KeyCode::Char('x')), false, &mut switch)
        .expect("key");
    assert_eq!(typed, LiveKeyOutcome::Consumed);
    // Space toggles: the row now shows the API-equivalent figures, no `~`.
    session
        .handle_live_key(key(KeyCode::Char(' ')), false, &mut switch)
        .expect("space");
    let frame = render_rows(&mut session, 202);
    assert!(shows(&frame, "[ ] Show real cost"));
    let api_at = line_of(&frame, "API-equivalent cost $").expect("api");
    let real_at = line_of(&frame, "Real cost ~$").expect("real");
    assert!(
        api_at < real_at,
        "the shown figure first, the other still shown"
    );
    let row = frame.last().expect("row").clone();
    assert_eq!(shown_cost(&row), Some(api_total.clone()), "{row:?}");
    assert!(!shown_rate(&row).expect("rate").starts_with('~'), "{row:?}");
    // Persisted for the next viewer, the file's other content kept.
    let written = std::fs::read_to_string(&config).expect("config");
    log.line(&written);
    assert!(
        written.contains("# my settings") && written.contains("log-level"),
        "{written}"
    );
    let restarted =
        ah_tui::settings::status_bar_cost_settings(&toml::from_str(&written).expect("toml"));
    assert_eq!(restarted.0, Some(CostChoice::ApiEquivalent));

    // A click on the checkbox switches back.
    let checkbox_row = frame.iter().position(|r| r.contains("Show real cost")).expect("box") as u16;
    let checkbox_col = column_of(&frame[usize::from(checkbox_row)], "[ ]");
    session
        .handle_live_mouse(
            left_click(checkbox_col, checkbox_row),
            tracking,
            &mut switch,
        )
        .expect("click the checkbox");
    assert!(session.cost_popup_open(), "a click inside keeps it open");
    let row = status_row(&mut session, 202);
    assert_eq!(shown_cost(&row), Some(format!("~{api_total}")), "{row:?}");
    let written = std::fs::read_to_string(&config).expect("config");
    assert_eq!(
        ah_tui::settings::status_bar_cost_settings(&toml::from_str(&written).expect("toml")).0,
        Some(CostChoice::Real)
    );

    // Esc closes it.
    session.handle_live_key(key(KeyCode::Esc), false, &mut switch).expect("esc");
    assert!(!session.cost_popup_open());
    // The spending rate opens it too, anchored to the spending rate, the
    // segment that was clicked (§ The shared status-row popup, "The
    // anchor"), and a click outside closes it.
    let row = status_row(&mut session, 202);
    let rate = shown_rate(&row).expect("rate");
    let rate_column = column_of(&row, &rate);
    let cost_column = column_of(&row, &shown_cost(&row).expect("cost"));
    assert_ne!(rate_column, cost_column, "the two segments are apart");
    session
        .handle_live_mouse(left_click(rate_column, HEIGHT - 1), tracking, &mut switch)
        .expect("click the rate");
    assert!(session.cost_popup_open());
    render_rows(&mut session, 202);
    let drawn = session.status_popup().and_then(|popup| popup.layout()).expect("drawn").rect;
    assert_eq!(
        drawn.x, rate_column,
        "the left edge is the spending rate's, not the cost's ({cost_column})"
    );
    session
        .handle_live_mouse(left_click(0, 0), tracking, &mut switch)
        .expect("click outside");
    assert!(!session.cost_popup_open(), "a click outside closed it");
}

/// § Cost popup, § Click targets: the command palette offers "Show the
/// session cost" and "Show real cost", which open the popup and toggle the
/// figure.
#[test]
fn the_palette_opens_the_cost_popup_and_toggles_the_figure() {
    let mut session = live_session(Settings::default(), 202);
    let mut switch = NoSwitch;
    let leader = KeyEvent::new(KeyCode::Char('6'), KeyModifiers::CONTROL);
    let run = |session: &mut SwitchableSession, switch: &mut NoSwitch, words: &str| {
        session.handle_live_key(leader, false, switch).expect("leader");
        session.handle_live_key(key(KeyCode::Char('?')), false, switch).expect("?");
        for c in words.chars() {
            session.handle_live_key(key(KeyCode::Char(c)), false, switch).expect("type");
        }
        let listed: Vec<String> = session
            .palette()
            .expect("palette")
            .entries()
            .into_iter()
            .map(|entry| entry.name.clone())
            .collect();
        session.handle_live_key(key(KeyCode::Enter), false, switch).expect("enter");
        listed
    };
    assert_eq!(
        run(&mut session, &mut switch, "session cost"),
        ["Show the session cost"]
    );
    assert!(session.cost_popup_open());
    session.handle_live_key(key(KeyCode::Esc), false, &mut switch).expect("esc");
    assert_eq!(
        session.activity().session_usage().cost_view().choice,
        CostChoice::Real
    );
    assert_eq!(
        run(&mut session, &mut switch, "real cost"),
        ["Show real cost"]
    );
    assert_eq!(
        session.activity().session_usage().cost_view().choice,
        CostChoice::ApiEquivalent
    );
}

/// § Configuration: `tui.status-bar.cost` and `tui.status-bar.cost-rate-window`
/// are read from the user file; the window is 1 to 5 minutes, and a 1-minute
/// window gives the last minute's cost per hour.
#[test]
fn the_configuration_chooses_the_figure_and_the_rate_window() {
    let user: toml::Value =
        toml::from_str("[tui.status-bar]\ncost = \"api-equivalent\"\ncost-rate-window = \"1m\"\n")
            .expect("toml");
    let (cost, window) = ah_tui::settings::status_bar_cost_settings(&user);
    assert_eq!(cost, Some(CostChoice::ApiEquivalent));
    assert_eq!(window, Some(1));
    for rejected in ["0m", "6m", "5", "five"] {
        assert_eq!(
            ah_tui::settings::parse_cost_rate_window(rejected),
            None,
            "{rejected}"
        );
    }
    let settings = Settings {
        status_bar_cost: cost,
        status_bar_cost_rate_window_minutes: window,
        ..Settings::default()
    };
    let mut session = live_session(settings, 202);
    // $1.20 of output spread over the last 2 minutes: $0.60 in the last
    // minute -> $36.00/h.
    let output = (1.2 / row_rates("claude-opus-5-5").1 * 1e6).round() as u64;
    session.feed_contract_session_event(usage(
        "req_a",
        "main",
        "claude-opus-5-5",
        [0, 0, 0, 0, output],
        (NOW_MS - 120_000, NOW_MS),
    ));
    let row = status_row(&mut session, 202);
    assert_eq!(shown_rate(&row).as_deref(), Some("$36.00/h"), "{row:?}");
    assert_eq!(shown_cost(&row).as_deref(), Some("$1.20"), "{row:?}");
}

/// The cost popup's view model and the replay viewer: a click on the cost
/// of the `.ahr` replay viewer's row opens the same popup.
#[test]
fn the_replay_viewer_opens_the_cost_popup_on_a_click() {
    use ah_tui::ViewerContextBreakdown;
    let (events, expected) = resumed_session();
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("session.ahr");
    write_recording(&path, &events);
    let recorded = ah_recorder::AhrReader::new(&path)
        .and_then(|mut reader| reader.read_all_events())
        .expect("read");
    let settings = Settings::default();
    let mut view_model = make_native(&settings, SessionViewerMode::SessionReview, 160);
    let mut usage = ah_tui::replay::recording_usage(&recorded);
    usage.pin_now_ms(Some(NOW_MS));
    let mut viewer = ViewerContextBreakdown::new(usage);
    let theme = Theme::default();
    let mut frame_of = |viewer: &mut ViewerContextBreakdown| -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(160, HEIGHT)).expect("terminal");
        terminal.draw(|f| viewer.render(f, &mut view_model, &theme)).expect("draw");
        let buffer = terminal.backend().buffer();
        (0..HEIGHT)
            .map(|y| (0..160).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    };
    let frame = frame_of(&mut viewer);
    let row = frame.last().expect("row").clone();
    let total = format_usd(expected);
    assert_eq!(shown_cost(&row), Some(total.clone()), "{row:?}");
    assert!(viewer.handle_click(column_of(&row, &total), HEIGHT - 1));
    assert!(viewer.cost_popup_open());
    let frame = frame_of(&mut viewer);
    assert!(shows(&frame, &format!("Real cost {total}")), "{frame:#?}");
    assert!(shows(&frame, &format!("API-equivalent cost {total}")));
    assert!(viewer.handle_key(&key(KeyCode::Esc)));
    assert!(!viewer.cost_popup_open());
}

// ---------------------------------------------------------------------------
// Reading a long recording (`specs/LLM-Request-Capture.md` LRC-AREQ2 "As
// implemented (M5)": a viewer builds the breakdown and the ledger once per
// frame that reads them after a change, never once per record)
// ---------------------------------------------------------------------------

/// A view reading a recording's records one by one builds neither the
/// context breakdown nor the cost ledger per record: `N% ctx` is kept as
/// each record arrives, and the breakdown and the ledger are built once,
/// when a frame reads them. 20,000 records (main, subagent, compaction and
/// auxiliary, one compaction per 100) are counted with `N% ctx` read after
/// each, then one frame reads everything: one build each. The generous time
/// bound (any build) catches a per-record rebuild, which took 1.3 s in
/// release before this change.
#[test]
fn reading_twenty_thousand_records_builds_the_breakdown_and_the_cost_once() {
    let roles = ["main", "subagent", "auxiliary", "main"];
    let mut usage = SessionUsage::default();
    usage.pin_now_ms(Some(NOW_MS));
    let started = std::time::Instant::now();
    let mut last_main_percent = 0;
    for index in 0..20_000u64 {
        let role = if index % 100 == 99 {
            "compaction"
        } else {
            roles[(index % 4) as usize]
        };
        let SessionEvent::LlmUsage(wire) = usage_event_for(index, role) else {
            unreachable!()
        };
        let record = ah_domain_types::LlmUsageRecord::from(&wire);
        assert!(usage.ingest(&record));
        let percent = usage.context_percent().expect("attached");
        if role == "main" {
            last_main_percent = percent;
        }
        assert_eq!(percent, last_main_percent, "record {index}");
    }
    assert_eq!(usage.build_counts(), (0, 0), "nothing built per record");
    let segment = usage.cost_segment().expect("segment");
    let breakdown = usage.breakdown().clone();
    let _ = usage.cost_segment();
    let _ = usage.breakdown();
    assert_eq!(usage.build_counts(), (1, 1), "one build each for the frame");
    assert_eq!(breakdown.compactions.len(), 200);
    assert_eq!(breakdown.percent(), last_main_percent);
    assert!(segment.total.starts_with('$'));
    let elapsed = started.elapsed();
    assert!(elapsed < std::time::Duration::from_secs(20), "{elapsed:?}");
}

fn usage_event_for(index: u64, role: &str) -> SessionEvent {
    // A main request's context grows and drops at each compaction.
    let context = 10_000 + (index % 100) * 1_000;
    usage(
        &format!("req_{index:05}"),
        role,
        "claude-sonnet-4-5",
        [100, context, 50, 0, 20],
        (
            NOW_MS - 3_600_000 + index * 100,
            NOW_MS - 3_600_000 + index * 100 + 50,
        ),
    )
}

/// § Cost popup, LRK-AREQ2: the leader followed by `$`
/// (`keys:show-cost-breakdown`) opens the cost popup, typed with or without
/// Shift (a kitty-protocol terminal reports Shift with `$`); a bare `$` is the
/// agent's, and the palette names the follower.
#[test]
fn the_leader_and_dollar_open_the_cost_popup() {
    let mut session = live_session(Settings::default(), 202);
    let mut switch = NoSwitch;
    let leader = KeyEvent::new(KeyCode::Char('6'), KeyModifiers::CONTROL);
    let dollar = key(KeyCode::Char('$'));
    assert!(
        matches!(
            session.handle_live_key(dollar, false, &mut switch).expect("bare $"),
            LiveKeyOutcome::Forward(_)
        ),
        "a bare $ is the agent's"
    );
    assert!(!session.cost_popup_open());
    for (label, follower) in [
        ("$", dollar),
        (
            "Shift+$",
            KeyEvent::new(KeyCode::Char('$'), KeyModifiers::SHIFT),
        ),
    ] {
        session.handle_live_key(leader, false, &mut switch).expect("leader");
        let outcome = session.handle_live_key(follower, false, &mut switch).expect("$");
        assert_eq!(outcome, LiveKeyOutcome::Consumed, "{label}");
        assert!(
            session.cost_popup_open(),
            "leader {label} opened the cost popup"
        );
        session.handle_live_key(key(KeyCode::Esc), false, &mut switch).expect("esc");
        assert!(!session.cost_popup_open());
    }
    session.handle_live_key(leader, false, &mut switch).expect("leader");
    session.handle_live_key(key(KeyCode::Char('h')), false, &mut switch).expect("h");
    let keys = session
        .palette()
        .expect("leader h opened the palette")
        .entries()
        .into_iter()
        .find(|entry| entry.name == "Show the session cost")
        .map(|entry| entry.keys.clone());
    assert_eq!(keys.as_deref(), Some("Ctrl+6 $"));
}
