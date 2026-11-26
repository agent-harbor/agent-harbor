// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The live viewer draws the agent's screen as the agent's own terminal
//! shows it, through any repaint and at any scrollback length
//! (`specs/ah-agent-record.md` §4, §7.7; the reproduction is in
//! `issues/2026-11-06-the-live-viewer-shows-scattered-letters-and-shifted-wrapped-lines-after-claude-repaints-a-long-scrollback-pane.org`).
//!
//! Layer: the real `SwitchableSession` the live `ah agent record` viewer
//! builds, drawn the way the live loop draws it (one persistent ratatui
//! `Terminal`, so every frame after the first is a diff), into a backend
//! that writes crossterm's bytes. Those bytes are fed to an emulator standing
//! for the outer terminal, and the agent's bytes to a second, reference
//! emulator standing for the agent's own terminal. The two screens must be
//! equal after every frame.
//!
//! The agent stand-in renders as Claude Code 2.1 does on the alternate
//! screen: it keeps a model of its last frame and writes only the cells that
//! changed, skipping unchanged ones with CHA, and moves between rows with
//! `CR`, `CUF` and `CUD`. Such output is only correct on a terminal that
//! holds exactly the previous frame, so any divergence of the recorder's
//! model shows as stale cells.
//!
//! @tag tui session-viewer live-recorder
//! @spec specs/ah-agent-record.md

use std::cell::RefCell;
use std::io::{self, Write as _};
use std::rc::Rc;
use std::sync::Arc;

use ah_recorder::TerminalState;
use ah_tui::settings::Settings;
use ah_tui::switchable::SwitchableSession;
use ah_tui::terminal::TerminalConfig;
use ah_tui::theme::Theme;
use ah_tui::view_model::agent_session_model::AgentSessionViewModel;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::session_viewer_model::{SessionViewerMode, SessionViewerViewModel};
use ah_tui::viewer::{ViewerConfig, update_row_metadata_with_autofollow};
use ratatui::Terminal;
use ratatui::backend::{Backend, ClearType, CrosstermBackend, WindowSize};
use ratatui::buffer::Cell;
use ratatui::layout::{Position, Size};

// ---------------------------------------------------------------------------
// The outer terminal: crossterm's bytes, at a size the test sets
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Sink(Rc<RefCell<Vec<u8>>>);

impl io::Write for Sink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The live viewer's backend (`CrosstermBackend`), with the terminal size
/// the test gives it instead of the process's TTY's.
struct OuterBackend {
    inner: CrosstermBackend<Sink>,
    size: Size,
}

impl Backend for OuterBackend {
    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        self.inner.draw(content)
    }
    fn hide_cursor(&mut self) -> io::Result<()> {
        self.inner.hide_cursor()
    }
    fn show_cursor(&mut self) -> io::Result<()> {
        self.inner.show_cursor()
    }
    fn get_cursor_position(&mut self) -> io::Result<Position> {
        Ok(Position::ORIGIN)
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
        Ok(self.size)
    }
    fn window_size(&mut self) -> io::Result<WindowSize> {
        Ok(WindowSize {
            columns_rows: self.size,
            pixels: Size::default(),
        })
    }
    fn flush(&mut self) -> io::Result<()> {
        Backend::flush(&mut self.inner)
    }
}

// ---------------------------------------------------------------------------
// Logging (AGENTS.md "Test writing guidelines")
// ---------------------------------------------------------------------------

struct TestLog {
    file: std::fs::File,
    path: std::path::PathBuf,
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
// The live viewer, driven as the live loop drives it
// ---------------------------------------------------------------------------

fn make_native(cols: u16, rows: u16, scrollback: usize) -> SessionViewerViewModel {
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
        "live-repaint",
        None,
        &Theme::default(),
    );
    let terminal_state = TerminalState::new_with_scrollback(rows - 1, cols, scrollback);
    let mut vm = SessionViewerViewModel::new(
        task_entry,
        Rc::new(RefCell::new(terminal_state)),
        cols,
        rows,
        autocomplete_deps,
        SessionViewerMode::LiveRecording,
        Theme::default(),
    );
    vm.hide_task_entry();
    vm
}

/// A screen's rows without their trailing blanks: the viewer paints the
/// blank cells of a row, an agent leaves them unwritten.
fn trimmed(rows: impl Iterator<Item = String>) -> Vec<String> {
    rows.map(|row| row.trim_end().to_string()).collect()
}

/// The recorder's live viewer and the two terminals around it.
struct Rig {
    session: SwitchableSession,
    terminal: Terminal<OuterBackend>,
    sink: Sink,
    /// The outer terminal (the tmux pane the recorder runs in).
    outer: vt100::Parser,
    /// The agent's own terminal, fed exactly the agent's bytes.
    reference: vt100::Parser,
    cols: u16,
    rows: u16,
    log: TestLog,
    frames: usize,
}

impl Rig {
    fn new(name: &str, cols: u16, rows: u16, scrollback: usize) -> Self {
        let settings = Settings::default();
        let native = make_native(cols, rows, scrollback);
        let mut activity = AgentSessionViewModel::new(
            "live-repaint",
            Vec::new(),
            20,
            settings.clone(),
            None,
            Theme::default(),
        );
        activity.set_show_task_entry(false);
        let session = SwitchableSession::for_live_recording(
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
        let sink = Sink::default();
        let terminal = Terminal::new(OuterBackend {
            inner: CrosstermBackend::new(sink.clone()),
            size: Size::new(cols, rows),
        })
        .unwrap();
        Self {
            session,
            terminal,
            sink,
            outer: vt100::Parser::new(rows, cols, 0),
            reference: vt100::Parser::new(rows - 1, cols, 0),
            cols,
            rows,
            log: TestLog::new(name),
            frames: 0,
        }
    }

    /// The agent writes `bytes`: one PTY read, fed to the recorder's model,
    /// and the same bytes to the agent's own terminal.
    fn agent_writes(&mut self, bytes: &[u8]) {
        self.session.feed_pty_bytes(bytes);
        self.reference.process(bytes);
    }

    fn deliver_to_outer(&mut self) {
        let bytes = std::mem::take(&mut *self.sink.0.borrow_mut());
        self.outer.process(&bytes);
    }

    /// One live-loop frame (`record.rs` `render_live_viewer`).
    fn frame(&mut self) {
        let config = ViewerConfig {
            terminal_cols: self.cols,
            terminal_rows: self.rows,
            scrollback: 0,
            is_replay_mode: false,
        };
        update_row_metadata_with_autofollow(self.session.native_mut(), &config);
        let _ = self.terminal.backend_mut().inner.write_all(b"\x1b[?25l");
        self.session.render(&mut self.terminal).expect("render");
        let suffix = self.session.cursor_frame_suffix();
        let _ = self.terminal.backend_mut().inner.write_all(&suffix);
        self.deliver_to_outer();
        self.frames += 1;
    }

    /// The outer terminal is resized to `cols`×`rows` (`record.rs`, the
    /// live loop's `Event::Resize`): the viewer resizes, and the agent's PTY
    /// gets every column and every row but the status bar's. Returns the
    /// PTY size, which reaches the recorder's model as a `PtyEvent::Resize`
    /// in the PTY event stream.
    fn outer_resized(&mut self, cols: u16, rows: u16) -> (u16, u16) {
        self.outer.screen_mut().set_size(rows, cols);
        self.terminal.backend_mut().size = Size::new(cols, rows);
        self.resize_event(cols, rows)
    }

    /// The live loop handles an `Event::Resize(cols, rows)` (`record.rs`)
    /// with the TTY at whatever size the backend has now: it may be a
    /// bounce that ended at the size it started from, or an event a stalled
    /// loop reads after the size changed again. Returns the PTY size the
    /// handler gives the agent.
    fn resize_event(&mut self, cols: u16, rows: u16) -> (u16, u16) {
        self.cols = cols;
        self.rows = rows;
        ah_tui::terminal::redraw_in_full_after_resize(&mut self.terminal)
            .expect("redraw after resize");
        let native = self.session.native_mut();
        native.terminal_cols = cols;
        native.terminal_rows = rows;
        self.deliver_to_outer();
        (cols, rows - 1)
    }

    /// The PTY resize reaches the recorder's model (`PtyEvent::Resize`),
    /// and the agent's own terminal is that size from now on.
    fn pty_resized(&mut self, cols: u16, rows: u16) {
        self.session.resize_native_grid(cols, rows);
        self.reference.screen_mut().set_size(rows, cols);
    }

    /// The symbols of `len` cells of `row` from `col` in the frame ratatui
    /// draws now (a fresh `TestBackend`, so the whole frame).
    fn buffer_symbols(&mut self, row: u16, col: u16, len: u16) -> Vec<String> {
        let mut terminal =
            Terminal::new(ratatui::backend::TestBackend::new(self.cols, self.rows)).unwrap();
        self.session.render(&mut terminal).expect("render");
        let buffer = terminal.backend().buffer();
        (col..col + len).map(|x| buffer[(x, row)].symbol().to_string()).collect()
    }

    fn outer_rows(&self) -> Vec<String> {
        trimmed(self.outer.screen().rows(0, self.cols).take(usize::from(self.rows - 1)))
    }

    fn reference_rows(&self) -> Vec<String> {
        trimmed(self.reference.screen().rows(0, self.cols))
    }

    fn model_rows(&self) -> Vec<String> {
        let state = self.session.native().recording_terminal_state.borrow();
        trimmed(state.parser().screen().rows(0, self.cols))
    }

    /// The pane shows exactly the agent's screen.
    fn assert_pane_shows_agent_screen(&mut self, what: &str) {
        self.frame();
        let pane = self.outer_rows();
        let agent = self.reference_rows();
        let model = self.model_rows();
        self.log.line(format!("== frame {} {what}", self.frames));
        for (i, ((p, a), m)) in pane.iter().zip(&agent).zip(&model).enumerate() {
            let mark = if p == a { ' ' } else { '!' };
            self.log.line(format!("{mark}{i:3} pane  |{}", p.trim_end()));
            if p != a {
                self.log.line(format!(" {i:3} agent |{}", a.trim_end()));
                self.log.line(format!(" {i:3} model |{}", m.trim_end()));
            }
        }
        if pane != agent {
            let first = pane.iter().zip(&agent).position(|(p, a)| p != a).unwrap_or(0);
            panic!(
                "{what}: the pane differs from the agent's screen from row {first}\n\
                 pane : {:?}\nagent: {:?}\nmodel: {:?}\n(model == agent: {})",
                pane[first].trim_end(),
                agent[first].trim_end(),
                model.get(first).map(|s| s.trim_end().to_string()),
                model == agent,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// The agent stand-in: a cell-diff renderer on the alternate screen
// ---------------------------------------------------------------------------

/// Words for the transcript, from the issue's capture.
const WORDS: &[&str] = &[
    "the",
    "runner",
    "behind",
    "queue",
    "compaction",
    "pane",
    "scrollback",
    "viewer",
    "terminal",
    "repaint",
    "wrapped",
    "lines",
    "letters",
    "cursor",
    "column",
    "shifted",
    "fleet",
    "agent",
    "manager",
    "evidence",
    "capture",
    "stale",
    "cells",
    "partial",
    "redraw",
    "because",
];

/// A deterministic transcript: paragraphs of words, `n` of them.
fn paragraphs(n: usize) -> Vec<String> {
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    (0..n)
        .map(|_| {
            let len = 20 + (next() % 50) as usize;
            let mut words: Vec<&str> =
                (0..len).map(|_| WORDS[(next() % WORDS.len() as u64) as usize]).collect();
            words.push("because `runner behind`.");
            words.join(" ")
        })
        .collect()
}

/// Wrap `text` to `width` columns after a two-column indent, as Claude Code
/// lays out an answer.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::from("  ");
    for word in text.split(' ') {
        if line.len() > 2 && line.len() + 1 + word.len() > width {
            lines.push(std::mem::replace(&mut line, String::from("  ")));
        }
        if line.len() > 2 {
            line.push(' ');
        }
        line.push_str(word);
    }
    lines.push(line);
    lines
}

/// Claude Code's fullscreen renderer, reduced to what matters here.
struct ClaudeStandIn {
    cols: usize,
    rows: usize,
    /// What it believes the terminal shows: its last frame.
    shown: Vec<Vec<char>>,
    /// Paragraphs of the answer streamed so far.
    paragraphs: Vec<String>,
}

impl ClaudeStandIn {
    fn new(cols: u16, rows: u16) -> Self {
        Self {
            cols: usize::from(cols),
            rows: usize::from(rows),
            shown: vec![vec![' '; usize::from(cols)]; usize::from(rows)],
            paragraphs: Vec::new(),
        }
    }

    /// Start: switch to the alternate screen and clear it.
    fn start(&mut self) -> Vec<u8> {
        let mut out = b"\x1b[?1049h\x1b[2J\x1b[H\x1b[?25l".to_vec();
        out.extend(self.render());
        out
    }

    /// The screen it wants: the tail of the transcript above the prompt.
    fn wanted(&self) -> Vec<Vec<char>> {
        let chrome = [
            String::new(),
            "\u{2500}".repeat(self.cols),
            "> ".to_string(),
            "\u{2500}".repeat(self.cols),
            "  auto mode on (shift+tab to cycle)".to_string(),
        ];
        let body_rows = self.rows - chrome.len();
        let mut body: Vec<String> = Vec::new();
        for p in &self.paragraphs {
            body.extend(wrap(p, self.cols - 2));
            body.push(String::new());
        }
        let skip = body.len().saturating_sub(body_rows);
        let mut lines: Vec<String> = body.into_iter().skip(skip).collect();
        lines.resize(body_rows, String::new());
        lines.extend(chrome);
        lines
            .into_iter()
            .map(|l| {
                let mut row: Vec<char> = l.chars().take(self.cols).collect();
                row.resize(self.cols, ' ');
                row
            })
            .collect()
    }

    /// The bytes that turn its last frame into the wanted one: only the
    /// changed cells, unchanged runs skipped with CHA, rows reached with
    /// `CR CUD`, a row whose rest is blank ended with EL.
    fn render(&mut self) -> Vec<u8> {
        let wanted = self.wanted();
        let mut out = b"\x1b[H".to_vec();
        for (r, row) in wanted.iter().enumerate() {
            if r > 0 {
                out.extend_from_slice(b"\r\x1b[1B");
            }
            let old = &self.shown[r];
            if old == row {
                continue;
            }
            let last = row.iter().rposition(|c| *c != ' ').map_or(0, |i| i + 1);
            let mut col = 0usize;
            let mut x = 0usize;
            while x < last {
                if row[x] == old[x] {
                    x += 1;
                    continue;
                }
                if x != col {
                    out.extend_from_slice(format!("\x1b[{}G", x + 1).as_bytes());
                }
                let mut s = String::new();
                while x < last && row[x] != old[x] {
                    s.push(row[x]);
                    x += 1;
                }
                out.extend_from_slice(s.as_bytes());
                col = x;
            }
            if old[last..].iter().any(|c| *c != ' ') {
                if last != col {
                    out.extend_from_slice(format!("\x1b[{}G", last + 1).as_bytes());
                }
                out.extend_from_slice(b"\x1b[K");
            }
        }
        self.shown = wanted;
        out
    }

    /// Stream the next paragraph, word by word, a frame per `step` words.
    fn stream_paragraph(&mut self, text: &str, step: usize) -> Vec<Vec<u8>> {
        let words: Vec<&str> = text.split(' ').collect();
        self.paragraphs.push(String::new());
        let mut frames = Vec::new();
        for chunk in words.chunks(step) {
            let last = self.paragraphs.last_mut().unwrap();
            for w in chunk {
                if !last.is_empty() {
                    last.push(' ');
                }
                last.push_str(w);
            }
            frames.push(self.render());
        }
        frames
    }

    /// Leave the (hidden) cursor in the prompt, after `> `, as Claude Code
    /// does between frames: three rows above the bottom of its screen.
    fn park_cursor_in_prompt(&self) -> Vec<u8> {
        format!("\x1b[{};3H", self.rows - 2).into_bytes()
    }

    /// SIGWINCH: home, erase every row going down, then draw the whole
    /// frame at the new size (what Claude Code 2.1 writes on a resize).
    fn resized(&mut self, cols: u16, rows: u16) -> Vec<u8> {
        self.cols = usize::from(cols);
        self.rows = usize::from(rows);
        let mut out = b"\x1b[H".to_vec();
        for _ in 0..self.rows {
            out.extend_from_slice(b"\x1b[2K\x1b[1B");
        }
        self.shown = vec![vec![' '; self.cols]; self.rows];
        out.extend(self.render());
        out
    }
}

// ---------------------------------------------------------------------------
// Scenarios
// ---------------------------------------------------------------------------

const COLS: u16 = 100;
const ROWS: u16 = 30;

/// Stream `n` paragraphs, a frame per agent read, checking the pane.
fn stream(rig: &mut Rig, claude: &mut ClaudeStandIn, texts: &[String], what: &str) {
    for (i, text) in texts.iter().enumerate() {
        for bytes in claude.stream_paragraph(text, 7) {
            rig.agent_writes(&bytes);
        }
        rig.assert_pane_shows_agent_screen(&format!("{what}: paragraph {i}"));
    }
}

#[test]
fn the_pane_follows_a_diff_rendering_agent() {
    let mut rig = Rig::new(
        "the_pane_follows_a_diff_rendering_agent",
        COLS,
        ROWS,
        100_000,
    );
    let mut claude = ClaudeStandIn::new(COLS, ROWS - 1);
    rig.agent_writes(&claude.start());
    rig.assert_pane_shows_agent_screen("start");
    stream(&mut rig, &mut claude, &paragraphs(10), "streaming");
}

#[test]
fn the_pane_follows_a_diff_rendering_agent_past_the_scrollback_cap() {
    let mut rig = Rig::new(
        "the_pane_follows_a_diff_rendering_agent_past_the_scrollback_cap",
        COLS,
        ROWS,
        50,
    );
    let mut claude = ClaudeStandIn::new(COLS, ROWS - 1);
    rig.agent_writes(&claude.start());
    stream(&mut rig, &mut claude, &paragraphs(30), "past the cap");
}

/// The outer terminal is resized while the agent streams; the agent
/// repaints for the new size once its PTY has it.
#[test]
fn the_pane_shows_the_agent_screen_after_a_resize_repaint() {
    let mut rig = Rig::new(
        "the_pane_shows_the_agent_screen_after_a_resize_repaint",
        COLS,
        ROWS,
        100_000,
    );
    let mut claude = ClaudeStandIn::new(COLS, ROWS - 1);
    rig.agent_writes(&claude.start());
    let texts = paragraphs(24);
    stream(&mut rig, &mut claude, &texts[..6], "before");
    for (i, (cols, rows)) in [(80u16, 30u16), (120, 40), (100, 24), (70, 45), (140, 20)]
        .into_iter()
        .enumerate()
    {
        let (pty_cols, pty_rows) = rig.outer_resized(cols, rows);
        rig.pty_resized(pty_cols, pty_rows);
        rig.agent_writes(&claude.resized(pty_cols, pty_rows));
        rig.assert_pane_shows_agent_screen(&format!("resize {i} to {cols}x{rows}"));
        stream(
            &mut rig,
            &mut claude,
            &texts[6 + i * 3..9 + i * 3],
            &format!("after resize {i}"),
        );
    }
}

/// A character with VS16 (U+FE0F) is two columns wide in the recorder's
/// model (`ah_recorder::TerminalState`), and the viewer draws it two columns
/// wide with the selector, so the outer terminal (tmux counts it two
/// columns) and ratatui's buffer agree on where the text after it is.
#[test]
fn the_viewer_draws_a_character_with_vs16_two_columns_wide() {
    let mut rig = Rig::new(
        "the_viewer_draws_a_character_with_vs16_two_columns_wide",
        40,
        6,
        100,
    );
    rig.agent_writes("\x1b[H  \u{26a0}\u{fe0f} Warning\r\n  \u{2714}\u{fe0f} Done".as_bytes());
    rig.frame();
    // Cells 2-3 are the sign (ratatui leaves the second one blank), 4 the
    // space after it.
    let row = rig.buffer_symbols(0, 2, 6);
    assert_eq!(
        (row[0].as_str(), row[2].as_str(), &row[3..]),
        (
            "\u{26a0}\u{fe0f}",
            " ",
            &["W", "a", "r"].map(String::from)[..]
        ),
        "the warning sign with its selector covers two cells, the text follows after: {row:?}"
    );
    let row = rig.buffer_symbols(1, 2, 6);
    assert_eq!(
        (row[0].as_str(), row[2].as_str(), &row[3..]),
        (
            "\u{2714}\u{fe0f}",
            " ",
            &["D", "o", "n"].map(String::from)[..]
        ),
        "{row:?}"
    );
    // ratatui wrote the text after it two columns on, where tmux puts it.
    let outer = rig.outer.screen();
    assert_eq!(
        outer.cell(0, 5).map(|c| c.contents().to_string()).as_deref(),
        Some("W")
    );
    // The agent writes into the sign's second column: tmux 3.6 then blanks
    // the sign, as it does any wide character whose second half is written
    // over, and shows what was written there.
    rig.agent_writes("\x1b[3;3H\u{26a0}\u{fe0f}X\x1b[3;4HZ".as_bytes());
    rig.frame();
    let row = rig.buffer_symbols(2, 2, 3);
    assert_eq!(
        row,
        [" ", "Z", "X"].map(String::from),
        "the character written into the second column is shown: {row:?}"
    );
    // In the agent's last column the character has no second column: the
    // recorder keeps it one column wide, and the viewer draws it there
    // without its selector, inside the pane, and the row is otherwise
    // unchanged.
    rig.agent_writes("\x1b[4;1Habc\x1b[4;40H\u{26a0}\u{fe0f}".as_bytes());
    rig.frame();
    let row = rig.buffer_symbols(3, 37, 3);
    assert_eq!(
        row,
        [" ", " ", "\u{26a0}"].map(String::from),
        "the sign in the last column is drawn one column wide: {row:?}"
    );
    assert_eq!(
        rig.outer.screen().cell(3, 39).map(|c| c.contents().to_string()).as_deref(),
        Some("\u{26a0}"),
        "the outer pane shows the sign in its last column"
    );
}

/// An emoji ZWJ sequence, an emoji with a skin-tone modifier and a flag are
/// each one wide cell in the recorder's model (`specs/ah-agent-record.md`
/// § 7.2, "Where the parser follows xterm"), and the viewer draws each whole
/// in that cell, which ratatui lays out two columns wide as one grapheme, so
/// the text after it is where tmux (two columns) puts it. Drawing only the
/// cell's first character drew the heart one column wide, and the rest of
/// the line one column left.
#[test]
fn the_viewer_draws_an_emoji_cluster_two_columns_wide() {
    let mut rig = Rig::new(
        "the_viewer_draws_an_emoji_cluster_two_columns_wide",
        40,
        6,
        100,
    );
    let clusters = [
        ("\u{2764}\u{fe0f}\u{200d}\u{1f525}", "Hot"),
        ("\u{1f44d}\u{1f3fd}", "Yes"),
        ("\u{1f1e7}\u{1f1ec}", "Bul"),
        ("\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}", "Fam"),
    ];
    let text: Vec<String> =
        clusters.iter().map(|(cluster, word)| format!("  {cluster} {word}")).collect();
    rig.agent_writes(format!("\x1b[H{}", text.join("\r\n")).as_bytes());
    rig.assert_pane_shows_agent_screen("emoji clusters");
    for (row, (cluster, word)) in clusters.iter().enumerate() {
        let row = u16::try_from(row).unwrap();
        // Cells 2-3 are the cluster (ratatui leaves the second one blank),
        // 4 the space after it.
        let symbols = rig.buffer_symbols(row, 2, 6);
        let letters: Vec<String> = word.chars().map(String::from).collect();
        assert_eq!(
            (symbols[0].as_str(), symbols[2].as_str(), &symbols[3..]),
            (*cluster, " ", &letters[..]),
            "the cluster covers two cells, the text follows after: {symbols:?}"
        );
        assert_eq!(
            rig.outer.screen().cell(row, 5).map(|c| c.contents().to_string()),
            Some(letters[0].clone()),
            "the outer pane has the word two columns after the cluster"
        );
    }
    // A flag from the agent's last column: the recorder keeps it one column
    // wide, and the viewer draws its first regional indicator there, one
    // column wide, inside the pane.
    rig.agent_writes("\x1b[5;1Habc\x1b[5;40H\u{1f1e7}\u{1f1ec}".as_bytes());
    rig.frame();
    let row = rig.buffer_symbols(4, 37, 3);
    assert_eq!(
        row,
        [" ", " ", "\u{1f1e7}"].map(String::from),
        "the flag in the last column is drawn one column wide: {row:?}"
    );
}

/// The viewer draws a line of any width the agent's terminal has. It
/// re-parses each formatted line in a parser one row high, which was 1000
/// columns wide whatever the agent's width: a line past column 999 wrapped
/// in it, and the wrap panicked, in release builds too
/// (`issues/2026-11-09-the-session-viewers-line-parser-panics-on-a-row-wider-than-1000-columns.org`).
#[test]
fn the_viewer_draws_a_line_wider_than_1000_columns() {
    let mut rig = Rig::new(
        "the_viewer_draws_a_line_wider_than_1000_columns",
        1200,
        4,
        100,
    );
    let line: String = (0..1150).map(|i| char::from(b'a' + (i % 26) as u8)).collect();
    rig.agent_writes(format!("\x1b[H{line}\r\nnext").as_bytes());
    rig.assert_pane_shows_agent_screen("a line 1150 columns wide");
    let tail: Vec<String> = line[1100..1105].chars().map(String::from).collect();
    assert_eq!(
        rig.buffer_symbols(0, 1100, 5),
        tail,
        "the line's columns past 1000 are drawn where the agent wrote them"
    );
}

/// A line of the frame scrollback keeps the width the agent's terminal had
/// when it was captured, and the viewer draws it from its start after the
/// terminal has narrowed. A full reset (`ESC c`) keeps the screen's lines
/// above the new one, formatted 1500 columns wide; after a resize to 1200
/// columns, a parser as wide as the terminal (and no narrower than 1000)
/// wrapped the 1400-column line and drew its last 200 columns from column 0.
#[test]
fn the_viewer_draws_a_frame_scrollback_line_wider_than_the_terminal_now() {
    let mut rig = Rig::new(
        "the_viewer_draws_a_frame_scrollback_line_wider_than_the_terminal_now",
        1500,
        4,
        100,
    );
    let line: String = (0..1400).map(|i| char::from(b'a' + (i % 26) as u8)).collect();
    rig.agent_writes(format!("\x1b[H{line}\x1bc").as_bytes());
    let (cols, rows) = rig.outer_resized(1200, 4);
    rig.pty_resized(cols, rows);
    rig.session.native_mut().scroll_up(100);
    rig.frame();
    let start: Vec<String> = line[..5].chars().map(String::from).collect();
    assert_eq!(
        rig.buffer_symbols(0, 0, 5),
        start,
        "the line is drawn from its start"
    );
    let end: Vec<String> = line[1195..1200].chars().map(String::from).collect();
    assert_eq!(
        rig.buffer_symbols(0, 1195, 5),
        end,
        "the line's columns up to the viewer's width are where the agent wrote them"
    );
}

// ---------------------------------------------------------------------------
// A resize that ends at the size it started from
// ---------------------------------------------------------------------------

/// The screen the outer pane is on when tmux resizes it.
#[derive(Clone, Copy, Debug)]
enum PaneScreen {
    /// The live viewer's (`record.rs` keeps it on the primary screen to
    /// preserve the pane's scrollback).
    Primary,
    /// The headless recorder's overlay viewer's.
    Alternate,
}

/// What tmux 3.6a does to a pane when its height goes from `rows` to `low`
/// and back to `rows` before the program has handled the first change
/// (`resize-window -y LOW \; resize-window -y ROWS`, or a loop that is
/// stalled while the client resizes). It does not reflow either screen on a
/// height change. Shrinking deletes the rows below the cursor first; the
/// rows still to go leave from the top, into the history on the primary
/// screen and for good on the alternate screen, which has none. Growing pulls
/// the history's rows back to the top and adds blank rows at the bottom. The
/// program then reads the size it already had.
///
/// So on the primary screen the rows below the cursor (up to `rows - low`
/// of them) end up blank and the rest stay in place; on the alternate screen
/// the rows that left from the top are gone, the others move up by that many
/// rows, and the bottom is blank. Checked on a private tmux 3.6a server with
/// a 40x20 pane of numbered rows bounced 20 -> 10 -> 20: on the primary
/// screen with the cursor on row 18, rows 19-20 went blank; with it on row 5,
/// rows 11-20; on the alternate screen with it on row 18, rows 9-18 moved to
/// rows 1-10 and rows 11-20 went blank.
///
/// The outer emulator here is vt100, whose `set_size` keeps the top rows
/// instead, so the outcome is written into it with control functions.
fn tmux_height_bounce(rig: &mut Rig, screen: PaneScreen, low: u16) {
    let rows = rig.rows;
    let (cursor_row, cursor_col) = rig.outer.screen().cursor_position();
    let removed = rows - low;
    let below_cursor = removed.min(rows - 1 - cursor_row);
    let from_top = removed - below_cursor;
    let mut bytes = Vec::new();
    let (first_blank, cursor_row) = match screen {
        PaneScreen::Primary => (rows - below_cursor, cursor_row),
        PaneScreen::Alternate => {
            // Delete the rows below the cursor, then scroll the rest up by
            // the rows that left from the top.
            bytes.extend(format!("\x1b[{};1H\x1b[J", rows - below_cursor + 1).into_bytes());
            bytes.extend(format!("\x1b[{rows};1H").into_bytes());
            bytes.extend(std::iter::repeat_n(b'\n', usize::from(from_top)));
            (low, cursor_row - from_top)
        }
    };
    bytes.extend(format!("\x1b[{};1H\x1b[J", first_blank + 1).into_bytes());
    bytes.extend(format!("\x1b[{};{}H", cursor_row + 1, cursor_col + 1).into_bytes());
    rig.outer.process(&bytes);
    rig.log.line(format!(
        "== tmux bounce {screen:?} {rows} -> {low} -> {rows}: {below_cursor} rows deleted below the cursor, {from_top} from the top"
    ));
}

/// A rig streaming the Claude stand-in, with the agent's cursor in its
/// prompt and the pane equal to the agent's screen.
fn streaming_rig(name: &str) -> (Rig, ClaudeStandIn, Vec<String>) {
    let mut rig = Rig::new(name, COLS, ROWS, 100_000);
    let mut claude = ClaudeStandIn::new(COLS, ROWS - 1);
    rig.agent_writes(&claude.start());
    let texts = paragraphs(8);
    stream(&mut rig, &mut claude, &texts[..4], "before");
    rig.agent_writes(&claude.park_cursor_in_prompt());
    rig.assert_pane_shows_agent_screen("cursor in the prompt");
    (rig, claude, texts)
}

/// The bounce damaged the pane: without that the scenario proves nothing.
fn assert_bounce_damaged_the_pane(rig: &Rig) {
    assert_ne!(
        rig.outer_rows(),
        rig.reference_rows(),
        "the simulated bounce left the pane intact"
    );
}

/// The outer pane bounces 30 -> 12 -> 30 rows between two live-loop frames
/// (issue g37,
/// `issues/2026-11-06-the-live-viewer-shows-scattered-letters-and-shifted-wrapped-lines-after-claude-repaints-a-long-scrollback-pane.org`).
/// The live loop gets one `Event::Resize(COLS, ROWS)`, the size it already
/// had, and the PTY keeps its size, so the agent is not signalled and does
/// not repaint: the next frame alone must restore the pane. With only
/// `Terminal::autoresize` the size is unchanged, nothing is cleared, and the
/// frame is a diff against a frame the pane no longer shows; once the agent
/// writes again only its changed cells are drawn into the damaged rows.
fn the_pane_recovers_from_a_resize_that_returns_to_the_same_size(name: &str, screen: PaneScreen) {
    let (mut rig, mut claude, texts) = streaming_rig(name);

    tmux_height_bounce(&mut rig, screen, 12);
    assert_bounce_damaged_the_pane(&rig);
    // The single SIGWINCH: crossterm reports the size the TTY has now.
    let (pty_cols, pty_rows) = rig.resize_event(COLS, ROWS);
    assert_eq!(
        (pty_cols, pty_rows),
        (COLS, ROWS - 1),
        "the PTY keeps its size"
    );

    rig.assert_pane_shows_agent_screen("after the bounce, before any agent output");
    stream(&mut rig, &mut claude, &texts[4..], "after the bounce");
}

#[test]
fn the_pane_shows_the_agent_screen_after_a_resize_that_returns_to_the_same_size() {
    the_pane_recovers_from_a_resize_that_returns_to_the_same_size(
        "the_pane_shows_the_agent_screen_after_a_resize_that_returns_to_the_same_size",
        PaneScreen::Primary,
    );
}

#[test]
fn the_pane_shows_the_agent_screen_after_a_same_size_resize_on_the_alternate_screen() {
    the_pane_recovers_from_a_resize_that_returns_to_the_same_size(
        "the_pane_shows_the_agent_screen_after_a_same_size_resize_on_the_alternate_screen",
        PaneScreen::Alternate,
    );
}

/// The live loop is stalled (the fleet session's recorder log shows its
/// heartbeat missed) while the pane bounces 30 -> 12 -> 30 rows; it then
/// reads both resize events in one burst. The first, `Resize(COLS, 12)`, is
/// stale: the TTY is back at 30 rows, so `Terminal::autoresize` sees the
/// size it has, while the handler gives the PTY 11 rows. The second,
/// `Resize(COLS, ROWS)`, gives it 29 again, and autoresize again sees no
/// change. The agent repaints for each size, and the pane must show it.
#[test]
fn the_pane_shows_the_agent_screen_after_a_stale_resize_from_a_stalled_loop() {
    let (mut rig, mut claude, texts) =
        streaming_rig("the_pane_shows_the_agent_screen_after_a_stale_resize_from_a_stalled_loop");

    tmux_height_bounce(&mut rig, PaneScreen::Primary, 12);
    assert_bounce_damaged_the_pane(&rig);
    let stale = rig.resize_event(COLS, 12);
    let current = rig.resize_event(COLS, ROWS);
    assert_eq!((stale, current), ((COLS, 11), (COLS, ROWS - 1)));
    // The PTY's resizes reach the recorder's model in order, each followed
    // by the agent's repaint for that size.
    for (cols, rows) in [stale, current] {
        rig.pty_resized(cols, rows);
        rig.agent_writes(&claude.resized(cols, rows));
    }
    rig.agent_writes(&claude.park_cursor_in_prompt());

    rig.assert_pane_shows_agent_screen("after the stale resize and the current one");
    stream(
        &mut rig,
        &mut claude,
        &texts[4..],
        "after the stalled bounce",
    );
}

/// Feed `bytes` into an ephemeral real `tmux` pane of `cols`x`rows` (with
/// `stty -opost` so raw `\n` is not translated) and return its visible rows
/// trimmed of trailing spaces, or `None` if `tmux` is not installed.
#[cfg(unix)]
fn render_in_real_tmux(cols: u16, rows: u16, bytes: &[u8]) -> Option<Vec<String>> {
    use ah_process_output::ReliableOutput as _;
    use std::process::{Command, Stdio};

    if Command::new("tmux")
        .arg("-V")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| !s.success())
        .unwrap_or(true)
    {
        return None;
    }

    let tmp = tempfile::Builder::new()
        .prefix("ahtt")
        .tempdir_in("/tmp")
        .expect("tmux tempdir");
    let socket = format!("ahtt-{}-0-repaint", std::process::id());
    let stream_path = tmp.path().join("stream.bin");
    std::fs::write(&stream_path, bytes).expect("write tmux probe stream");

    let tmux_cmd = |tmpdir: &std::path::Path, sock: &str| {
        let mut cmd = Command::new("tmux");
        cmd.env("TMUX_TMPDIR", tmpdir).env_remove("TMUX").env_remove("TMUX_PANE").args([
            "-L",
            sock,
            "-f",
            "/dev/null",
        ]);
        cmd
    };

    struct TmuxServerGuard {
        tmpdir: std::path::PathBuf,
        socket: String,
    }
    impl Drop for TmuxServerGuard {
        fn drop(&mut self) {
            let _ = Command::new("tmux")
                .env("TMUX_TMPDIR", &self.tmpdir)
                .env_remove("TMUX")
                .env_remove("TMUX_PANE")
                .args(["-L", &self.socket, "-f", "/dev/null", "kill-server"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }

    let guard = TmuxServerGuard {
        tmpdir: tmp.path().to_path_buf(),
        socket: socket.clone(),
    };

    let marker = format!("__AH_DONE_{}__", std::process::id());
    let shell_cmd = format!(
        "stty -opost; cat '{}'; TMUX= TMUX_PANE= TMUX_TMPDIR='{}' tmux -L '{}' wait-for -S '{}'; sleep 30",
        stream_path.display(),
        guard.tmpdir.display(),
        guard.socket,
        marker,
    );
    let watchdog = format!(
        r#"exec sh -c 'while kill -0 "$1" 2>/dev/null; do sleep 1; done; tmux -S "$2" kill-server 2>/dev/null || kill "$3"' ahtt-watchdog {} '#{{socket_path}}' '#{{pid}}'"#,
        std::process::id()
    );
    let status = tmux_cmd(&guard.tmpdir, &guard.socket)
        .args([
            "new-session",
            "-d",
            "-x",
            &cols.to_string(),
            "-y",
            &rows.to_string(),
            &shell_cmd,
            ";",
            "run-shell",
            "-b",
            &watchdog,
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("spawn ephemeral tmux");
    assert!(status.success(), "ephemeral tmux new-session failed");

    let wait = tmux_cmd(&guard.tmpdir, &guard.socket)
        .args(["wait-for", &marker])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("wait for tmux render");
    assert!(wait.success(), "tmux wait-for failed");

    let output = tmux_cmd(&guard.tmpdir, &guard.socket)
        .args(["capture-pane", "-p", "-t", "0:0"])
        .reliable_output()
        .expect("tmux capture-pane");
    assert!(output.status.success(), "tmux capture-pane failed");

    let captured = String::from_utf8_lossy(&output.stdout);
    let mut lines: Vec<String> = captured
        .lines()
        .take(usize::from(rows))
        .map(|l| l.trim_end().to_string())
        .collect();
    lines.resize(usize::from(rows), String::new());
    Some(lines)
}

/// The live viewer must agree with a real terminal (and exact ECMA-48
/// expectations) when an agent like `agy` emits `HPA` (`CSI Ps \``), `REP`
/// (`CSI Ps b`), and `CBT` (`CSI Ps Z`) during startup and differential
/// repaints. Comparing against an external `tmux` pane catches any
/// terminal-emulator blind spot where both the recorder and an in-process
/// `vt100` oracle would otherwise share the same missing sequence.
#[test]
fn the_pane_matches_a_real_terminal_on_cbt_hpa_and_rep_repaints() {
    let mut rig = Rig::new(
        "the_pane_matches_a_real_terminal_on_cbt_hpa_and_rep_repaints",
        COLS,
        ROWS,
        100_000,
    );

    let frame1 = concat!(
        "\x1b[6`\u{2584}\u{2580}\u{2580}\u{2584} \x1b[7bAntigravity CLI\r\n",
        "\x1b[5`\u{2580}\u{2580}\u{2580}\u{2580}\u{2580}\u{2580} \x1b[6buser@example.com\r\n",
        "| Col A | \x1b[9b| Col B |\r\n",
        "0123456789012345678901234567890123456789012345678901234567890123456789",
    );
    let frame2 = concat!(
        "\x1b[9Z",
        "\x1b[2KRewritten cleanly after CBT without right-margin wrap\r\n",
        "prefix: ..............................................................",
        "\x1b[8Z",
        "REPLACED",
    );

    rig.agent_writes(frame1.as_bytes());
    rig.frame();
    rig.agent_writes(frame2.as_bytes());
    rig.frame();

    let pane = rig.outer_rows();
    rig.log.line(format!("== outer pane rows ==\n{pane:#?}"));

    assert_eq!(
        pane[0],
        "     \u{2584}\u{2580}\u{2580}\u{2584}        Antigravity CLI"
    );
    assert_eq!(
        pane[1],
        "    \u{2580}\u{2580}\u{2580}\u{2580}\u{2580}\u{2580}       user@example.com"
    );
    assert_eq!(pane[2], "| Col A |          | Col B |");
    assert_eq!(
        pane[3],
        "Rewritten cleanly after CBT without right-margin wrap"
    );
    assert_eq!(
        pane[4],
        "prefix: REPLACED......................................................"
    );

    #[cfg(unix)]
    {
        let mut full = Vec::new();
        full.extend_from_slice(frame1.as_bytes());
        full.extend_from_slice(frame2.as_bytes());
        if let Some(tmux_rows) = render_in_real_tmux(COLS, ROWS - 1, &full) {
            rig.log.line(format!("== real tmux rows ==\n{tmux_rows:#?}"));
            assert_eq!(
                pane, tmux_rows,
                "live viewer outer pane must match real tmux screen on HPA/REP/CBT stream"
            );
        }
    }
}
