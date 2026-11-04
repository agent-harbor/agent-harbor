// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Known failures of the session viewer's hardware cursor
//! (`specs/ah-agent-record.md` §6.0.6), left open by
//! `issues/2026-11-03-the-live-viewer-shows-the-cursor-away-from-the-agents-input-line.org`.
//! Each case asserts the spec and records how the viewer fails it today,
//! through [`known_failure`]: it passes while the spec still fails in the
//! recorded way, and fails both when the spec holds (the issue is fixed:
//! drop the wrapper so the case is its regression test, and close the
//! issue) and when the failure changed.
//!
//! * `a_popup_over_the_activity_composer_hides_the_cursor`:
//!   `issues/2026-11-03-a-popup-over-the-agent-activity-composer-leaves-its-cursor-showing.org`.
//! * `a_terminal_reset_restores_the_default_cursor_shape`:
//!   `issues/2026-11-03-a-terminal-reset-leaves-the-tracked-cursor-shape-in-place.org`.
//! * `a_file_view_over_the_agents_terminal_does_not_show_the_agents_cursor`:
//!   `issues/2026-11-03-the-agents-cursor-and-shape-stay-on-screen-while-an-editor-view-has-it.org`.
//!
//! Layer: the real `SwitchableSession` (`ah session view` builds it with
//! `SwitchableSession::new`), rendered through a backend that records what
//! ratatui does with the cursor, and the recorder's and the in-house
//! multiplexer's `TerminalState`s. No TTY.

use std::cell::RefCell;
use std::io::{self, Write as _};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use ah_domain_types::SplitMode;
use ah_mux_ah::cursor::CursorShape;
use ah_mux_ah::pane::AhPane;
use ah_recorder::TerminalState;
use ah_tui::settings::Settings;
use ah_tui::switchable::{ActiveUi, SwitchableSession};
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use ratatui::Terminal;
use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
use ratatui::buffer::Cell;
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

/// Render one frame and return where ratatui shows the cursor (`None` when
/// it hides it). The frame's rows go to the log.
fn render(log: &mut TestLog, what: &str, session: &mut SwitchableSession) -> Option<Position> {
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
    log.line(format!("== {what}: cursor shown at {shown_at:?}"));
    for y in 0..HEIGHT {
        let row: String = (0..WIDTH).map(|x| buffer.cell((x, y)).unwrap().symbol()).collect();
        log.line(row.trim_end());
    }
    shown_at
}

/// Run the spec's assertions for a case that does not hold yet (the
/// pattern of `session_viewer_moments.rs`). `violations` are the spec's
/// assertions that fail; `today` checks that the viewer failed the way
/// `issue` records (an `Err` when it did not). The case passes while both
/// hold. It fails when the spec's assertions pass (the issue is fixed:
/// remove this wrapper so the case asserts the spec alone, and close the
/// issue) and when today's failure changed (find out why before touching
/// the test).
fn known_failure(
    log: &mut TestLog,
    issue: &str,
    violations: Vec<String>,
    today: Result<(), String>,
) {
    log.line(format!(
        "spec violations (expected, {issue}): {violations:#?}"
    ));
    log.line(format!("today's failure as recorded: {today:?}"));
    let hint = format!("log: {}", log.path.display());
    assert!(
        !violations.is_empty(),
        "UNEXPECTED PASS: the spec holds now. Remove the known_failure wrapper so this case \
         is the regression test, and close {issue}; {hint}"
    );
    if let Err(changed) = today {
        panic!(
            "the known failure changed: {changed}. The case still violates the spec \
             ({violations:?}), but not the way {issue} records; {hint}"
        );
    }
}

/// A spec assertion: `Some(message)` when `holds` is false.
fn check(holds: bool, message: impl Into<String>) -> Option<String> {
    (!holds).then(|| message.into())
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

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

/// The session `ah session view` builds (`agent_session_loop.rs`): both
/// views, the native one fed from the agent's terminal, the Agent Activity
/// one with its composer when `composer` is set.
fn viewer_session(active: ActiveUi, composer: bool) -> SwitchableSession {
    let settings = Settings::default();
    let native = make_native(&settings);
    let mut activity = AgentSessionViewModel::new(
        "cursor-followups",
        Vec::new(),
        20,
        settings.clone(),
        None,
        Theme::default(),
    );
    activity.set_show_task_entry(composer);
    let config = TerminalConfig {
        alternate_screen: false,
        mouse_capture: false,
        bracketed_paste: true,
        ..TerminalConfig::minimal()
    };
    SwitchableSession::new(
        active,
        native,
        activity,
        config.clone(),
        config,
        settings,
        Theme::default(),
        true,
    )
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

// ---------------------------------------------------------------------------
// The cases
// ---------------------------------------------------------------------------

const POPUP_ISSUE: &str =
    "issues/2026-11-03-a-popup-over-the-agent-activity-composer-leaves-its-cursor-showing.org";
const RESET_ISSUE: &str =
    "issues/2026-11-03-a-terminal-reset-leaves-the-tracked-cursor-shape-in-place.org";
const FILE_VIEW_ISSUE: &str =
    "issues/2026-11-03-the-agents-cursor-and-shape-stay-on-screen-while-an-editor-view-has-it.org";

/// §6.0.6 CUR-AREQ3: a popup menu has no text input, so while it is open
/// the cursor is hidden, also over the Agent Activity view's composer. The
/// Activity view positions its composer's cursor itself (ratatui's
/// `Frame::set_cursor_position`), and ratatui cannot unset a frame's cursor
/// once set, so today the composer's cursor stays shown under the popup, at
/// the same cell as without it; `frame_cursor()` meanwhile reports a hidden
/// cursor, which is not what the terminal shows.
#[test]
fn a_popup_over_the_activity_composer_hides_the_cursor() {
    let mut log = TestLog::new("a_popup_over_the_activity_composer_hides_the_cursor");
    let mut session = viewer_session(ActiveUi::Activity, true);
    session.feed_pty_bytes(PROMPT_BOX);
    let composer = render(&mut log, "the composer", &mut session);
    assert!(
        composer.is_some(),
        "the composer shows its cursor (the case's premise); log: {}",
        log.path.display()
    );
    session.open_view_switcher_submenu();
    assert!(
        session.view_switcher_submenu_open(),
        "the view-switcher popup is open (the case's premise); log: {}",
        log.path.display()
    );
    let shown = render(
        &mut log,
        "the view-switcher popup over the composer",
        &mut session,
    );
    let frame_cursor = session.frame_cursor();

    let violations: Vec<String> = [
        check(
            shown.is_none(),
            format!("the cursor is hidden while the popup is open, but it is shown at {shown:?}"),
        ),
        check(
            frame_cursor.shown_at() == shown,
            format!(
                "frame_cursor() reports what the frame shows ({shown:?}), but it reports \
                 {frame_cursor:?}"
            ),
        ),
    ]
    .into_iter()
    .flatten()
    .collect();
    let today = if shown == composer && frame_cursor.shown_at().is_none() {
        Ok(())
    } else {
        Err(format!(
            "expected the composer's cursor {composer:?} under the popup and a hidden \
             frame_cursor(), got {shown:?} and {frame_cursor:?}"
        ))
    };
    known_failure(&mut log, POPUP_ISSUE, violations, today);
}

/// §6.0.6 CUR-AREQ1: a terminal's cursor shape returns to the default on a
/// full reset (RIS, `ESC c`), as it does on a soft reset (DECSTR, `CSI ! p`),
/// so the viewer mirrors the default shape after a program resets its
/// terminal. The vt100 parser performs RIS without a callback, so neither
/// the recorder's nor the in-house multiplexer's `TerminalState` notices it,
/// and the shape the program selected before the reset stays tracked. RIS
/// does reset the position (to the top-left corner) and the visibility.
#[test]
fn a_terminal_reset_restores_the_default_cursor_shape() {
    let mut log = TestLog::new("a_terminal_reset_restores_the_default_cursor_shape");
    let mut recorder = TerminalState::new(AGENT_ROWS, WIDTH);
    recorder.process_data(b"\x1b[11;5H\x1b[?25l\x1b[4 q");
    recorder.process_data(b"\x1bc");
    let after = recorder.program_cursor();
    log.line(format!("recorder TerminalState after RIS: {after:?}"));

    let mut pane = ah_mux_ah::terminal_state::TerminalState::new(AGENT_ROWS, WIDTH);
    pane.process_data(b"\x1b[11;5H\x1b[?25l\x1b[4 q");
    pane.process_data(b"\x1bc");
    let pane_after = pane.pane_cursor();
    log.line(format!("ah-mux-ah TerminalState after RIS: {pane_after:?}"));

    let violations: Vec<String> = [
        check(
            after.shape == 0,
            format!(
                "the recorder's shape is the default (0) after RIS, but it is {}",
                after.shape
            ),
        ),
        check(
            pane_after.shape == CursorShape::Default,
            format!(
                "the pane's shape is the default after RIS, but it is {:?}",
                pane_after.shape
            ),
        ),
    ]
    .into_iter()
    .flatten()
    .collect();
    let reset_otherwise = (after.row, after.col, after.visible) == (0, 0, true)
        && (pane_after.row, pane_after.col, pane_after.visible) == (0, 0, true);
    let today = if after.shape == 4
        && pane_after.shape == CursorShape::SteadyUnderline
        && reset_otherwise
    {
        Ok(())
    } else {
        Err(format!(
            "expected the underline (4) kept and the position and visibility reset, got \
             {after:?} and {pane_after:?}"
        ))
    };
    known_failure(&mut log, RESET_ISSUE, violations, today);
}

/// §6.0.6 CUR-AREQ2..4: the agent's cursor is shown only where the agent's
/// terminal is drawn, and a view without a text input hides it. A file
/// opened in the viewer (click-to-open, §6.0.3) in front, full-screen, covers
/// the agent's terminal: while no running editor has the focus (the editor
/// could not be started and the file is shown read-only, or the editor has
/// exited and its view is still drawn), nothing on screen owns a cursor, so
/// it is hidden, in the default shape. Today the compositor only takes the
/// cursor for a running interactive pane, so the agent's cursor stays shown
/// over the file, at the agent's cell and in the agent's shape.
#[test]
fn a_file_view_over_the_agents_terminal_does_not_show_the_agents_cursor() {
    let mut log =
        TestLog::new("a_file_view_over_the_agents_terminal_does_not_show_the_agents_cursor");
    let mut violations = Vec::new();
    let mut today = Vec::new();

    // The read-only file view the viewer falls back to without an editor
    // process (`SwitchableSession::open_in_viewer`).
    let mut session = viewer_session(ActiveUi::Native, false);
    session.feed_pty_bytes(PROMPT_BOX);
    let mut preview = AhPane::new("file:1:src/lib.rs".to_string(), WIDTH, AGENT_ROWS);
    preview.terminal_state_mut().process_data(b"fn main() {}\r\n");
    session.host_view("file:1:src/lib.rs", "src/lib.rs", preview, SplitMode::None);
    let shown = render(&mut log, "a read-only file view in front", &mut session);
    let cursor = session.frame_cursor();
    violations.extend(check(
        shown.is_none() && cursor.shape == CursorShape::Default,
        format!(
            "over the read-only file view the cursor is hidden in the default shape, but it \
             is shown at {shown:?} in {:?}",
            cursor.shape
        ),
    ));
    if shown != Some(cell(11, 5)) || cursor.shape != CursorShape::SteadyUnderline {
        today.push(format!(
            "read-only view: expected the agent's cursor at {:?} in the underline, got \
             {shown:?} {cursor:?}",
            cell(11, 5)
        ));
    }

    // An editor that ran in the view and exited: until the view is closed,
    // its last screen is in front.
    let mut session = viewer_session(ActiveUi::Native, false);
    session.feed_pty_bytes(PROMPT_BOX);
    let mut editor = AhPane::new("file:2:src/lib.rs".to_string(), WIDTH, AGENT_ROWS);
    editor
        .spawn_argv(
            std::ffi::OsStr::new("sh"),
            &["-c".into(), "printf 'EDITOR-SCREEN'".into()],
            None,
            None,
        )
        .expect("spawn the stand-in editor");
    session.host_interactive_view("file:2:src/lib.rs", "src/lib.rs", editor, SplitMode::None);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while session.has_interactive_focus() {
        assert!(
            std::time::Instant::now() < deadline,
            "the stand-in editor exits; log: {}",
            log.path.display()
        );
        session.pump_interactive_panes();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let shown = render(&mut log, "an exited editor's view in front", &mut session);
    let cursor = session.frame_cursor();
    violations.extend(check(
        shown.is_none() && cursor.shape == CursorShape::Default,
        format!(
            "over the exited editor's view the cursor is hidden in the default shape, but it \
             is shown at {shown:?} in {:?}",
            cursor.shape
        ),
    ));
    if shown != Some(cell(11, 5)) || cursor.shape != CursorShape::SteadyUnderline {
        today.push(format!(
            "exited editor: expected the agent's cursor at {:?} in the underline, got \
             {shown:?} {cursor:?}",
            cell(11, 5)
        ));
    }

    let today = if today.is_empty() {
        Ok(())
    } else {
        Err(today.join("; "))
    };
    known_failure(&mut log, FILE_VIEW_ISSUE, violations, today);
}
