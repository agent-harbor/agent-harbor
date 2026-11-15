// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `N% ctx` and the context breakdown in the live recorder
//! (`specs/LLM-Request-Capture.md` LRC-AREQ3; `specs/Session-Viewer-Status-Bar.md`
//! SVSB-AREQ3, § Context breakdown, § Popups).
//!
//! Layer: the real `SwitchableSession` the live recorder builds
//! (`SwitchableSession::for_live_recording`), fed usage records the way the
//! recorder's loop feeds them (`feed_contract_session_event` with
//! `SessionEvent::LlmUsage`, the wire record of LRC-AREQ1), driven through
//! its real key and mouse routers and rendered through the real renderers
//! into a `TestBackend`. Nothing is mocked; the only stand-ins are the
//! terminal (a `TestBackend` instead of a TTY) and the terminal-mode switch
//! (`NoSwitch`, which records nothing: the live recorder never changes
//! modes).
//!
//! The fixture is a Claude Code session on `claude-sonnet-4-5` (a 200K
//! window in the price table) whose requests make the turn sum and the last
//! main request disagree: two main turns of 40,000 and 44,000 tokens sum to
//! 42% while the last request is 22%; a larger subagent request (82% on its
//! own) and an auxiliary call follow; a compaction then drops the next main
//! request to 8%.

use std::cell::RefCell;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use ah_recorder::TerminalState;
use ah_rest_api_contract::{SessionEvent, SessionLlmUsageEvent, TokenUsage};
use ah_tui::live_mouse::AgentMouseTracking;
use ah_tui::settings::Settings;
use ah_tui::switchable::{LiveKeyOutcome, SwitchableSession, TerminalModeSwitch};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::context_breakdown::BreakdownRowKind;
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

const WIDTH: u16 = 160;
const HEIGHT: u16 = 30;
const MODEL: &str = "claude-sonnet-4-5";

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
    let autocomplete_deps = Arc::new(AutocompleteDependencies {
        workspace_files,
        workspace_workflows,
        workspace_terms,
        settings: settings.clone(),
    });
    let task_entry = SessionViewerViewModel::build_task_entry_view_model(
        &autocomplete_deps,
        "context-occupancy",
        None,
        &Theme::default(),
    );
    let terminal_state = TerminalState::new_with_scrollback(HEIGHT, WIDTH, 100_000);
    SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(terminal_state)),
        WIDTH,
        HEIGHT,
        autocomplete_deps,
        mode,
        Theme::default(),
    )
}

fn live_session() -> SwitchableSession {
    let settings = Settings::default();
    let native = make_native(&settings, SessionViewerMode::LiveRecording);
    let activity = AgentSessionViewModel::new(
        "context-occupancy",
        Vec::new(),
        20,
        settings.clone(),
        None,
        Theme::default(),
    );
    let mut session = SwitchableSession::for_live_recording(
        native,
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
    session
}

/// The wire usage record of one Anthropic request (LRC-AREQ1): `input`
/// uncached, `read` from the cache, `write` written to it, `output`
/// generated, completed at `completed` ms.
fn usage(
    id: &str,
    role: &str,
    [input, read, write, output]: [u64; 4],
    completed: u64,
) -> SessionEvent {
    SessionEvent::LlmUsage(SessionLlmUsageEvent {
        request_id: id.as_bytes().to_vec(),
        role: role.as_bytes().to_vec(),
        model: MODEL.as_bytes().to_vec(),
        usage: Some(Arc::new(TokenUsage {
            input_tokens: Some(input),
            cache_read_input_tokens: Some(read),
            cache_creation_input_tokens: Some(write),
            output_tokens: Some(output),
            ..TokenUsage::default()
        })),
        source: b"local-proxy".to_vec(),
        started_at_ms: completed.saturating_sub(5),
        completed_at_ms: completed,
        ..Default::default()
    })
}

/// The turn's `TurnComplete` as the agent reports it (its input and output
/// counts): what the replaced turn sum added up.
fn turn(input: u64, output: u64) -> ah_core::SessionEvent {
    ah_core::SessionEvent::TurnComplete {
        stop_reason: "end_turn".to_string(),
        input_tokens: input,
        output_tokens: output,
        ts: chrono::Utc::now(),
    }
}

/// Every cell of the frame, one string per row.
fn render(session: &mut SwitchableSession) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
    session.render(&mut terminal).expect("render");
    let buffer = terminal.backend().buffer();
    (0..HEIGHT)
        .map(|y| (0..WIDTH).map(|x| buffer[(x, y)].symbol()).collect())
        .collect()
}

fn status_row(session: &mut SwitchableSession) -> String {
    render(session).pop().expect("a last row")
}

/// The `N% ctx` the status row shows, read off the rendered row.
fn shown_percent(session: &mut SwitchableSession) -> Option<u8> {
    let row = status_row(session);
    let words: Vec<&str> = row.split_whitespace().collect();
    words
        .windows(2)
        .find(|pair| pair[1] == "ctx")
        .and_then(|pair| pair[0].strip_suffix('%'))
        .and_then(|n| n.parse().ok())
}

/// The column of `N% ctx`'s first cell in the status row.
fn context_column(session: &mut SwitchableSession) -> u16 {
    let row = status_row(session);
    let byte = row.find("% ctx").expect("`N% ctx` in the row");
    let start = row[..byte].rfind(' ').map_or(0, |i| i + 1);
    // Every cell before it is one column wide (the row's glyphs are).
    row[..start].chars().count() as u16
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

/// What crossterm reports for byte 0x1E (`Ctrl+^` / `Ctrl+6`), the leader.
fn leader() -> KeyEvent {
    KeyEvent::new(KeyCode::Char('6'), KeyModifiers::CONTROL)
}

/// The rows of the breakdown as text, `label value`.
fn breakdown_texts(session: &SwitchableSession) -> Vec<String> {
    session
        .activity()
        .context_breakdown()
        .rows()
        .into_iter()
        .map(|row| match row.kind {
            BreakdownRowKind::Figure => format!("{} {}", row.label, row.value),
            _ => row.label,
        })
        .collect()
}

/// Whether `frame` shows `text` with runs of spaces collapsed.
fn shows(frame: &[String], text: &str) -> bool {
    let collapse = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let wanted = collapse(text);
    frame.iter().any(|row| collapse(row).contains(&wanted))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// LRC-AREQ3: `N% ctx` is the last main request over the model's window. It
/// is shown from the first frame of the live recorder (0% before any
/// request), follows each main request, ignores a subagent and an auxiliary
/// request that complete after it, and drops after a compaction to the size
/// of the first main request that follows. The vacuity guard: the agent's
/// turn counts sum to 42% where the last request is 22%, and the subagent
/// request alone is 82%, so a figure built on either reads differently.
#[test]
fn ctx_follows_the_last_main_request_and_drops_after_a_compaction() {
    let mut log = TestLog::new("ctx_follows_the_last_main_request_and_drops_after_a_compaction");
    let mut session = live_session();
    assert_eq!(
        shown_percent(&mut session),
        Some(0),
        "{}",
        status_row(&mut session)
    );

    // Two main turns: 40,000 then 44,000 tokens of a 200K window.
    let steps: Vec<(Vec<ah_core::SessionEvent>, SessionEvent, u8)> = vec![
        (
            vec![turn(39_000, 1_000)],
            usage("req_main-1", "main", [2_000, 30_000, 7_000, 1_000], 10),
            20,
        ),
        (
            vec![turn(43_000, 1_000)],
            usage("req_main-2", "main", [1_000, 40_000, 2_000, 1_000], 20),
            22,
        ),
        // A subagent request after it (164,000 tokens: 82% on its own) and
        // an auxiliary call change nothing.
        (
            vec![],
            usage("req_sub-1", "subagent", [5_000, 150_000, 0, 9_000], 30),
            22,
        ),
        (
            vec![],
            usage("req_aux-1", "auxiliary", [500, 0, 0, 20], 40),
            22,
        ),
        // The conversation grows to 153,000 tokens, 77%.
        (
            vec![turn(151_000, 2_000)],
            usage("req_main-3", "main", [1_000, 140_000, 10_000, 2_000], 50),
            77,
        ),
        // The compaction itself does not change it ...
        (
            vec![],
            usage(
                "req_compact-1",
                "compaction",
                [1_000, 150_000, 0, 6_000],
                60,
            ),
            77,
        ),
        // ... the first main request after it does: 16,000 tokens, 8%.
        (
            vec![turn(15_000, 1_000)],
            usage("req_main-4", "main", [3_000, 0, 12_000, 1_000], 70),
            8,
        ),
    ];
    let mut turn_sum = 0u64;
    for (turns, record, expected) in steps {
        for event in &turns {
            if let ah_core::SessionEvent::TurnComplete {
                input_tokens,
                output_tokens,
                ..
            } = event
            {
                turn_sum += input_tokens + output_tokens;
            }
            session.feed_session_event(event);
        }
        assert!(
            session.feed_contract_session_event(record),
            "a new request changes the view"
        );
        let row = status_row(&mut session);
        log.line(format!("turn sum {turn_sum}: {row:?}"));
        assert_eq!(shown_percent(&mut session), Some(expected), "{row:?}");
        if turn_sum == 84_000 {
            // The vacuity guard: the turn sum reads 42%, not the 22% shown.
            assert_eq!(turn_sum * 100 / 200_000, 42);
            assert!(!row.contains("42% ctx"), "{row:?}");
        }
    }
    // The compaction is listed with the occupancy before and after it.
    let texts = breakdown_texts(&session);
    log.line(format!("{texts:#?}"));
    assert!(
        texts.contains(&"#1 77% \u{2192} 8%".to_string()),
        "{texts:#?}"
    );
    assert!(texts.contains(&"Occupancy 8% of 200K (16,000 tokens)".to_string()));
}

/// SVSB-AREQ3, § Popups: a click on `N% ctx` in the native live recorder
/// opens the context breakdown above the row, which takes every key (none
/// reaches the agent) until `Esc` closes it; a click outside closes it too.
#[test]
fn clicking_ctx_opens_the_breakdown_popup() {
    let mut log = TestLog::new("clicking_ctx_opens_the_breakdown_popup");
    let mut session = live_session();
    session.feed_contract_session_event(usage(
        "req_main-1",
        "main",
        [1_000, 40_000, 2_000, 1_000],
        10,
    ));
    let mut switch = NoSwitch;
    let tracking = AgentMouseTracking::default();

    let before = render(&mut session);
    assert!(!shows(&before, "Occupancy"), "no popup before the click");
    let column = context_column(&mut session);
    let row = HEIGHT - 1;
    session
        .handle_live_mouse(left_click(column, row), tracking, &mut switch)
        .expect("click");
    assert!(
        session.context_popup_open(),
        "the click opened the breakdown"
    );
    let frame = render(&mut session);
    for line in &frame {
        log.line(line.trim_end());
    }
    for text in breakdown_texts(&session) {
        assert!(shows(&frame, &text), "the popup shows {text:?}");
    }
    assert!(shows(&frame, "Occupancy 22% of 200K (44,000 tokens)"));
    assert!(shows(&frame, "Cached 40,000 (91%)"));
    // It expands upward from the row, which stays drawn.
    let last = frame.last().expect("last row");
    assert!(last.contains("22% ctx"), "{last:?}");

    // It takes every key; Esc closes it.
    let typed = session
        .handle_live_key(key(KeyCode::Char('x')), false, &mut switch)
        .expect("key");
    assert_eq!(typed, LiveKeyOutcome::Consumed, "no key reaches the agent");
    assert!(session.context_popup_open());
    session.handle_live_key(key(KeyCode::Esc), false, &mut switch).expect("esc");
    assert!(!session.context_popup_open(), "Esc closed it");
    assert!(!shows(&render(&mut session), "Occupancy"));

    // A click outside it closes it.
    session
        .handle_live_mouse(left_click(column, row), tracking, &mut switch)
        .expect("click");
    render(&mut session);
    assert!(session.context_popup_open());
    session
        .handle_live_mouse(left_click(0, 0), tracking, &mut switch)
        .expect("click outside");
    assert!(!session.context_popup_open(), "a click outside closed it");
}

/// SVSB-AREQ3, LRK-AREQ2: the leader followed by `c`
/// (`keys:show-context-breakdown`) opens the breakdown in the native live
/// recorder, and the command palette lists it with that sequence. A bare `c`
/// is the agent's.
#[test]
fn the_leader_and_the_palette_open_the_breakdown() {
    let mut session = live_session();
    let mut switch = NoSwitch;

    assert!(
        matches!(
            session
                .handle_live_key(key(KeyCode::Char('c')), false, &mut switch)
                .expect("bare c"),
            LiveKeyOutcome::Forward(_)
        ),
        "a bare c is the agent's"
    );
    assert!(!session.context_popup_open());
    session.handle_live_key(leader(), false, &mut switch).expect("leader");
    let outcome = session.handle_live_key(key(KeyCode::Char('c')), false, &mut switch).expect("c");
    assert_eq!(outcome, LiveKeyOutcome::Consumed);
    assert!(
        session.context_popup_open(),
        "leader c opened the breakdown"
    );
    session.handle_live_key(key(KeyCode::Esc), false, &mut switch).expect("esc");
    assert!(!session.context_popup_open());

    session.handle_live_key(leader(), false, &mut switch).expect("leader");
    session.handle_live_key(key(KeyCode::Char('?')), false, &mut switch).expect("?");
    let entry = session
        .palette()
        .expect("palette")
        .entries()
        .into_iter()
        .find(|e| e.name == "Show the context breakdown")
        .map(|e| e.keys.clone());
    assert_eq!(entry.as_deref(), Some("Ctrl+6 c"));
    for c in "context breakdown".chars() {
        session
            .handle_live_key(key(KeyCode::Char(c)), false, &mut switch)
            .expect("type");
    }
    session.handle_live_key(key(KeyCode::Enter), false, &mut switch).expect("enter");
    assert!(session.palette().is_none());
    assert!(session.context_popup_open(), "the palette entry opened it");
}

/// SVSB-AREQ3, LRK-AREQ2: `F2` is not a follower of the leader in the native
/// live recorder. A bare `F2` is the agent's, and the leader followed by `F2`
/// opens nothing (it is discarded like any key bound to no command). In the
/// Agent Activity view `F2` still toggles the context sidebar.
#[test]
fn f2_is_not_the_breakdowns_follower_in_the_native_view() {
    let mut session = live_session();
    let mut switch = NoSwitch;

    assert!(
        matches!(
            session
                .handle_live_key(key(KeyCode::F(2)), false, &mut switch)
                .expect("bare F2"),
            LiveKeyOutcome::Forward(_)
        ),
        "a bare F2 is the agent's"
    );
    assert!(!session.context_popup_open());
    session.handle_live_key(leader(), false, &mut switch).expect("leader");
    let outcome = session.handle_live_key(key(KeyCode::F(2)), false, &mut switch).expect("F2");
    assert_eq!(
        outcome,
        LiveKeyOutcome::Consumed,
        "the follower is discarded"
    );
    assert!(!session.leader_pending(), "F2 ended leader mode");
    assert!(
        !session.context_popup_open(),
        "leader F2 no longer opens the breakdown"
    );
    assert!(
        !session.activity().context_sidebar_visible(),
        "nor the hidden Activity view's sidebar"
    );

    // In the Agent Activity view F2 stays the sidebar key: bare and after the
    // leader alike, it toggles the sidebar and opens no popup.
    session.toggle(&mut switch).expect("toggle");
    session
        .handle_live_key(key(KeyCode::F(2)), false, &mut switch)
        .expect("bare F2");
    assert!(
        session.activity().context_sidebar_visible(),
        "bare F2 opened the sidebar"
    );
    session.handle_live_key(leader(), false, &mut switch).expect("leader");
    session
        .handle_live_key(key(KeyCode::F(2)), false, &mut switch)
        .expect("leader F2");
    assert!(
        !session.activity().context_sidebar_visible(),
        "leader F2 closed it"
    );
    assert!(!session.context_popup_open(), "F2 opens no popup there");
}

/// § Context breakdown: the Agent Activity view's `F2` context sidebar shows
/// the same content as the native popup, read from the same view model, and
/// its status row the same `N% ctx`.
#[test]
fn the_activity_sidebar_shows_the_same_breakdown() {
    let mut log = TestLog::new("the_activity_sidebar_shows_the_same_breakdown");
    let mut session = live_session();
    let mut switch = NoSwitch;
    session.feed_contract_session_event(usage(
        "req_main-1",
        "main",
        [1_000, 150_000, 9_000, 2_000],
        10,
    ));
    session.feed_contract_session_event(usage(
        "req_compact-1",
        "compaction",
        [1_000, 160_000, 0, 6_000],
        20,
    ));
    session.feed_contract_session_event(usage("req_main-2", "main", [3_000, 0, 12_000, 1_000], 30));
    let texts = breakdown_texts(&session);

    session.toggle(&mut switch).expect("toggle");
    assert!(session.active().is_activity());
    session.handle_live_key(key(KeyCode::F(2)), false, &mut switch).expect("F2");
    assert!(session.activity().context_sidebar_visible());
    let frame = render(&mut session);
    for line in &frame {
        log.line(line.trim_end());
    }
    assert!(frame.last().expect("row").contains("8% ctx"));
    for text in &texts {
        assert!(shows(&frame, text), "the sidebar shows {text:?}");
    }
    assert!(shows(&frame, "#1 81% \u{2192} 8%"));
}

// ---------------------------------------------------------------------------
// The views that read a session's usage records from a recording or from the
// session's event stream (SVSB-AREQ3: "whenever a usage source is attached")
// ---------------------------------------------------------------------------

/// Write a recording the way the recorder writes one (`ah_recorder`'s writer;
/// every session event a JSON contract `SessionEvent` in an `AgentEvent`
/// record tagged by `session_event_kind_tag`): some terminal output, then
/// `events`.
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

/// The fixture's requests as a recording holds them, the session's other
/// events around them.
fn fixture_events() -> Vec<SessionEvent> {
    vec![
        SessionEvent::thought("thinking".to_string(), None, 1),
        usage("req_main-1", "main", [2_000, 30_000, 7_000, 1_000], 10),
        usage("req_main-2", "main", [1_000, 40_000, 2_000, 1_000], 20),
        usage("req_sub-1", "subagent", [5_000, 150_000, 0, 9_000], 30),
    ]
}

/// The session the post-record viewer builds (`SwitchableSession::new`, as
/// `agent_session_loop::build_viewer_session` does), not the live recorder:
/// it attaches no usage source of its own.
fn post_record_session() -> SwitchableSession {
    let settings = Settings::default();
    let native = make_native(&settings, SessionViewerMode::SessionReview);
    let activity = AgentSessionViewModel::new(
        "context-occupancy",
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
    SwitchableSession::new(
        ah_tui::switchable::ActiveUi::Native,
        native,
        activity,
        config.clone(),
        config,
        settings,
        Theme::default(),
        true,
    )
}

/// The native post-record viewer reads the recording's usage records (what
/// `record.rs` hands the viewer, `recorded_usage_event_feed`), and they reach
/// its status row through the path every view's events take: `22% ctx`, the
/// last main request, which the subagent request after it does not change.
/// The `.ahr` replay viewer (`ah agent replay --viewer`, which the dashboard
/// opens for a finished session) reads the same records to the same figure.
/// Without them neither shows a figure.
#[test]
fn the_post_record_and_replay_viewers_read_the_recordings_usage_records() {
    let mut log =
        TestLog::new("the_post_record_and_replay_viewers_read_the_recordings_usage_records");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("session.ahr");
    write_recording(&path, &fixture_events());

    let mut session = post_record_session();
    assert_eq!(
        shown_percent(&mut session),
        None,
        "no usage source before the records"
    );
    let feed = ah_tui::record::recorded_usage_event_feed(&path).expect("the recording's records");
    let mut fed = 0;
    for event in feed.try_iter() {
        assert!(
            matches!(event, ah_core::SessionEvent::LlmUsage { .. }),
            "{event:?}"
        );
        session.feed_session_event(&event);
        fed += 1;
    }
    let row = status_row(&mut session);
    log.line(format!("post-record row: {row:?}"));
    assert_eq!(
        fed, 3,
        "the recording's three usage records, not its other events"
    );
    assert_eq!(shown_percent(&mut session), Some(22), "{row:?}");

    let replay = ah_tui::replay::recording_context_percent(
        &ah_recorder::AhrReader::new(&path)
            .and_then(|mut reader| reader.read_all_events())
            .expect("read the recording"),
    );
    assert_eq!(replay, Some(22), "the replay viewer's figure");
}

/// A recording made before the recorder wrote usage records has no usage
/// source: the post-record viewer and the replay viewer show no `N% ctx`
/// (SVSB-AREQ3), rather than a 0% they do not know.
#[test]
fn a_recording_without_usage_records_shows_no_ctx() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("old.ahr");
    write_recording(
        &path,
        &[SessionEvent::thought("thinking".to_string(), None, 1)],
    );
    assert!(ah_tui::record::recorded_usage_event_feed(&path).is_none());
    let events = ah_recorder::AhrReader::new(&path)
        .and_then(|mut reader| reader.read_all_events())
        .expect("read the recording");
    assert_eq!(ah_tui::replay::recording_context_percent(&events), None);
    let mut session = post_record_session();
    let row = status_row(&mut session);
    assert!(!row.contains("% ctx"), "{row:?}");
}

/// `ah session view` folds the session's event history and live stream (the
/// daemon's or the hub's, which carry `llm_usage` since M2) into the Agent
/// Activity model through `ah_core::session_event_from_contract`, as the
/// catch-up hydration does: the usage records arrive as usage records, so the
/// view's `N% ctx` is the last main request.
#[test]
fn the_session_event_stream_carries_usage_records_to_the_view() {
    let contract = fixture_events();
    let converted: Vec<ah_core::SessionEvent> =
        contract.iter().cloned().map(ah_core::session_event_from_contract).collect();
    assert_eq!(
        converted
            .iter()
            .filter(|event| matches!(event, ah_core::SessionEvent::LlmUsage { .. }))
            .count(),
        3,
        "{converted:?}"
    );
    let model = ah_tui::view_model::hydrate_agent_session_view_model(
        "session-view",
        &contract,
        20,
        Settings::default(),
        Theme::default(),
        std::sync::Arc::new(ah_tui::clock::SystemClock),
    );
    assert_eq!(model.context_percent_opt(), Some(22));
    assert_eq!(
        model.activity().len(),
        1,
        "the thought is the one timeline row; the records add none: {:?}",
        model.activity()
    );
}

/// SVSB-AREQ3 in the `.ahr` replay viewer (`ah agent replay --viewer`, the
/// standalone `ViewerEventLoop` the dashboard opens for a finished session):
/// a click on `N% ctx`, at the cells the status row registered for it, opens
/// the same breakdown popup from the recording's usage source; it takes every
/// key, `Esc` closes it, and a click outside closes it too. No key opens it:
/// `F2` is the Agent Activity view's sidebar key, not this viewer's.
#[test]
fn the_replay_viewer_opens_the_breakdown_on_a_click() {
    use ah_tui::ViewerContextBreakdown;
    let mut log = TestLog::new("the_replay_viewer_opens_the_breakdown_on_a_click");
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("session.ahr");
    write_recording(&path, &fixture_events());
    let events = ah_recorder::AhrReader::new(&path)
        .and_then(|mut reader| reader.read_all_events())
        .expect("read the recording");

    let settings = Settings::default();
    let mut view_model = make_native(&settings, SessionViewerMode::SessionReview);
    let mut context = ViewerContextBreakdown::new(ah_tui::replay::recording_usage(&events));
    context.apply_to(&mut view_model);
    let theme = Theme::default();
    let mut frame_of = |context: &mut ViewerContextBreakdown| -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT)).expect("terminal");
        terminal.draw(|f| context.render(f, &mut view_model, &theme)).expect("draw");
        let buffer = terminal.backend().buffer();
        (0..HEIGHT)
            .map(|y| (0..WIDTH).map(|x| buffer[(x, y)].symbol()).collect())
            .collect()
    };

    let frame = frame_of(&mut context);
    let row = frame.last().expect("status row").clone();
    log.line(format!("status row: {row:?}"));
    assert!(row.contains("22% ctx"), "{row:?}");
    assert!(!shows(&frame, "Occupancy"), "no popup before the click");
    let byte = row.find("22% ctx").expect("segment");
    let column = row[..byte].chars().count() as u16;

    assert!(
        context.handle_click(column, HEIGHT - 1),
        "the click on `N% ctx` is taken"
    );
    assert!(context.popup_open());
    let frame = frame_of(&mut context);
    for line in &frame {
        log.line(line.trim_end());
    }
    assert!(
        shows(&frame, "Occupancy 22% of 200K (44,000 tokens)"),
        "the popup is drawn"
    );
    assert!(
        frame.last().expect("row").contains("22% ctx"),
        "above the row"
    );

    // It takes every key; Esc closes it.
    assert!(
        context.handle_key(&key(KeyCode::Char('q'))),
        "`q` does not quit under the popup"
    );
    assert!(context.popup_open());
    assert!(context.handle_key(&key(KeyCode::Esc)));
    assert!(!context.popup_open(), "Esc closed it");
    assert!(!shows(&frame_of(&mut context), "Occupancy"));

    // F2 does not open it; a click does, and a click outside closes it.
    assert!(
        !context.handle_key(&key(KeyCode::F(2))),
        "F2 is not this viewer's key"
    );
    assert!(!context.popup_open(), "F2 opened nothing");
    assert!(context.handle_click(column, HEIGHT - 1));
    frame_of(&mut context);
    assert!(context.popup_open());
    assert!(context.handle_click(0, 0));
    assert!(!context.popup_open(), "a click outside closed it");
    // A click elsewhere on the row is not the segment's.
    frame_of(&mut context);
    assert!(!context.handle_click(0, HEIGHT - 1));
    assert!(!context.popup_open());
}
