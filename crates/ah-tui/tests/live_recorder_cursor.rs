// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hardware cursor of the live recorder's viewer
//! (`specs/ah-agent-record.md` §6.0.6, CUR-AREQ1..5; the reproduction is in
//! `issues/2026-11-03-the-live-viewer-shows-the-cursor-away-from-the-agents-input-line.org`).
//!
//! Layer: the real `SwitchableSession` the live `ah agent record` viewer
//! builds (`SwitchableSession::for_live_recording`), fed the agent's output
//! and rendered through a backend that records what ratatui does with the
//! cursor (a `TestBackend` underneath), no TTY. The real binary in tmux is
//! covered by `ah-cli`'s `recorder_terminal_input_e2e`
//! (`recorder_mirrors_the_agents_cursor`).
//!
//! The stand-in output is what an inline TUI writes: a prompt box drawn
//! with CUP, the cursor parked after `> ` with CUP, typed characters echoed
//! and the cursor moved after them.

use std::cell::RefCell;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use ah_mux_ah::cursor::CursorShape;
use ah_recorder::TerminalState;
use ah_tui::settings::Settings;
use ah_tui::switchable::{ActiveUi, SwitchableSession, TerminalModeSwitch};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use ratatui::Terminal;
use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
use ratatui::buffer::Cell;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Position, Size};

const WIDTH: u16 = 100;
const HEIGHT: u16 = 30;
/// The agent's terminal: every column, every row but the status bar's.
const AGENT_ROWS: u16 = HEIGHT - 1;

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
            let _ = writeln!(
                std::io::stderr(),
                "log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

// ---------------------------------------------------------------------------
// A backend that remembers whether ratatui shows the cursor
// ---------------------------------------------------------------------------

/// `TestBackend` keeps the cursor's visibility to itself; this keeps it too.
struct CursorProbe {
    inner: TestBackend,
    shown: bool,
}

impl Backend for CursorProbe {
    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        self.inner.draw(content)
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.shown = false;
        self.inner.hide_cursor()
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.shown = true;
        self.inner.show_cursor()
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        self.inner.get_cursor_position()
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        self.inner.set_cursor_position(position)
    }

    fn clear(&mut self) -> io::Result<()> {
        self.inner.clear()
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        self.inner.clear_region(clear_type)
    }

    fn size(&self) -> io::Result<Size> {
        self.inner.size()
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        self.inner.window_size()
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// One rendered frame: its rows and where ratatui left the cursor.
struct Frame {
    rows: Vec<Vec<String>>,
    /// The cursor's cell when ratatui shows it, `None` when it hides it.
    shown_at: Option<Position>,
}

impl Frame {
    fn row_text(&self, y: u16) -> String {
        self.rows[y as usize].concat()
    }

    fn symbol(&self, x: u16, y: u16) -> &str {
        &self.rows[y as usize][x as usize]
    }

    /// The first cell showing `symbol`.
    fn find(&self, symbol: &str) -> Option<Position> {
        self.rows.iter().enumerate().find_map(|(y, row)| {
            row.iter().position(|s| s == symbol).map(|x| Position::new(x as u16, y as u16))
        })
    }
}

fn render(log: &mut TestLog, what: &str, session: &mut SwitchableSession) -> Frame {
    let mut terminal = Terminal::new(CursorProbe {
        inner: TestBackend::new(WIDTH, HEIGHT),
        shown: false,
    })
    .unwrap();
    session.render(&mut terminal).unwrap();
    let probe = terminal.backend_mut();
    let shown_at = if probe.shown {
        Some(probe.get_cursor_position().unwrap())
    } else {
        None
    };
    let buffer = probe.inner.buffer();
    let rows: Vec<Vec<String>> = (0..HEIGHT)
        .map(|y| (0..WIDTH).map(|x| buffer.cell((x, y)).unwrap().symbol().to_string()).collect())
        .collect();
    log.line(format!("== {what}: cursor shown at {shown_at:?}"));
    for row in &rows {
        log.line(row.concat().trim_end());
    }
    Frame { rows, shown_at }
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

#[derive(Default)]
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

fn make_native(settings: &Settings) -> SessionViewerViewModel {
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
        settings: settings.clone(),
    });
    let task_entry = SessionViewerViewModel::build_task_entry_view_model(
        &autocomplete_deps,
        "live-cursor",
        None,
        &Theme::default(),
    );
    let terminal_state = TerminalState::new_with_scrollback(AGENT_ROWS, WIDTH, 100_000);
    SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(terminal_state)),
        WIDTH,
        HEIGHT,
        autocomplete_deps,
        SessionViewerMode::LiveRecording,
        Theme::default(),
    )
}

/// The session the live recorder builds (`record.rs`
/// `build_live_switchable_session`).
fn live_session() -> SwitchableSession {
    let settings = Settings::default();
    let native = make_native(&settings);
    let mut activity = AgentSessionViewModel::new(
        "live-cursor",
        Vec::new(),
        20,
        settings.clone(),
        None,
        Theme::default(),
    );
    // The live Activity view has no composer: input is typed in the agent's TUI.
    activity.set_show_task_entry(false);
    SwitchableSession::for_live_recording(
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
    )
}

/// Feed the agent's output, as the recorder does for each PTY read.
fn agent_writes(session: &mut SwitchableSession, bytes: &[u8]) {
    session.feed_pty_bytes(bytes);
}

/// The stand-in's prompt box: rows 10..15 (1-based), the prompt `> ` at
/// column 3 of row 11, the cursor after it, in a steady underline.
const PROMPT_BOX: &[u8] = b"\x1b[4 q\x1b[2J\x1b[HAGENT-READY\r\n\
\x1b[10;1H+--------------------------------------+\
\x1b[11;1H|\x1b[11;40H|\x1b[12;1H|\x1b[12;40H|\
\x1b[13;1H+--------------------------------------+\
\x1b[11;3H> \x1b[11;5H";

/// The screen cell of the agent's 1-based (`row`, `col`): its terminal is
/// drawn from the top-left corner of the viewer.
fn cell(row: u16, col: u16) -> Position {
    Position::new(col - 1, row - 1)
}

fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

/// What crossterm reports for byte 0x1E (Ctrl+^, the leader).
fn leader() -> KeyEvent {
    key(KeyCode::Char('6'), KeyModifiers::CONTROL)
}

// ---------------------------------------------------------------------------
// CUR-AREQ2: the agent's cursor is the frame's
// ---------------------------------------------------------------------------

/// The cursor follows the agent's CUPs as it types, as it streams output
/// elsewhere on its screen, and onto the next input line.
#[test]
fn the_agents_cursor_is_the_frame_cursor_as_it_types_and_streams() {
    let mut log = TestLog::new("the_agents_cursor_is_the_frame_cursor_as_it_types_and_streams");
    let mut session = live_session();
    agent_writes(&mut session, PROMPT_BOX);
    let frame = render(&mut log, "startup", &mut session);
    assert_eq!(frame.shown_at, Some(cell(11, 5)), "after the prompt");

    agent_writes(&mut session, b"abc\x1b[11;8H");
    let frame = render(&mut log, "typed abc", &mut session);
    assert_eq!(frame.shown_at, Some(cell(11, 8)), "after the typed text");

    // Streaming above the box, the cursor parked back at the input.
    for n in 0..20 {
        let line = format!("\x1b[{};1Hstream line {n}\x1b[K\x1b[11;8H", 2 + n % 7);
        agent_writes(&mut session, line.as_bytes());
    }
    let frame = render(&mut log, "streamed", &mut session);
    assert_eq!(
        frame.shown_at,
        Some(cell(11, 8)),
        "streaming leaves it at the input"
    );

    agent_writes(&mut session, b"\x1b[12;5Hxy\x1b[12;7H");
    let frame = render(&mut log, "second input line", &mut session);
    assert_eq!(
        frame.shown_at,
        Some(cell(12, 7)),
        "on the second input line"
    );
}

/// A wide character takes two columns of the agent's grid and two of the
/// viewer's: the text after it stays in the columns the agent's cursor is
/// counted in. Before the fix every wide character was followed by a blank
/// column, so the cursor showed inside the typed text.
#[test]
fn wide_characters_keep_the_text_aligned_with_the_cursor() {
    let mut log = TestLog::new("wide_characters_keep_the_text_aligned_with_the_cursor");
    let mut session = live_session();
    agent_writes(&mut session, PROMPT_BOX);
    // `> 日本語 abc`: the three wide characters take columns 5..10 (1-based).
    agent_writes(&mut session, "日本語 abc\x1b[11;15H".as_bytes());
    let frame = render(&mut log, "wide input", &mut session);
    let row = 10;
    assert_eq!(frame.symbol(4, row), "日", "{}", frame.row_text(row));
    assert_eq!(frame.symbol(6, row), "本", "{}", frame.row_text(row));
    assert_eq!(frame.symbol(8, row), "語", "{}", frame.row_text(row));
    assert_eq!(
        (
            frame.symbol(11, row),
            frame.symbol(12, row),
            frame.symbol(13, row)
        ),
        ("a", "b", "c"),
        "the text after the wide characters is in the agent's columns: {}",
        frame.row_text(row)
    );
    assert_eq!(frame.shown_at, Some(cell(11, 15)), "right after `c`");
}

// ---------------------------------------------------------------------------
// CUR-AREQ1, CUR-AREQ5: visibility and shape
// ---------------------------------------------------------------------------

/// A hidden cursor is not shown, but the frame still moves it to the agent's
/// cursor cell (an input method and a screen reader use it); the agent's
/// DECSCUSR shape is the frame's, written once per change.
#[test]
fn a_hidden_cursor_keeps_its_cell_and_the_shape_is_mirrored() {
    let mut log = TestLog::new("a_hidden_cursor_keeps_its_cell_and_the_shape_is_mirrored");
    let mut session = live_session();
    agent_writes(&mut session, PROMPT_BOX);
    render(&mut log, "startup", &mut session);
    let cursor = session.frame_cursor();
    assert_eq!(cursor.shape, CursorShape::SteadyUnderline);
    assert_eq!(
        session.cursor_frame_suffix(),
        b"\x1b[4 q",
        "the first frame selects the agent's shape"
    );
    assert!(
        session.cursor_frame_suffix().is_empty(),
        "an unchanged shape is not written again"
    );

    agent_writes(&mut session, b"\x1b[?25l");
    let frame = render(&mut log, "hidden", &mut session);
    assert_eq!(frame.shown_at, None, "the agent hid its cursor");
    let cursor = session.frame_cursor();
    assert_eq!(
        (cursor.position, cursor.visible),
        (Some(cell(11, 5)), false)
    );
    assert_eq!(
        session.cursor_frame_suffix(),
        b"\x1b[11;5H",
        "the hidden cursor is moved to the agent's cell"
    );

    agent_writes(&mut session, b"\x1b[?25h\x1b[1 q");
    let frame = render(&mut log, "shown, blinking block", &mut session);
    assert_eq!(frame.shown_at, Some(cell(11, 5)));
    assert_eq!(session.cursor_frame_suffix(), b"\x1b[1 q");
}

// ---------------------------------------------------------------------------
// CUR-AREQ3: overlays own the cursor and give it back
// ---------------------------------------------------------------------------

/// The command palette shows the cursor after its search text, not at the
/// agent's prompt under it, and closing the palette gives it back.
#[test]
fn the_command_palette_owns_the_cursor_and_gives_it_back() {
    let mut log = TestLog::new("the_command_palette_owns_the_cursor_and_gives_it_back");
    let mut session = live_session();
    let mut switch = NoSwitch;
    agent_writes(&mut session, PROMPT_BOX);
    agent_writes(&mut session, b"abc\x1b[11;8H");

    session.handle_live_key(leader(), false, &mut switch).unwrap();
    session
        .handle_live_key(
            key(KeyCode::Char('?'), KeyModifiers::NONE),
            false,
            &mut switch,
        )
        .unwrap();
    for c in "scr".chars() {
        session
            .handle_live_key(
                key(KeyCode::Char(c), KeyModifiers::NONE),
                false,
                &mut switch,
            )
            .unwrap();
    }
    assert!(session.palette().is_some(), "the palette is open");
    let frame = render(&mut log, "palette open", &mut session);
    let prompt = frame.find("\u{203a}").expect("the palette's search prompt");
    assert_eq!(
        frame.shown_at,
        Some(Position::new(prompt.x + 2 + 3, prompt.y)),
        "the cursor is after the palette's search text, not at the agent's prompt"
    );
    assert_eq!(session.frame_cursor().shape, CursorShape::Default);

    session
        .handle_live_key(key(KeyCode::Esc, KeyModifiers::NONE), false, &mut switch)
        .unwrap();
    assert!(session.palette().is_none(), "Esc closes the palette");
    let frame = render(&mut log, "palette closed", &mut session);
    assert_eq!(
        frame.shown_at,
        Some(cell(11, 8)),
        "the agent's cursor is back"
    );
    assert_eq!(session.frame_cursor().shape, CursorShape::SteadyUnderline);
}

/// The incremental search field is drawn (over the status row) and shows the
/// cursor after its query; ending the search gives the cursor back.
#[test]
fn the_search_field_is_shown_and_owns_the_cursor() {
    let mut log = TestLog::new("the_search_field_is_shown_and_owns_the_cursor");
    let mut session = live_session();
    agent_writes(&mut session, PROMPT_BOX);
    session.native_mut().start_search();
    session.native_mut().update_search("hist".to_string());
    let frame = render(&mut log, "searching", &mut session);
    let last = HEIGHT - 1;
    assert!(
        frame.row_text(last).starts_with("/hist"),
        "the search field is drawn: {:?}",
        frame.row_text(last)
    );
    assert_eq!(
        frame.shown_at,
        Some(Position::new(5, last)),
        "after `/hist`"
    );

    session.native_mut().search_state = None;
    let frame = render(&mut log, "search ended", &mut session);
    assert_eq!(frame.shown_at, Some(cell(11, 5)));
}

/// The Agent Activity view has no text input in the live recorder: no
/// cursor. Back on the agent's terminal, its cursor is shown again.
#[test]
fn the_activity_view_hides_the_cursor_and_the_native_view_restores_it() {
    let mut log =
        TestLog::new("the_activity_view_hides_the_cursor_and_the_native_view_restores_it");
    let mut session = live_session();
    let mut switch = NoSwitch;
    agent_writes(&mut session, PROMPT_BOX);
    session.toggle(&mut switch).unwrap();
    assert_eq!(session.active(), ActiveUi::Activity);
    let frame = render(&mut log, "activity", &mut session);
    assert_eq!(frame.shown_at, None);
    session.toggle(&mut switch).unwrap();
    let frame = render(&mut log, "native again", &mut session);
    assert_eq!(frame.shown_at, Some(cell(11, 5)));
}

// ---------------------------------------------------------------------------
// CUR-AREQ4: a cursor scrolled off screen is hidden
// ---------------------------------------------------------------------------

#[test]
fn a_cursor_scrolled_off_screen_is_hidden_and_comes_back() {
    let mut log = TestLog::new("a_cursor_scrolled_off_screen_is_hidden_and_comes_back");
    let mut session = live_session();
    let mut history = Vec::new();
    for n in 0..80 {
        history.extend_from_slice(format!("history line {n}\r\n").as_bytes());
    }
    agent_writes(&mut session, &history);
    agent_writes(&mut session, b"\x1b[29;1H> \x1b[29;3H");
    let viewport = session.native().display_rows() as usize;
    session.native_mut().scroll_to_bottom(viewport);
    let frame = render(&mut log, "at the bottom", &mut session);
    assert_eq!(frame.shown_at, Some(cell(29, 3)));

    session.native_mut().scroll_up(10);
    let frame = render(&mut log, "scrolled up", &mut session);
    assert_eq!(frame.shown_at, None, "the cursor's row is off screen");
    let cursor = session.frame_cursor();
    assert_eq!((cursor.position, cursor.visible), (None, false));

    session.native_mut().scroll_to_bottom(viewport);
    let frame = render(&mut log, "back at the bottom", &mut session);
    assert_eq!(frame.shown_at, Some(cell(29, 3)));
}
