// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TUI-level tests for the `ah session view` interactive native session viewer
//! over a live in-process follower (Session-Sharing **M12**).
//!
//! These exercise the three seams the launch path relies on, headlessly:
//!
//! 1. **Live output → viewer render.** PTY bytes fed via
//!    `SwitchableSession::feed_pty_bytes` (the same call the loop's live-follower
//!    select arm makes) land in the native vt100 grid and render through the
//!    `TestBackend`, and `has_native_view()` stays `true` so the F4 switch to the
//!    Agent Activity view remains reachable.
//! 2. **Keystroke forwarding.** With a keystroke sink attached, keys pressed on
//!    the native view are encoded to terminal bytes and pushed to the sink (→ the
//!    follower's `Keystrokes` writer in production).
//! 3. **Share seam.** Ctrl+Alt+S opens the Share popup even though the native
//!    SessionViewer is the *initial* active UI (the state `ah session view`
//!    starts in), and `build_follower_session_view_deps` threads the REST client
//!    + session id in so the popup mints live.
//!
//! @tag session-sharing tui

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use ah_recorder::TerminalState;
use ah_tui::settings::Settings;
use ah_tui::switchable::{ActiveUi, SwitchableSession, TerminalModeSwitch, encode_key_to_bytes};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Default)]
struct RecordingSwitch;
impl TerminalModeSwitch for RecordingSwitch {
    fn set_alternate_screen(&mut self, _on: bool) -> std::io::Result<()> {
        Ok(())
    }
    fn set_mouse_capture(&mut self, _on: bool) -> std::io::Result<()> {
        Ok(())
    }
    fn set_bracketed_paste(&mut self, _on: bool) -> std::io::Result<()> {
        Ok(())
    }
}

fn native_config() -> TerminalConfig {
    TerminalConfig {
        alternate_screen: true,
        mouse_capture: true,
        bracketed_paste: true,
        ..TerminalConfig::minimal()
    }
}

fn activity_config() -> TerminalConfig {
    TerminalConfig {
        alternate_screen: false,
        mouse_capture: false,
        bracketed_paste: true,
        ..TerminalConfig::minimal()
    }
}

fn make_native(width: u16, height: u16) -> SessionViewerViewModel {
    use ah_core::WorkspaceFilesEnumerator;
    use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};

    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(ah_repo::VcsRepo::new(std::path::PathBuf::from(".")).unwrap());
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
    let workspace_terms: Arc<dyn ah_core::WorkspaceTermsEnumerator> = Arc::new(
        ah_core::DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    let autocomplete_deps = Arc::new(AutocompleteDependencies {
        workspace_files,
        workspace_workflows,
        workspace_terms,
        settings: Settings::default(),
    });
    let task_entry = SessionViewerViewModel::build_task_entry_view_model(
        &autocomplete_deps,
        "sv-native",
        None,
        &Theme::default(),
    );
    let terminal_state = TerminalState::new_with_scrollback(height, width, 100_000);
    let mut vm = SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(terminal_state)),
        width,
        height,
        autocomplete_deps,
        SessionViewerMode::LiveRecording,
        Theme::default(),
    );
    vm.hide_task_entry();
    vm
}

fn make_session(initial: ActiveUi) -> SwitchableSession {
    let native = make_native(100, 30);
    let activity = AgentSessionViewModel::new(
        "sv-session",
        Vec::new(),
        20,
        Settings::default(),
        None,
        Theme::default(),
    );
    SwitchableSession::new(
        initial,
        native,
        activity,
        native_config(),
        activity_config(),
        Settings::default(),
        Theme::default(),
        true,
    )
}

fn buffer_text(backend: &TestBackend) -> String {
    let buf = backend.buffer();
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf.cell((x, y)).unwrap().symbol());
        }
        out.push('\n');
    }
    out
}

/// Seam 1: live PTY output fed into the viewer renders, and the native view
/// remains switchable.
#[test]
fn feed_pty_bytes_renders_and_keeps_native_view() {
    let mut session = make_session(ActiveUi::Native);
    assert!(
        session.has_native_view(),
        "record/replay path exposes a native view"
    );

    // The same call the loop's live-follower select arm makes for each PtyData
    // chunk decoded by the in-process follower.
    session.feed_pty_bytes(b"PROXIED-REMOTE-OUTPUT\r\n");
    {
        // Pin to the top so the seeded line is on-screen deterministically.
        let n = session.native_mut();
        n.auto_follow = false;
        n.scroll_offset = ah_recorder::LineIndex(0);
    }

    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    session.render(&mut terminal).unwrap();
    let text = buffer_text(terminal.backend());
    assert!(
        text.contains("PROXIED-REMOTE-OUTPUT"),
        "native grid should show the proxied recorder output; got:\n{text}"
    );
}

/// Seam 2: with a keystroke sink attached, keys typed on the native view are
/// encoded and forwarded (interactive shared session).
#[test]
fn native_key_forwards_encoded_bytes_to_sink() {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let mut session = make_session(ActiveUi::Native);
    session.set_keystroke_tx(tx);
    assert!(session.has_live_follower());

    let mut switch = RecordingSwitch;

    // A printable char forwards its UTF-8 byte.
    session
        .handle_key(
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
            &mut switch,
        )
        .unwrap();
    assert_eq!(rx.try_recv().unwrap(), b"x".to_vec());

    // Enter forwards CR.
    session
        .handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut switch,
        )
        .unwrap();
    assert_eq!(rx.try_recv().unwrap(), b"\r".to_vec());

    // Up arrow forwards its ANSI sequence (agent prompt history), NOT a local
    // scroll, when a follower is attached.
    session
        .handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), &mut switch)
        .unwrap();
    assert_eq!(rx.try_recv().unwrap(), b"\x1b[A".to_vec());

    // Ctrl+C forwards the ETX control byte.
    session
        .handle_key(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &mut switch,
        )
        .unwrap();
    assert_eq!(rx.try_recv().unwrap(), vec![0x03]);
}

/// The key encoder itself covers the common cases directly.
#[test]
fn encode_key_covers_printable_control_and_nav() {
    let enc = |code, mods| encode_key_to_bytes(&KeyEvent::new(code, mods));
    assert_eq!(
        enc(KeyCode::Char('A'), KeyModifiers::NONE),
        Some(b"A".to_vec())
    );
    assert_eq!(
        enc(KeyCode::Char('a'), KeyModifiers::CONTROL),
        Some(vec![0x01])
    );
    assert_eq!(enc(KeyCode::Tab, KeyModifiers::NONE), Some(b"\t".to_vec()));
    assert_eq!(
        enc(KeyCode::Backspace, KeyModifiers::NONE),
        Some(vec![0x7f])
    );
    assert_eq!(enc(KeyCode::Esc, KeyModifiers::NONE), Some(vec![0x1b]));
    assert_eq!(
        enc(KeyCode::Left, KeyModifiers::NONE),
        Some(b"\x1b[D".to_vec())
    );
    // A bare modifier / unmapped key yields nothing to forward.
    assert_eq!(enc(KeyCode::F(5), KeyModifiers::NONE), None);
}

/// Seam 3a: Ctrl+Alt+S opens the Share popup from the native-initial state that
/// `ah session view` starts in, surfacing the Activity UI so it renders.
#[test]
fn ctrl_alt_s_opens_share_from_native_initial_state() {
    let mut session = make_session(ActiveUi::Native);
    session.activity_mut().set_session_id("sess-view-42");
    assert!(session.activity().share_modal().is_none());

    let mut switch = RecordingSwitch;
    session
        .handle_key(
            KeyEvent::new(
                KeyCode::Char('s'),
                KeyModifiers::CONTROL | KeyModifiers::ALT,
            ),
            &mut switch,
        )
        .unwrap();

    assert!(
        session.activity().share_modal().is_some(),
        "Ctrl+Alt+S must open the Share popup even when the native view is active"
    );
    assert_eq!(
        session.active(),
        ActiveUi::Activity,
        "opening Share surfaces the Activity UI so the popup renders"
    );
}

// ── The `ah session view` launch path, end to end through its deps ──────────
//
// `issues/2026-10-12-session-view-never-paints-follower-output.org`: the
// switchable session `run_session_viewer` built from
// `build_follower_session_view_deps` opened the native view as a *review* of
// a finished recording — a `New Task` composer over a terminal scrolled to its
// first row, so the follower's output landed below the viewport and was never
// shown — and its Agent Activity view had no event source, no agent name and
// the placeholder title `mock-agent session`. These tests build the session
// through the same factory the loop uses
// (`agent_session_loop::build_session_viewer_switchable`), so they hold the
// launch path itself rather than a hand-assembled session.

use ah_tui::agent_session_loop::{
    build_follower_session_view_deps, build_session_viewer_switchable,
};
use ah_tui::session_viewer_deps::AgentSessionDependencies;

/// `build_follower_session_view_deps` as `ah session view` calls it, with the
/// channels' far ends kept alive for the test.
struct FollowerDeps {
    deps: AgentSessionDependencies,
    _pty_tx: crossbeam_channel::Sender<Vec<u8>>,
    _keystroke_rx: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
    _floor_tx: crossbeam_channel::Sender<u64>,
}

fn follower_deps() -> FollowerDeps {
    let client = ah_rest_client::RestClient::from_url(
        "http://127.0.0.1:1",
        ah_rest_client::AuthConfig::default(),
    )
    .expect("build rest client");
    let (pty_tx, pty_rx) = crossbeam_channel::unbounded::<Vec<u8>>();
    let (keystroke_tx, keystroke_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<u8>>();
    let (floor_tx, floor_rx) = crossbeam_channel::unbounded::<u64>();
    let deps = build_follower_session_view_deps(
        Arc::new(client),
        "sess-follow-1",
        pty_rx,
        keystroke_tx,
        None,
        None,
        floor_rx,
    );
    FollowerDeps {
        deps,
        _pty_tx: pty_tx,
        _keystroke_rx: keystroke_rx,
        _floor_tx: floor_tx,
    }
}

fn user_input(content: &str) -> ah_core::SessionEvent {
    ah_core::SessionEvent::UserInput {
        author: "user".to_string(),
        content: content.to_string(),
        ts: chrono::Utc::now(),
    }
}

/// The native view of a followed session is a live terminal: no task
/// composer, and the newest output on screen as it arrives.
#[test]
fn follower_native_view_paints_live_output_at_the_bottom() {
    let follower = follower_deps();
    let mut session = build_session_viewer_switchable(&follower.deps);
    assert_eq!(session.active(), ActiveUi::Native);
    assert!(session.has_native_view());

    for i in 0..40 {
        session.feed_pty_bytes(format!("follower-marker {i}\r\n").as_bytes());
    }
    let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
    session.render(&mut terminal).unwrap();
    let text = buffer_text(terminal.backend());
    assert!(
        text.contains("follower-marker 39"),
        "the newest follower output must be on screen; got:\n{text}"
    );
    assert!(
        !text.contains("New Task"),
        "a followed live session shows its terminal, not a task composer; got:\n{text}"
    );

    // Output that arrives later is followed too.
    session.feed_pty_bytes(b"follower-later-output\r\n");
    session.render(&mut terminal).unwrap();
    let text = buffer_text(terminal.backend());
    assert!(
        text.contains("follower-later-output"),
        "the native view must follow output arriving after the first frame; got:\n{text}"
    );
}

/// The follower's grid starts empty: the follower's backlog replays the
/// session's terminal from its start, so a seeded blank screen would only push
/// the real output down by a screenful.
#[test]
fn follower_native_view_starts_without_a_blank_screen_of_rows() {
    let follower = follower_deps();
    let mut session = build_session_viewer_switchable(&follower.deps);
    session.feed_pty_bytes(b"first-line\r\n");
    assert!(
        session.native_total_rows() <= follower.deps.viewer_config.terminal_rows as usize,
        "one line of output must not follow a screenful of blank rows ({} rows)",
        session.native_total_rows()
    );
}

/// A followed agent draws for its own terminal's width. Fed into the
/// follower's default 120-column grid, a line of a 197-column agent wrapped
/// at column 120, and every cursor-addressed redraw after it landed in the
/// wrong place: the scrambled view the operator reported (2026-11-05). Sized
/// to the agent's grid, the line stays one line.
#[test]
fn follower_native_grid_takes_the_agents_size() {
    let follower = follower_deps();
    let mut session = build_session_viewer_switchable(&follower.deps);
    session.resize_native_grid(197, 20);
    let wide = format!("{}{}", "A".repeat(150), "B".repeat(40));
    session.feed_pty_bytes(format!("{wide}\r\n").as_bytes());
    // A cursor-addressed redraw at a column past the old width.
    session.feed_pty_bytes(b"\x1b[1;160HXYZ");
    let mut terminal = Terminal::new(TestBackend::new(200, 25)).unwrap();
    session.render(&mut terminal).unwrap();
    let text = buffer_text(terminal.backend());
    let expected = format!("{}{}XYZ{}", "A".repeat(150), "B".repeat(9), "B".repeat(28));
    assert!(
        text.lines().any(|line| line.contains(&expected)),
        "the agent's 197-column line must be one row, redrawn in place; got:\n{text}"
    );
}

/// A followed session keeps its native view while its Agent Activity view is
/// fed the session's structured events, and the Activity view names the
/// session's agent in its title and its switch affordance.
#[test]
fn follower_activity_view_is_fed_and_named_while_the_native_view_stays() {
    let mut follower = follower_deps();
    let (event_tx, event_rx) = crossbeam_channel::unbounded::<ah_core::SessionEvent>();
    follower.deps.live_session_event_rx = Some(event_rx);
    follower.deps.agent_display_name = Some("Claude".to_string());
    let mut session = build_session_viewer_switchable(&follower.deps);
    assert!(
        session.has_native_view(),
        "a live structured event stream must not take the native view away from a follower"
    );
    assert_eq!(session.active(), ActiveUi::Native);

    // The loop folds every event it receives, whichever view is shown.
    event_tx.send(user_input("caught-up-history-event")).unwrap();
    for event in follower.deps.live_session_event_rx.as_ref().unwrap().try_iter() {
        session.feed_session_event(&event);
    }

    let mut switch = RecordingSwitch;
    session.toggle(&mut switch).unwrap();
    assert_eq!(session.active(), ActiveUi::Activity);
    let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
    session.render(&mut terminal).unwrap();
    let text = buffer_text(terminal.backend());
    assert!(
        text.contains("caught-up-history-event"),
        "the Activity view must show the session's events; got:\n{text}"
    );
    let title = text.lines().find(|line| line.contains("Agent Activity")).unwrap_or_default();
    assert!(
        title.contains("Claude") && !text.contains("mock-agent session"),
        "the Activity title must name the session's agent; title line: {title:?}"
    );
    assert!(
        text.contains("Switch to Claude TUI"),
        "the Activity footer must name the agent's TUI; got:\n{text}"
    );

    session.toggle(&mut switch).unwrap();
    assert_eq!(
        session.active(),
        ActiveUi::Native,
        "the switch back must reach the terminal"
    );
}

/// A [`ratatui::backend::Backend`] with a primary and an alternate screen, as
/// a real terminal has: switching screens shows the other screen's own
/// content, not the last frame drawn.
struct TwoScreenBackend {
    primary: TestBackend,
    alternate: TestBackend,
    on_alternate: Rc<std::cell::Cell<bool>>,
}

impl TwoScreenBackend {
    /// The primary screen starts out holding what the shell showed before the
    /// viewer took over the alternate screen; every cell of it is `~` here, so
    /// any cell a frame leaves undrawn on it is visible.
    fn new(width: u16, height: u16, on_alternate: Rc<std::cell::Cell<bool>>) -> Self {
        use ratatui::backend::Backend as _;
        let mut primary = TestBackend::new(width, height);
        let mut shell = ratatui::buffer::Cell::default();
        shell.set_symbol("~");
        let cells: Vec<(u16, u16, ratatui::buffer::Cell)> = (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .map(|(x, y)| (x, y, shell.clone()))
            .collect();
        primary
            .draw(cells.iter().map(|(x, y, cell)| (*x, *y, cell)))
            .expect("fill the primary screen");
        Self {
            primary,
            alternate: TestBackend::new(width, height),
            on_alternate,
        }
    }

    fn screen(&mut self) -> &mut TestBackend {
        if self.on_alternate.get() {
            &mut self.alternate
        } else {
            &mut self.primary
        }
    }

    fn shown(&self) -> &TestBackend {
        if self.on_alternate.get() {
            &self.alternate
        } else {
            &self.primary
        }
    }
}

impl ratatui::backend::Backend for TwoScreenBackend {
    fn draw<'a, I>(&mut self, content: I) -> std::io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a ratatui::buffer::Cell)>,
    {
        self.screen().draw(content)
    }
    fn hide_cursor(&mut self) -> std::io::Result<()> {
        self.screen().hide_cursor()
    }
    fn show_cursor(&mut self) -> std::io::Result<()> {
        self.screen().show_cursor()
    }
    fn get_cursor_position(&mut self) -> std::io::Result<ratatui::layout::Position> {
        self.screen().get_cursor_position()
    }
    fn set_cursor_position<P: Into<ratatui::layout::Position>>(
        &mut self,
        position: P,
    ) -> std::io::Result<()> {
        self.screen().set_cursor_position(position)
    }
    fn clear(&mut self) -> std::io::Result<()> {
        self.screen().clear()
    }
    fn size(&self) -> std::io::Result<ratatui::layout::Size> {
        self.shown().size()
    }
    fn window_size(&mut self) -> std::io::Result<ratatui::backend::WindowSize> {
        self.screen().window_size()
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.screen().flush()
    }
}

/// Flips the [`TwoScreenBackend`]'s screen when the session switches the
/// alternate screen.
struct ScreenSwitch(Rc<std::cell::Cell<bool>>);
impl TerminalModeSwitch for ScreenSwitch {
    fn set_alternate_screen(&mut self, on: bool) -> std::io::Result<()> {
        self.0.set(on);
        Ok(())
    }
    fn set_mouse_capture(&mut self, _on: bool) -> std::io::Result<()> {
        Ok(())
    }
    fn set_bracketed_paste(&mut self, _on: bool) -> std::io::Result<()> {
        Ok(())
    }
}

/// The follower's native view is on the alternate screen and its Activity
/// view on the primary one. After a switch the whole frame must be drawn on
/// the screen now shown: drawing only the cells that differ from the previous
/// frame (which is on the *other* screen) left the primary screen's old
/// content in every cell the two frames share — the footer read
/// `Switch to Na ive TUI` in a 140-column terminal.
#[test]
fn switching_screens_draws_the_whole_frame_on_the_new_screen() {
    let mut follower = follower_deps();
    follower.deps.agent_display_name = Some("Claude".to_string());
    let mut session = build_session_viewer_switchable(&follower.deps);
    for i in 0..40 {
        session.feed_pty_bytes(format!("follower-marker {i}\r\n").as_bytes());
    }
    // `run_session_viewer` sets up the terminal for the initial (native) view.
    let on_alternate = Rc::new(std::cell::Cell::new(session.modes().alternate_screen));
    assert!(
        on_alternate.get(),
        "precondition: the native view is on the alternate screen"
    );
    let mut terminal = Terminal::new(TwoScreenBackend::new(140, 40, on_alternate.clone())).unwrap();
    let mut switch = ScreenSwitch(on_alternate.clone());
    let draw = |session: &mut SwitchableSession, terminal: &mut Terminal<TwoScreenBackend>| {
        // What the loop does before each frame.
        if session.take_screen_switched() {
            terminal.clear().unwrap();
        }
        session.render(terminal).unwrap();
    };

    draw(&mut session, &mut terminal);
    session.toggle(&mut switch).unwrap();
    assert!(
        !on_alternate.get(),
        "precondition: the native view is on the alternate screen and the Activity view on \
         the primary one"
    );
    draw(&mut session, &mut terminal);
    let shown = buffer_text(terminal.backend().shown());
    // What the frame drew, cell by cell, is what the screen shows.
    let mut expected = Terminal::new(TestBackend::new(140, 40)).unwrap();
    session.render(&mut expected).unwrap();
    assert_eq!(
        shown,
        buffer_text(expected.backend()),
        "the Activity view must be drawn whole on the primary screen"
    );
    assert!(shown.contains("Switch to Claude TUI"), "got:\n{shown}");

    session.toggle(&mut switch).unwrap();
    draw(&mut session, &mut terminal);
    let shown = buffer_text(terminal.backend().shown());
    assert!(
        shown.contains("follower-marker 39") && shown.contains("Switch to AH TUI"),
        "the native view must be drawn whole on the alternate screen; got:\n{shown}"
    );
}

/// The native view of a session with no live follower starts from a snapshot
/// of its recorded terminal (`native_terminal_seed`), replayed into a grid as
/// wide as the terminal is now. `build_follower_session_view_deps` is the
/// builder at hand; without its live PTY channel the seed path is the one a
/// recorded session takes. Lines of the frame scrollback captured wider than
/// the terminal are cut to its width, so the grid has one line per held line.
/// Before, a wider line wrapped into an extra line
/// (`issues/2026-11-09-the-terminal-snapshot-replays-wrap-a-frame-scrollback-line-wider-than-the-terminal-now.org`).
#[test]
fn the_native_view_seed_cuts_a_frame_line_wider_than_the_terminal_now() {
    let mut follower = follower_deps();
    follower.deps.live_pty_rx = None;
    follower.deps.viewer_config.terminal_cols = 20;
    follower.deps.viewer_config.terminal_rows = 4;
    let mut recorded = TerminalState::new_with_scrollback(3, 40, 100);
    // A 40-column frame, `中` across column 20 in the first line and ending
    // at it in the second, kept 40 columns wide by a full reset.
    recorded.process_data(
        format!(
            "{}\u{4e2d}{}\r\n{}\u{4e2d}{}\r\nshort",
            "a".repeat(19),
            "b".repeat(19),
            "c".repeat(18),
            "d".repeat(20)
        )
        .as_bytes(),
    );
    recorded.process_data(b"\x1bc");
    // Now 20 columns and one row: the frame's three lines and `after`.
    recorded.resize(20, 1);
    recorded.process_data(b"after");
    assert_eq!(recorded.total_output_lines_in_memory(), 4);
    follower.deps.recording_terminal_state = Rc::new(RefCell::new(recorded));

    let session = build_session_viewer_switchable(&follower.deps);
    let native = session.native().recording_terminal_state.borrow();
    let lines: Vec<String> = (0..native.total_output_lines_in_memory())
        .map(|i| native.line_content(ah_recorder::InMemoryLineIndex(i)))
        .collect();
    assert_eq!(
        lines,
        [
            "a".repeat(19),
            format!("{}\u{4e2d}", "c".repeat(18)),
            "short".to_string(),
            "after".to_string(),
        ],
        "one grid line per held line, cut to the terminal's width now"
    );
}
