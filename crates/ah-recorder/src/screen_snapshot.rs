// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A terminal model of one session's PTY output, and the **screen snapshot**
//! that repaints it on a terminal attaching late.
//!
//! `specs/REST-Service/API.md` § "Attach Session Terminal" (backlog
//! `screen`): an attaching follower — the WebUI / Electron terminal panel,
//! `ah session attach` — is sent the screen as it stands, not a tail of raw
//! bytes. A tail fails twice over for a full-screen agent: the bytes that drew
//! most of the screen were written long ago (an agent like Claude Code redraws
//! incrementally, with relative cursor motion), and the bytes that turned on
//! the terminal modes the agent relies on — bracketed paste, application
//! cursor keys, the alternate screen, a hidden cursor — were written once, at
//! its start. A snapshot built from a model fed with the whole stream has
//! neither problem.
//!
//! The snapshot is plain terminal output: a full reset (`ESC c`), up to
//! [`SNAPSHOT_SCROLLBACK_LINES`] lines of scrollback, the visible screen, the
//! input modes, the cursor and the drawing attributes. Fed to any VT100-family
//! terminal of the model's size (xterm.js in the browser, the user's terminal
//! for `ah session attach`) it reproduces what a terminal attached from the
//! start would show; the reset makes it idempotent, so a reconnect repaints
//! over a stale screen rather than below it.
//!
//! Known limits, all of state `vt100` does not expose: while the alternate
//! screen is active the main screen behind it is not sent (a program leaving
//! the alternate screen then finds the main screen blank), and a scroll
//! region (`DECSTBM`), origin mode and the window title are not restored.
//!
//! Escape sequences: [xterm control sequences](https://invisible-island.net/xterm/ctlseqs/ctlseqs.html).

/// Scrollback lines a snapshot repaints above the visible screen, and the
/// model keeps.
pub const SNAPSHOT_SCROLLBACK_LINES: usize = 500;

/// Full terminal reset (RIS).
const RESET: &[u8] = b"\x1bc";
/// Switch to the alternate screen, saving the cursor (`DECSET 1049`).
const ENTER_ALTERNATE_SCREEN: &[u8] = b"\x1b[?1049h";
/// Focus reporting on (`DECSET 1004`): the terminal sends `CSI I` / `CSI O`.
const FOCUS_REPORTING_ON: &[u8] = b"\x1b[?1004h";
/// The DEC private mode number of focus reporting.
const FOCUS_REPORTING_MODE: u16 = 1004;

/// The text of a modelled screen read at one look: as
/// [`vt100::Screen::contents`] gives it, and the same text with every dim
/// (faint, SGR 2) cell blank. The draft reader
/// (`ah_agent_activity::read_draft_undimmed`, `specs/Live-Upgrades.md` § Safe
/// checkpoint, "Capture") finds the input row in `plain` and, for an agent that
/// draws a dim suggestion in its empty composer (Claude Code), reads the row's
/// text from `undimmed`, so the suggestion is not taken for a draft. Both come
/// from the same frame, so a row of one is the row of the other at its index.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScreenText {
    /// The text, without formatting.
    pub plain: String,
    /// The text with every dim cell written as a blank.
    pub undimmed: String,
}

impl ScreenText {
    /// Both texts of `screen`.
    pub fn of(screen: &vt100::Screen) -> Self {
        Self {
            plain: screen.contents(),
            undimmed: undimmed_contents(screen),
        }
    }
}

/// [`vt100::Screen::contents`] with every dim cell written as a blank. It walks
/// the visible rows the way `vt100`'s own `Grid::write_contents` and
/// `Row::write_contents` do, so a cell keeps its column and the blanks at the
/// end of a row are dropped (a dim suggestion at the end of the input row
/// leaves nothing). A row break is decided from the cells' text whatever their
/// attributes (a wrapped row continues its line, an empty continuation row is a
/// line of its own), so every line of the result is the line of `contents` at
/// the same index; only blank lines at the very end may be missing.
fn undimmed_contents(screen: &vt100::Screen) -> String {
    let (rows, cols) = screen.size();
    let mut text = String::new();
    let mut wrapping = false;
    for row in 0..rows {
        // The column the text written so far reaches, and whether the row has
        // any text at all, dim or not (what `vt100` breaks the line on).
        let mut written = 0u16;
        let mut has_text = false;
        let mut col = 0u16;
        while col < cols {
            let Some(cell) = screen.cell(row, col) else {
                break;
            };
            let width = if cell.is_wide() { 2 } else { 1 };
            if cell.has_contents() {
                has_text = true;
                if !cell.dim() {
                    (written..col).for_each(|_| text.push(' '));
                    text.push_str(cell.contents());
                    written = col.saturating_add(width);
                }
            }
            // A wide cell covers the next column, which holds no text of its own.
            col = col.saturating_add(width);
        }
        if wrapping && !has_text {
            text.push('\n');
        }
        let wrapped = screen.row_wrapped(row);
        if !wrapped {
            text.push('\n');
        }
        wrapping = wrapped;
    }
    while text.ends_with('\n') {
        text.pop();
    }
    text
}

/// The terminal state of one PTY stream.
pub struct ScreenModel {
    parser: vt100::Parser,
    /// Focus reporting, which `vt100` does not track.
    focus: FocusReporting,
    /// Whether any output was processed.
    has_output: bool,
}

impl std::fmt::Debug for ScreenModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (cols, rows) = self.size();
        f.debug_struct("ScreenModel")
            .field("cols", &cols)
            .field("rows", &rows)
            .field("has_output", &self.has_output)
            .finish_non_exhaustive()
    }
}

impl ScreenModel {
    /// A blank terminal of `cols`×`rows` (each at least 1).
    pub fn new(cols: u16, rows: u16) -> Self {
        Self {
            parser: vt100::Parser::new(rows.max(1), cols.max(1), SNAPSHOT_SCROLLBACK_LINES),
            focus: FocusReporting::default(),
            has_output: false,
        }
    }

    /// Feed PTY output.
    pub fn process(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        self.has_output = true;
        self.parser.process(bytes);
        self.focus.scan(bytes);
    }

    /// The PTY was resized to `cols`×`rows`. A zero dimension is ignored, as
    /// the recorder ignores it.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        if cols == 0 || rows == 0 {
            return;
        }
        self.parser.screen_mut().set_size(rows, cols);
    }

    /// The grid as (cols, rows).
    pub fn size(&self) -> (u16, u16) {
        let (rows, cols) = self.parser.screen().size();
        (cols, rows)
    }

    /// Whether any output was processed.
    pub fn has_output(&self) -> bool {
        self.has_output
    }

    /// The modelled screen.
    pub fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    /// Whether the program enabled focus reporting.
    pub fn focus_reporting(&self) -> bool {
        self.focus.enabled
    }

    /// The bytes that repaint this terminal's state on a terminal of the same
    /// size (see the module docs).
    pub fn snapshot(&self) -> Vec<u8> {
        let screen = self.parser.screen();
        let (rows, _) = screen.size();
        let mut out = Vec::with_capacity(16 * 1024);
        out.extend_from_slice(RESET);
        if screen.alternate_screen() {
            out.extend_from_slice(ENTER_ALTERNATE_SCREEN);
        } else {
            let used = screen.used_scrollback_lines();
            let start = used.saturating_sub(SNAPSHOT_SCROLLBACK_LINES);
            for index in start..used {
                // Each row is formatted from default attributes.
                out.extend_from_slice(b"\x1b[0m");
                out.extend_from_slice(&screen.row_by_global_index_formatted(index));
                out.extend_from_slice(b"\x1b[0m\r\n");
            }
            if used > start {
                // The scrollback rows above still fill the top of the screen;
                // scroll every one of them into the receiving terminal's own
                // history before the screen is drawn over it. After k rows and
                // k line feeds the cursor is on row min(k, rows - 1), so
                // rows - 1 more line feeds scroll exactly k rows off the top.
                for _ in 1..rows {
                    out.extend_from_slice(b"\r\n");
                }
            }
        }
        // Clears the screen, then draws every row with its attributes.
        out.extend_from_slice(&screen.contents_formatted());
        out.extend_from_slice(&screen.input_mode_formatted());
        if self.focus.enabled {
            out.extend_from_slice(FOCUS_REPORTING_ON);
        }
        out.extend_from_slice(&screen.cursor_state_formatted());
        // `cursor_state_formatted` may change the attributes it draws with to
        // reach the cursor; end on the screen's own.
        out.extend_from_slice(&screen.attributes_formatted());
        out
    }
}

/// Tracks `DECSET` / `DECRST 1004` (and a full reset) across chunk
/// boundaries: the one input mode a snapshot restores that `vt100` does not
/// model.
#[derive(Debug, Default)]
struct FocusReporting {
    enabled: bool,
    state: ScanState,
}

#[derive(Debug, Default)]
enum ScanState {
    #[default]
    Ground,
    Escape,
    /// `CSI`, before its first parameter byte.
    Csi,
    /// `CSI ?`, with the parameters read so far.
    DecPrivate {
        params: Vec<u16>,
        current: Option<u16>,
    },
    /// Inside some other control sequence, skipped to its final byte.
    OtherCsi,
}

impl FocusReporting {
    fn scan(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.state = match std::mem::take(&mut self.state) {
                ScanState::Ground => match byte {
                    0x1b => ScanState::Escape,
                    _ => ScanState::Ground,
                },
                ScanState::Escape => match byte {
                    b'[' => ScanState::Csi,
                    // RIS resets every mode.
                    b'c' => {
                        self.enabled = false;
                        ScanState::Ground
                    }
                    0x1b => ScanState::Escape,
                    _ => ScanState::Ground,
                },
                ScanState::Csi => match byte {
                    b'?' => ScanState::DecPrivate {
                        params: Vec::new(),
                        current: None,
                    },
                    0x40..=0x7e => ScanState::Ground,
                    0x1b => ScanState::Escape,
                    _ => ScanState::OtherCsi,
                },
                ScanState::DecPrivate {
                    mut params,
                    current,
                } => match byte {
                    b'0'..=b'9' => {
                        let digit = u16::from(byte - b'0');
                        let value = current.unwrap_or(0).saturating_mul(10).saturating_add(digit);
                        ScanState::DecPrivate {
                            params,
                            current: Some(value),
                        }
                    }
                    b';' => {
                        params.push(current.unwrap_or(0));
                        ScanState::DecPrivate {
                            params,
                            current: None,
                        }
                    }
                    b'h' | b'l' => {
                        params.extend(current);
                        if params.contains(&FOCUS_REPORTING_MODE) {
                            self.enabled = byte == b'h';
                        }
                        ScanState::Ground
                    }
                    0x40..=0x7e => ScanState::Ground,
                    0x1b => ScanState::Escape,
                    _ => ScanState::OtherCsi,
                },
                ScanState::OtherCsi => match byte {
                    0x40..=0x7e => ScanState::Ground,
                    0x1b => ScanState::Escape,
                    _ => ScanState::OtherCsi,
                },
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feed `bytes` to a fresh model of the same size and return it: what a
    /// terminal attached from the start would hold.
    fn replay(cols: u16, rows: u16, bytes: &[u8]) -> ScreenModel {
        let mut model = ScreenModel::new(cols, rows);
        model.process(bytes);
        model
    }

    /// The observable state a snapshot must carry over.
    fn assert_same_terminal(expected: &ScreenModel, actual: &ScreenModel) {
        let (e, a) = (expected.screen(), actual.screen());
        assert_eq!(a.size(), e.size(), "size");
        assert_eq!(a.contents_formatted(), e.contents_formatted(), "screen");
        assert_eq!(a.contents(), e.contents(), "screen text");
        assert_eq!(a.cursor_position(), e.cursor_position(), "cursor");
        assert_eq!(a.hide_cursor(), e.hide_cursor(), "cursor visibility");
        assert_eq!(
            a.alternate_screen(),
            e.alternate_screen(),
            "alternate screen"
        );
        assert_eq!(
            a.application_cursor(),
            e.application_cursor(),
            "application cursor"
        );
        assert_eq!(
            a.application_keypad(),
            e.application_keypad(),
            "application keypad"
        );
        assert_eq!(a.bracketed_paste(), e.bracketed_paste(), "bracketed paste");
        assert_eq!(
            a.mouse_protocol_mode(),
            e.mouse_protocol_mode(),
            "mouse mode"
        );
        assert_eq!(
            a.mouse_protocol_encoding(),
            e.mouse_protocol_encoding(),
            "mouse encoding"
        );
        assert_eq!(
            actual.focus_reporting(),
            expected.focus_reporting(),
            "focus reporting"
        );
        assert_eq!(
            a.attributes_formatted(),
            e.attributes_formatted(),
            "attributes"
        );
    }

    /// The snapshot of a full-screen program, fed to a blank terminal,
    /// reproduces its screen, cursor and every input mode — although it was
    /// drawn incrementally and the modes were set once, at the start.
    #[test]
    fn a_snapshot_reproduces_screen_cursor_and_modes() {
        let mut stream = Vec::new();
        // Modes set once, at start.
        stream.extend_from_slice(b"\x1b[?2004h\x1b[?1h\x1b=\x1b[?1000h\x1b[?1006h\x1b[?1004h");
        stream.extend_from_slice(b"\x1b[2J\x1b[H\x1b[1;34mHEADER\x1b[0m drawn once");
        // Incremental redraws with relative motion and colour.
        for i in 0..200 {
            stream.extend_from_slice(format!("\x1b[5;3H\x1b[32mcounter {i:05}\x1b[0m").as_bytes());
        }
        stream.extend_from_slice("\x1b[8;1H> draft input ünïcödé 中文".as_bytes());
        stream.extend_from_slice(b"\x1b[8;9H\x1b[?25l\x1b[4m");
        let source = replay(60, 12, &stream);

        let painted = replay(60, 12, &source.snapshot());
        assert_same_terminal(&source, &painted);
        assert!(painted.screen().contents().contains("HEADER drawn once"));
        assert!(painted.screen().contents().contains("counter 00199"));
    }

    /// Two emoji cells that would join into one cluster when printed one
    /// after the other (`👍` and a skin-tone modifier) stay apart when the
    /// program writes them apart, as in tmux, because the parser joins on the
    /// cursor's position alone (`specs/ah-agent-record.md` § 7.2, "An emoji
    /// cluster is one cell"). The snapshot keeps them apart too: the modifier
    /// written before its base, a pair in the last cells of a wrapped row, and
    /// a modifier moved to the first column of the row a wrapped row
    /// continues. Fails with the vt100 fork at fb1bf65, whose formatted
    /// contents printed each pair in order, so the receiving terminal joined
    /// them.
    #[test]
    fn a_snapshot_keeps_emoji_cells_the_program_wrote_apart() {
        let stream = "\x1b[1;3H\u{1f3fd}\x1b[1;1H\u{1f44d}\x1b[1;5HZ\
            \x1b[3;19H\u{1f3fd}x\x1b[3;17H\u{1f44d}\
            \x1b[5;1Habcdefghijklmnopqr\u{1f44d}x\r\u{1f3fd}Z";
        let source = replay(20, 6, stream.as_bytes());
        let snapshot = source.snapshot();
        // The snapshot's bytes, for a failure to point at.
        let log = std::env::temp_dir().join(format!(
            "ah-recorder-a-snapshot-keeps-emoji-cells-apart-{}.log",
            std::process::id()
        ));
        std::fs::write(
            &log,
            format!("snapshot: {:?}\n", String::from_utf8_lossy(&snapshot)),
        )
        .expect("write the test log");
        let painted = replay(20, 6, &snapshot);
        assert_same_terminal(&source, &painted);

        // The cells tmux 3.6a lays the stream out in, measured in a detached
        // 20x6 pane written with `stty -opost`, as (row, column, contents,
        // two columns wide); rows 2 and 4 are wrapped (`capture-pane -J`
        // joins them) and the cursor ends at row 5, column 3.
        let mut tmux = vec![
            (0, 0, "\u{1f44d}".to_string(), true),
            (0, 2, "\u{1f3fd}".to_string(), true),
            (0, 4, "Z".to_string(), false),
            (2, 16, "\u{1f44d}".to_string(), true),
            (2, 18, "\u{1f3fd}".to_string(), true),
            (3, 0, "x".to_string(), false),
        ];
        tmux.extend(('a'..='r').zip(0..).map(|(c, col)| (4, col, c.to_string(), false)));
        tmux.extend([
            (4, 18, "\u{1f44d}".to_string(), true),
            (5, 0, "\u{1f3fd}".to_string(), true),
            (5, 2, "Z".to_string(), false),
        ]);
        let screen = painted.screen();
        let mut cells = Vec::new();
        for row in 0..6 {
            for col in 0..20 {
                if let Some(cell) = screen.cell(row, col).filter(|cell| cell.has_contents()) {
                    cells.push((row, col, cell.contents().to_string(), cell.is_wide()));
                }
            }
        }
        assert_eq!(
            cells,
            tmux,
            "the painted cells, as (row, column, contents, wide); log: {}",
            log.display()
        );
        let wrapped: Vec<u16> = (0..6).filter(|&row| screen.row_wrapped(row)).collect();
        assert_eq!(wrapped, [2, 4], "the wrapped rows");
        assert_eq!(screen.cursor_position(), (5, 3), "the cursor");
    }

    /// A cluster completed in the last column of a row (a second regional
    /// indicator, or VS16 after `⚠`) stays one column wide there with the
    /// cursor on it, as in tmux (`specs/ah-agent-record.md` § 7.2, "An emoji
    /// cluster is one cell"). Completed over the last cell of a row that had
    /// wrapped, the row stays wrapped, and the snapshot rebuilds it so: the
    /// cluster in the last column, the row wrapped, the cursor on the cell.
    /// Fails with the vt100 fork at 2f692e5, whose formatted contents printed
    /// the cell whole, so the next row's first character was printed over it
    /// instead of wrapping the row.
    #[test]
    fn a_snapshot_keeps_a_cluster_completed_in_the_last_column_of_a_wrapped_row() {
        let flag = "\u{1f1ec}\u{1f1ec}";
        let warning = "\u{26a0}\u{fe0f}";
        let stream =
            format!("\x1b[2;10H\u{1f1ec}x\x1b[2;10H{flag}\x1b[4;10H\u{26a0}x\x1b[4;10H{warning}");
        let source = replay(10, 5, stream.as_bytes());
        let snapshot = source.snapshot();
        // The snapshot's bytes, for a failure to point at.
        let log = std::env::temp_dir().join(format!(
            "ah-recorder-a-snapshot-keeps-a-cluster-completed-in-the-last-column-{}.log",
            std::process::id()
        ));
        std::fs::write(
            &log,
            format!("snapshot: {:?}\n", String::from_utf8_lossy(&snapshot)),
        )
        .expect("write the test log");
        let painted = replay(10, 5, &snapshot);
        assert_same_terminal(&source, &painted);

        // The cells tmux 3.6a lays the stream out in, measured in a detached
        // 10x5 pane written with `stty -opost`, as (row, column, contents,
        // two columns wide); rows 1 and 3 are wrapped (`capture-pane -J`
        // joins them) and the cursor ends at row 3, column 9.
        let tmux = vec![
            (1, 9, flag.to_string(), false),
            (2, 0, "x".to_string(), false),
            (3, 9, warning.to_string(), false),
            (4, 0, "x".to_string(), false),
        ];
        let screen = painted.screen();
        let mut cells = Vec::new();
        for row in 0..5 {
            for col in 0..10 {
                if let Some(cell) = screen.cell(row, col).filter(|cell| cell.has_contents()) {
                    cells.push((row, col, cell.contents().to_string(), cell.is_wide()));
                }
            }
        }
        assert_eq!(
            cells,
            tmux,
            "the painted cells, as (row, column, contents, wide); log: {}",
            log.display()
        );
        let wrapped: Vec<u16> = (0..5).filter(|&row| screen.row_wrapped(row)).collect();
        assert_eq!(wrapped, [1, 3], "the wrapped rows");
        assert_eq!(screen.cursor_position(), (3, 9), "the cursor");
    }

    /// On the alternate screen the snapshot enters it, so the program's
    /// eventual leave works as the program expects.
    #[test]
    fn a_snapshot_of_the_alternate_screen_enters_it() {
        let stream = b"main screen text\r\n\x1b[?1049h\x1b[H\x1b[2JALT SCREEN\x1b[3;4H";
        let source = replay(40, 6, stream);
        let painted = replay(40, 6, &source.snapshot());
        assert_same_terminal(&source, &painted);
        assert!(painted.screen().alternate_screen());
    }

    /// Lines that scrolled off the screen are repainted as the receiving
    /// terminal's scrollback, in order, above an identical screen.
    #[test]
    fn a_snapshot_repaints_the_scrollback_above_the_screen() {
        let mut stream = Vec::new();
        for i in 0..30 {
            stream.extend_from_slice(format!("line {i:02} \x1b[31mred\x1b[0m\r\n").as_bytes());
        }
        stream.extend_from_slice(b"prompt> ");
        let source = replay(30, 8, &stream);
        assert_eq!(source.screen().used_scrollback_lines(), 23);

        let painted = replay(30, 8, &source.snapshot());
        assert_same_terminal(&source, &painted);
        let history = |model: &ScreenModel| {
            let screen = model.screen();
            (0..screen.used_scrollback_lines())
                .map(|index| screen.row_by_global_index(index))
                .collect::<Vec<_>>()
        };
        assert_eq!(history(&painted), history(&source));
        assert_eq!(history(&painted)[0].trim_end(), "line 00 red");
    }

    /// The scrollback a snapshot carries is bounded.
    #[test]
    fn the_scrollback_in_a_snapshot_is_bounded() {
        let mut stream = Vec::new();
        for i in 0..(SNAPSHOT_SCROLLBACK_LINES + 300) {
            stream.extend_from_slice(format!("history {i}\r\n").as_bytes());
        }
        let source = replay(20, 5, &stream);
        let painted = replay(20, 5, &source.snapshot());
        assert_same_terminal(&source, &painted);
        assert_eq!(
            painted.screen().used_scrollback_lines(),
            SNAPSHOT_SCROLLBACK_LINES
        );
    }

    /// The snapshot begins with a full reset, so painting it over a terminal
    /// that already shows something (a reconnect) replaces what it shows.
    #[test]
    fn a_snapshot_replaces_what_the_terminal_showed() {
        let source = replay(30, 6, b"\x1b[?2004hcurrent screen");
        let mut stale = replay(30, 6, b"\x1b[?1hstale screen\r\nmore stale\x1b[?1004h");
        stale.process(&source.snapshot());
        assert_same_terminal(&source, &stale);
        assert!(!stale.screen().contents().contains("stale"));
    }

    /// Focus reporting is tracked across chunk boundaries, in combined mode
    /// lists, and is cleared by a reset.
    #[test]
    fn focus_reporting_is_tracked_across_chunks() {
        let mut model = ScreenModel::new(10, 3);
        model.process(b"\x1b[?10");
        model.process(b"04h");
        assert!(model.focus_reporting());
        model.process(b"\x1b[?2004;1004l");
        assert!(!model.focus_reporting());
        model.process(b"\x1b[?25;1004h");
        assert!(model.focus_reporting());
        // Mode 10040 is not 1004; a non-private CSI is not a mode change.
        model.process(b"\x1b[?10040l\x1b[1004l");
        assert!(model.focus_reporting());
        model.process(b"\x1bc");
        assert!(!model.focus_reporting());
    }

    /// A resize takes effect, and a zero dimension is ignored.
    #[test]
    fn resize_ignores_a_zero_dimension() {
        let mut model = ScreenModel::new(80, 24);
        model.resize(120, 40);
        assert_eq!(model.size(), (120, 40));
        model.resize(0, 10);
        model.resize(10, 0);
        assert_eq!(model.size(), (120, 40));
        assert!(!model.has_output());
        model.process(b"x");
        assert!(model.has_output());
    }
}
