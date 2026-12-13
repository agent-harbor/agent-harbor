// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// TerminalState - Core state machine for accurate terminal reconstruction
//
// This module provides TerminalState which maintains a vt100 parser and processes
// terminal events in chronological order to provide accurate answers about terminal
// content and snapshot positioning.
//
// PROBLEM STATEMENT:
// Terminal output is not immutable - lines can be overwritten by subsequent output
// (especially with carriage returns '\r'). Byte-position based approaches that try to
// correlate snapshots with "last_write_byte" positions become unreliable because the
// terminal content at those positions can change after the snapshot was taken.
//
// SOLUTION:
// Process all events (PTY data and snapshots) in the exact chronological order they
// occurred. When a snapshot is recorded, capture which line was currently active
// (cursor position) in the vt100 model. This association remains valid even if the
// line content changes later, because we're tracking the line index that was active
// at snapshot time, not the content that happened to be there.
//
// ALGORITHM OVERVIEW:
// 1. Live recording: PTY bytes → vt100 parser → terminal state updates
//    When snapshot arrives → record association with current active line (cursor row)
//    UI queries current vt100 state for content and snapshot indicators
//
// 2. Replay: Start with fresh TerminalState → replay all events chronologically
//    (data, resizes, snapshots) → final state contains accurate associations
//    Iterate through lines, emitting content and snapshot markers
//
// This ensures snapshot positioning reflects the actual terminal state at capture time,
// not potentially incorrect byte-based approximations that can become stale.

/// An absolute line index representing a line in the complete terminal output history.
///
/// This represents the total number of lines that have been processed since
/// terminal initialization, regardless of scrollback buffer limits. LineIndex(0)
/// refers to the first line ever output, LineIndex(1) to the second line, etc.
///
/// Please note that line here means a screen line (which may originate from a long
/// real line that was wrapped to multiple screen lines).
///
/// This type is used for snapshot positioning, which must remain valid even when
/// lines have scrolled out of the scrollback buffer entirely.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct LineIndex(pub usize);

impl LineIndex {
    /// Get the underlying usize value
    pub fn as_usize(self) -> usize {
        self.0
    }
}

impl std::fmt::Display for LineIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::ops::Add<usize> for LineIndex {
    type Output = LineIndex;

    fn add(self, rhs: usize) -> Self::Output {
        LineIndex(self.0 + rhs)
    }
}

/// A line index within the currently accessible terminal memory.
///
/// This includes lines in both the visible screen area and the scrollback buffer,
/// but excludes lines that have scrolled out of the scrollback buffer entirely.
/// InMemoryLineIndex(0) refers to the oldest line still in memory (top of scrollback),
/// and higher indices refer to more recent lines.
///
/// This type is used for accessing terminal content that is currently available
/// for display and navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InMemoryLineIndex(pub usize);

impl InMemoryLineIndex {
    /// Get the underlying usize value
    pub fn as_usize(self) -> usize {
        self.0
    }
}

impl std::fmt::Display for InMemoryLineIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// A line index within the currently visible screen area.
///
/// This represents rows on the terminal screen that are currently visible to the user.
/// ScreenLineIndex(0) refers to the top row of the screen, ScreenLineIndex(1) to the
/// second row, etc., up to the screen height.
///
/// This type is used for operations that are specific to the visible viewport,
/// such as cursor positioning within the visible area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScreenLineIndex(pub usize);

impl ScreenLineIndex {
    /// Get the underlying usize value
    pub fn as_usize(self) -> usize {
        self.0
    }
}

impl std::fmt::Display for ScreenLineIndex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// A newtype for terminal column indices to prevent accidental assignments
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct ColumnIndex(pub usize);

impl ColumnIndex {
    /// Get the underlying usize value
    pub fn as_usize(self) -> usize {
        self.0
    }
}

/// Terminal feature flags that track which input-affecting modes are active
///
/// The mouse tracking modes (`?9`, `?1000`, `?1002`, `?1003`) are handled by
/// the vt100 parser itself and are read from its screen by
/// [`TerminalState::term_features`]. The parser keeps a single current mouse
/// *encoding*, so a program that enables both `?1006` and `?1005` would lose
/// one of them there; [`TerminalState`] therefore tracks those two encodings
/// as independent flags by scanning the PTY data itself
/// ([`MouseEncodingModes`]). The parser does not know `?1015` (URXVT
/// encoding) or `?1016` (SGR-pixel encoding); those reach the
/// `unhandled_csi` callback and are tracked here
/// (<https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h2-Mouse-Tracking>).
#[derive(Debug, Clone, Default)]
pub struct TermFeatures {
    pub mouse_1000: bool, // click
    pub mouse_1002: bool, // button-motion
    pub mouse_1003: bool, // any-motion
    /// `?1005`: UTF-8 mouse encoding.
    pub utf8_mouse_1005: bool,
    /// `?1006`: SGR mouse encoding (`CSI < b ; x ; y M/m`).
    pub sgr_mouse_1006: bool,
    /// `?1015`: URXVT mouse encoding (`CSI 32+b ; x ; y M`).
    pub urxvt_mouse_1015: bool,
    /// `?1016`: SGR mouse encoding with pixel coordinates.
    pub sgr_pixel_mouse_1016: bool,
    pub focus_1004: bool,
    pub bracketed_paste_2004: bool,
    pub app_cursor_1: bool, // DECCKM
    /// The cursor shape the program last selected with DECSCUSR
    /// (`CSI Ps SP q`): its parameter `Ps`, 0 (the terminal's default shape)
    /// until it selects one and again after a soft reset (DECSTR, `CSI ! p`).
    /// The vt100 parser does not model the shape; it is tracked from the
    /// `unhandled_csi` callback
    /// (<https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h3-Functions-using-CSI-_-ordered-by-the-final-character_s_>).
    pub cursor_shape: u16,
}

/// A program's terminal cursor ([`TerminalState::program_cursor`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ProgramCursor {
    /// The cursor's row on the program's screen (0-based).
    pub row: u16,
    /// The cursor's column (0-based).
    pub col: u16,
    /// Whether the program shows the cursor (DECTCEM, `CSI ? 25 h/l`).
    pub visible: bool,
    /// The DECSCUSR parameter of the shape it selected (0: the default).
    pub shape: u16,
}

/// No-op callbacks implementation for vt100 parser when no PTY interaction is needed
#[allow(dead_code)]
struct NoOpCallbacks;

impl vt100::Callbacks for NoOpCallbacks {
    fn unhandled_csi(
        &mut self,
        _screen: &mut vt100::Screen,
        _i1: Option<u8>,
        _i2: Option<u8>,
        _params: &[&[u16]],
        _action: char,
    ) {
        // Do nothing
    }
}

/// VT100 callbacks implementation for handling terminal queries and mode changes
pub type WriteReplyFn = std::sync::Arc<dyn Fn(&[u8]) + Send + Sync>;
#[derive(Clone)]
pub struct TermCallbacks {
    pub feats: std::sync::Arc<std::sync::Mutex<TermFeatures>>,
    /// Where to write terminal replies (CPR, DA, etc.)
    pub write_reply: WriteReplyFn,
}

impl vt100::Callbacks for TermCallbacks {
    fn unhandled_csi(
        &mut self,
        screen: &mut vt100::Screen,
        i1: Option<u8>,
        i2: Option<u8>,
        params: &[&[u16]],
        action: char,
    ) {
        // Handle DEC Private Modes: CSI ? Pm h/l
        if i1 == Some(b'?') && (action == 'h' || action == 'l') {
            let set = action == 'h';
            if let Ok(mut feats) = self.feats.lock() {
                for p in params.iter() {
                    for &m in p.iter() {
                        match m {
                            // Note: mode 1 (DECCKM) is handled natively by the vt100
                            // parser and never reaches unhandled_csi. The app_cursor_1
                            // field is read from parser.screen().application_cursor()
                            // instead. This arm is kept for documentation only.
                            1 => feats.app_cursor_1 = set,
                            1000 => feats.mouse_1000 = set,
                            1002 => feats.mouse_1002 = set,
                            1003 => feats.mouse_1003 = set,
                            1004 => feats.focus_1004 = set,
                            1006 => feats.sgr_mouse_1006 = set,
                            1015 => feats.urxvt_mouse_1015 = set,
                            1016 => feats.sgr_pixel_mouse_1016 = set,
                            2004 => feats.bracketed_paste_2004 = set,
                            _ => {}
                        }
                    }
                }
            }
            return;
        }

        // DECSCUSR, `CSI Ps SP q`: the cursor shape. A parameter xterm does
        // not define (above 6) is ignored, as a terminal ignores it.
        if i1 == Some(b' ') && i2.is_none() && action == 'q' {
            let ps = params.first().and_then(|p| p.first().copied()).unwrap_or(0);
            if ps <= 6 {
                if let Ok(mut feats) = self.feats.lock() {
                    feats.cursor_shape = ps;
                }
            }
            return;
        }

        // DECSTR, `CSI ! p` (soft terminal reset): the cursor shape returns to
        // the terminal's default.
        if i1 == Some(b'!') && i2.is_none() && action == 'p' {
            if let Ok(mut feats) = self.feats.lock() {
                feats.cursor_shape = 0;
            }
            return;
        }

        // Device Status Report request we must answer: CSI 6 n -> reply CSI row;col R
        if i1.is_none() && i2.is_none() && action == 'n' {
            if let Some(p) = params.first() {
                if p.first() == Some(&6) {
                    // Get 1-based cursor position from vt100 screen
                    let (row0, col0) = screen.cursor_position();
                    let (row, col) = (row0 + 1, col0 + 1);
                    let reply = format!("\x1b[{};{}R", row, col);
                    (self.write_reply)(reply.as_bytes());
                }
            }
        }
    }
}

/// A line of the frame scrollback as the vt100 formatter wrote it, with the
/// column count of the screen it was formatted from. The terminal can be
/// resized after the line was captured, and the line keeps its own width: a
/// consumer that parses it again needs a parser at least that wide, or the
/// line wraps there and its start is lost
/// (`issues/2026-11-09-the-session-viewers-line-parser-panics-on-a-row-wider-than-1000-columns.org`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct FormattedLine {
    bytes: Vec<u8>,
    cols: u16,
}

impl FormattedLine {
    /// Row `row` (a global index: scrollback, then visible rows) of `screen`.
    fn of_row(screen: &vt100::Screen, row: usize) -> Self {
        Self {
            bytes: screen.row_by_global_index_formatted(row),
            cols: screen.size().1,
        }
    }
}

/// TerminalState maintains accurate terminal state by processing events chronologically
///
/// This state machine processes PTY data and snapshot events in the exact order they
/// occurred during recording, maintaining a vt100 parser to accurately track terminal
/// content and associate snapshots with the lines that were active when they were captured.
///
/// Key operations:
/// - `process_data()`: Feeds PTY output through vt100 parser, updating terminal state
/// - `record_snapshot()`: Associates snapshot with current active line (cursor position)
/// - `has_snapshot_at_line()`: Binary search to check for snapshots at specific lines
/// - `line_content()`: Returns ANSI-formatted content of any terminal line
///
/// The snapshot associations are immutable once recorded - they reflect the terminal
/// state at the exact moment the snapshot was taken, not subject to later content changes.
pub struct TerminalState {
    /// vt100 parser for terminal state reconstruction (contains callbacks)
    parser: vt100::Parser<TermCallbacks>,
    /// Current terminal feature flags (shared with callbacks)
    term_features: std::sync::Arc<std::sync::Mutex<TermFeatures>>,
    /// Snapshots associated with specific positions, sorted by line index
    /// Since snapshots are recorded chronologically, line numbers are strictly increasing
    snapshots: Vec<crate::Snapshot>,

    /// Whether `compute_indicator_lines()` has been called.
    ///
    /// Set to `true` after the first call to avoid redundant work. Reset to
    /// `false` when new snapshots are added so the next render pass will
    /// recompute.
    indicator_lines_computed: bool,

    /// Virtual scrollback for cursor-addressed TUI applications (Codex, Claude Code, etc.).
    ///
    /// These apps redraw the screen in-place using cursor positioning (`ESC[H` etc.) and
    /// never produce natural scrollback in the vt100 parser. To enable scrolling in the
    /// session viewer, we detect full-screen redraws and capture the current screen content
    /// before the redraw overwrites it. Each captured frame is stored as individual lines
    /// in this buffer, preserving ANSI formatting.
    ///
    /// The buffer grows as the TUI app redraws. Consecutive duplicate frames are suppressed
    /// to avoid wasting memory on cursor-blink or status-bar-only refreshes. Its lines
    /// precede the parser's scrollback, in the absolute numbering as in time, and count
    /// toward the same cap ([`Self::scrollback_cap`]): the oldest frame lines are
    /// discarded first (`specs/ah-agent-record.md` section 7.7).
    frame_scrollback_formatted: Vec<FormattedLine>,
    /// Plain-text version of frame_scrollback for text-mode callers.
    frame_scrollback_plain: Vec<String>,
    /// Last captured (trimmed) screen frame, stored for overlap detection.
    ///
    /// We store this explicitly rather than reconstructing it from the tail of
    /// `frame_scrollback_plain` because the scrollback is intentionally compacted:
    /// when consecutive frames overlap heavily (typical for chat UIs), we only
    /// append the non-overlapping "new" lines to avoid massive duplication.
    last_captured_frame_plain: Option<Vec<String>>,
    /// Formatted (ANSI) version of `last_captured_frame_plain`.
    last_captured_frame_formatted: Option<Vec<FormattedLine>>,
    /// The main screen as it was when the program switched to the alternate
    /// screen, as bytes that redraw it (its visible contents, then its cursor
    /// position), or `None` while the program is on the main screen.
    ///
    /// The alternate-screen switches are stripped (see [`Self::process_data`]),
    /// so everything a program draws there lands on the one screen the parser
    /// has. A program that leaves the alternate screen expects a terminal to
    /// show the main screen again: agy, for one, draws its sign-in interstitial
    /// ("You are currently not signed in. Signing in...") on the alternate
    /// screen and its session on the main screen after leaving it. The leave
    /// therefore redraws this saved main screen, so what was drawn on the
    /// alternate screen does not stay visible under the program's next output
    /// (`specs/ah-agent-record.md` § 7.2).
    main_screen_before_alternate: Option<SavedMainScreen>,
    /// The mouse encodings `?1005` and `?1006` the program has enabled, each
    /// on its own (the parser keeps only the last one set).
    mouse_encodings: MouseEncodingModes,
    /// How many lines may be held above the screen: the parser's scrollback
    /// and the frame scrollback together (`specs/ah-agent-record.md` section 7.7).
    scrollback_cap: usize,
    /// Frame scrollback lines discarded to keep within [`Self::scrollback_cap`].
    /// They are the oldest lines of the session, so they count among the lines
    /// that dropped off the top (see [`Self::lines_dropped`]).
    frame_lines_dropped: usize,
    /// Finds each full reset (`ESC c`) in the bytes the parser is fed, so the
    /// held lines can be kept across it ([`Self::keep_held_lines_across_full_reset`]).
    full_reset_scan: FullResetScan,
    /// The start of an alternate-screen switch at the end of the last PTY
    /// read, held back until the next read completes it or shows it is
    /// something else ([`Self::process_data`]).
    alternate_screen_pending: Vec<u8>,
    /// The gutter the program keeps at the edges of its screen, measured on
    /// each full redraw (each frame boundary, the screen then holding the
    /// finished previous frame) and on each resize
    /// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ5; see
    /// [`crate::screen_gutter`]).
    gutter: crate::screen_gutter::GutterTracker,
}

/// Finds a full reset (RIS, `ESC c`) where the parser performs one, across
/// the PTY reads that split it.
///
/// The parser (`vte`) enters its escape state on every `ESC`, whatever it was
/// parsing: an `ESC` ends a CSI or DCS sequence and an OSC or APC string. In
/// the escape state it executes C0 controls and ignores `DEL` and bytes from
/// 0x80 without leaving it, `CAN` and `SUB` cancel it, and any other byte ends
/// it; `c` ends it as RIS, which the vt100 fork performs by replacing its
/// screen (and its count of dropped lines) with a new one. A `c` that follows
/// an intermediate byte (`ESC # c`), or that is a sequence's final byte or a
/// string's content, is not a reset. Nor is a `c` after an 8-bit CSI (0x9b):
/// `vte` executes 0x9b as a C1 control and stays in its ground state.
/// (<https://vt100.net/emu/dec_ansi_parser>,
/// <https://vt100.net/docs/vt510-rm/RIS.html>)
#[derive(Debug, Clone, Default)]
struct FullResetScan {
    /// The parser is in its escape state, with no intermediate bytes.
    escape: bool,
}

impl FullResetScan {
    /// Scan one byte the parser is about to be fed; `true` when the parser
    /// will perform a full reset on it.
    fn completes_full_reset(&mut self, byte: u8) -> bool {
        match byte {
            0x1b => {
                self.escape = true;
                false
            }
            _ if !self.escape => false,
            b'c' => {
                self.escape = false;
                true
            }
            0x18 | 0x1a => {
                self.escape = false;
                false
            }
            0x00..=0x1f | 0x7f..=0xff => false,
            _ => {
                self.escape = false;
                false
            }
        }
    }
}

/// The alternate-screen switches [`split_alternate_screen_sequences`] finds.
const ALTERNATE_SCREEN_SWITCHES: [&[u8]; 6] = [
    b"\x1b[?1049h",
    b"\x1b[?1049l",
    b"\x1b[?47h",
    b"\x1b[?47l",
    b"\x1b[?1047h",
    b"\x1b[?1047l",
];

/// The length of the start of an alternate-screen switch that `data` ends
/// with (`ESC`, `ESC [`, ... `ESC [ ? 1049`), or 0.
fn incomplete_alternate_screen_switch_len(data: &[u8]) -> usize {
    let longest = ALTERNATE_SCREEN_SWITCHES.iter().map(|s| s.len()).max().unwrap_or(0);
    let from = data.len().saturating_sub(longest - 1);
    let Some(esc) = data[from..].iter().rposition(|&b| b == 0x1b) else {
        return 0;
    };
    let tail = &data[from + esc..];
    if ALTERNATE_SCREEN_SWITCHES
        .iter()
        .any(|switch| switch.len() > tail.len() && switch.starts_with(tail))
    {
        tail.len()
    } else {
        0
    }
}

/// The mouse report encodings `?1005` (UTF-8) and `?1006` (SGR) a program has
/// enabled, tracked as independent flags.
///
/// The vt100 parser handles both modes itself (they never reach the
/// `unhandled_csi` callback) but keeps one current encoding, the last one set,
/// and a reset of the other one leaves it at the default. A program that
/// enables several encodings asks for the most capable one it knows, so the
/// live recorder prefers SGR, then URXVT, then UTF-8
/// (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ8); that needs each flag. This
/// scans the PTY data for `CSI ? Pm h` / `CSI ? Pm l`, keeping an incomplete
/// sequence at the end of one chunk until the next
/// (<https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h2-Mouse-Tracking>).
#[derive(Debug, Clone, Default)]
struct MouseEncodingModes {
    utf8_1005: bool,
    sgr_1006: bool,
    /// The start of a DEC private mode sequence cut off at the end of the last
    /// chunk.
    pending: Vec<u8>,
}

/// The longest incomplete `CSI ? Pm` kept for the next chunk; a longer one is
/// not a mode change any program sends and is dropped.
const MAX_PENDING_DEC_MODE_BYTES: usize = 64;

/// How a DEC private mode sequence starting at an ESC parses.
enum DecModeScan<'a> {
    /// `CSI ? Pm h|l`: its length, whether it sets, and its parameter bytes.
    Complete {
        len: usize,
        set: bool,
        params: &'a [u8],
    },
    /// A prefix of one, cut off by the end of the data.
    Incomplete,
    /// Not a DEC private mode set/reset.
    Other,
}

impl MouseEncodingModes {
    /// Scan a chunk of PTY data.
    fn scan(&mut self, data: &[u8]) {
        if self.pending.is_empty() {
            let tail = self.scan_complete(data);
            self.keep_pending(&data[tail..]);
        } else {
            let mut joined = std::mem::take(&mut self.pending);
            joined.extend_from_slice(data);
            let tail = self.scan_complete(&joined);
            self.keep_pending(&joined[tail..]);
        }
    }

    /// Apply every complete DEC private mode change in `data`; return where an
    /// incomplete one at its end starts (`data.len()` when there is none).
    fn scan_complete(&mut self, data: &[u8]) -> usize {
        let mut i = 0;
        while i < data.len() {
            if data[i] != 0x1b {
                i += 1;
                continue;
            }
            match Self::parse(&data[i..]) {
                DecModeScan::Complete { len, set, params } => {
                    for param in params.split(|&b| b == b';') {
                        match param {
                            b"1005" => self.utf8_1005 = set,
                            b"1006" => self.sgr_1006 = set,
                            _ => {}
                        }
                    }
                    i += len;
                }
                DecModeScan::Incomplete => return i,
                DecModeScan::Other => i += 1,
            }
        }
        data.len()
    }

    /// Parse the sequence at the start of `bytes`, which starts with ESC.
    fn parse(bytes: &[u8]) -> DecModeScan<'_> {
        const INTRODUCER: &[u8] = b"\x1b[?";
        let prefix = bytes.len().min(INTRODUCER.len());
        if bytes[..prefix] != INTRODUCER[..prefix] {
            return DecModeScan::Other;
        }
        if bytes.len() < INTRODUCER.len() {
            return DecModeScan::Incomplete;
        }
        let params_end = bytes[INTRODUCER.len()..]
            .iter()
            .position(|&b| !(b.is_ascii_digit() || b == b';'))
            .map(|n| n + INTRODUCER.len());
        match params_end {
            None => DecModeScan::Incomplete,
            Some(end) if bytes[end] == b'h' || bytes[end] == b'l' => DecModeScan::Complete {
                len: end + 1,
                set: bytes[end] == b'h',
                params: &bytes[INTRODUCER.len()..end],
            },
            Some(_) => DecModeScan::Other,
        }
    }

    fn keep_pending(&mut self, tail: &[u8]) {
        self.pending.clear();
        if tail.len() <= MAX_PENDING_DEC_MODE_BYTES {
            self.pending.extend_from_slice(tail);
        }
    }
}

/// How many lines the live recorder holds above the screen: the cap of
/// `specs/ah-agent-record.md` section 7.7, which replays of a recording that
/// must number lines as the live recorder did use too.
///
/// It bounds the recorder's memory. A held line costs a few kilobytes at a
/// wide terminal (the parser keeps every cell with its attributes), so a
/// session that prints for hours holds tens of megabytes here rather than
/// growing toward the gigabytes a cap of a million lines allowed. Older output
/// stays in the recording, where replay reads all of it.
pub const LIVE_SCROLLBACK_LINES: usize = 10_000;

/// How many lines a replay of a finished recording holds above the screen when
/// it shows or prints the recording's output: the replay viewer,
/// `ah agent replay --fast`, branch points and terminal logs.
///
/// The live recorder holds only the last [`LIVE_SCROLLBACK_LINES`] lines, and
/// the recording keeps all of them; these replays are where the older output is
/// read. They run on demand and end when their output is produced, so they can
/// afford the larger cap. Absolute line numbers do not depend on the cap
/// (`specs/ah-agent-record.md` section 7.7), so a moment has the same line here
/// as in the live recorder.
pub const REPLAY_SCROLLBACK_LINES: usize = 1_000_000;

impl TerminalState {
    /// Create a new TerminalState with the given dimensions, holding
    /// [`LIVE_SCROLLBACK_LINES`] lines above the screen.
    pub fn new(rows: u16, cols: u16) -> Self {
        TerminalState::new_with_scrollback(rows, cols, LIVE_SCROLLBACK_LINES)
    }

    /// Create a new TerminalState with the given dimensions and scrollback
    pub fn new_with_scrollback(rows: u16, cols: u16, scrollback: usize) -> Self {
        let term_features = std::sync::Arc::new(std::sync::Mutex::new(TermFeatures::default()));
        let callbacks = TermCallbacks {
            feats: term_features.clone(),
            write_reply: std::sync::Arc::new(|_| {}), // no-op initially
        };
        let parser = vt100::Parser::new_with_callbacks(rows, cols, scrollback, callbacks);

        Self {
            parser,
            term_features,
            snapshots: Vec::new(),
            indicator_lines_computed: false,
            frame_scrollback_formatted: Vec::new(),
            frame_scrollback_plain: Vec::new(),
            last_captured_frame_plain: None,
            last_captured_frame_formatted: None,
            main_screen_before_alternate: None,
            mouse_encodings: MouseEncodingModes::default(),
            scrollback_cap: scrollback,
            frame_lines_dropped: 0,
            full_reset_scan: FullResetScan::default(),
            alternate_screen_pending: Vec::new(),
            gutter: crate::screen_gutter::GutterTracker::default(),
        }
    }

    /// The gutter the program keeps at the edges of its screen, once the same
    /// value has been measured on two consecutive full redraws or resizes;
    /// `None` before (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ5).
    pub fn measured_gutter(&self) -> Option<crate::screen_gutter::Gutter> {
        self.gutter.applied()
    }

    /// Measure the gutter of the screen as it stands
    /// ([`Self::measured_gutter`]).
    fn measure_gutter(&mut self) {
        let measured = crate::screen_gutter::measure_screen_gutter(self.parser.screen());
        self.gutter.observe(measured);
    }

    /// Process PTY data through the vt100 parser.
    ///
    /// Alternate screen sequences (DECSET/DECRST 1049, 47, 1047) are stripped before
    /// parsing so that TUI applications (Codex, Claude Code, etc.) which use the
    /// alternate screen buffer still accumulate output in the main screen's scrollback.
    /// Without this, scrolling in the session viewer would be impossible because the
    /// alternate screen buffer has no scrollback — `used_scrollback_lines()` returns 0.
    ///
    /// This is the same technique tmux uses with its `alternate-screen off` option,
    /// with one difference: leaving the alternate screen redraws the main screen as
    /// it was when the program switched away from it (as a terminal shows it), after
    /// capturing the alternate screen's last frame into the frame scrollback. A
    /// switch is therefore stripped but not ignored; see
    /// [`Self::main_screen_before_alternate`].
    ///
    /// Additionally, for cursor-addressed TUI apps (which never produce natural scrollback),
    /// we detect full-screen redraws and capture the current screen content before the redraw
    /// overwrites it. This builds a virtual scrollback so the session viewer can scroll
    /// through past frames of TUI output.
    ///
    /// Reference: https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h3-Functions-using-CSI-_-ordered-by-the-character_s_
    ///
    /// A switch is recognised wherever the PTY reads cut it: the start of one
    /// at the end of `data` is held back until the next call completes it or
    /// shows it is something else.
    pub fn process_data(&mut self, data: &[u8]) {
        self.mouse_encodings.scan(data);
        let joined;
        let data = if self.alternate_screen_pending.is_empty() {
            data
        } else {
            let mut pending = std::mem::take(&mut self.alternate_screen_pending);
            pending.extend_from_slice(data);
            joined = pending;
            &joined[..]
        };
        let held = incomplete_alternate_screen_switch_len(data);
        let (data, tail) = data.split_at(data.len() - held);
        self.alternate_screen_pending.extend_from_slice(tail);
        for segment in split_alternate_screen_sequences(data) {
            match segment {
                AlternateScreenSegment::Data(bytes) => self.process_program_data(bytes),
                AlternateScreenSegment::Enter => self.enter_alternate_screen(),
                AlternateScreenSegment::Leave => self.leave_alternate_screen(),
            }
        }
        self.enforce_scrollback_cap();
    }

    /// Discard the oldest frame scrollback lines while the lines held above the
    /// screen (frame scrollback plus the parser's scrollback) exceed the cap.
    ///
    /// Frames are captured only while the parser has no scrollback of its own,
    /// so every frame line is older than every parser scrollback line. Dropping
    /// frame lines first therefore discards only the oldest lines, and by the
    /// time the parser drops lines itself (its scrollback is full) no frame line
    /// is left: the held lines stay one contiguous absolute range starting at
    /// [`Self::first_line_index_in_memory`].
    fn enforce_scrollback_cap(&mut self) {
        let room = self.scrollback_cap.saturating_sub(self.parser.screen().used_scrollback_lines());
        let excess = self.frame_scrollback_plain.len().saturating_sub(room);
        if excess == 0 {
            return;
        }
        self.frame_scrollback_plain.drain(..excess);
        self.frame_scrollback_formatted.drain(..excess);
        self.frame_lines_dropped += excess;
    }

    /// [`Self::process_data`] for bytes without alternate-screen switches:
    /// split them at each full reset (`ESC c`) and keep the held lines across
    /// it before the parser performs it. Each piece then goes through the
    /// frame capture on its own, so a reset starts it afresh (the parser's
    /// scrollback is empty again) wherever the PTY reads were split.
    fn process_program_data(&mut self, data: &[u8]) {
        if !self.full_reset_scan.escape && !data.contains(&0x1b) {
            self.process_main_screen_data(data);
            return;
        }
        let mut start = 0;
        for (i, &byte) in data.iter().enumerate() {
            if self.full_reset_scan.completes_full_reset(byte) {
                // `data[start..i]` ends with the reset's `ESC` (or it came
                // in an earlier read); the parser performs the reset on `c`,
                // which it is fed alone: the frame capture of the bytes after
                // it must see the blank screen the reset leaves, not copy the
                // screen kept here a second time.
                self.process_main_screen_data(&data[start..i]);
                self.keep_held_lines_across_full_reset();
                self.process_main_screen_data(&data[i..=i]);
                start = i + 1;
            }
        }
        self.process_main_screen_data(&data[start..]);
    }

    /// A full reset is about to reach the parser, which replaces its screen
    /// with a new one: an empty scrollback, a blank screen and no count of
    /// dropped lines. Keep what the reset would discard from the recording
    /// (`specs/ah-agent-record.md` section 7.7): the parser's scrollback and
    /// screen rows move to the end of the frame scrollback, where they keep
    /// their absolute indices, and its dropped lines are counted among
    /// [`Self::frame_lines_dropped`], so [`Self::lines_dropped`] does not move
    /// back and the first line after the reset follows the last one before it.
    ///
    /// Every screen row is kept, blank or not: a moment recorded on a blank
    /// row (the cursor on an empty prompt line) keeps a line of its own. The
    /// parser's scrollback is empty after the reset, so the kept lines are
    /// older than every line that follows, the order
    /// [`Self::enforce_scrollback_cap`] relies on.
    ///
    /// The reset also returns a terminal to its main screen, so a later leave
    /// of the alternate screen has no main screen to redraw, and the next
    /// frame captured is compared with nothing before it: it must not be
    /// compacted into the lines kept here.
    fn keep_held_lines_across_full_reset(&mut self) {
        // A model nothing was drawn on has no lines to keep: its rows are the
        // blank grid it was made with, and no moment stands on them. A
        // terminal follower (`ah session view`) starts every attach this way:
        // the screen snapshot it is painted from begins with a full reset, and
        // keeping its blank grid put a screenful of empty "history" above the
        // agent's screen, where the view then opened (2026-11-05).
        if self.is_pristine() {
            return;
        }
        let screen = self.parser.screen();
        let parser_lines = screen.used_scrollback_lines() + screen.size().0 as usize;
        for row in 0..parser_lines {
            self.frame_scrollback_plain.push(screen.row_by_global_index(row));
            self.frame_scrollback_formatted.push(FormattedLine::of_row(screen, row));
        }
        self.frame_lines_dropped += screen.dropped_off_scrollback_lines();
        self.last_captured_frame_plain = None;
        self.last_captured_frame_formatted = None;
        self.main_screen_before_alternate = None;
    }

    /// Lines that have dropped off the top: frame scrollback lines discarded
    /// by [`Self::enforce_scrollback_cap`] and lines the parser dropped from its
    /// own scrollback. An absolute [`LineIndex`] is an [`InMemoryLineIndex`]
    /// plus this.
    fn lines_dropped(&self) -> usize {
        self.frame_lines_dropped + self.parser.screen().dropped_off_scrollback_lines()
    }

    /// The program switched to the alternate screen: remember the main screen
    /// so the matching leave can redraw it. A second switch without a leave in
    /// between (a terminal ignores it) keeps the first saved screen.
    fn enter_alternate_screen(&mut self) {
        if self.main_screen_before_alternate.is_some() {
            return;
        }
        self.main_screen_before_alternate = Some(SavedMainScreen::save(self.parser.screen()));
    }

    /// The program left the alternate screen: capture its last frame into the
    /// frame scrollback (as a full-screen redraw would, so the session viewer
    /// can still scroll to it), then redraw the main screen saved at the
    /// switch. The cursor's visibility is the program's current one, which a
    /// terminal does not restore on the leave. A leave without a switch (a
    /// terminal ignores it) changes nothing.
    fn leave_alternate_screen(&mut self) {
        let Some(saved) = self.main_screen_before_alternate.take() else {
            return;
        };
        if self.parser.screen().used_scrollback_lines() == 0 && !self.is_screen_blank() {
            self.capture_frame_to_scrollback();
        }
        let redraw = saved.redraw(self.parser.screen());
        self.parser.process(&redraw);
        // The redraw ends with a complete sequence, so whatever escape the
        // program's last bytes left open is over: a `c` next is printed.
        self.full_reset_scan = FullResetScan::default();
        self.indicator_lines_computed = false;
        for snapshot in &mut self.snapshots {
            snapshot.indicator_line = None;
        }
    }

    /// [`Self::process_program_data`] for a piece of the program's bytes with
    /// no full reset in it, or for the `c` that completes one, fed alone once
    /// the held lines have been kept across it.
    fn process_main_screen_data(&mut self, filtered: &[u8]) {
        if !filtered.is_empty() {
            // Later PTY output can write a tool marker onto the same line where
            // a snapshot was just recorded, so indicator positions must be
            // recomputed after new terminal data arrives. Previously computed
            // snapped positions are derived from mutable terminal contents, so
            // clear them before the next render recomputes the full set.
            self.indicator_lines_computed = false;
            for snapshot in &mut self.snapshots {
                snapshot.indicator_line = None;
            }
        }

        // For cursor-addressed TUI apps: detect full-screen redraws and capture the
        // current screen into our virtual scrollback before the new frame overwrites it.
        // Only triggers when the parser has no natural scrollback (cursor-addressed mode)
        // to avoid interfering with apps that produce scrollback normally (shells, etc.).
        if self.parser.screen().used_scrollback_lines() == 0 {
            let positions = find_frame_boundary_positions(filtered);
            if positions.len() > 1 {
                // Multiple frame boundaries in one chunk (common when a TUI produces
                // output quickly and the PTY read batches multiple frames together).
                // Split at each boundary so that every intermediate frame is captured
                // to scrollback before the next frame overwrites it.

                // Process any data before the first boundary (e.g. trailing bytes
                // from a previous incomplete write).
                if positions[0] > 0 {
                    self.parser.process(&filtered[..positions[0]]);
                }

                for (i, &pos) in positions.iter().enumerate() {
                    // Before processing this frame's data, capture the current screen
                    // into scrollback (the screen still shows the *previous* frame).
                    // A segment that scrolled the screen into the parser's scrollback
                    // ends capture for the rest of the chunk, as it would for a later
                    // chunk: frame lines must stay older than every scrollback line.
                    if self.parser.screen().used_scrollback_lines() == 0 && !self.is_screen_blank()
                    {
                        self.capture_frame_to_scrollback();
                    }
                    self.measure_gutter();

                    let segment_end = positions.get(i + 1).copied().unwrap_or(filtered.len());
                    self.parser.process(&filtered[pos..segment_end]);
                }
                return;
            }

            // Single boundary: capture once before processing (existing behavior).
            if !positions.is_empty() && !self.is_screen_blank() {
                self.capture_frame_to_scrollback();
            }
            self.process_measuring_gutter(filtered, &positions);
            return;
        }

        let positions = find_frame_boundary_positions(filtered);
        self.process_measuring_gutter(filtered, &positions);
    }

    /// Feed `data` to the parser, measuring the gutter at each of its frame
    /// boundaries `positions` (at most one when frames are captured, any
    /// number for a program whose output scrolls), where the screen holds the
    /// finished previous frame.
    fn process_measuring_gutter(&mut self, data: &[u8], positions: &[usize]) {
        let mut start = 0;
        for &position in positions {
            self.parser.process(&data[start..position]);
            self.measure_gutter();
            start = position;
        }
        self.parser.process(&data[start..]);
    }

    /// Set callbacks with a write_reply function for PTY interaction
    pub fn set_write_reply(&mut self, write_reply: WriteReplyFn) {
        self.parser.callbacks_mut().write_reply = write_reply;
    }

    /// Get current terminal features.
    ///
    /// `app_cursor_1` (DECCKM) and `bracketed_paste_2004` are read from the vt100
    /// parser's built-in state because the parser handles `CSI ? 1 h/l` and
    /// `CSI ? 2004 h/l` natively: it never calls `unhandled_csi` for them, so a
    /// callback-tracked flag would stay `false` forever. (Bracketed paste was
    /// tracked by the callback until Agent Notification Channel M6 found it never
    /// set: the paste the recorder forwards, and the notice TUI injection types,
    /// both depend on it.) The mouse tracking modes `?1000`/`?1002`/`?1003` are
    /// likewise the parser's, which keeps one current mode (xterm's model: a
    /// later mode replaces an earlier one). The encodings `?1005`/`?1006` are
    /// tracked independently of each other ([`MouseEncodingModes`]). The
    /// remaining flags are tracked via the `unhandled_csi` callback.
    pub fn term_features(&self) -> TermFeatures {
        let mut feats = self.term_features.lock().unwrap().clone();
        let screen = self.parser.screen();
        feats.app_cursor_1 = screen.application_cursor();
        feats.bracketed_paste_2004 = screen.bracketed_paste();
        let mode = screen.mouse_protocol_mode();
        feats.mouse_1000 = mode == vt100::MouseProtocolMode::PressRelease;
        feats.mouse_1002 = mode == vt100::MouseProtocolMode::ButtonMotion;
        feats.mouse_1003 = mode == vt100::MouseProtocolMode::AnyMotion;
        feats.utf8_mouse_1005 = self.mouse_encodings.utf8_1005;
        feats.sgr_mouse_1006 = self.mouse_encodings.sgr_1006;
        feats
    }

    /// The program's cursor, as it last set it: its position on the screen
    /// (row, column, 0-based, in the program's grid), whether it is shown
    /// (DECTCEM) and the DECSCUSR shape parameter (see
    /// [`TermFeatures::cursor_shape`]). A viewer that draws this grid puts
    /// its own terminal's cursor there (`specs/ah-agent-record.md` §6.0.6).
    pub fn program_cursor(&self) -> ProgramCursor {
        let screen = self.parser.screen();
        let (row, col) = screen.cursor_position();
        ProgramCursor {
            row,
            col,
            visible: !screen.hide_cursor(),
            shape: self.term_features.lock().map(|feats| feats.cursor_shape).unwrap_or(0),
        }
    }

    /// Record a snapshot associated with the current cursor position
    ///
    /// This captures both the line and column that were active when the snapshot was taken,
    /// providing accurate positioning for moments and branch-points output.
    /// Unlike byte-position approaches that can become stale, this associates snapshots
    /// with the exact cursor position that was active at snapshot time.
    ///
    /// The association is immutable - it reflects the true terminal state at capture time,
    /// unaffected by subsequent output that might overwrite the line content.
    ///
    /// Since snapshots are recorded chronologically during a session, line numbers are
    /// strictly increasing, allowing efficient sorted storage and binary search lookups.
    pub fn record_snapshot(&mut self, mut snapshot: crate::AhrSnapshot) -> crate::Snapshot {
        // Get the current cursor position (row, column)
        let screen = self.parser.screen();
        let (cursor_row, cursor_col) = screen.cursor_position();
        let cursor_col = cursor_col as usize;

        // Calculate absolute line number accounting for fallen scrollback lines
        let cursor_row = cursor_row as usize;
        let screen_rows = screen.size().0 as usize;

        let lines_in_memory = self.total_output_lines_in_memory();
        let lines_fallen_out = self.lines_dropped();

        // Equivalent to get_visible_line_absolute_index(ScreenLineIndex(cursor_row)):
        // starting_position_in_memory = frame_scrollback.len() + used_scrollback_lines
        let starting_position_in_memory = lines_in_memory.saturating_sub(screen_rows);
        let position_in_memory = starting_position_in_memory + cursor_row;
        let absolute_line = LineIndex(lines_fallen_out + position_in_memory);

        // Populate the terminal line index on the AhrSnapshot so it is available
        // to any code that inspects the snapshot after recording.
        snapshot.terminal_line_index = Some(absolute_line.as_usize());

        // Preserve the PTY coordinate alongside the computed terminal position.
        // Replay validates that on-disk snapshots always carry this anchor;
        // direct in-memory callers may still construct legacy unanchored events.
        let full_snapshot = crate::Snapshot {
            ts_ns: snapshot.ts_ns,
            label: snapshot.label,
            kind: None, // Will be set later if needed
            anchor_byte: snapshot.pty_byte_offset.unwrap_or(0),
            line: absolute_line,
            column: ColumnIndex(cursor_col),
            indicator_line: None,
        };

        // Since line numbers are strictly increasing, we can just push to maintain sorted order
        self.snapshots.push(full_snapshot.clone());
        self.indicator_lines_computed = false;
        full_snapshot
    }

    /// Check if the current screen is blank (all rows empty or whitespace-only).
    /// Used to avoid capturing empty frames before the TUI app has written any content.
    /// Whether nothing has been drawn on this model or recorded against it:
    /// a blank screen, no scrollback (the parser's or the frame
    /// scrollback), no line dropped and no snapshot.
    fn is_pristine(&self) -> bool {
        self.snapshots.is_empty()
            && self.frame_scrollback_plain.is_empty()
            && self.parser.screen().used_scrollback_lines() == 0
            && self.lines_dropped() == 0
            && self.is_screen_blank()
    }

    fn is_screen_blank(&self) -> bool {
        let screen = self.parser.screen();
        let rows = screen.size().0 as usize;
        let scrollback = screen.used_scrollback_lines();
        (0..rows).all(|r: usize| {
            screen.row_by_global_index(scrollback + r).chars().all(char::is_whitespace)
        })
    }

    /// Capture the current screen content into the frame scrollback buffer.
    ///
    /// Called before a cursor-addressed TUI app performs a full-screen redraw.
    /// Stores each screen row as both ANSI-formatted bytes and plain text.
    ///
    /// Important: cursor-addressed TUI apps (Codex, Claude Code, etc.) often redraw
    /// the entire screen for small changes (cursor blink, spinner, context counters).
    /// If we naively append the full screen on every redraw, the virtual scrollback
    /// becomes enormous and scrolling "cycles" through near-identical content.
    ///
    /// To approximate a natural scrollback, we compact heavily overlapping frames:
    /// - Identical frames are suppressed (dedup).
    /// - If the new frame is a scrolled/extended version of the previous frame
    ///   (suffix(prev) == prefix(curr)), we append only the non-overlapping tail.
    /// - If the new frame is an in-place update of the previous frame (most lines
    ///   unchanged at the same positions), we update the last captured frame in-place
    ///   rather than appending duplicates.
    fn capture_frame_to_scrollback(&mut self) {
        let screen = self.parser.screen();
        let rows = screen.size().0 as usize;

        // Capture plain + formatted content for the current screen.
        // This is reasonably small (<= terminal rows), so O(n^2) overlap checks
        // are fine and keep the logic simple and robust.
        let mut new_plain: Vec<String> = Vec::with_capacity(rows);
        let mut new_formatted: Vec<FormattedLine> = Vec::with_capacity(rows);
        for r in 0..rows {
            new_plain.push(screen.row_by_global_index(r));
            new_formatted.push(FormattedLine::of_row(screen, r));
        }

        // Trim trailing blank rows — cursor-addressed TUI apps often leave the
        // bottom portion of the screen blank. Including these as scrollback creates
        // large swaths of empty space when the user scrolls up.
        let content_rows = new_plain
            .iter()
            .rposition(|line| !line.chars().all(char::is_whitespace))
            .map_or(0, |last_non_blank| last_non_blank + 1);

        if content_rows == 0 {
            return; // Entire screen is blank, nothing to capture
        }

        new_plain.truncate(content_rows);
        new_formatted.truncate(content_rows);

        let shift_overlap_len = |prev: &[String], curr: &[String]| -> usize {
            let max = prev.len().min(curr.len());
            for k in (1..=max).rev() {
                if prev[prev.len() - k..] == curr[..k] {
                    return k;
                }
            }
            0
        };

        // Current scrollback must always keep plain + formatted aligned.
        debug_assert_eq!(
            self.frame_scrollback_plain.len(),
            self.frame_scrollback_formatted.len(),
            "frame_scrollback plain/formatted length mismatch"
        );

        match (
            self.last_captured_frame_plain.as_ref(),
            self.last_captured_frame_formatted.as_ref(),
        ) {
            (None, None) => {
                // First capture: append the full frame.
                self.frame_scrollback_plain.extend(new_plain.iter().cloned());
                self.frame_scrollback_formatted.extend(new_formatted.iter().cloned());
            }
            (Some(prev_plain), Some(_prev_formatted)) => {
                // Fast-path dedup: identical frames.
                if prev_plain == &new_plain {
                    return;
                }

                let prev_len = prev_plain.len();
                let curr_len = new_plain.len();
                let min_len = prev_len.min(curr_len);

                // In-place similarity: count matching lines at the same positions.
                let same_pos_matches = prev_plain
                    .iter()
                    .zip(new_plain.iter())
                    .take(min_len)
                    .filter(|(a, b)| Self::frame_lines_equivalent_for_compaction(a, b))
                    .count();
                let same_pos_ratio = if min_len == 0 {
                    0.0
                } else {
                    same_pos_matches as f64 / min_len as f64
                };
                let tool_markers_changed =
                    Self::frame_tool_markers(prev_plain) != Self::frame_tool_markers(&new_plain);

                if tool_markers_changed {
                    // Preserve changed tool rows as semantic history even when
                    // the surrounding TUI frame looks like an in-place update.
                    self.frame_scrollback_plain.extend(new_plain.iter().cloned());
                    self.frame_scrollback_formatted.extend(new_formatted.iter().cloned());
                } else {
                    // 1) Scroll/extension compaction (suffix(prev) == prefix(curr)).
                    //
                    // This is the common case for chat-style TUIs where a new line arrives,
                    // the visible window shifts up, and a small set of new lines appear at
                    // the bottom.
                    let overlap = shift_overlap_len(prev_plain, &new_plain);
                    if overlap > 0 && overlap >= (min_len * 2) / 3 && curr_len > overlap {
                        self.frame_scrollback_plain.extend(new_plain.iter().skip(overlap).cloned());
                        self.frame_scrollback_formatted
                            .extend(new_formatted.iter().skip(overlap).cloned());
                    } else {
                        // 1b) Chrome-aware fallback: Codex (and similar TUI apps) end every
                        // frame with fixed "chrome" rows (separator, prompt, shortcuts, status
                        // bar). The shift-overlap check above fails because suffix(prev) is
                        // chrome while prefix(curr) is content — they never match. Strip the
                        // identical trailing chrome and retry shift-overlap on the content
                        // portion only.
                        let trailing = common_trailing_lines(prev_plain, &new_plain);
                        let chrome_compacted = if trailing > 0 && trailing < min_len {
                            let prev_content = &prev_plain[..prev_len - trailing];
                            let curr_content = &new_plain[..curr_len - trailing];
                            let content_overlap = shift_overlap_len(prev_content, curr_content);
                            let content_min = prev_content.len().min(curr_content.len());
                            if content_overlap > 0
                                && content_overlap >= (content_min * 2) / 3
                                && curr_content.len() > content_overlap
                            {
                                // Append only the new content lines (skip chrome entirely
                                // — it will be present on the current screen anyway).
                                self.frame_scrollback_plain
                                    .extend(curr_content.iter().skip(content_overlap).cloned());
                                self.frame_scrollback_formatted.extend(
                                    new_formatted[..curr_len - trailing]
                                        .iter()
                                        .skip(content_overlap)
                                        .cloned(),
                                );
                                true
                            } else {
                                false
                            }
                        } else {
                            false
                        };

                        if !chrome_compacted {
                            if same_pos_ratio >= 0.85 {
                                // 2) In-place update (spinner, context counters, streaming text).
                                //
                                // Avoid appending duplicates. Instead, update the trailing lines
                                // of the scrollback so that the captured history reflects the
                                // latest state for the last captured frame.
                                let doc_len = self.frame_scrollback_plain.len();
                                if doc_len >= curr_len {
                                    let start = doc_len - curr_len;
                                    for (idx, line) in new_plain.iter().enumerate() {
                                        self.frame_scrollback_plain[start + idx] = line.clone();
                                    }
                                    for (idx, line) in new_formatted.iter().enumerate() {
                                        self.frame_scrollback_formatted[start + idx] = line.clone();
                                    }
                                } else {
                                    // Defensive fallback: if the doc is shorter than the frame,
                                    // we can't update in-place safely; append the full frame.
                                    self.frame_scrollback_plain.extend(new_plain.iter().cloned());
                                    self.frame_scrollback_formatted
                                        .extend(new_formatted.iter().cloned());
                                }
                            } else {
                                // 3) Major redraw / screen change: preserve history by appending
                                // the full frame (might contain content that won't reappear).
                                self.frame_scrollback_plain.extend(new_plain.iter().cloned());
                                self.frame_scrollback_formatted
                                    .extend(new_formatted.iter().cloned());
                            }
                        }
                    }
                }
            }
            _ => {
                // Should be unreachable: both last-frame fields are set/cleared together.
                debug_assert!(
                    false,
                    "last_captured_frame_plain/formatted must be set/cleared together"
                );
                self.frame_scrollback_plain.extend(new_plain.iter().cloned());
                self.frame_scrollback_formatted.extend(new_formatted.iter().cloned());
            }
        }

        self.last_captured_frame_plain = Some(new_plain);
        self.last_captured_frame_formatted = Some(new_formatted);
    }

    fn frame_tool_markers(lines: &[String]) -> Vec<String> {
        lines
            .iter()
            .map(|line| line.trim())
            .filter_map(Self::frame_tool_marker_key)
            .collect()
    }

    fn frame_tool_marker_key(trimmed: &str) -> Option<String> {
        if Self::is_active_opencode_tui_tool_marker(trimmed) {
            let text = Self::active_opencode_tui_tool_marker_text(trimmed)?;
            return Some(format!("opencode-active:{text}"));
        }
        if Self::is_tool_marker(trimmed) || Self::is_opencode_tool_marker(trimmed) {
            return Some(trimmed.to_string());
        }
        None
    }

    fn frame_lines_equivalent_for_compaction(previous: &str, current: &str) -> bool {
        if previous == current {
            return true;
        }

        match (
            Self::frame_tool_marker_key(previous.trim()),
            Self::frame_tool_marker_key(current.trim()),
        ) {
            (Some(previous_key), Some(current_key)) => previous_key == current_key,
            _ => false,
        }
    }

    /// Resize the terminal
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.parser.screen_mut().set_size(rows, cols);
        self.enforce_scrollback_cap();
        // A resize re-measures the gutter (SVSB-AREQ5): the right gutter of a
        // row that reached the old right edge changes with the width.
        self.measure_gutter();
    }

    /// Get the current number of lines in the terminal (screen height)
    pub fn line_count(&self) -> usize {
        let screen = self.parser.screen();
        screen.size().0 as usize
    }

    /// Get the content of a line currently in memory (visible area + scrollback)
    /// This does not include any formatting information. It is in plain text format.
    /// Newlines are not included.
    ///
    /// For cursor-addressed TUI apps, lines with indices below
    /// `frame_scrollback_plain.len()` are served from the virtual frame scrollback.
    pub fn line_content(&self, line_idx: InMemoryLineIndex) -> String {
        let idx = line_idx.as_usize();
        let fs_len = self.frame_scrollback_plain.len();
        if idx < fs_len {
            return self.frame_scrollback_plain[idx].clone();
        }
        self.parser.screen().row_by_global_index(idx - fs_len)
    }

    /// Get the formatted content of a line currently in memory (visible area + scrollback)
    /// This includes ANSI escape codes for colors and formatting.
    /// Newlines are not included.
    ///
    /// For cursor-addressed TUI apps, lines with indices below
    /// `frame_scrollback_formatted.len()` are served from the virtual frame scrollback.
    pub fn line_content_formatted(&self, line_idx: InMemoryLineIndex) -> Vec<u8> {
        let idx = line_idx.as_usize();
        let fs_len = self.frame_scrollback_formatted.len();
        if idx < fs_len {
            return self.frame_scrollback_formatted[idx].bytes.clone();
        }
        self.parser.screen().row_by_global_index_formatted(idx - fs_len)
    }

    /// The column count [`Self::line_content_formatted`] wrote the line at.
    ///
    /// A line of the frame scrollback keeps the width the terminal had when
    /// it was captured, which can differ from the width now; every other
    /// line has the terminal's current width (the parser cuts its own
    /// scrollback to it on a resize).
    pub fn line_formatted_cols(&self, line_idx: InMemoryLineIndex) -> u16 {
        self.frame_scrollback_formatted
            .get(line_idx.as_usize())
            .map_or_else(|| self.parser.screen().size().1, |line| line.cols)
    }

    /// Every line held in memory (the frame scrollback, the parser's
    /// scrollback and the screen), formatted and joined with `CR LF`.
    /// Replayed into a fresh parser as wide as the terminal is now, it
    /// rebuilds one row per held line, each as the session viewer draws it.
    ///
    /// A line of the frame scrollback keeps the width the terminal had when
    /// it was captured ([`Self::line_formatted_cols`]), which can be wider
    /// than now. Printed whole, such a line would wrap into an extra row and
    /// move every row after it down one. Instead it is parsed again in a
    /// parser one row high at its own width, and only its first columns, as
    /// many as the terminal has now, are formatted. The viewer draws it cut
    /// there too. A wide character whose second column falls past the cut is
    /// left out: printed in the last column it would not fit, and the parser
    /// would move it to the next row
    /// (`issues/2026-11-09-the-terminal-snapshot-replays-wrap-a-frame-scrollback-line-wider-than-the-terminal-now.org`).
    ///
    /// The formatter writes a line's attributes as changes from the defaults
    /// and leaves its last ones set, so each line is followed by an SGR reset:
    /// otherwise the next line's cells with the default attributes, and the
    /// blank cells it erases, would take the colours a line ended in (a line
    /// cut inside coloured text, or as wide as the terminal with coloured
    /// last cells).
    pub fn snapshot_formatted(&self) -> Vec<u8> {
        // SGR 0: every attribute back to its default (ECMA-48 8.3.117).
        const SGR_RESET: &[u8] = b"\x1b[m";
        let cols = self.parser.screen().size().1;
        let mut out = Vec::new();
        for i in 0..self.total_output_lines_in_memory() {
            if i > 0 {
                out.extend_from_slice(b"\r\n");
            }
            let idx = InMemoryLineIndex(i);
            let formatted = self.line_content_formatted(idx);
            let line_cols = self.line_formatted_cols(idx);
            if line_cols <= cols {
                out.extend_from_slice(&formatted);
                out.extend_from_slice(SGR_RESET);
                continue;
            }
            let mut line = vt100::Parser::new(1, line_cols, 0);
            line.process(&formatted);
            let screen = line.screen();
            // A wide cell starting in the last column kept has its second
            // column past the cut.
            let last = cols.saturating_sub(1);
            let straddles = screen.cell(0, last).is_some_and(vt100::Cell::is_wide);
            let width = if straddles { last } else { cols };
            let row = screen.rows_formatted(0, width).next().unwrap_or_default();
            out.extend_from_slice(&row);
            out.extend_from_slice(SGR_RESET);
        }
        out
    }

    /// Convert an absolute LineIndex to an InMemoryLineIndex if the line is still in memory
    /// Returns None if the line has scrolled out of the scrollback buffer
    pub fn line_index_to_in_memory(&self, line_idx: LineIndex) -> Option<InMemoryLineIndex> {
        let lines_in_memory = self.total_output_lines_in_memory();
        let lines_fallen_out = self.lines_dropped();

        if line_idx.as_usize() >= lines_fallen_out {
            let in_memory_idx = line_idx.as_usize() - lines_fallen_out;
            if in_memory_idx < lines_in_memory {
                Some(InMemoryLineIndex(in_memory_idx))
            } else {
                None
            }
        } else {
            None
        }
    }

    /// Check if an absolute LineIndex is still available in memory
    /// Returns true if the line content can be accessed, false if it has scrolled out
    pub fn is_line_index_in_memory(&self, line_idx: LineIndex) -> bool {
        self.line_index_to_in_memory(line_idx).is_some()
    }

    /// Get the content of a line by its absolute LineIndex
    /// Returns None if the line is no longer in memory (has scrolled out of scrollback)
    pub fn line_content_by_line_index(&self, line_idx: LineIndex) -> Option<String> {
        self.line_index_to_in_memory(line_idx)
            .map(|in_memory_idx| self.line_content(in_memory_idx))
    }

    /// Get the formatted content of a line by its absolute LineIndex
    /// Returns None if the line is no longer in memory (has scrolled out of scrollback)
    /// This includes ANSI escape codes for colors and formatting.
    pub fn line_content_by_line_index_formatted(&self, line_idx: LineIndex) -> Option<Vec<u8>> {
        self.line_index_to_in_memory(line_idx)
            .map(|in_memory_idx| self.line_content_formatted(in_memory_idx))
    }

    /// [`Self::line_formatted_cols`] by absolute LineIndex. Returns None if
    /// the line is no longer in memory.
    pub fn line_formatted_cols_by_line_index(&self, line_idx: LineIndex) -> Option<u16> {
        self.line_index_to_in_memory(line_idx)
            .map(|in_memory_idx| self.line_formatted_cols(in_memory_idx))
    }

    /// Add a snapshot associated with a specific position (for live recording)
    pub fn add_snapshot_at_position(
        &mut self,
        line: usize,
        column: usize,
        snapshot: crate::Snapshot,
    ) {
        let mut positioned_snapshot = snapshot;
        positioned_snapshot.line = LineIndex(line);
        positioned_snapshot.column = ColumnIndex(column);
        self.snapshots.push(positioned_snapshot);
        self.indicator_lines_computed = false;
    }

    /// Add a snapshot associated with a specific line (for backward compatibility)
    /// Defaults column to 0
    pub fn add_snapshot_at_line(&mut self, line: LineIndex, snapshot: crate::Snapshot) {
        self.add_snapshot_at_position(line.as_usize(), 0, snapshot);
    }

    /// Check whether a line's content starts with a tool-use marker.
    ///
    /// Currently recognises:
    /// - `⏺` (U+23FA) and `●` (U+25CF) — Claude Code tool blocks
    ///   (older Claude builds used U+23FA; Claude Code 2.1.77+ emits U+25CF)
    /// - `→`, `←`, and `✱` — OpenCode read/write/edit/grep tool rows
    /// - `exec` and `collab: ...` — Codex non-interactive tool rows
    /// - known `• <Label>` rows rendered by the regular Codex TUI for
    ///   command, patch, MCP, plan, image, and multi-agent tool activity
    /// - `● Create/Edit <path> +N [-M]` and `● <command> (shell)` —
    ///   GitHub Copilot CLI tool rows
    /// - `✓ WriteFile ...` / `✓ Edit ...` and related Gemini CLI tool rows
    /// - `developer__*:`, `─── <tool> | developer ...`, and
    ///   `▸ <tool> developer`, and `▸ <tool>` — Goose developer tool rows
    ///
    /// Extend this function to support additional agent patterns.
    pub fn is_tool_marker(line: &str) -> bool {
        let trimmed = line.trim_start();
        Self::is_claude_code_tool_marker(trimmed)
            || Self::is_opencode_file_tool_marker(trimmed)
            || trimmed == "exec" // Codex shell command block
            || trimmed.starts_with("collab: ") // Codex collaboration/sub-agent block
            || Self::is_codex_tui_tool_marker(trimmed)
            || Self::is_copilot_tool_marker(trimmed)
            || Self::is_gemini_tui_tool_marker(trimmed)
            || Self::is_goose_developer_tool_marker(trimmed)
            || Self::is_goose_text_tool_header_marker(trimmed)
    }

    /// Return true for Claude Code rows that describe actual tool activity.
    /// Claude also prefixes ordinary assistant narration with the same bullet
    /// glyph (historically `⏺` U+23FA, currently `●` U+25CF in Claude Code
    /// 2.1.77+); those narrative rows are intentionally excluded by the label
    /// allowlist so snapshot indicators do not drift to prose between tool
    /// operations.
    pub fn is_claude_code_tool_marker(line: &str) -> bool {
        let trimmed = line.trim_start();
        // Accept both the historical U+23FA (BLACK CIRCLE FOR RECORD) and the
        // current U+25CF (BLACK CIRCLE) glyphs Claude Code uses to introduce
        // tool rows. The label allowlist below distinguishes tool rows from
        // ordinary assistant narration so the U+25CF acceptance does not
        // collide with Copilot's `● <Create/Edit/Delete> ... +N` or
        // `● <command> (shell)` rows, which use disjoint suffixes.
        let rest = trimmed.strip_prefix("\u{23FA} ").or_else(|| trimmed.strip_prefix("\u{25CF} "));
        let Some(rest) = rest else {
            return false;
        };

        const EXACT_LABELS: &[&str] = &["Read", "Write", "Edit", "MultiEdit", "Bash"];
        const PREFIX_LABELS: &[&str] = &[
            "Agent(",
            "Bash(",
            "Edit(",
            "Grep(",
            "Glob(",
            "LS(",
            "MultiEdit(",
            "NotebookEdit(",
            "NotebookRead(",
            "Read(",
            "Task(",
            "TodoRead(",
            "TodoWrite(",
            "Update(",
            "WebFetch(",
            "WebSearch(",
            "Write(",
            "Read ",
            "Reading ",
            "Wrote ",
            "Writing ",
            "Edited ",
            "Editing ",
            "Updated ",
            "Updating ",
            "Deleted ",
            "Running ",
            "Searched ",
            "Searching ",
        ];

        EXACT_LABELS.contains(&rest) || PREFIX_LABELS.iter().any(|label| rest.starts_with(label))
    }

    fn is_opencode_file_tool_marker(trimmed: &str) -> bool {
        trimmed.starts_with('\u{2192}') // → OpenCode read
            || trimmed.starts_with('\u{2190}') // ← OpenCode write/edit
            || trimmed.starts_with('\u{2731}') // ✱ OpenCode grep
    }

    /// Return true for OpenCode terminal rows that introduce a tool operation.
    /// `opencode run` and the regular TUI render completed read/write/grep rows
    /// with symbolic prefixes; the regular TUI can also still show an active
    /// spinner row when the after-tool hook arrives. Shell commands render as
    /// `$ <command>`.
    pub fn is_opencode_tool_marker(line: &str) -> bool {
        let trimmed = line.trim_start();
        Self::is_opencode_file_tool_marker(trimmed)
            || Self::is_active_opencode_tui_tool_marker(trimmed)
            || trimmed.strip_prefix("$ ").is_some_and(|command| !command.trim().is_empty())
    }

    fn active_opencode_tui_tool_marker_text(trimmed: &str) -> Option<&str> {
        let mut chars = trimmed.chars();
        let first = chars.next()?;
        if !matches!(
            first,
            '⠋' | '⠙' | '⠹' | '⠸' | '⠼' | '⠴' | '⠦' | '⠧' | '⠇' | '⠏'
        ) {
            return None;
        }
        let rest = chars.as_str().trim_start();
        if rest.is_empty() {
            return None;
        }
        Some(rest)
    }

    fn is_active_opencode_tui_tool_marker(trimmed: &str) -> bool {
        let Some(rest) = Self::active_opencode_tui_tool_marker_text(trimmed) else {
            return false;
        };

        rest.strip_prefix("$ ").is_some_and(|command| !command.trim().is_empty())
            || Self::opencode_active_tool_label(rest).is_some()
    }

    fn opencode_active_tool_label(rest: &str) -> Option<&'static str> {
        const TOOL_LABELS: &[&str] = &[
            "Read",
            "Write",
            "Edit",
            "MultiEdit",
            "Grep",
            "Glob",
            "List",
            "Ls",
            "Find",
            "Task",
            "TodoWrite",
            "TodoRead",
            "WebFetch",
            "WebSearch",
            "CodeSearch",
            "LSP",
            "Lsp",
            "Skill",
            "Question",
            "ApplyPatch",
            "apply_patch",
            "PlanEnter",
            "plan_enter",
            "PlanExit",
            "plan_exit",
            "Batch",
        ];

        TOOL_LABELS
            .iter()
            .copied()
            .find(|label| Self::opencode_active_tool_label_matches(rest, label))
    }

    fn opencode_active_tool_label_matches(rest: &str, label: &str) -> bool {
        let Some(tail) = rest.strip_prefix(label) else {
            return false;
        };

        tail.chars().next().is_none_or(|ch| !ch.is_ascii_alphanumeric() && ch != '_')
    }

    fn normalize_opencode_tool_name(tool_name: &str) -> String {
        tool_name
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    }

    fn canonical_opencode_tool_name(tool_name: &str) -> Option<&'static str> {
        match Self::normalize_opencode_tool_name(tool_name).as_str() {
            "read" | "readfile" => Some("read"),
            "write" | "writefile" => Some("write"),
            "edit" | "editfile" => Some("edit"),
            "multiedit" => Some("multiedit"),
            "grep" => Some("grep"),
            "bash" | "shell" | "runcmd" => Some("shell"),
            "glob" => Some("glob"),
            "list" | "listdir" | "ls" => Some("list"),
            "find" => Some("find"),
            "task" => Some("task"),
            "todowrite" => Some("todowrite"),
            "todoread" => Some("todoread"),
            "webfetch" => Some("webfetch"),
            "websearch" => Some("websearch"),
            "codesearch" => Some("codesearch"),
            "lsp" => Some("lsp"),
            "skill" => Some("skill"),
            "question" => Some("question"),
            "applypatch" => Some("applypatch"),
            "planenter" => Some("planenter"),
            "planexit" => Some("planexit"),
            "batch" => Some("batch"),
            _ => None,
        }
    }

    fn opencode_prefixed_tool_label_canonical_tool_name(
        rest: &str,
        labels: &[&str],
    ) -> Option<&'static str> {
        labels.iter().find_map(|label| {
            if Self::opencode_active_tool_label_matches(rest, label) {
                Self::canonical_opencode_tool_name(label)
            } else {
                None
            }
        })
    }

    fn opencode_tool_marker_canonical_tool_name(trimmed: &str) -> Option<&'static str> {
        if let Some(text) = Self::active_opencode_tui_tool_marker_text(trimmed) {
            if text.strip_prefix("$ ").is_some_and(|command| !command.trim().is_empty()) {
                return Some("shell");
            }

            let label = Self::opencode_active_tool_label(text)?;
            return Self::canonical_opencode_tool_name(label);
        }

        if trimmed.strip_prefix("$ ").is_some_and(|command| !command.trim().is_empty()) {
            return Some("shell");
        }

        if let Some(rest) = trimmed.strip_prefix('\u{2192}') {
            return Self::opencode_prefixed_tool_label_canonical_tool_name(
                rest.trim_start(),
                &["Read", "Glob", "List", "Ls", "Find"],
            );
        }

        if let Some(rest) = trimmed.strip_prefix('\u{2190}') {
            return Self::opencode_prefixed_tool_label_canonical_tool_name(
                rest.trim_start(),
                &["Write", "Edit", "MultiEdit"],
            );
        }

        if let Some(rest) = trimmed.strip_prefix('\u{2731}') {
            return Self::opencode_prefixed_tool_label_canonical_tool_name(
                rest.trim_start(),
                &["Grep", "Glob"],
            );
        }

        None
    }

    fn opencode_tool_marker_matches_tool_name(line: &str, tool_name: &str) -> bool {
        let trimmed = line.trim_start();
        let Some(expected_tool) = Self::canonical_opencode_tool_name(tool_name) else {
            return false;
        };

        Self::opencode_tool_marker_canonical_tool_name(trimmed)
            .is_some_and(|marker_tool| marker_tool == expected_tool)
    }

    fn is_command_trace_instrumentation_line(line: &str) -> bool {
        let trimmed = line.trim_start();
        trimmed.starts_with("[stackable-hooks]")
            || trimmed.starts_with("[sta")
            || trimmed.contains(" ah_command_trace_shim::")
            || trimmed.contains("[ah-command-trace-shim]")
            || trimmed.contains("cmdtrace.sock")
            || trimmed.contains("Command trace client initialized")
            || trimmed.contains("Shim logging configuration resolved")
            || trimmed.contains("Shim Ready state established")
    }

    fn is_command_trace_instrumentation_continuation_line(line: &str) -> bool {
        let trimmed = line.trim_start();
        trimmed == "se"
            || trimmed.starts_with("with hooks (self-reported)")
            || trimmed.starts_with("self-reported)")
    }

    /// Regular Codex TUI transcript cells all use `•` as the visible row
    /// marker, including ordinary assistant text. Match only the fixed labels
    /// Codex uses for tool/activity cells so assistant messages like
    /// `• I will run tests next` are not treated as tool boundaries.
    fn is_codex_tui_tool_marker(trimmed: &str) -> bool {
        Self::is_completed_codex_tui_tool_marker(trimmed)
            || Self::is_active_codex_tui_tool_marker(trimmed)
    }

    fn codex_tui_marker_label(trimmed: &str) -> Option<&str> {
        trimmed.strip_prefix("• ")
    }

    pub fn is_completed_codex_tui_tool_marker(line: &str) -> bool {
        let Some(rest) = Self::codex_tui_marker_label(line.trim_start()) else {
            return false;
        };
        const EXACT_LABELS: &[&str] = &[
            "Explored",
            "Finished waiting",
            "Proposed Plan",
            "Questions",
            "Updated Plan",
            "Waited for background terminal",
        ];
        const PREFIX_LABELS: &[&str] = &[
            "Added ",
            "Called ",
            "Closed ",
            "Deleted ",
            "Edited ",
            "Generated Image:",
            "Ran ",
            "Resumed ",
            "Sent input to ",
            "Spawned ",
            "Viewed Image",
            "You ran ",
        ];

        EXACT_LABELS.contains(&rest) || PREFIX_LABELS.iter().any(|label| rest.starts_with(label))
    }

    pub fn is_completed_gemini_tui_tool_marker(line: &str) -> bool {
        let trimmed = Self::trim_gemini_tui_tool_cell_prefix(line);
        let Some(rest) = trimmed.strip_prefix('\u{2713}') else {
            return false;
        };
        Self::is_gemini_tui_tool_name(rest.trim_start())
    }

    pub fn is_completed_qwen_tui_tool_marker(line: &str) -> bool {
        Self::is_completed_gemini_tui_tool_marker(line)
    }

    fn is_active_gemini_tui_tool_marker(line: &str) -> bool {
        Self::active_gemini_tui_tool_marker_text(line).is_some()
    }

    fn active_gemini_tui_tool_marker_text(line: &str) -> Option<&str> {
        let trimmed = Self::trim_gemini_tui_tool_cell_prefix(line);
        let rest = trimmed
            .strip_prefix('\u{22B6}')
            .or_else(|| trimmed.strip_prefix('\u{22B7}'))
            .or_else(|| trimmed.strip_prefix('o'))
            .or_else(|| trimmed.strip_prefix('?'))?;
        let rest = rest.trim_start();
        Self::is_gemini_tui_tool_name(rest).then_some(rest)
    }

    fn is_gemini_tui_tool_marker(line: &str) -> bool {
        Self::is_completed_gemini_tui_tool_marker(line)
            || Self::is_active_gemini_tui_tool_marker(line)
    }

    fn trim_gemini_tui_tool_cell_prefix(line: &str) -> &str {
        line.trim_start()
            .trim_start_matches(['\u{2502}', '\u{2503}', '\u{2551}'])
            .trim_start()
    }

    fn is_gemini_tui_tool_name(rest: &str) -> bool {
        const TOOL_LABELS: &[&str] = &[
            "Shell Command",
            "FindFiles",
            "ReadFile",
            "WriteFile",
            "Shell",
            "Edit",
        ];

        TOOL_LABELS.iter().any(|label| Self::gemini_tui_tool_label_matches(rest, label))
    }

    fn gemini_tui_tool_label_matches(rest: &str, label: &str) -> bool {
        let Some(tail) = rest.strip_prefix(label) else {
            return false;
        };

        tail.chars()
            .next()
            .is_none_or(|ch| ch.is_whitespace() || matches!(ch, ':' | '('))
    }

    fn is_active_codex_tui_tool_marker(line: &str) -> bool {
        let Some(rest) = Self::codex_tui_marker_label(line.trim_start()) else {
            return false;
        };
        const EXACT_LABELS: &[&str] = &["Exploring"];
        const PREFIX_LABELS: &[&str] = &["Calling ", "Resuming ", "Running ", "Waiting for "];

        EXACT_LABELS.contains(&rest) || PREFIX_LABELS.iter().any(|label| rest.starts_with(label))
    }

    fn is_tool_result_snapshot_label(label: Option<&str>) -> bool {
        label.is_some_and(|label| label.starts_with("shim-tool-result-"))
    }

    fn tool_result_snapshot_tool_name(label: Option<&str>) -> Option<&str> {
        let rest = label?.strip_prefix("shim-tool-result-")?;
        let (tool_name, _tool_use_id) = rest.split_once(':')?;
        (!tool_name.is_empty()).then_some(tool_name)
    }

    fn is_copilot_terminal_marker_snapshot_label(label: Option<&str>) -> bool {
        label.is_some_and(|label| label.starts_with("copilot-terminal-marker-"))
    }

    fn goose_terminal_marker_snapshot_ordinal(label: Option<&str>) -> Option<usize> {
        let rest = label?.strip_prefix("goose-terminal-marker-")?;
        let (ordinal, snapshot_id) = rest.split_once('-')?;
        if snapshot_id.is_empty() {
            return None;
        }
        ordinal.parse::<usize>().ok().filter(|ordinal| *ordinal > 0)
    }

    fn is_completed_codex_tui_tool_marker_line(&self, mem: usize) -> bool {
        let content = self.line_content(InMemoryLineIndex(mem));
        Self::is_completed_codex_tui_tool_marker(content.trim_start())
    }

    fn is_codex_tui_chrome_line(line: &str) -> bool {
        let trimmed = line.trim_start();
        trimmed.starts_with('›') || trimmed.contains("OpenAI Codex")
    }

    fn has_codex_tui_chrome(&self, total: usize) -> bool {
        (0..total).any(|mem| {
            let content = self.line_content(InMemoryLineIndex(mem));
            Self::is_codex_tui_chrome_line(&content)
        })
    }

    fn is_codex_tui_prompt_or_separator_boundary_line(&self, mem: usize) -> bool {
        let content = self.line_content(InMemoryLineIndex(mem));
        let trimmed = content.trim();
        trimmed.is_empty() || content.trim_start().starts_with('›')
    }

    fn find_codex_tui_prompt_or_separator_boundary_forward(
        &self,
        base_mem: usize,
        total: usize,
        limit: usize,
    ) -> Option<usize> {
        for offset in 0..=limit {
            let mem = base_mem + offset;
            if mem >= total {
                break;
            }
            if self.is_codex_tui_prompt_or_separator_boundary_line(mem) {
                return Some(mem);
            }
        }
        None
    }

    fn find_codex_tui_prompt_or_separator_boundary_backward(
        &self,
        base_mem: usize,
        limit: usize,
    ) -> Option<usize> {
        let first = base_mem.saturating_sub(limit);
        (first..=base_mem)
            .rev()
            .find(|mem| self.is_codex_tui_prompt_or_separator_boundary_line(*mem))
    }

    fn is_claude_code_tool_marker_line(&self, mem: usize) -> bool {
        let content = self.line_content(InMemoryLineIndex(mem));
        Self::is_claude_code_tool_marker(content.trim_start())
    }

    fn is_copilot_native_file_tool_marker_line(&self, mem: usize) -> bool {
        let content = self.line_content(InMemoryLineIndex(mem));
        Self::is_copilot_native_file_tool_marker(content.trim_start())
    }

    fn is_completed_gemini_tui_tool_marker_line(&self, mem: usize) -> bool {
        let content = self.line_content(InMemoryLineIndex(mem));
        Self::is_completed_gemini_tui_tool_marker(content.trim_start())
    }

    fn completed_gemini_tui_tool_marker_text(line: &str) -> Option<&str> {
        let trimmed = Self::trim_gemini_tui_tool_cell_prefix(line);
        let rest = trimmed.strip_prefix('\u{2713}')?.trim_start();
        Self::is_gemini_tui_tool_name(rest).then_some(rest)
    }

    fn canonical_gemini_tui_marker_tool_name(marker_text: &str) -> Option<&'static str> {
        if Self::gemini_tui_tool_label_matches(marker_text, "WriteFile") {
            return Some("write");
        }
        if Self::gemini_tui_tool_label_matches(marker_text, "Edit") {
            return Some("edit");
        }
        if Self::gemini_tui_tool_label_matches(marker_text, "Shell Command")
            || Self::gemini_tui_tool_label_matches(marker_text, "Shell")
        {
            return Some("shell");
        }
        if Self::gemini_tui_tool_label_matches(marker_text, "ReadFile") {
            return Some("read");
        }
        if Self::gemini_tui_tool_label_matches(marker_text, "FindFiles") {
            return Some("find");
        }
        None
    }

    fn canonical_gemini_tool_result_tool_name(tool_name: &str) -> Option<&'static str> {
        let normalized: String = tool_name
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect();

        match normalized.as_str() {
            "write" | "writefile" => Some("write"),
            "edit" | "editfile" | "replace" | "replacestring" => Some("edit"),
            "runshellcommand" | "shell" | "bash" | "runcommand" => Some("shell"),
            "read" | "readfile" => Some("read"),
            "find" | "findfiles" | "glob" => Some("find"),
            _ => None,
        }
    }

    fn gemini_tui_tool_marker_text_matches_tool_name(marker_text: &str, tool_name: &str) -> bool {
        let Some(marker_tool) = Self::canonical_gemini_tui_marker_tool_name(marker_text) else {
            return false;
        };
        let Some(expected_tool) = Self::canonical_gemini_tool_result_tool_name(tool_name) else {
            return false;
        };
        marker_tool == expected_tool
    }

    pub fn completed_gemini_tui_tool_marker_matches_tool_name(line: &str, tool_name: &str) -> bool {
        let Some(rest) = Self::completed_gemini_tui_tool_marker_text(line) else {
            return false;
        };

        Self::gemini_tui_tool_marker_text_matches_tool_name(rest, tool_name)
    }

    pub fn active_gemini_tui_tool_marker_matches_tool_name(line: &str, tool_name: &str) -> bool {
        let Some(rest) = Self::active_gemini_tui_tool_marker_text(line) else {
            return false;
        };

        Self::gemini_tui_tool_marker_text_matches_tool_name(rest, tool_name)
    }

    fn is_completed_gemini_tui_tool_marker_matching_line(
        &self,
        mem: usize,
        tool_name: &str,
    ) -> bool {
        let content = self.line_content(InMemoryLineIndex(mem));
        Self::completed_gemini_tui_tool_marker_matches_tool_name(content.trim_start(), tool_name)
    }

    fn is_active_gemini_tui_tool_marker_matching_line(&self, mem: usize, tool_name: &str) -> bool {
        let content = self.line_content(InMemoryLineIndex(mem));
        Self::active_gemini_tui_tool_marker_matches_tool_name(content.trim_start(), tool_name)
    }

    fn find_completed_codex_tui_tool_marker_forward(
        &self,
        base_mem: usize,
        total: usize,
        limit: usize,
    ) -> Option<usize> {
        for offset in 0..=limit {
            let mem = base_mem + offset;
            if mem >= total {
                break;
            }
            if self.is_completed_codex_tui_tool_marker_line(mem) {
                return Some(mem);
            }
        }
        None
    }

    fn find_completed_codex_tui_tool_marker_backward(
        &self,
        base_mem: usize,
        limit: usize,
    ) -> Option<usize> {
        let first = base_mem.saturating_sub(limit);
        (first..=base_mem)
            .rev()
            .find(|mem| self.is_completed_codex_tui_tool_marker_line(*mem))
    }

    fn find_claude_code_tool_marker_backward(
        &self,
        base_mem: usize,
        limit: usize,
    ) -> Option<usize> {
        let first = base_mem.saturating_sub(limit);
        (first..=base_mem).rev().find(|mem| self.is_claude_code_tool_marker_line(*mem))
    }

    fn find_claude_code_tool_marker_forward(
        &self,
        base_mem: usize,
        total: usize,
        limit: usize,
    ) -> Option<usize> {
        for offset in 0..=limit {
            let mem = base_mem + offset;
            if mem >= total {
                break;
            }
            if self.is_claude_code_tool_marker_line(mem) {
                return Some(mem);
            }
        }
        None
    }

    fn find_completed_gemini_tui_tool_marker_forward(
        &self,
        base_mem: usize,
        total: usize,
        limit: usize,
    ) -> Option<usize> {
        for offset in 0..=limit {
            let mem = base_mem + offset;
            if mem >= total {
                break;
            }
            if self.is_completed_gemini_tui_tool_marker_line(mem) {
                return Some(mem);
            }
        }
        None
    }

    fn find_completed_gemini_tui_tool_marker_backward(
        &self,
        base_mem: usize,
        limit: usize,
    ) -> Option<usize> {
        let first = base_mem.saturating_sub(limit);
        (first..=base_mem)
            .rev()
            .find(|mem| self.is_completed_gemini_tui_tool_marker_line(*mem))
    }

    fn find_completed_gemini_tui_tool_marker_matching_forward(
        &self,
        base_mem: usize,
        total: usize,
        limit: usize,
        tool_name: &str,
    ) -> Option<usize> {
        for offset in 0..=limit {
            let mem = base_mem + offset;
            if mem >= total {
                break;
            }
            if self.is_completed_gemini_tui_tool_marker_matching_line(mem, tool_name) {
                return Some(mem);
            }
        }
        None
    }

    fn find_completed_gemini_tui_tool_marker_matching_backward(
        &self,
        base_mem: usize,
        limit: usize,
        tool_name: &str,
    ) -> Option<usize> {
        let first = base_mem.saturating_sub(limit);
        (first..=base_mem)
            .rev()
            .find(|mem| self.is_completed_gemini_tui_tool_marker_matching_line(*mem, tool_name))
    }

    fn find_active_gemini_tui_tool_marker_matching_backward(
        &self,
        base_mem: usize,
        limit: usize,
        tool_name: &str,
    ) -> Option<usize> {
        let first = base_mem.saturating_sub(limit);
        (first..=base_mem)
            .rev()
            .find(|mem| self.is_active_gemini_tui_tool_marker_matching_line(*mem, tool_name))
    }

    fn nearest_marker_to_base(
        base_mem: usize,
        backward_marker: Option<usize>,
        forward_marker: Option<usize>,
    ) -> Option<usize> {
        match (backward_marker, forward_marker) {
            (Some(backward), Some(forward)) => {
                let backward_distance = base_mem.saturating_sub(backward);
                let forward_distance = forward.saturating_sub(base_mem);
                if backward_distance <= forward_distance {
                    Some(backward)
                } else {
                    Some(forward)
                }
            }
            (Some(marker), None) | (None, Some(marker)) => Some(marker),
            (None, None) => None,
        }
    }

    fn is_unstructured_hook_snapshot_label(label: Option<&str>) -> bool {
        let Some(label) = label else {
            return false;
        };
        let bytes = label.as_bytes();
        if bytes.len() != 36 {
            return false;
        }

        for (idx, byte) in bytes.iter().enumerate() {
            if matches!(idx, 8 | 13 | 18 | 23) {
                if *byte != b'-' {
                    return false;
                }
            } else if !byte.is_ascii_hexdigit() {
                return false;
            }
        }
        true
    }

    fn find_opencode_tool_marker_forward(
        &self,
        base_mem: usize,
        total: usize,
        limit: usize,
    ) -> Option<usize> {
        let last = total.min(base_mem.saturating_add(limit).saturating_add(1));
        (base_mem..last).find(|mem| {
            let content = self.line_content(InMemoryLineIndex(*mem));
            Self::is_opencode_tool_marker(&content)
        })
    }

    fn find_opencode_tool_marker_backward(&self, base_mem: usize, limit: usize) -> Option<usize> {
        let first = base_mem.saturating_sub(limit);
        (first..=base_mem).rev().find(|mem| {
            let content = self.line_content(InMemoryLineIndex(*mem));
            Self::is_opencode_tool_marker(&content)
        })
    }

    fn find_opencode_tool_marker_matching_forward(
        &self,
        base_mem: usize,
        total: usize,
        limit: usize,
        tool_name: &str,
    ) -> Option<usize> {
        let last = total.min(base_mem.saturating_add(limit).saturating_add(1));
        (base_mem..last).find(|mem| {
            let content = self.line_content(InMemoryLineIndex(*mem));
            Self::opencode_tool_marker_matches_tool_name(&content, tool_name)
        })
    }

    fn find_opencode_tool_marker_matching_backward(
        &self,
        base_mem: usize,
        limit: usize,
        tool_name: &str,
    ) -> Option<usize> {
        let first = base_mem.saturating_sub(limit);
        (first..=base_mem).rev().find(|mem| {
            let content = self.line_content(InMemoryLineIndex(*mem));
            Self::opencode_tool_marker_matches_tool_name(&content, tool_name)
        })
    }

    fn find_copilot_native_file_tool_marker_forward(
        &self,
        base_mem: usize,
        total: usize,
        limit: usize,
    ) -> Option<usize> {
        for offset in 0..=limit {
            let mem = base_mem + offset;
            if mem >= total {
                break;
            }
            if self.is_copilot_native_file_tool_marker_line(mem) {
                return Some(mem);
            }
        }
        None
    }

    fn find_copilot_native_file_tool_marker_backward(
        &self,
        base_mem: usize,
        limit: usize,
    ) -> Option<usize> {
        let first = base_mem.saturating_sub(limit);
        (first..=base_mem)
            .rev()
            .find(|mem| self.is_copilot_native_file_tool_marker_line(*mem))
    }

    fn find_goose_text_tool_header_marker_by_ordinal(
        &self,
        ordinal: usize,
        total: usize,
    ) -> Option<usize> {
        if ordinal == 0 {
            return None;
        }

        let mut seen = 0usize;
        for mem in 0..total {
            let content = self.line_content(InMemoryLineIndex(mem));
            if Self::is_goose_text_tool_header_marker(&content) {
                seen += 1;
                if seen == ordinal {
                    return Some(mem);
                }
            }
        }
        None
    }

    fn indicator_after_tool_block(&self, marker_mem: usize, total: usize) -> usize {
        let mut indicator_mem = marker_mem;
        for mem in marker_mem.saturating_add(1)..total.min(marker_mem.saturating_add(20)) {
            let content = self.line_content(InMemoryLineIndex(mem));
            if Self::is_tool_marker(&content) {
                break;
            }
            indicator_mem = mem;
            if Self::is_tui_tool_block_bottom_border(&content) {
                let next_mem = mem.saturating_add(1);
                if next_mem < total {
                    let next_content = self.line_content(InMemoryLineIndex(next_mem));
                    if next_content.trim().is_empty() {
                        indicator_mem = next_mem;
                    }
                }
                break;
            }
            if content.trim().is_empty() {
                break;
            }
        }
        indicator_mem
    }

    fn indicator_after_opencode_tool_block(&self, marker_mem: usize, total: usize) -> usize {
        let mut fallback_mem = marker_mem;
        let mut skipping_instrumentation_continuation = false;
        for mem in marker_mem.saturating_add(1)..total.min(marker_mem.saturating_add(200)) {
            let content = self.line_content(InMemoryLineIndex(mem));
            if Self::is_opencode_tool_marker(&content) {
                break;
            }
            if Self::is_command_trace_instrumentation_line(&content) {
                skipping_instrumentation_continuation = true;
                continue;
            }
            if skipping_instrumentation_continuation
                && Self::is_command_trace_instrumentation_continuation_line(&content)
            {
                continue;
            }
            skipping_instrumentation_continuation = false;
            if Self::is_tui_tool_block_bottom_border(&content) {
                let next_mem = mem.saturating_add(1);
                if next_mem < total {
                    let next_content = self.line_content(InMemoryLineIndex(next_mem));
                    if next_content.trim().is_empty() {
                        return next_mem;
                    }
                }
                return mem;
            }
            if Self::is_tui_empty_decorated_separator(&content) {
                return mem;
            }
            fallback_mem = mem;
        }
        fallback_mem
    }

    /// True for a full-width Unicode bottom border that closes boxed TUI tool
    /// output. Qwen Code renders adjacent tool blocks without a blank separator,
    /// so this border is the stable line after the completed tool details and
    /// before the next operation begins.
    pub fn is_tui_tool_block_bottom_border(line: &str) -> bool {
        let trimmed = line.trim();
        trimmed.starts_with('\u{2570}') && trimmed.ends_with('\u{256F}')
    }

    /// True for a visually empty TUI row that still contains frame or scrollbar
    /// glyphs. Some full-screen agents render blank separator rows inside a
    /// bordered panel (`┃`) or beside a scrollbar (`█`), so `trim().is_empty()`
    /// is not enough to identify the visual gap between tool operations.
    pub fn is_tui_empty_decorated_separator(line: &str) -> bool {
        line.chars().all(|ch| {
            ch.is_whitespace() || matches!(ch, '\u{2502}' | '\u{2503}' | '\u{2551}' | '\u{2588}')
        })
    }

    /// Copilot CLI text output uses `●` for both assistant rows and tool
    /// rows. Match only the tool shapes that include either native file-tool
    /// diff stats or the shell-tool suffix.
    fn is_copilot_tool_marker(trimmed: &str) -> bool {
        if Self::is_copilot_native_file_tool_marker(trimmed) {
            return true;
        }

        let Some(rest) = trimmed.strip_prefix("● ") else {
            return false;
        };

        rest.ends_with(" (shell)") && !rest.trim_end_matches(" (shell)").trim().is_empty()
    }

    /// Return true for Copilot native file-tool rows that describe a
    /// filesystem modification. Copilot 1.0.40 can render these either as the
    /// older one-line diff-stat row (`● Edit path +1 -1`) or as a two-line
    /// block where the stable action/path detail is on a nested row
    /// (`└ Edit path`).
    pub fn is_copilot_native_file_tool_marker(line: &str) -> bool {
        let trimmed = line.trim_start();
        Self::is_copilot_native_file_tool_diff_marker(trimmed)
            || Self::is_copilot_native_file_tool_detail_marker(trimmed)
    }

    fn is_copilot_native_file_tool_diff_marker(trimmed: &str) -> bool {
        let Some(rest) = trimmed.strip_prefix("● ") else {
            return false;
        };

        const FILE_TOOL_LABELS: &[&str] = &["Create", "Edit", "Delete"];
        let Some((label, tail)) = rest.split_once(' ') else {
            return false;
        };
        if !FILE_TOOL_LABELS.contains(&label) {
            return false;
        }

        let tokens: Vec<&str> = tail.split_whitespace().collect();
        let first_stat = tokens.iter().position(|token| Self::is_diff_stat_token(token));
        let Some(first_stat) = first_stat else {
            return false;
        };

        first_stat > 0 && tokens[first_stat..].iter().all(|token| Self::is_diff_stat_token(token))
    }

    fn is_copilot_native_file_tool_detail_marker(trimmed: &str) -> bool {
        let Some(rest) = trimmed.strip_prefix("└ ") else {
            return false;
        };

        const FILE_TOOL_LABELS: &[&str] = &["Create", "Edit", "Delete"];
        let Some((label, tail)) = rest.split_once(' ') else {
            return false;
        };
        FILE_TOOL_LABELS.contains(&label) && !tail.trim().is_empty()
    }

    fn is_diff_stat_token(token: &str) -> bool {
        let Some(number) = token.strip_prefix('+').or_else(|| token.strip_prefix('-')) else {
            return false;
        };
        !number.is_empty() && number.chars().all(|ch| ch.is_ascii_digit())
    }

    fn is_goose_developer_tool_marker(trimmed: &str) -> bool {
        let Some(rest) = trimmed.strip_prefix("developer__") else {
            return false;
        };
        let Some((tool_name, _args)) = rest.split_once(':') else {
            return false;
        };

        !tool_name.is_empty() && tool_name.chars().all(|ch| ch.is_alphanumeric() || ch == '_')
    }

    /// Extract the tool name from a completed Goose developer-tool header.
    ///
    /// Three renderings are accepted, one per Goose generation, while
    /// surrounding prose is rejected:
    ///
    /// - `─── <tool> | developer ───` — the 1.2x betas; the decorative
    ///   separator tail may follow the two label tokens.
    /// - `▸ <tool> developer` — 1.28.
    /// - `▸ <tool>` — 1.50.1 (the pinned build): the glyph is followed by the
    ///   bare tool name and nothing else.
    ///
    /// 1.50.1 dropped the extension label from the header row, the same release
    /// that dropped the `developer__` prefix from the tool names it declares on
    /// the wire. `▸` is the only occurrence of that glyph in the 1.50.1 binary,
    /// so the one-token form cannot collide with other Goose chrome; what it can
    /// no longer do is tell a `developer` tool from another extension's tool, so
    /// the extension is not part of the one-token form's identity. The bare
    /// extension label (`▸ developer`) still names no tool, exactly as
    /// `developer__` and `─── | developer ───` name none, and is rejected.
    pub fn goose_text_tool_header_tool_name(line: &str) -> Option<&str> {
        let trimmed = line.trim_start();
        let valid_tool_name = |tool_name: &str| {
            !tool_name.is_empty()
                && tool_name.chars().all(|ch| ch.is_alphanumeric() || ch == '_' || ch == '-')
        };

        if let Some(rest) = trimmed.strip_prefix("─── ") {
            let (tool_name, extension_and_rest) = rest.split_once(" | ")?;
            let tool_name = tool_name.trim();
            let extension = extension_and_rest.split_whitespace().next().unwrap_or("");
            return (extension == "developer" && valid_tool_name(tool_name)).then_some(tool_name);
        }

        // Goose 1.28 renders completed tool blocks as `▸ <tool> developer`;
        // 1.50.1 renders `▸ <tool>`. Accept at most those two label tokens so
        // ordinary output carrying the same words cannot become a snapshot
        // boundary.
        let rest = trimmed.strip_prefix("▸ ")?;
        let mut parts = rest.split_whitespace();
        let tool_name = parts.next().unwrap_or("");
        let extension = parts.next();
        if parts.next().is_some() {
            return None;
        }
        let extension_names_the_developer_tools = match extension {
            Some(extension) => extension == "developer",
            // 1.50.1 omits the label; only the extension's own name standing
            // alone is still not a tool.
            None => tool_name != "developer",
        };
        (extension_names_the_developer_tools && valid_tool_name(tool_name)).then_some(tool_name)
    }

    pub fn is_goose_text_tool_header_marker(line: &str) -> bool {
        Self::goose_text_tool_header_tool_name(line).is_some()
    }

    /// Snap snapshot indicators to the blank line before the next tool marker.
    ///
    /// For each snapshot whose `indicator_line` is still `None`, this scans
    /// nearby lines (forward up to 30) for a line
    /// matching `is_tool_marker()`. When found, the indicator is placed on
    /// the blank line immediately before that marker. If no marker is found
    /// ahead, `indicator_line` stays `None` and the indicator renders at the
    /// raw cursor position.
    ///
    /// This method is idempotent — calling it multiple times is harmless.
    /// It should be called once after all PTY data has been processed (or
    /// lazily before the first render).
    pub fn compute_indicator_lines(&mut self) {
        if self.indicator_lines_computed {
            return;
        }
        self.indicator_lines_computed = true;

        let total = self.total_output_lines_in_memory();
        let fallen = self.lines_dropped();

        for snap_idx in 0..self.snapshots.len() {
            if self.snapshots[snap_idx].indicator_line.is_some() {
                continue; // already computed
            }

            let raw_line = self.snapshots[snap_idx].line;

            // Convert to in-memory index; skip if the line has fallen out
            let Some(base_mem) = self.line_index_to_in_memory(raw_line) else {
                continue;
            };

            if Self::is_tool_result_snapshot_label(self.snapshots[snap_idx].label.as_deref()) {
                // Codex's regular TUI redraws history with cursor addressing, and
                // the cursor commonly rests on static chrome while the completed
                // `• Ran ...`/`• Edited ...` row is elsewhere in the frame. For
                // protocol-level ToolResult snapshots, anchor after the nearest
                // completed Codex tool block rather than trusting the raw cursor.
                let marker_mem = self
                    .find_completed_codex_tui_tool_marker_forward(base_mem.as_usize(), total, 100)
                    .or_else(|| {
                        self.find_completed_codex_tui_tool_marker_backward(base_mem.as_usize(), 100)
                    });
                if let Some(marker_mem) = marker_mem {
                    let indicator_mem = self.indicator_after_tool_block(marker_mem, total);
                    self.snapshots[snap_idx].indicator_line =
                        Some(LineIndex(fallen + indicator_mem));
                    continue;
                }

                // Some Codex TUI runs expose protocol ToolResult events without
                // durable completed `• Ran ...` rows in the final replay. When
                // the replay still clearly contains Codex chrome, keep the
                // indicator on a prompt/separator boundary instead of leaving it
                // on static welcome-card metadata.
                if self.has_codex_tui_chrome(total) {
                    let boundary_mem = Self::nearest_marker_to_base(
                        base_mem.as_usize(),
                        self.find_codex_tui_prompt_or_separator_boundary_backward(
                            base_mem.as_usize(),
                            100,
                        ),
                        self.find_codex_tui_prompt_or_separator_boundary_forward(
                            base_mem.as_usize(),
                            total,
                            100,
                        ),
                    );
                    if let Some(boundary_mem) = boundary_mem {
                        self.snapshots[snap_idx].indicator_line =
                            Some(LineIndex(fallen + boundary_mem));
                        continue;
                    }
                }

                // Gemini and Qwen Code redraw completed tool rows in a stable
                // transcript (`✓ WriteFile ...`, `✓ Shell ...`). Native
                // protocol ToolResult notifications can arrive while the
                // cursor is still near composer/status chrome, so anchor to
                // the completed visible tool row when it is present.
                let marker_mem = if let Some(tool_name) =
                    Self::tool_result_snapshot_tool_name(self.snapshots[snap_idx].label.as_deref())
                {
                    Self::nearest_marker_to_base(
                        base_mem.as_usize(),
                        self.find_completed_gemini_tui_tool_marker_matching_backward(
                            base_mem.as_usize(),
                            100,
                            tool_name,
                        ),
                        self.find_completed_gemini_tui_tool_marker_matching_forward(
                            base_mem.as_usize(),
                            total,
                            100,
                            tool_name,
                        ),
                    )
                } else {
                    Self::nearest_marker_to_base(
                        base_mem.as_usize(),
                        self.find_completed_gemini_tui_tool_marker_backward(
                            base_mem.as_usize(),
                            100,
                        ),
                        self.find_completed_gemini_tui_tool_marker_forward(
                            base_mem.as_usize(),
                            total,
                            100,
                        ),
                    )
                };
                if let Some(marker_mem) = marker_mem {
                    let indicator_mem = self.indicator_after_tool_block(marker_mem, total);
                    self.snapshots[snap_idx].indicator_line =
                        Some(LineIndex(fallen + indicator_mem));
                    continue;
                }

                if let Some(tool_name) =
                    Self::tool_result_snapshot_tool_name(self.snapshots[snap_idx].label.as_deref())
                {
                    // Some Gemini/Qwen TUI versions keep the durable tool row
                    // on its active glyph after the protocol ToolResult has
                    // arrived. Treat only a preceding row with a matching tool
                    // name as the completed operation boundary; never scan
                    // forward to an active row because that can be the next
                    // operation starting.
                    if let Some(marker_mem) = self
                        .find_active_gemini_tui_tool_marker_matching_backward(
                            base_mem.as_usize(),
                            100,
                            tool_name,
                        )
                    {
                        let indicator_mem = self.indicator_after_tool_block(marker_mem, total);
                        self.snapshots[snap_idx].indicator_line =
                            Some(LineIndex(fallen + indicator_mem));
                        continue;
                    }
                }

                let marker_mem = if let Some(tool_name) =
                    Self::tool_result_snapshot_tool_name(self.snapshots[snap_idx].label.as_deref())
                {
                    // Interactive OpenCode can emit the ToolResult hook while
                    // startup/status frames are still being captured into
                    // virtual scrollback. Keep this wider than the generic
                    // marker fallback, but still bounded by nearby replay
                    // context and the label's tool-name match.
                    let matching_limit = 300;
                    let matching_marker = Self::nearest_marker_to_base(
                        base_mem.as_usize(),
                        self.find_opencode_tool_marker_matching_backward(
                            base_mem.as_usize(),
                            matching_limit,
                            tool_name,
                        ),
                        self.find_opencode_tool_marker_matching_forward(
                            base_mem.as_usize(),
                            total,
                            matching_limit,
                            tool_name,
                        ),
                    );
                    matching_marker
                        .or_else(|| {
                            self.find_opencode_tool_marker_backward(base_mem.as_usize(), 100)
                        })
                        .or_else(|| {
                            self.find_opencode_tool_marker_forward(
                                base_mem.as_usize(),
                                total,
                                matching_limit,
                            )
                        })
                } else {
                    Self::nearest_marker_to_base(
                        base_mem.as_usize(),
                        self.find_opencode_tool_marker_backward(base_mem.as_usize(), 100),
                        self.find_opencode_tool_marker_forward(base_mem.as_usize(), total, 100),
                    )
                };
                if let Some(marker_mem) = marker_mem {
                    let indicator_mem = self.indicator_after_opencode_tool_block(marker_mem, total);
                    self.snapshots[snap_idx].indicator_line =
                        Some(LineIndex(fallen + indicator_mem));
                    continue;
                }
            }

            if Self::is_copilot_terminal_marker_snapshot_label(
                self.snapshots[snap_idx].label.as_deref(),
            ) {
                // Copilot native file tools are detected from completed terminal
                // rows (`● Create/Edit/Delete ... +N`). These snapshots are
                // emitted immediately after that completed row is processed, so
                // anchor them to that row instead of letting the generic
                // forward scan drift across assistant text toward a later tool.
                let marker_mem = self
                    .find_copilot_native_file_tool_marker_backward(base_mem.as_usize(), 30)
                    .or_else(|| {
                        self.find_copilot_native_file_tool_marker_forward(
                            base_mem.as_usize(),
                            total,
                            5,
                        )
                    });
                if let Some(marker_mem) = marker_mem {
                    let indicator_mem = self.indicator_after_tool_block(marker_mem, total);
                    self.snapshots[snap_idx].indicator_line =
                        Some(LineIndex(fallen + indicator_mem));
                    continue;
                }
            }

            if let Some(ordinal) = Self::goose_terminal_marker_snapshot_ordinal(
                self.snapshots[snap_idx].label.as_deref(),
            ) {
                // Regular Goose TUI terminal-marker snapshots are emitted from
                // parsed rendered state. The raw cursor can be on composer or
                // status chrome, so the label carries the 1-based completed
                // block ordinal and replay anchors to the matching header row.
                if let Some(marker_mem) =
                    self.find_goose_text_tool_header_marker_by_ordinal(ordinal, total)
                {
                    let indicator_mem = self.indicator_after_tool_block(marker_mem, total);
                    self.snapshots[snap_idx].indicator_line =
                        Some(LineIndex(fallen + indicator_mem));
                    continue;
                }
            }

            if Self::is_unstructured_hook_snapshot_label(self.snapshots[snap_idx].label.as_deref())
            {
                let previous_mem = base_mem.as_usize().saturating_sub(1);
                if let Some(marker_mem) =
                    self.find_claude_code_tool_marker_backward(previous_mem, 100)
                {
                    let indicator_mem = self.indicator_after_tool_block(marker_mem, total);
                    self.snapshots[snap_idx].indicator_line =
                        Some(LineIndex(fallen + indicator_mem));
                    continue;
                }

                if let Some(marker_mem) =
                    self.find_claude_code_tool_marker_forward(base_mem.as_usize(), total, 100)
                {
                    let indicator_mem = self.indicator_after_tool_block(marker_mem, total);
                    self.snapshots[snap_idx].indicator_line =
                        Some(LineIndex(fallen + indicator_mem));
                    continue;
                }

                // OpenCode plugin snapshots currently arrive with the generated
                // filesystem snapshot id as their label instead of a tool-use
                // label. Depending on renderer timing, the raw cursor can be on
                // the tool row itself or on the separator immediately after the
                // previous completed row. Anchor these snapshots to the nearest
                // OpenCode tool row and render after that row's completed block.
                let marker_mem = Self::nearest_marker_to_base(
                    base_mem.as_usize(),
                    self.find_opencode_tool_marker_backward(base_mem.as_usize(), 30),
                    self.find_opencode_tool_marker_forward(base_mem.as_usize(), total, 30),
                );
                if let Some(marker_mem) = marker_mem {
                    let indicator_mem = self.indicator_after_opencode_tool_block(marker_mem, total);
                    self.snapshots[snap_idx].indicator_line =
                        Some(LineIndex(fallen + indicator_mem));
                    continue;
                }
            }

            let mut found_marker_mem: Option<usize> = {
                let content = self.line_content(base_mem);
                if Self::is_tool_marker(&content) {
                    Some(base_mem.as_usize())
                } else {
                    None
                }
            };

            // Scan forward up to 30 lines
            if found_marker_mem.is_none() {
                for offset in 1..=30 {
                    let mem = base_mem.as_usize() + offset;
                    if mem >= total {
                        break;
                    }
                    let content = self.line_content(InMemoryLineIndex(mem));
                    if Self::is_tool_marker(&content) {
                        found_marker_mem = Some(mem);
                        break;
                    }
                }
            }

            if let Some(marker_mem) = found_marker_mem {
                let indicator_mem = if marker_mem > 0 {
                    // Prefer the separator line immediately before the marker
                    // when it is blank. If there is no blank separator, fall
                    // back to the marker line so we do not mark unrelated text.
                    let prev_mem = marker_mem - 1;
                    let prev_content = self.line_content(InMemoryLineIndex(prev_mem));
                    if prev_content.trim().is_empty() {
                        prev_mem
                    } else {
                        marker_mem
                    }
                } else {
                    marker_mem
                };

                // Convert back to absolute LineIndex
                let indicator_abs = LineIndex(fallen + indicator_mem);
                self.snapshots[snap_idx].indicator_line = Some(indicator_abs);
            }
        }
    }

    /// Check if an absolute line has any snapshot indicator associated with it.
    ///
    /// After `compute_indicator_lines()` has been called, this checks the
    /// effective indicator position (snapped to a blank line before a tool
    /// marker) rather than the raw cursor position. Before that call, it
    /// falls back to the raw `line` field.
    ///
    /// Uses linear scan because snapped indicator lines may not be sorted.
    /// For the typical number of snapshots per session (tens) this is fine.
    pub fn has_snapshot_at_line(&self, line_idx: LineIndex) -> bool {
        self.snapshots.iter().any(|s| s.effective_indicator_line() == line_idx)
    }

    /// Get all snapshots whose effective indicator line matches `line_idx`.
    pub fn get_snapshots_for_line(&self, line_idx: LineIndex) -> Vec<&crate::Snapshot> {
        self.snapshots
            .iter()
            .filter(|s| s.effective_indicator_line() == line_idx)
            .collect()
    }

    /// Get the first snapshot whose effective indicator line matches (for backwards compatibility)
    pub fn get_snapshot_for_line(&self, line_idx: LineIndex) -> Option<&crate::Snapshot> {
        self.snapshots.iter().find(|s| s.effective_indicator_line() == line_idx)
    }

    /// Find the last snapshot that occurred before the given line index
    /// Uses binary search to efficiently find the rightmost snapshot with line < line_idx
    pub fn last_snapshot_before_line(&self, line_idx: usize) -> Option<&crate::Snapshot> {
        // Use partition_point to find the first snapshot where line >= target
        let partition_idx = self.snapshots.partition_point(|s| s.line < LineIndex(line_idx));

        // If partition_idx > 0, then snapshots[partition_idx - 1] is the last one before target
        if partition_idx > 0 {
            Some(&self.snapshots[partition_idx - 1])
        } else {
            None // No snapshots before this line
        }
    }

    /// Find the first snapshot that occurred after the given line index
    /// Uses binary search to efficiently find the leftmost snapshot with line > line_idx
    pub fn next_snapshot_after_line(&self, line_idx: usize) -> Option<&crate::Snapshot> {
        // Use partition_point to find the first snapshot where line > target
        let partition_idx = self.snapshots.partition_point(|s| s.line <= LineIndex(line_idx));

        // If partition_idx < len, then snapshots[partition_idx] is the first one after target
        if partition_idx < self.snapshots.len() {
            Some(&self.snapshots[partition_idx])
        } else {
            None // No snapshots after this line
        }
    }

    /// Get all snapshots (for serialization/debugging)
    pub fn all_snapshots(&self) -> &[crate::Snapshot] {
        &self.snapshots
    }

    /// Get the effective indicator LineIndex of a snapshot by its index.
    ///
    /// Returns the snapped indicator line if `compute_indicator_lines()` has
    /// been called, otherwise falls back to the raw cursor-position line.
    ///
    /// # Preconditions
    /// - `snapshot_idx` must be a valid index into the snapshots array
    ///   (i.e., `snapshot_idx < self.snapshots.len()`)
    ///
    /// # Panics
    /// Panics if `snapshot_idx` is out of bounds.
    pub fn snapshot_line_index(&self, snapshot_idx: usize) -> LineIndex {
        self.snapshots[snapshot_idx].effective_indicator_line()
    }

    /// Get the terminal dimensions
    pub fn dimensions(&self) -> (u16, u16) {
        let size = self.parser.screen().size();
        (size.0, size.1) // Return (rows, cols) standard order
    }

    /// The text the terminal shows now, one line per row, without formatting or
    /// scrollback. The activity record reads the idle prompt from it
    /// (Live-Upgrades.md § Generic signals).
    pub fn visible_text(&self) -> String {
        self.parser.screen().contents()
    }

    /// [`Self::visible_text`] together with the same text with every dim cell
    /// blank, read at one look ([`crate::screen_snapshot::ScreenText`]): what
    /// the draft reader needs to tell typed text from a dim suggestion
    /// (Live-Upgrades.md § Safe checkpoint, "Capture").
    pub fn visible_texts(&self) -> crate::screen_snapshot::ScreenText {
        crate::screen_snapshot::ScreenText::of(self.parser.screen())
    }

    /// Get the underlying vt100 parser (for advanced operations)
    pub fn parser(&self) -> &vt100::Parser<TermCallbacks> {
        &self.parser
    }

    /// Get the underlying vt100 parser (mutable, for advanced operations)
    pub fn parser_mut(&mut self) -> &mut vt100::Parser<TermCallbacks> {
        &mut self.parser
    }

    /// Drop the frame scrollback's lines but those of the last captured frame,
    /// for the recorder's memory guard (`specs/Process-Memory-Bounds.md`
    /// § Escalation of the recorder (PMB-AREQ6), step 2). They are the oldest
    /// lines held (frames are captured only while the parser holds no
    /// scrollback of its own), and the recording on disk holds them. They count
    /// as dropped, so the absolute number of every line still held does not
    /// move (`specs/ah-agent-record.md` section 7.7). The last frame stays so
    /// that an in-place update of it still overwrites it rather than adding
    /// it again. Returns how many lines it dropped.
    pub fn shed_frame_scrollback(&mut self) -> usize {
        let held = self.frame_scrollback_plain.len();
        let last_frame = self.last_captured_frame_plain.as_ref().map_or(0, Vec::len);
        let dropped = held.saturating_sub(last_frame);
        if dropped == 0 {
            return 0;
        }
        self.frame_scrollback_plain.drain(..dropped);
        self.frame_scrollback_formatted.drain(..dropped);
        self.frame_scrollback_plain.shrink_to_fit();
        self.frame_scrollback_formatted.shrink_to_fit();
        self.frame_lines_dropped += dropped;
        dropped
    }

    /// Number of lines in the virtual frame scrollback buffer.
    ///
    /// Non-zero only for cursor-addressed TUI agents (Codex, Claude Code) that
    /// trigger frame boundary detection. Line-oriented agents produce zero
    /// because their output never contains TUI frame boundaries.
    pub fn frame_scrollback_line_count(&self) -> usize {
        self.frame_scrollback_plain.len()
    }

    /// Get the total number of output lines currently held in memory.
    ///
    /// This includes lines in the virtual frame scrollback (for cursor-addressed TUI apps),
    /// lines in the vt100 parser's scrollback buffer, and the visible screen area.
    /// Excludes any lines that have scrolled out of the scrollback buffer entirely.
    /// The count represents what is currently accessible for display and navigation.
    ///
    /// Note: This may be less than `total_output_lines()` when the scrollback buffer
    /// has reached its capacity and older lines have been discarded.
    pub fn total_output_lines_in_memory(&self) -> usize {
        let screen = self.parser.screen();
        self.frame_scrollback_plain.len()
            + screen.used_scrollback_lines()
            + screen.size().0 as usize
    }

    /// Get the total number of output lines that have been processed since initialization.
    ///
    /// This counts every line that has been output to the terminal, including lines that
    /// are currently visible, lines in scrollback, and lines that have scrolled out
    /// of the scrollback buffer entirely and are no longer accessible.
    ///
    /// This count is based on the number of newline characters (`\n`) in the processed
    /// terminal output stream. ANSI escape sequences and other control characters
    /// do not create additional lines - they only modify terminal state.
    ///
    /// This provides a complete count of all logical output lines from the program,
    /// regardless of what is currently retained in memory due to scrollback limits.
    pub fn total_output_lines(&self) -> usize {
        let total_in_memory = self.total_output_lines_in_memory();
        total_in_memory + self.lines_dropped()
    }

    /// The absolute [`LineIndex`] of the oldest line still held in memory,
    /// i.e. the absolute index of `InMemoryLineIndex(0)`.
    ///
    /// It is the number of lines that have dropped off the top of the
    /// scrollback (frame scrollback lines included): 0 until the scrollback
    /// reaches its cap, then advancing by one with every new line. The held
    /// lines are the absolute range
    /// `first_line_index_in_memory() .. total_output_lines()`.
    pub fn first_line_index_in_memory(&self) -> LineIndex {
        LineIndex(self.lines_dropped())
    }

    /// Get the current scrollback position (offset for display)
    pub fn get_current_scrollback(&self) -> usize {
        self.parser.screen().scrollback()
    }

    /// Get the absolute line index for a given visible screen row.
    ///
    /// This accounts for:
    /// - Frame scrollback lines captured from cursor-addressed TUI agents (e.g. Codex, Claude Code)
    /// - Lines that have scrolled into the vt100 scrollback buffer
    /// - Lines that have fallen out of the scrollback buffer entirely
    ///
    /// The result is consistent with `total_output_lines_in_memory()` and `record_snapshot()`:
    /// all three include `frame_scrollback_plain.len()` in the absolute line calculation.
    pub fn get_visible_line_absolute_index(&self, visible_row_idx: ScreenLineIndex) -> LineIndex {
        let screen = self.parser.screen();

        let frame_scrollback_lines = self.frame_scrollback_plain.len();
        let lines_fallen_out = self.lines_dropped();
        let used_scrollback_lines = screen.used_scrollback_lines();

        LineIndex(
            frame_scrollback_lines
                + used_scrollback_lines
                + lines_fallen_out
                + visible_row_idx.as_usize(),
        )
    }

    /// Get the absolute line indices for all currently visible screen lines
    /// Returns a pair (start, end) representing the range of absolute line indices
    /// for visible rows: [start, start+1, ..., end-1]
    /// Accounts for lines that have fallen out of scrollback
    pub fn get_visible_lines_absolute_indices(&self) -> (LineIndex, LineIndex) {
        let screen = self.parser.screen();
        let (rows, _cols) = screen.size();
        let screen_rows = rows as usize;

        // Get the absolute index of the first visible line
        let first_visible = self.get_visible_line_absolute_index(ScreenLineIndex(0));

        // Calculate the last visible line, but don't exceed the available lines
        let total_in_memory = self.total_output_lines_in_memory();
        let lines_fallen_out = self.lines_dropped();
        let last_available = lines_fallen_out + total_in_memory - 1;
        let last_visible =
            LineIndex(first_visible.as_usize() + screen_rows - 1).min(LineIndex(last_available));

        (first_visible, last_visible)
    }
}

/// Check if the data contains sequences indicating a TUI frame update.
///
/// Detects the following frame-boundary sequences:
/// - `ESC[H`       — Cursor Position to (1,1) (default parameters)
/// - `ESC[1;1H`    — Cursor Position to row 1, column 1 (explicit)
/// - `ESC[?2026h`  — Begin Synchronized Output (DEC private mode 2026)
///
/// The first two are used by traditional TUI apps that redraw from the top.
/// Synchronized output (`ESC[?2026h`) is used by modern TUI frameworks like Ink
/// (Codex CLI) to batch screen updates. Each synchronized output block represents
/// a "frame" of the TUI — the application positions the cursor to specific rows
/// and updates them within the sync block.
///
/// When detected, the session viewer captures the current screen content before
/// the update so it can provide scrollback through past frames.
///
/// Reference: https://gist.github.com/fnky/458719343aabd01cfb17a3a4f7296797#synchronized-output
/// Check if the data contains sequences indicating a TUI frame update.
///
/// Thin wrapper around [`find_frame_boundary_positions`] for readability in
/// call sites that only need a boolean answer.
#[cfg(test)]
fn contains_tui_frame_boundary(data: &[u8]) -> bool {
    !find_frame_boundary_positions(data).is_empty()
}

/// Find byte offsets of ALL frame boundary sequences in a data slice.
///
/// Returns sorted, deduplicated positions of:
/// - `ESC[H`       (3 bytes) — Cursor Position to (1,1)
/// - `ESC[1;1H`    (6 bytes) — Cursor Position to row 1, column 1 (explicit)
/// - `ESC[?2026h`  (8 bytes) — Begin Synchronized Output
///
/// Used by `process_data` to split multi-frame chunks so that each intermediate
/// frame is captured to scrollback before the next frame overwrites it.
fn find_frame_boundary_positions(data: &[u8]) -> Vec<usize> {
    let mut positions = Vec::new();

    // Fast path: no ESC byte means no escape sequences
    if !data.contains(&0x1b) {
        return positions;
    }

    for i in 0..data.len() {
        if data[i] != 0x1b {
            continue;
        }
        // Check longest patterns first to avoid false substring matches.
        let is_boundary =
            // ESC[?2026h (8 bytes) — Begin Synchronized Output
            (i + 7 < data.len() && data[i..i + 8] == *b"\x1b[?2026h")
            // ESC[1;1H (6 bytes) — explicit cursor to (1,1)
            || (i + 5 < data.len() && data[i..i + 6] == *b"\x1b[1;1H")
            // ESC[H (3 bytes) — default cursor to (1,1)
            || (i + 2 < data.len() && data[i..i + 3] == *b"\x1b[H");
        if is_boundary {
            positions.push(i);
        }
    }

    positions
}

/// Count identical trailing lines shared between two frames.
///
/// Used by the chrome-aware compaction path: Codex frames always end with fixed
/// chrome rows (separator, prompt, shortcuts, status bar). By counting how many
/// trailing rows are identical, we can strip the chrome and retry shift-overlap
/// on the content portion only.
fn common_trailing_lines(prev: &[String], curr: &[String]) -> usize {
    prev.iter().rev().zip(curr.iter().rev()).take_while(|(a, b)| a == b).count()
}

/// A main screen saved when a program switched to the alternate screen, as
/// the bytes that redraw it on a terminal: its visible contents, its cursor
/// position and its drawing attributes.
///
/// Both renderings of an agent's output whose terminal has one screen use it
/// to emulate the switch (`specs/ah-agent-record.md` § 7.2, "Alternate
/// screen"): [`TerminalState`], for the session viewer, and the headless
/// mirror that writes the agent's output to the pane (`--no-viewer`), which
/// keeps its own model of the pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedMainScreen(Vec<u8>);

impl SavedMainScreen {
    /// Save `screen`, the main screen at the switch to the alternate screen.
    pub fn save(screen: &vt100::Screen) -> Self {
        let mut redraw = screen.contents_formatted();
        redraw.extend_from_slice(&screen.cursor_state_formatted());
        // `cursor_state_formatted` may change the drawing attributes it uses
        // to reach the cursor; end on the saved screen's own.
        redraw.extend_from_slice(&screen.attributes_formatted());
        Self(redraw)
    }

    /// The bytes that redraw the saved screen over `current`, the screen as
    /// the program leaves the alternate screen. They start by homing the
    /// cursor and erasing the whole screen (`CSI H CSI J`), which tmux, with
    /// its default `scroll-on-clear`, scrolls into the pane's history first.
    /// The cursor's visibility stays `current`'s: a terminal does not restore
    /// it on the leave.
    pub fn redraw(self, current: &vt100::Screen) -> Vec<u8> {
        let mut redraw = self.0;
        redraw.extend_from_slice(if current.hide_cursor() {
            b"\x1b[?25l"
        } else {
            b"\x1b[?25h"
        });
        redraw
    }
}

/// A piece of PTY data as [`split_alternate_screen_sequences`] divides it.
#[derive(Debug, PartialEq, Eq)]
enum AlternateScreenSegment<'a> {
    /// Bytes without alternate-screen switches.
    Data(&'a [u8]),
    /// `ESC[?1049h`, `ESC[?47h` or `ESC[?1047h`: the program switched to the
    /// alternate screen.
    Enter,
    /// `ESC[?1049l`, `ESC[?47l` or `ESC[?1047l`: the program switched back to
    /// the main screen.
    Leave,
}

/// Split PTY data at its alternate screen DECSET/DECRST sequences, which are
/// left out of the data segments.
///
/// TUI applications (Codex, Claude Code, etc.) enter the alternate screen buffer via
/// `ESC[?1049h` (and variants `?47h`, `?1047h`). The alternate screen has no scrollback,
/// which makes the session viewer unable to scroll through past output. By filtering
/// these sequences, all output stays on the main screen and accumulates in the scrollback
/// buffer normally; the switches themselves are reported as [`AlternateScreenSegment::Enter`]
/// and [`AlternateScreenSegment::Leave`], in their place in the stream, so the caller can
/// redraw the main screen on the leave (Reference:
/// <https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h2-The-Alternate-Screen-Buffer>).
///
/// Matched sequences (case-sensitive, both set `h` and reset `l` variants):
///   - `ESC[?1049h` / `ESC[?1049l`  — xterm: save/restore cursor + alternate screen
///   - `ESC[?47h`   / `ESC[?47l`    — xterm: alternate screen (legacy)
///   - `ESC[?1047h`  / `ESC[?1047l` — xterm: alternate screen (another variant)
///
/// The filter scans for `ESC[?` and then checks if the parameter + final byte form one
/// of the known alternate-screen sequences. Non-matching `ESC[?` sequences are passed
/// through unchanged. Empty data segments are not produced.
fn split_alternate_screen_sequences(data: &[u8]) -> Vec<AlternateScreenSegment<'_>> {
    let mut segments = Vec::new();
    let mut start = 0;
    let mut i = 0;

    while i < data.len() {
        // Look for `ESC [ ?`
        if data[i] == 0x1b && i + 2 < data.len() && data[i + 1] == b'[' && data[i + 2] == b'?' {
            // Scan the parameter bytes (digits) after `ESC[?`
            let param_start = i + 3;
            let mut j = param_start;
            while j < data.len() && data[j].is_ascii_digit() {
                j += 1;
            }

            // Check for the final byte `h` (set) or `l` (reset) of an
            // alternate-screen parameter.
            if j < data.len()
                && (data[j] == b'h' || data[j] == b'l')
                && matches!(&data[param_start..j], b"1049" | b"47" | b"1047")
            {
                if start < i {
                    segments.push(AlternateScreenSegment::Data(&data[start..i]));
                }
                segments.push(if data[j] == b'h' {
                    AlternateScreenSegment::Enter
                } else {
                    AlternateScreenSegment::Leave
                });
                i = j + 1;
                start = i;
                continue;
            }
        }
        i += 1;
    }
    if start < data.len() {
        segments.push(AlternateScreenSegment::Data(&data[start..]));
    }
    segments
}

/// The bytes of `data` without its alternate screen DECSET/DECRST sequences.
#[cfg(test)]
fn strip_alternate_screen_sequences(data: &[u8]) -> Vec<u8> {
    split_alternate_screen_sequences(data)
        .into_iter()
        .filter_map(|segment| match segment {
            AlternateScreenSegment::Data(bytes) => Some(bytes),
            _ => None,
        })
        .flatten()
        .copied()
        .collect()
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;

    /// Bracketed-paste mode, which the vt100 parser handles itself, is reported
    /// as the agent last set it: the recorder wraps a forwarded paste, and TUI
    /// injection (Agent Notification Channel M6) types a notice, only while the
    /// agent has it on. Fails if the flag is read from the `unhandled_csi`
    /// callback, which never sees `CSI ? 2004 h`.
    #[test]
    fn bracketed_paste_mode_is_reported_as_the_agent_set_it() {
        let mut log = TestLog::new("bracketed_paste_mode_is_reported");
        let mut state = TerminalState::new(24, 80);
        assert!(!state.term_features().bracketed_paste_2004);
        state.process_data(b"\x1b[?2004h> ");
        log.record("enabled bracketed paste");
        assert!(
            state.term_features().bracketed_paste_2004,
            "the agent enabled it"
        );
        state.process_data(b"\x1b[?2004l");
        assert!(
            !state.term_features().bracketed_paste_2004,
            "the agent disabled it"
        );
    }
    use std::{
        fs::{File, metadata},
        io::Write,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    /// Scrollback cap for the frame-capture tests: large enough that no captured
    /// frame line is discarded. Frame lines count toward the cap (section 7.7 of
    /// `specs/ah-agent-record.md`), so a cap of 0 would hold none of them.
    const FRAME_TEST_SCROLLBACK: usize = 10_000;

    struct TestLog {
        path: PathBuf,
        file: File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let mut path = std::env::temp_dir();
            let unique = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("time moves forward")
                .as_nanos();
            path.push(format!(
                "ah-recorder-terminal_state-{}-{}-{}.log",
                name,
                std::process::id(),
                unique
            ));
            let file = File::create(&path).expect("create log file");
            Self { path, file }
        }

        fn record(&mut self, msg: &str) {
            writeln!(self.file, "{}", msg).expect("write log line");
        }
    }

    impl std::io::Write for TestLog {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.file.write(buf)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            self.file.flush()
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                if let Ok(meta) = metadata(&self.path) {
                    eprintln!(
                        "test log available at {} ({} bytes)",
                        self.path.display(),
                        meta.len()
                    );
                } else {
                    eprintln!("test log available at {}", self.path.display());
                }
            }
        }
    }

    /// Verifies TerminalState initializes with correct dimensions and processes data.
    #[test]
    fn test_terminal_state_basic() {
        let mut state = TerminalState::new(24, 80);

        // Check dimensions - vt100::Parser::new(rows, cols, scrollback) creates parser
        // and screen.size() returns (rows, cols)
        let (actual_rows, actual_cols) = state.dimensions();
        // The parameters might be interpreted differently, just check that we have dimensions
        assert!(actual_cols > 0);
        assert!(actual_rows > 0);

        // Process some data
        state.process_data(b"Hello World\n");
        state.process_data(b"Line 2\n");

        // Check line count - should be the number of rows (height)
        assert_eq!(state.line_count(), actual_rows as usize);

        // Check content
        let line0 = state.line_content(InMemoryLineIndex(0));
        assert!(line0.contains("Hello World"));
    }

    /// Verifies snapshots are correctly associated with terminal lines and sorted.
    #[test]
    fn test_snapshot_association() {
        let mut state = TerminalState::new(24, 80);

        // Process data and record snapshot
        state.process_data(b"Before snapshot\n");
        state.process_data(b"Active line\n");

        let ahr_snapshot = crate::AhrSnapshot::new(1000).with_label("test".to_string());

        state.record_snapshot(ahr_snapshot);

        // Check that some line has the snapshot
        let mut found_line = None;
        for line_idx in 0..state.line_count() {
            if state.has_snapshot_at_line(LineIndex(line_idx)) {
                found_line = Some(line_idx);
                break;
            }
        }

        assert!(found_line.is_some(), "No line found with snapshot");
        let snapshot_line = found_line.unwrap();

        let retrieved = state.get_snapshot_for_line(LineIndex(snapshot_line));
        assert!(retrieved.is_some(), "Should find snapshot for the line");

        // Verify that snapshots are sorted by line
        let all_snapshots = state.all_snapshots();
        for i in 1..all_snapshots.len() {
            assert!(
                all_snapshots[i - 1].line <= all_snapshots[i].line,
                "Snapshots should be sorted by line index"
            );
        }

        // Verify newtype prevents accidental assignments
        let line_idx = LineIndex(5);
        assert_eq!(line_idx.as_usize(), 5);

        // This would be a compile error if we tried to assign usize to LineIndex without wrapping:
        // let bad_assignment: LineIndex = 5; // Compile error!
        // But we can do:
        let good_assignment: LineIndex = LineIndex(5);
        assert_eq!(good_assignment, line_idx);
    }

    /// Verifies snapshot navigation with before/after lookup functions.
    #[test]
    fn test_snapshot_navigation() {
        let mut state = TerminalState::new(24, 80);

        // Record snapshots at specific lines
        state.process_data(b"Line 0\n");
        state.process_data(b"Line 1\n");
        state.record_snapshot(crate::AhrSnapshot::new(1000).with_label("snapshot-1".to_string()));

        state.process_data(b"Line 2\n");
        state.process_data(b"Line 3\r\n");
        state.record_snapshot(crate::AhrSnapshot::new(2000).with_label("snapshot-2".to_string()));

        state.process_data(b"Line 4\n");
        state.process_data(b"Line 5\r\n");
        state.record_snapshot(crate::AhrSnapshot::new(3000).with_label("snapshot-3".to_string()));

        // Verify snapshots are at expected positions
        let all_snapshots = state.all_snapshots();
        assert_eq!(all_snapshots.len(), 3);
        assert_eq!(all_snapshots[0].line, LineIndex(2)); // After "Line 0\nLine 1\n"
        assert_eq!(all_snapshots[0].column, ColumnIndex(12)); // Cursor position after "Line 1\n"
        assert_eq!(all_snapshots[1].line, LineIndex(4)); // After "Line 2\nLine 3\r\n"
        assert_eq!(all_snapshots[1].column, ColumnIndex(0)); // Cursor position after "Line 3\n"
        assert_eq!(all_snapshots[2].line, LineIndex(6)); // After "Line 4\nLine 5\r\n"
        assert_eq!(all_snapshots[2].column, ColumnIndex(0)); // Cursor position after "Line 5\n"

        // The screen is not filled up yet, so the number of lines
        // should be equal to the number of screen rows
        let total_lines = state.total_output_lines_in_memory();
        assert_eq!(total_lines, 24);

        // The same goes for the total output lines
        let total_processed = state.total_output_lines();
        assert_eq!(total_processed, 24);

        let scrollback = state.get_current_scrollback();
        assert_eq!(scrollback, 0); // No scrolling has occurred yet

        let (start_idx, end_idx) = state.get_visible_lines_absolute_indices();
        assert_eq!(start_idx, LineIndex(0)); // absolute_line for first visible line
        assert_eq!(end_idx, LineIndex(23)); // absolute_line for last visible line (total_lines - 1)

        // Test last_snapshot_before_line
        assert_eq!(state.last_snapshot_before_line(0), None); // Nothing before line 0
        assert_eq!(state.last_snapshot_before_line(1), None); // Nothing before line 1
        assert_eq!(state.last_snapshot_before_line(2), None); // Nothing before line 2 (snapshot is at line 2)
        assert!(state.last_snapshot_before_line(3).is_some()); // Snapshot 1 before line 3
        assert!(state.last_snapshot_before_line(4).is_some()); // Snapshot 1 before line 4
        assert!(state.last_snapshot_before_line(5).is_some()); // Snapshot 2 before line 5
        assert!(state.last_snapshot_before_line(6).is_some()); // Snapshot 2 before line 6
        assert!(state.last_snapshot_before_line(7).is_some()); // Snapshot 3 before line 7

        // Test next_snapshot_after_line
        assert!(state.next_snapshot_after_line(0).is_some()); // Snapshot 1 after line 0
        assert!(state.next_snapshot_after_line(1).is_some()); // Snapshot 1 after line 1
        assert!(state.next_snapshot_after_line(2).is_some()); // Snapshot 2 after line 2
        assert!(state.next_snapshot_after_line(3).is_some()); // Snapshot 2 after line 3
        assert!(state.next_snapshot_after_line(4).is_some()); // Snapshot 3 after line 4
        assert!(state.next_snapshot_after_line(5).is_some()); // Snapshot 3 after line 5
        assert_eq!(state.next_snapshot_after_line(6), None); // Nothing after line 6
        assert_eq!(state.next_snapshot_after_line(7), None); // Nothing after line 7

        // Test that snapshots are found at their absolute positions
        assert!(state.has_snapshot_at_line(LineIndex(2))); // Snapshot 1 at line 2
        assert!(state.has_snapshot_at_line(LineIndex(4))); // Snapshot 2 at line 4
        assert!(state.has_snapshot_at_line(LineIndex(6))); // Snapshot 3 at line 6
    }

    /// Verifies visible line absolute indices are correct after scrollback.
    #[test]
    fn test_scrollback_absolute_indices() {
        // Create a terminal with small height to force scrolling
        let mut state = TerminalState::new_with_scrollback(3, 80, 100); // 3 rows, scrollback 100

        // Fill the screen and cause scrolling
        for i in 0..10 {
            state.process_data(format!("Line {}\n", i).as_bytes());
        }

        // Test the APIs work correctly
        let total_lines = state.total_output_lines_in_memory();
        let scrollback = state.get_current_scrollback();
        let (start_idx, end_idx) = state.get_visible_lines_absolute_indices();

        // Basic sanity checks
        // removed meaningless assert on unsigned comparison

        // Verify the range covers the visible screen height
        let num_lines = end_idx.as_usize() - start_idx.as_usize() + 1;
        assert_eq!(num_lines, 3); // Should match screen height

        // Test individual index calculation matches the expected absolute indices
        for i in 0..total_lines {
            let expected_idx = state.get_visible_line_absolute_index(ScreenLineIndex(i));
            let actual_idx = LineIndex(start_idx.as_usize() + i);
            assert_eq!(actual_idx, expected_idx);
        }

        // The visible indices should all be >= scrollback
        assert!(start_idx.as_usize() >= scrollback);
        assert!(end_idx.as_usize() >= scrollback);
    }

    /// Verifies total line count tracks lines that fall out of scrollback buffer.
    #[test]
    fn test_lines_fallen_out_of_scrollback() {
        // Create a terminal with very small scrollback to force lines to fall out
        let mut state = TerminalState::new_with_scrollback(3, 80, 5); // 3 rows, only 5 lines scrollback

        // Track how many lines we add
        let mut lines_added = 0;

        // Add enough lines to exceed the scrollback buffer
        for i in 0..20 {
            state.process_data(format!("Line {}\r\n", i).as_bytes());
            lines_added += 1; // Each call adds one newline
        }

        // Verify that all lines added are tracked
        // There is always one empty line at the end the screen buffer
        assert_eq!(state.total_output_lines() - 1, lines_added);

        // The current buffer should only contain lines within scrollback + screen height
        let total_lines_in_buffer = state.total_output_lines_in_memory();
        let _scrollback = state.get_current_scrollback();

        // The buffer should contain at most screen_height + scrollback lines
        assert!(total_lines_in_buffer == 3 + 5); // screen height + scrollback
    }

    /// Verifies line_content_by_line_index retrieves content for all processed lines.
    #[test]
    fn test_line_content_by_line_index() {
        let mut state = TerminalState::new_with_scrollback(24, 80, 100);

        // Add more lines than the terminal can display (24 rows) to test scrolling
        for i in 1..=35 {
            state.process_data(format!("line {}\r\n", i).as_bytes());
        }

        // Now test accessing all lines by index
        let total_processed = state.total_output_lines();
        let total_in_memory = state.total_output_lines_in_memory();

        println!("Total lines processed: {}", total_processed);
        println!("Total lines in memory: {}", total_in_memory);

        // With the new logic, total_in_memory should be at least the visible rows (24)
        assert!(
            total_in_memory >= 24,
            "Total in memory should be at least visible rows"
        );

        // Since we processed 35 lines, all of them should be conceptually in memory
        // (though some may be empty if beyond actual scrollback)
        assert!(
            total_in_memory >= total_processed,
            "All processed lines should be in memory"
        );

        // All processed lines should return Some(content), even if empty
        for i in 0..total_processed {
            let content = state.line_content_by_line_index(LineIndex(i));
            println!("Line {} content: {:?}", i, content);
            assert!(
                content.is_some(),
                "Line {} should have content (processed)",
                i
            );
        }

        // Lines beyond total_processed should return None
        for i in total_processed..(total_processed + 5) {
            let content = state.line_content_by_line_index(LineIndex(i));
            println!("Line {} content (beyond processed): {:?}", i, content);
            assert!(
                content.is_none(),
                "Line {} should not have content (beyond processed)",
                i
            );
        }
    }

    /// Verifies snapshots remain accessible after their lines fall out of scrollback.
    #[test]
    fn test_snapshots_persist_when_lines_fall_out_of_scrollback() {
        // Create a terminal with very small scrollback to force lines to fall out
        let mut state = TerminalState::new_with_scrollback(3, 80, 2); // 3 rows, only 2 lines scrollback

        // Add a few lines and record snapshots
        state.process_data(b"Line 0\r\n"); // LineIndex(0)
        state.record_snapshot(crate::AhrSnapshot::new(1000).with_label("snap-0".to_string()));

        state.process_data(b"Line 1\r\n"); // LineIndex(1)
        state.record_snapshot(crate::AhrSnapshot::new(2000).with_label("snap-1".to_string()));

        state.process_data(b"Line 2\r\n"); // LineIndex(2)
        state.record_snapshot(crate::AhrSnapshot::new(3000).with_label("snap-2".to_string()));

        state.process_data(b"Line 3\r\n"); // LineIndex(3)
        state.record_snapshot(crate::AhrSnapshot::new(4000).with_label("snap-3".to_string()));

        // Record which lines actually have snapshots
        let snapshots_before = state.all_snapshots().iter().map(|s| s.line).collect::<Vec<_>>();

        // Add many more lines to force the early lines out of scrollback
        for i in 4..20 {
            state.process_data(format!("Line {}\r\n", i).as_bytes());
        }

        // Verify that all snapshots that were recorded are still found,
        // even if their lines have fallen out of scrollback
        for &snapshot_line in &snapshots_before {
            assert!(
                state.has_snapshot_at_line(snapshot_line),
                "Snapshot at line {} should still be found",
                snapshot_line.as_usize()
            );
            assert!(
                !state.get_snapshots_for_line(snapshot_line).is_empty(),
                "Should be able to retrieve snapshot at line {}",
                snapshot_line.as_usize()
            );
        }

        // The total output lines should include all processed lines
        // +1 for the empty line at the end of the screen buffer
        assert_eq!(state.total_output_lines(), 20 + 1);

        // But the lines currently in memory should be much fewer
        let in_memory = state.total_output_lines_in_memory();
        assert!(in_memory == 3 + 2); // screen height + scrollback
    }

    fn find_line_containing(state: &TerminalState, needle: &str) -> LineIndex {
        for line_idx in 0..state.total_output_lines_in_memory() {
            if state.line_content(InMemoryLineIndex(line_idx)).contains(needle) {
                return LineIndex(line_idx);
            }
        }
        panic!("line containing {needle:?} not found");
    }

    fn find_line_containing_after(
        state: &TerminalState,
        needle: &str,
        after: LineIndex,
    ) -> LineIndex {
        for line_idx in after.as_usize().saturating_add(1)..state.total_output_lines_in_memory() {
            if state.line_content(InMemoryLineIndex(line_idx)).contains(needle) {
                return LineIndex(line_idx);
            }
        }
        panic!("line containing {needle:?} after line {after:?} not found");
    }

    #[test]
    fn test_claude_code_tool_marker_patterns_reject_assistant_rows() {
        // Historical U+23FA glyph (older Claude Code builds).
        assert!(TerminalState::is_claude_code_tool_marker(
            "\u{23FA} Update(src/utils.rs)"
        ));
        assert!(TerminalState::is_claude_code_tool_marker(
            "\u{23FA} Bash(cargo test)"
        ));
        assert!(TerminalState::is_claude_code_tool_marker(
            "\u{23FA} Read 1 file (ctrl+o to expand)"
        ));
        assert!(TerminalState::is_claude_code_tool_marker(
            "\u{23FA} Reading 1 file\u{2026} (ctrl+o to expand)"
        ));

        assert!(!TerminalState::is_claude_code_tool_marker(
            "\u{23FA} I'll inspect the project first."
        ));
        assert!(!TerminalState::is_claude_code_tool_marker(
            "\u{23FA} Added module documentation with an example."
        ));

        // Current U+25CF glyph (Claude Code 2.1.77+).
        assert!(TerminalState::is_claude_code_tool_marker(
            "\u{25CF} Update(src/utils.rs)"
        ));
        assert!(TerminalState::is_claude_code_tool_marker(
            "\u{25CF} Bash(cargo test)"
        ));
        assert!(TerminalState::is_claude_code_tool_marker(
            "\u{25CF} Write(src/utils.rs)"
        ));
        assert!(TerminalState::is_claude_code_tool_marker(
            "\u{25CF} Agent(Create unit tests for src/utils.rs)"
        ));
        assert!(TerminalState::is_claude_code_tool_marker(
            "\u{25CF} Read 1 file (ctrl+o to expand)"
        ));
        assert!(TerminalState::is_claude_code_tool_marker(
            "\u{25CF} Searched for 1 pattern (ctrl+o to expand)"
        ));
        assert!(TerminalState::is_claude_code_tool_marker(
            "\u{25CF} Searching for 1 pattern\u{2026} (ctrl+o to expand)"
        ));

        assert!(!TerminalState::is_claude_code_tool_marker(
            "\u{25CF} I'll inspect the project first."
        ));
        assert!(!TerminalState::is_claude_code_tool_marker(
            "\u{25CF} Added module documentation with an example."
        ));
        assert!(!TerminalState::is_claude_code_tool_marker(
            "\u{25CF} Found existing public functions. Let me check the full"
        ));

        // Copilot rows (also `●` U+25CF prefix) must not be misidentified as
        // Claude Code tool markers — the disjoint label allowlist enforces
        // this even though both agents share the bullet glyph.
        assert!(!TerminalState::is_claude_code_tool_marker(
            "\u{25CF} Create test.txt +1"
        ));
        assert!(!TerminalState::is_claude_code_tool_marker(
            "\u{25CF} Edit test.txt +1 -1"
        ));
        assert!(!TerminalState::is_claude_code_tool_marker(
            "\u{25CF} git status --short (shell)"
        ));
    }

    /// Verifies hook snapshots from Claude Code anchor after the completed
    /// tool block instead of drifting to composer chrome or the next assistant
    /// narration row.
    #[test]
    fn test_unstructured_hook_snapshot_anchors_after_claude_tool_block() {
        let mut log = TestLog::new("unstructured_hook_snapshot_anchors_after_claude_tool_block");
        let mut state = TerminalState::new_with_scrollback(14, 100, 100);

        state.process_data("\u{23FA} Read 1 file (ctrl+o to expand)\r\n".as_bytes());
        state.process_data(b"\r\n");
        state.process_data("\u{23FA} Good, this is a Rust project.\r\n".as_bytes());
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000)
                .with_label("12345678-1234-1234-1234-123456789abc".to_string()),
        );
        state.process_data("\u{23FA} Bash(cargo test)\r\n".as_bytes());

        state.compute_indicator_lines();

        let tool_marker_line = find_line_containing(&state, "Read 1 file");
        let assistant_line = find_line_containing(&state, "Good, this is");
        let next_tool_line = find_line_containing(&state, "Bash(cargo test)");
        let expected_indicator_line = tool_marker_line + 1;
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, tool_marker={}, assistant={}, next_tool={}, expected={}, effective={}",
            recorded.line.as_usize(),
            tool_marker_line.as_usize(),
            assistant_line.as_usize(),
            next_tool_line.as_usize(),
            expected_indicator_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, expected_indicator_line);
        assert!(state.has_snapshot_at_line(expected_indicator_line));
        assert!(!state.has_snapshot_at_line(assistant_line));
        assert!(!state.has_snapshot_at_line(next_tool_line));
    }

    /// Claude Code can emit the hook snapshot while a tool row is still an
    /// active redraw (`Reading 1 file...`) and only later redraw the durable
    /// completed `⏺` row. The indicator should follow the completed row, not
    /// remain on startup/composer chrome from the raw hook position.
    #[test]
    fn test_unstructured_hook_snapshot_anchors_after_following_claude_tool_redraw() {
        let mut log =
            TestLog::new("unstructured_hook_snapshot_anchors_after_following_claude_tool_redraw");
        let mut state = TerminalState::new_with_scrollback(20, 120, 120);

        state.process_data(b"Claude Code v2.1.77\r\n");
        state.process_data(b"> Create a file named test.txt with content hello\r\n");
        state.process_data("\u{23FA} I'll inspect the project first.\r\n".as_bytes());
        state.process_data("  Reading 1 file\u{2026} (ctrl+o to expand)\r\n".as_bytes());
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000)
                .with_label("12345678-1234-1234-1234-123456789abc".to_string()),
        );
        state.process_data("\u{23FA} Reading 1 file\u{2026} (ctrl+o to expand)\r\n".as_bytes());
        state.process_data("  \u{23BF}  project.toml\r\n".as_bytes());
        state.process_data(b"\r\n");
        state.process_data("\u{23FA} Update(src/utils.rs)\r\n".as_bytes());

        state.compute_indicator_lines();

        let completed_read_line = find_line_containing(&state, "\u{23FA} Reading 1 file");
        let result_line = find_line_containing(&state, "project.toml");
        let next_tool_line = find_line_containing(&state, "Update(src/utils.rs)");
        let expected_indicator_line = result_line + 1;
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, completed_read={}, result={}, next_tool={}, expected={}, effective={}",
            recorded.line.as_usize(),
            completed_read_line.as_usize(),
            result_line.as_usize(),
            next_tool_line.as_usize(),
            expected_indicator_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, expected_indicator_line);
        assert!(state.has_snapshot_at_line(expected_indicator_line));
        assert!(!state.has_snapshot_at_line(completed_read_line));
        assert!(!state.has_snapshot_at_line(next_tool_line));
    }

    /// Verifies OpenCode-style tool rows place the indicator on the separator
    /// before the next tool, not on the completed tool row itself.
    #[test]
    fn test_indicator_line_snaps_before_next_opencode_tool_marker() {
        let mut log = TestLog::new("indicator_line_snaps_before_next_opencode_tool_marker");
        let mut state = TerminalState::new_with_scrollback(20, 80, 100);

        state.process_data("→ Read Cargo.toml [offset=1, limit=30]\r\n".as_bytes());
        state.process_data(b"Read completed successfully.\r\n");
        let recorded =
            state.record_snapshot(crate::AhrSnapshot::new(1000).with_label("read".to_string()));
        state.process_data(b"\r\n");
        state.process_data(b"Assistant text before next tool.\r\n");
        state.process_data(b"\r\n");
        state.process_data("✱ Grep \"fn\" in src/ · 2 matches\r\n".as_bytes());

        state.compute_indicator_lines();

        let next_tool_line = find_line_containing(&state, "Grep \"fn\"");
        let expected_indicator_line = LineIndex(next_tool_line.as_usize() - 1);
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, expected={}, effective={}",
            recorded.line.as_usize(),
            expected_indicator_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, expected_indicator_line);
        assert!(state.has_snapshot_at_line(expected_indicator_line));
        assert!(!state.has_snapshot_at_line(find_line_containing(&state, "Read Cargo.toml")));
    }

    /// Verifies OpenCode hook snapshots with generated UUID labels anchor to
    /// the completed current tool row, not the next operation's marker.
    #[test]
    fn test_indicator_line_anchors_opencode_hook_snapshot_after_current_tool_row() {
        let mut log =
            TestLog::new("indicator_line_anchors_opencode_hook_snapshot_after_current_tool_row");
        let mut state = TerminalState::new_with_scrollback(20, 80, 100);

        state.process_data(b"The project has source files.\r\n");
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000)
                .with_label("4687c2c9-66b3-4845-90ca-3f21a9028b1e".to_string()),
        );
        state.process_data("→ Read Cargo.toml [offset=1, limit=30]\r\n".as_bytes());
        state.process_data(b"\r\n");
        state.process_data(b"I will search for string helpers.\r\n");
        state.process_data("✱ Grep \"fn\" in src/ · 2 matches\r\n".as_bytes());

        state.compute_indicator_lines();

        let read_line = find_line_containing(&state, "Read Cargo.toml");
        let grep_line = find_line_containing(&state, "Grep \"fn\"");
        let expected_indicator_line = read_line + 1;
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, read={}, grep={}, expected={}, effective={}",
            recorded.line.as_usize(),
            read_line.as_usize(),
            grep_line.as_usize(),
            expected_indicator_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, expected_indicator_line);
        assert!(effective_indicator_line < grep_line);
        assert!(state.has_snapshot_at_line(expected_indicator_line));
    }

    /// Verifies OpenCode shell snapshots skip command-trace instrumentation and
    /// land on the separator after the command output.
    #[test]
    fn test_opencode_shell_indicator_skips_command_trace_noise() {
        let mut log = TestLog::new("opencode_shell_indicator_skips_command_trace_noise");
        let mut state = TerminalState::new_with_scrollback(30, 120, 100);

        state.process_data("$ cargo clippy -- -D warnings\r\n".as_bytes());
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000)
                .with_label("shim-tool-result-bash:opencode-shell-lint".to_string()),
        );
        state.process_data("[stackable-hooks] resolved close -> 0x182eed8d4\r\n".as_bytes());
        state.process_data(
            "2026-05-04T11:44:58.186985Z  INFO ah_command_trace_shim::core: Socket path configured socket_path=/tmp/cmdtrace.sock\r\n"
                .as_bytes(),
        );
        state.process_data("se\r\n".as_bytes());
        state.process_data(" with hooks (self-reported)\r\n".as_bytes());
        state.process_data("[sta\r\n".as_bytes());
        state.process_data("Checking text-processor v0.3.0\r\n".as_bytes());
        state.process_data("\r\n".as_bytes());
        state.process_data("→ Read src/lib.rs\r\n".as_bytes());

        state.compute_indicator_lines();

        let command_line = find_line_containing(&state, "$ cargo clippy");
        let output_line = find_line_containing(&state, "Checking text-processor");
        let expected_indicator_line = output_line + 1;
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, command={}, output={}, expected={}, effective={}",
            recorded.line.as_usize(),
            command_line.as_usize(),
            output_line.as_usize(),
            expected_indicator_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, expected_indicator_line);
        assert!(effective_indicator_line > command_line);
        assert!(state.has_snapshot_at_line(expected_indicator_line));
    }

    /// Verifies OpenCode TUI hook snapshots can anchor to the active spinner
    /// row when the after-tool hook fires before OpenCode redraws it as a
    /// completed row.
    #[test]
    fn test_opencode_labeled_snapshot_anchors_after_active_spinner_row() {
        let mut log = TestLog::new("opencode_labeled_snapshot_anchors_after_active_spinner_row");
        let mut state = TerminalState::new_with_scrollback(30, 120, 100);

        state.process_data(b"The project has source files.\r\n");
        state.process_data("⠏ Read Cargo.toml [offset=1, limit=30]\r\n".as_bytes());
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000)
                .with_label("shim-tool-result-read:opencode-read-config".to_string()),
        );
        state.process_data("\r\n".as_bytes());
        state.process_data(b"The project has four source files.\r\n");
        state.process_data("← Edit src/strings.rs\r\n".as_bytes());

        state.compute_indicator_lines();

        let read_line = find_line_containing(&state, "Read Cargo.toml");
        let edit_line = find_line_containing(&state, "Edit src/strings.rs");
        let expected_indicator_line = read_line + 1;
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, read={}, edit={}, expected={}, effective={}",
            recorded.line.as_usize(),
            read_line.as_usize(),
            edit_line.as_usize(),
            expected_indicator_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, expected_indicator_line);
        assert!(effective_indicator_line < edit_line);
        assert!(state.has_snapshot_at_line(expected_indicator_line));
    }

    /// Verifies OpenCode TUI ToolResult snapshots recorded during startup can
    /// still anchor to the later matching active tool row after startup/status
    /// chrome has been captured ahead of the tool frame.
    #[test]
    fn test_opencode_labeled_snapshot_searches_past_startup_status_for_active_row() {
        let mut log =
            TestLog::new("opencode_labeled_snapshot_searches_past_startup_status_for_active_row");
        let mut state = TerminalState::new_with_scrollback(160, 120, 200);

        state.process_data(b"OpenCode startup logo\r\n");
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000)
                .with_label("shim-tool-result-read:opencode-read-config".to_string()),
        );

        for row in 0..110 {
            state.process_data(format!("startup/status row {row}\r\n").as_bytes());
        }
        state.process_data("⠦ Read Cargo.toml [limit=30, offset=1]\r\n".as_bytes());
        state.process_data(
            "  ┃                                                                                                               \r\n"
                .as_bytes(),
        );
        state.process_data("  ┃  Build  GPT-4o OpenAI\r\n".as_bytes());
        state.process_data("✱ Grep \"fn\" in src/\r\n".as_bytes());

        state.compute_indicator_lines();

        let read_line = find_line_containing(&state, "Read Cargo.toml");
        let separator_line = read_line + 1;
        let build_line = find_line_containing(&state, "Build  GPT-4o");
        let grep_line = find_line_containing(&state, "Grep \"fn\"");
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, read={}, separator={}, build={}, grep={}, effective={}",
            recorded.line.as_usize(),
            read_line.as_usize(),
            separator_line.as_usize(),
            build_line.as_usize(),
            grep_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, separator_line);
        assert!(effective_indicator_line > recorded.line);
        assert!(effective_indicator_line < build_line);
        assert!(effective_indicator_line < grep_line);
        assert!(state.has_snapshot_at_line(separator_line));
    }

    /// OpenCode's regular TUI renders visual separators as blank rows inside a
    /// bordered panel. Treat those decorated empty rows as valid indicator
    /// targets instead of drifting to later chrome or status rows.
    #[test]
    fn test_opencode_labeled_snapshot_anchors_on_decorated_tui_separator() {
        let mut log = TestLog::new("opencode_labeled_snapshot_anchors_on_decorated_tui_separator");
        let mut state = TerminalState::new_with_scrollback(30, 120, 100);

        state.process_data("⠏ Read Cargo.toml [offset=1, limit=30]\r\n".as_bytes());
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000)
                .with_label("shim-tool-result-read:opencode-read-config".to_string()),
        );
        state.process_data(
            "  ┃                                                                                                               \r\n"
                .as_bytes(),
        );
        state.process_data("  ┃  Build  GPT-4o OpenAI\r\n".as_bytes());
        state.process_data("✱ Grep \"fn\" in src/\r\n".as_bytes());

        state.compute_indicator_lines();

        let read_line = find_line_containing(&state, "Read Cargo.toml");
        let separator_line = read_line + 1;
        let grep_line = find_line_containing(&state, "Grep \"fn\"");
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, read={}, separator={}, grep={}, effective={}",
            recorded.line.as_usize(),
            read_line.as_usize(),
            separator_line.as_usize(),
            grep_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, separator_line);
        assert!(effective_indicator_line < grep_line);
        assert!(state.has_snapshot_at_line(separator_line));
    }

    /// If OpenCode's TUI does not render a visible row for a fast tool, the
    /// hook label still identifies the completed operation. Anchor to the
    /// preceding OpenCode operation block instead of drifting forward to the
    /// next visible operation or status chrome.
    #[test]
    fn test_opencode_hidden_labeled_tool_prefers_preceding_marker() {
        let mut log = TestLog::new("opencode_hidden_labeled_tool_prefers_preceding_marker");
        let mut state = TerminalState::new_with_scrollback(30, 120, 100);

        state.process_data("⠏ Read Cargo.toml [offset=1, limit=30]\r\n".as_bytes());
        state.process_data(
            "  ┃                                                                                                               \r\n"
                .as_bytes(),
        );
        state.process_data("  ┃  Build  GPT-4o OpenAI\r\n".as_bytes());
        state.process_data(
            "   ⬝⬝⬝⬝■■■■  esc interrupt                                                           tab agents  ctrl+p commands"
                .as_bytes(),
        );
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000)
                .with_label("shim-tool-result-grep:opencode-grep-strings".to_string()),
        );
        state.process_data("\r\n".as_bytes());
        state.process_data("⠇ Read src/lib.rs [offset=1, limit=30]\r\n".as_bytes());

        state.compute_indicator_lines();

        let first_read_line = find_line_containing(&state, "Read Cargo.toml");
        let separator_line = first_read_line + 1;
        let second_read_line = find_line_containing(&state, "Read src/lib.rs");
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, first_read={}, separator={}, second_read={}, effective={}",
            recorded.line.as_usize(),
            first_read_line.as_usize(),
            separator_line.as_usize(),
            second_read_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, separator_line);
        assert!(effective_indicator_line < second_read_line);
        assert!(state.has_snapshot_at_line(separator_line));
    }

    /// Verifies Codex non-interactive `exec` tool rows are recognized as
    /// marker lines, so snapshots land on the separator before the next tool.
    #[test]
    fn test_indicator_line_snaps_before_next_codex_exec_marker() {
        let mut log = TestLog::new("indicator_line_snaps_before_next_codex_exec_marker");
        let mut state = TerminalState::new_with_scrollback(20, 80, 100);

        state.process_data(b"codex\r\n");
        state.process_data(b"Updated lib.rs to include the validate module.\r\n");
        state.process_data(b"Let me run clippy to verify everything compiles cleanly.\r\n");
        state.process_data(b"\r\n");
        let recorded = state
            .record_snapshot(crate::AhrSnapshot::new(1000).with_label("codex-write".to_string()));
        state.process_data(b"exec\r\n");
        state.process_data(b"/bin/zsh -lc 'cargo clippy -- -D warnings'\r\n");
        state.process_data(b" succeeded in 0ms:\r\n");

        state.compute_indicator_lines();

        let exec_line = find_line_containing(&state, "exec");
        let expected_indicator_line = LineIndex(exec_line.as_usize() - 1);
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, exec={}, expected={}, effective={}",
            recorded.line.as_usize(),
            exec_line.as_usize(),
            expected_indicator_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, expected_indicator_line);
        assert!(state.has_snapshot_at_line(expected_indicator_line));
        assert!(!state.has_snapshot_at_line(exec_line));
    }

    /// Verifies Codex collaboration tool rows (for example sub-agent dispatch)
    /// are also treated as tool markers.
    #[test]
    fn test_indicator_line_snaps_before_next_codex_collab_marker() {
        let mut log = TestLog::new("indicator_line_snaps_before_next_codex_collab_marker");
        let mut state = TerminalState::new_with_scrollback(20, 80, 100);

        state.process_data(b"codex\r\n");
        state.process_data(b"Clippy passes with no warnings.\r\n");
        state.process_data(b"\r\n");
        let recorded = state
            .record_snapshot(crate::AhrSnapshot::new(1000).with_label("codex-verify".to_string()));
        state.process_data(b"collab: SpawnAgent\r\n");
        state.process_data(b"codex\r\n");
        state.process_data(b"The sub-agent created 15 unit tests.\r\n");

        state.compute_indicator_lines();

        let collab_line = find_line_containing(&state, "collab: SpawnAgent");
        let expected_indicator_line = LineIndex(collab_line.as_usize() - 1);
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, collab={}, expected={}, effective={}",
            recorded.line.as_usize(),
            collab_line.as_usize(),
            expected_indicator_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, expected_indicator_line);
        assert!(state.has_snapshot_at_line(expected_indicator_line));
        assert!(!state.has_snapshot_at_line(collab_line));
    }

    /// Verifies regular Codex TUI history rows rendered through synchronized
    /// output are treated as tool markers. This covers the non-`codex exec`
    /// path where the UI uses rows such as `• Running ...` instead of the
    /// line-oriented `exec` marker.
    #[test]
    fn test_indicator_line_snaps_before_next_codex_tui_tool_marker() {
        let mut log = TestLog::new("indicator_line_snaps_before_next_codex_tui_tool_marker");
        let mut state = TerminalState::new_with_scrollback(8, 80, 100);

        let mut frame1 = Vec::new();
        frame1.extend_from_slice(b"\x1b[?2026h");
        frame1.extend_from_slice("\x1b[1;1H• Ran cat Cargo.toml".as_bytes());
        frame1.extend_from_slice("\x1b[2;1H  └ [package]".as_bytes());
        frame1.extend_from_slice(b"\x1b[3;1H");
        frame1.extend_from_slice(
            "\x1b[4;1H• I read the config and will update the validation module.".as_bytes(),
        );
        frame1.extend_from_slice(b"\x1b[5;1H");
        frame1.extend_from_slice("\x1b[8;1H› codex".as_bytes());
        frame1.extend_from_slice(b"\x1b[?2026l");
        state.process_data(&frame1);

        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000).with_label("codex-tui-read".to_string()),
        );

        let mut frame2 = Vec::new();
        frame2.extend_from_slice(b"\x1b[?2026h");
        frame2.extend_from_slice(
            "\x1b[1;1H• I read the config and will update the validation module.".as_bytes(),
        );
        frame2.extend_from_slice(
            "\x1b[2;1H                                                                                "
                .as_bytes(),
        );
        frame2.extend_from_slice("\x1b[3;1H• Running cargo clippy -- -D warnings".as_bytes());
        frame2.extend_from_slice(
            "\x1b[4;1H                                                                                "
                .as_bytes(),
        );
        frame2.extend_from_slice("\x1b[8;1H› codex".as_bytes());
        frame2.extend_from_slice(b"\x1b[?2026l");
        state.process_data(&frame2);

        state.compute_indicator_lines();

        let marker_line = find_line_containing(&state, "Running cargo clippy");
        let expected_indicator_line = LineIndex(marker_line.as_usize() - 1);
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, marker={}, expected={}, effective={}",
            recorded.line.as_usize(),
            marker_line.as_usize(),
            expected_indicator_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, expected_indicator_line);
        assert!(state.has_snapshot_at_line(expected_indicator_line));
        assert!(!state.has_snapshot_at_line(marker_line));
    }

    /// Verifies protocol ToolResult snapshots for the regular Codex TUI land
    /// after the completed tool block when the TUI cursor is still on static
    /// chrome before the `• Ran ...` history row.
    #[test]
    fn test_tool_result_indicator_snaps_after_codex_tui_tool_block() {
        let mut log = TestLog::new("tool_result_indicator_snaps_after_codex_tui_tool_block");
        let mut state = TerminalState::new_with_scrollback(12, 80, 100);

        state.process_data(b"  Tip: keep changes small.\r\n");
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000)
                .with_label("shim-tool-result-codex-write-test".to_string()),
        );
        state.process_data("• Ran cat > test.txt <<'EOF'\r\n".as_bytes());
        state.process_data("  │ hello\r\n".as_bytes());
        state.process_data("  └ (no output)\r\n".as_bytes());
        state.process_data(b"\r\n");
        state.process_data("• Working (0s • esc to interrupt)\r\n".as_bytes());

        state.compute_indicator_lines();

        let marker_line = find_line_containing(&state, "Ran cat > test.txt");
        let expected_indicator_line = LineIndex(marker_line.as_usize() + 3);
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, marker={}, expected={}, effective={}",
            recorded.line.as_usize(),
            marker_line.as_usize(),
            expected_indicator_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, expected_indicator_line);
        assert!(state.has_snapshot_at_line(expected_indicator_line));
        assert!(!state.has_snapshot_at_line(marker_line));
    }

    /// Verifies a Codex ToolResult snapshot recorded after a redraw still
    /// anchors after the nearest visible Codex tool block instead of snapping
    /// to the separator before a duplicated history row.
    #[test]
    fn test_tool_result_indicator_uses_codex_tui_redraw_marker_block() {
        let mut log = TestLog::new("tool_result_indicator_uses_codex_tui_redraw_marker_block");
        let mut state = TerminalState::new_with_scrollback(20, 80, 100);

        state.process_data("• Ran cat > test.txt <<'EOF'\r\n".as_bytes());
        state.process_data("  │ hello\r\n".as_bytes());
        state.process_data("  └ (no output)\r\n".as_bytes());
        state.process_data(b"\r\n");
        state.process_data(b"  Tip: keep changes small.\r\n");
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000)
                .with_label("shim-tool-result-codex-verify-file".to_string()),
        );
        state.process_data("• Ran cat > test.txt <<'EOF'\r\n".as_bytes());
        state.process_data("  │ hello\r\n".as_bytes());
        state.process_data("  └ (no output)\r\n".as_bytes());
        state.process_data(b"\r\n");

        state.compute_indicator_lines();

        let marker_line = find_line_containing(&state, "Ran cat > test.txt");
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, first_marker={}, effective={}",
            recorded.line.as_usize(),
            marker_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert!(
            effective_indicator_line.as_usize() > marker_line.as_usize(),
            "tool-result indicator should be after a visible Codex TUI tool block"
        );
        assert!(
            state
                .line_content_by_line_index(effective_indicator_line)
                .is_some_and(|content| content.trim().is_empty())
        );
        assert!(!state.has_snapshot_at_line(marker_line));
    }

    /// Verifies ToolResult-specific Codex anchoring does not treat active TUI
    /// rows as completed tool results. Active rows should still act as the next
    /// operation boundary through the generic marker placement path.
    #[test]
    fn test_tool_result_indicator_does_not_anchor_after_active_codex_tui_marker() {
        let mut log =
            TestLog::new("tool_result_indicator_does_not_anchor_after_active_codex_tui_marker");
        let mut state = TerminalState::new_with_scrollback(10, 80, 100);

        state.process_data(b"  Tip: keep changes small.\r\n");
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000)
                .with_label("shim-tool-result-codex-running-test".to_string()),
        );
        state.process_data(b"\r\n");
        state.process_data("• Running cargo test\r\n".as_bytes());

        state.compute_indicator_lines();

        let active_marker_line = find_line_containing(&state, "Running cargo test");
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, active_marker={}, effective={}",
            recorded.line.as_usize(),
            active_marker_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, recorded.line);
        assert!(!state.has_snapshot_at_line(active_marker_line));
    }

    /// Verifies protocol ToolResult snapshots for Codex TUI runs that do not
    /// retain completed tool rows still avoid static welcome-card metadata.
    #[test]
    fn test_tool_result_indicator_without_codex_completed_row_snaps_to_boundary() {
        let mut log =
            TestLog::new("tool_result_indicator_without_codex_completed_row_snaps_to_boundary");
        let mut state = TerminalState::new_with_scrollback(12, 80, 100);

        state.process_data(b"\r\n");
        state.process_data("› Use /skills to list available skills\r\n".as_bytes());
        state.process_data(b"\r\n");
        state.process_data(
            "╭──────────────────────────────────────────────────────────╮\r\n".as_bytes(),
        );
        state.process_data(
            "│ >_ OpenAI Codex (v0.125.0)                               │\r\n".as_bytes(),
        );
        state.process_data(
            "│ directory:   /tmp/workspace                              │\r\n".as_bytes(),
        );
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000)
                .with_label("shim-tool-result-function_call_output:codex-write-test".to_string()),
        );
        state.process_data(
            "│ permissions: YOLO mode                                   │\r\n".as_bytes(),
        );
        state.process_data(
            "╰──────────────────────────────────────────────────────────╯\r\n".as_bytes(),
        );
        state.process_data(b"\r\n");

        state.compute_indicator_lines();

        let separator_line = LineIndex(find_line_containing(&state, "permissions").as_usize() + 2);
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, separator={}, effective={}",
            recorded.line.as_usize(),
            separator_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, separator_line);
        assert!(state.has_snapshot_at_line(separator_line));
    }

    /// Verifies Gemini ToolResult snapshots anchor after completed Gemini TUI
    /// file-tool rows instead of staying on composer/status chrome.
    #[test]
    fn test_tool_result_indicator_snaps_after_gemini_tui_tool_block() {
        let mut log = TestLog::new("tool_result_indicator_snaps_after_gemini_tui_tool_block");
        let mut state = TerminalState::new_with_scrollback(16, 100, 100);

        state.process_data(b"  Authenticated with gemini-api-key /auth\r\n");
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000)
                .with_label("shim-tool-result-gemini-write-test".to_string()),
        );
        state.process_data("\u{2713} WriteFile Writing to test.txt\r\n".as_bytes());
        state.process_data("  \u{2502} + hello\r\n".as_bytes());
        state.process_data("  \u{2570} Created test.txt\r\n".as_bytes());
        state.process_data(b"\r\n");
        state.process_data(b"Done. Created test.txt with content hello.\r\n");

        state.compute_indicator_lines();

        let marker_line = find_line_containing(&state, "WriteFile Writing to test.txt");
        let expected_indicator_line = LineIndex(marker_line.as_usize() + 3);
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, marker={}, expected={}, effective={}",
            recorded.line.as_usize(),
            marker_line.as_usize(),
            expected_indicator_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, expected_indicator_line);
        assert!(state.has_snapshot_at_line(expected_indicator_line));
        assert!(!state.has_snapshot_at_line(marker_line));
    }

    /// Verifies Gemini ToolResult anchoring rejects active tool rows; an
    /// executing row can mark the next boundary but is not a completed block
    /// for the protocol result that just arrived.
    #[test]
    fn test_tool_result_indicator_does_not_anchor_after_active_gemini_tui_marker() {
        let mut log =
            TestLog::new("tool_result_indicator_does_not_anchor_after_active_gemini_tui_marker");
        let mut state = TerminalState::new_with_scrollback(10, 100, 100);

        state.process_data(b"  Authenticated with gemini-api-key /auth\r\n");
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000)
                .with_label("shim-tool-result-gemini-running-test".to_string()),
        );
        state.process_data(b"\r\n");
        state.process_data("\u{22B7} WriteFile Writing to test.txt\r\n".as_bytes());

        state.compute_indicator_lines();

        let active_marker_line = find_line_containing(&state, "WriteFile Writing to test.txt");
        let expected_indicator_line = LineIndex(active_marker_line.as_usize() - 1);
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, active_marker={}, expected={}, effective={}",
            recorded.line.as_usize(),
            active_marker_line.as_usize(),
            expected_indicator_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, expected_indicator_line);
        assert!(!state.has_snapshot_at_line(active_marker_line));
    }

    /// Verifies Gemini/Qwen ToolResult snapshots may anchor to a preceding
    /// durable operation row that still uses an active glyph after the tool
    /// result has arrived. This covers Gemini CLI versions that do not redraw
    /// the row to `✓` before the snapshot is recorded.
    #[test]
    fn test_tool_result_indicator_anchors_after_preceding_active_gemini_tui_marker() {
        let mut log =
            TestLog::new("tool_result_indicator_anchors_after_preceding_active_gemini_tui_marker");
        let mut state = TerminalState::new_with_scrollback(16, 120, 100);

        state.process_data(b"Gemini CLI\r\n");
        state.process_data("\u{256D}\u{2500}\u{2500}\u{256E}\r\n".as_bytes());
        state.process_data(
            "\u{2502} \u{22B6} WriteFile Writing to test.txt \u{2502}\r\n".as_bytes(),
        );
        state.process_data("\u{2502} \u{2502}\r\n".as_bytes());
        state.process_data("\u{2570}\u{2500}\u{2500}\u{256F}\r\n".as_bytes());
        state.process_data(b"\r\n");
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000)
                .with_label("shim-tool-result-write_file:gemini-write-test".to_string()),
        );
        state.process_data(b"Done. Created test.txt with content hello.\r\n");

        state.compute_indicator_lines();

        let marker_line = find_line_containing(&state, "WriteFile Writing to test.txt");
        let bottom_border_line = find_line_containing(&state, "\u{2570}\u{2500}");
        let expected_indicator_line = bottom_border_line + 1;
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, active_marker={}, bottom_border={}, expected={}, effective={}",
            recorded.line.as_usize(),
            marker_line.as_usize(),
            bottom_border_line.as_usize(),
            expected_indicator_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, expected_indicator_line);
        assert!(state.has_snapshot_at_line(expected_indicator_line));
        assert!(!state.has_snapshot_at_line(marker_line));
    }

    #[test]
    fn test_qwen_tui_completed_tool_marker_patterns() {
        assert!(TerminalState::is_completed_qwen_tui_tool_marker(
            "\u{2713} Shell Command printf hello > test.txt"
        ));
        assert!(TerminalState::is_completed_qwen_tui_tool_marker(
            "\u{2713} Shell Command: cargo test"
        ));
        assert!(
            TerminalState::completed_gemini_tui_tool_marker_matches_tool_name(
                "\u{2713} Shell Command: cargo test",
                "run_shell_command"
            )
        );
        assert!(TerminalState::is_completed_qwen_tui_tool_marker(
            "\u{2502} \u{2713}  Shell printf hello > test.txt"
        ));
        assert!(TerminalState::is_completed_qwen_tui_tool_marker(
            "\u{2502} \u{2713} WriteFile Writing to test.txt"
        ));
        assert!(TerminalState::is_completed_qwen_tui_tool_marker(
            "\u{2502} \u{2713} WriteFile"
        ));
        assert!(
            TerminalState::completed_gemini_tui_tool_marker_matches_tool_name(
                "\u{2502} \u{2713} WriteFile",
                "write_file"
            )
        );
        assert!(TerminalState::is_completed_qwen_tui_tool_marker(
            "\u{2713} Edit test.txt"
        ));

        assert!(!TerminalState::is_completed_qwen_tui_tool_marker(
            "\u{22B7} Shell Command printf hello > test.txt"
        ));
        assert!(!TerminalState::is_completed_qwen_tui_tool_marker(
            "Done. Created test.txt"
        ));
        assert!(!TerminalState::is_completed_qwen_tui_tool_marker(
            "\u{2713} Shellfish are not a tool marker"
        ));
        assert!(!TerminalState::is_completed_qwen_tui_tool_marker(
            "\u{2713} WriteFileSummary is prose"
        ));
        assert!(
            !TerminalState::completed_gemini_tui_tool_marker_matches_tool_name(
                "\u{2713} WriteFileSummary is prose",
                "write_file"
            )
        );
    }

    /// Verifies Qwen ToolResult snapshots use the same completed-tool anchoring
    /// as Gemini while accepting Qwen's compact `✓ Shell <command>` rows.
    #[test]
    fn test_tool_result_indicator_snaps_after_qwen_tui_tool_block() {
        let mut log = TestLog::new("tool_result_indicator_snaps_after_qwen_tui_tool_block");
        let mut state = TerminalState::new_with_scrollback(16, 100, 100);

        state.process_data(b"Qwen Code\r\n");
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000)
                .with_label("shim-tool-result-qwen-shell-write-test".to_string()),
        );
        state.process_data(
            "\u{2502} \u{2713}  Shell printf \"%s\\n\" \"hello\" > test.txt\r\n".as_bytes(),
        );
        state.process_data("\u{2502}    Created test.txt\r\n".as_bytes());
        state.process_data("\u{2570}\u{2500}\u{2500}\u{2500}\u{256F}\r\n".as_bytes());
        state.process_data(b"\r\n");
        state.process_data(b"Done. Created test.txt.\r\n");

        state.compute_indicator_lines();

        let marker_line = find_line_containing(&state, "Shell printf");
        let expected_indicator_line = LineIndex(marker_line.as_usize() + 3);
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, marker={}, expected={}, effective={}",
            recorded.line.as_usize(),
            marker_line.as_usize(),
            expected_indicator_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, expected_indicator_line);
        assert!(state.has_snapshot_at_line(expected_indicator_line));
        assert!(!state.has_snapshot_at_line(marker_line));
    }

    /// Verifies Qwen's adjacent boxed tool blocks use the completed block's
    /// bottom border when there is no blank separator, instead of drifting to
    /// the next tool block's top border.
    #[test]
    fn test_tool_result_indicator_snaps_to_qwen_tui_box_bottom_before_next_tool() {
        let mut log =
            TestLog::new("tool_result_indicator_snaps_to_qwen_tui_box_bottom_before_next_tool");
        let mut state = TerminalState::new_with_scrollback(24, 120, 100);

        state.process_data(b"Qwen Code\r\n");
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000)
                .with_label("shim-tool-result-qwen-write-test".to_string()),
        );
        state.process_data("\u{2502} \u{2713}  WriteFile Writing to test.txt\r\n".as_bytes());
        state.process_data("\u{2502}    1 hello\r\n".as_bytes());
        state.process_data(
            "\u{2570}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{256F}\r\n".as_bytes(),
        );
        state.process_data("\u{2726} I'll edit it next.\r\n".as_bytes());
        state.process_data(
            "\u{256D}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{256E}\r\n".as_bytes(),
        );
        state.process_data("\u{2502} \u{2713}  Edit test.txt: hello => hello\r\n".as_bytes());

        state.compute_indicator_lines();

        let marker_line = find_line_containing(&state, "WriteFile Writing to test.txt");
        let bottom_border_line = find_line_containing(&state, "\u{2570}\u{2500}");
        let next_top_border_line = find_line_containing(&state, "\u{256D}\u{2500}");
        let next_marker_line = find_line_containing(&state, "Edit test.txt");
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, marker={}, bottom={}, next_top={}, next_marker={}, effective={}",
            recorded.line.as_usize(),
            marker_line.as_usize(),
            bottom_border_line.as_usize(),
            next_top_border_line.as_usize(),
            next_marker_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, bottom_border_line);
        assert!(state.has_snapshot_at_line(bottom_border_line));
        assert!(!state.has_snapshot_at_line(marker_line));
        assert!(!state.has_snapshot_at_line(next_top_border_line));
        assert!(!state.has_snapshot_at_line(next_marker_line));
    }

    /// Verifies a Qwen ToolResult observed after the completed row but before
    /// the next boxed operation prefers the previous completed marker instead
    /// of drifting forward to the next operation.
    #[test]
    fn test_tool_result_indicator_prefers_previous_qwen_tui_tool_before_next_tool() {
        let mut log =
            TestLog::new("tool_result_indicator_prefers_previous_qwen_tui_tool_before_next_tool");
        let mut state = TerminalState::new_with_scrollback(24, 120, 100);

        state.process_data(b"Qwen Code\r\n");
        state.process_data("\u{2502} \u{2713}  WriteFile Writing to test.txt\r\n".as_bytes());
        state.process_data("\u{2502}    1 hello\r\n".as_bytes());
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000)
                .with_label("shim-tool-result-qwen-write-test".to_string()),
        );
        state.process_data(
            "\u{2570}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{256F}\r\n".as_bytes(),
        );
        state.process_data(b"\r\n");
        state.process_data(
            "\u{256D}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{256E}\r\n".as_bytes(),
        );
        state.process_data("\u{2502} \u{2713}  Edit test.txt: hello => hello\r\n".as_bytes());
        state.process_data(
            "\u{2570}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{256F}\r\n".as_bytes(),
        );

        state.compute_indicator_lines();

        let marker_line = find_line_containing(&state, "WriteFile Writing to test.txt");
        let expected_indicator_line = find_line_containing(&state, "\u{2570}\u{2500}") + 1;
        let next_top_border_line = find_line_containing(&state, "\u{256D}\u{2500}");
        let next_marker_line = find_line_containing(&state, "Edit test.txt");
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, marker={}, expected={}, next_top={}, next_marker={}, effective={}",
            recorded.line.as_usize(),
            marker_line.as_usize(),
            expected_indicator_line.as_usize(),
            next_top_border_line.as_usize(),
            next_marker_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, expected_indicator_line);
        assert!(effective_indicator_line < next_top_border_line);
        assert!(effective_indicator_line < next_marker_line);
        assert!(state.has_snapshot_at_line(expected_indicator_line));
        assert!(!state.has_snapshot_at_line(marker_line));
        assert!(!state.has_snapshot_at_line(next_top_border_line));
        assert!(!state.has_snapshot_at_line(next_marker_line));
    }

    /// Verifies Qwen ToolResult labels that include the native tool name can
    /// anchor forward to the matching completed marker when the TUI cursor is
    /// still near the previous tool block.
    #[test]
    fn test_tool_result_indicator_uses_qwen_tool_name_to_match_next_marker() {
        let mut log =
            TestLog::new("tool_result_indicator_uses_qwen_tool_name_to_match_next_marker");
        let mut state = TerminalState::new_with_scrollback(24, 120, 100);

        state.process_data(b"Qwen Code\r\n");
        state.process_data("\u{2502} \u{2713}  WriteFile Writing to test.txt\r\n".as_bytes());
        state.process_data("\u{2502}    1 hello\r\n".as_bytes());
        state.process_data(
            "\u{2570}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{256F}\r\n".as_bytes(),
        );
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000)
                .with_label("shim-tool-result-edit:qwen-edit-test".to_string()),
        );
        state.process_data(
            "\u{256D}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{256E}\r\n".as_bytes(),
        );
        state.process_data("\u{2502} \u{2713}  Edit test.txt: hello => hello\r\n".as_bytes());
        state.process_data(
            "\u{2570}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{256F}\r\n".as_bytes(),
        );

        state.compute_indicator_lines();

        let previous_marker_line = find_line_containing(&state, "WriteFile Writing to test.txt");
        let edit_marker_line = find_line_containing(&state, "Edit test.txt");
        let edit_bottom_border_line =
            find_line_containing_after(&state, "\u{2570}\u{2500}", edit_marker_line);
        let expected_indicator_line = edit_bottom_border_line + 1;
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, previous_marker={}, edit_marker={}, edit_bottom={}, expected={}, effective={}",
            recorded.line.as_usize(),
            previous_marker_line.as_usize(),
            edit_marker_line.as_usize(),
            edit_bottom_border_line.as_usize(),
            expected_indicator_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, expected_indicator_line);
        assert!(state.has_snapshot_at_line(expected_indicator_line));
        assert!(!state.has_snapshot_at_line(previous_marker_line));
        assert!(!state.has_snapshot_at_line(edit_marker_line));
    }

    /// Verifies Goose developer tool rows are recognized as marker lines by the
    /// SessionViewer placement path, including Goose's text output headers.
    #[test]
    fn test_indicator_line_snaps_before_next_goose_developer_tool_marker() {
        let mut log = TestLog::new("indicator_line_snaps_before_next_goose_developer_tool_marker");
        let mut state = TerminalState::new_with_scrollback(20, 80, 100);

        state.process_data(b"I created the first file.\r\n");
        state.process_data(b"\r\n");
        let recorded = state
            .record_snapshot(crate::AhrSnapshot::new(1000).with_label("goose-write".to_string()));
        state.process_data("─── shell | developer ──────────────────────────\r\n".as_bytes());
        state.process_data(b"command: printf '%s\\n' goose >> test.txt\r\n");
        state.process_data(b"Updated test.txt\r\n");

        state.compute_indicator_lines();

        let marker_line = find_line_containing(&state, "shell | developer");
        let expected_indicator_line = LineIndex(marker_line.as_usize() - 1);
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, marker={}, expected={}, effective={}",
            recorded.line.as_usize(),
            marker_line.as_usize(),
            expected_indicator_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, expected_indicator_line);
        assert!(state.has_snapshot_at_line(expected_indicator_line));
        assert!(!state.has_snapshot_at_line(marker_line));
    }

    /// Verifies Copilot `●` tool rows are recognized without treating
    /// ordinary Copilot assistant `●` rows as marker lines.
    #[test]
    fn test_indicator_line_snaps_before_next_copilot_tool_marker() {
        let mut log = TestLog::new("indicator_line_snaps_before_next_copilot_tool_marker");
        let mut state = TerminalState::new_with_scrollback(20, 80, 100);

        state.process_data("● Create test.txt +1\r\n".as_bytes());
        state.process_data(b"\r\n");
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000).with_label("copilot-create".to_string()),
        );
        state.process_data("● Done. Created test.txt with content hello.\r\n".as_bytes());
        state.process_data(b"\r\n");
        state.process_data("● Edit test.txt +1 -1\r\n".as_bytes());

        state.compute_indicator_lines();

        let marker_line = find_line_containing(&state, "Edit test.txt");
        let assistant_line = find_line_containing(&state, "Done. Created");
        let expected_indicator_line = LineIndex(marker_line.as_usize() - 1);
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, assistant={}, marker={}, expected={}, effective={}",
            recorded.line.as_usize(),
            assistant_line.as_usize(),
            marker_line.as_usize(),
            expected_indicator_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, expected_indicator_line);
        assert!(state.has_snapshot_at_line(expected_indicator_line));
        assert!(!state.has_snapshot_at_line(assistant_line));
        assert!(!state.has_snapshot_at_line(marker_line));
    }

    /// Verifies a Copilot terminal-marker snapshot recorded immediately after
    /// the completed marker row remains on the blank separator before the
    /// final assistant row when there is no later tool marker to snap to.
    #[test]
    fn test_indicator_line_after_final_copilot_tool_stays_before_assistant() {
        let mut log =
            TestLog::new("indicator_line_after_final_copilot_tool_stays_before_assistant");
        let mut state = TerminalState::new_with_scrollback(20, 80, 100);

        state.process_data("● Edit test.txt +1 -1\r\n".as_bytes());
        let recorded = state
            .record_snapshot(crate::AhrSnapshot::new(1000).with_label("copilot-edit".to_string()));
        state.process_data(b"\r\n");
        state.process_data("● Done. Created and updated test.txt.\r\n".as_bytes());

        state.compute_indicator_lines();

        let assistant_line = find_line_containing(&state, "Done. Created");
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, assistant={}, effective={}",
            recorded.line.as_usize(),
            assistant_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, recorded.line);
        assert!(
            state
                .line_content_by_line_index(effective_indicator_line)
                .is_some_and(|content| content.trim().is_empty())
        );
        assert!(state.has_snapshot_at_line(recorded.line));
        assert!(!state.has_snapshot_at_line(assistant_line));
    }

    /// Verifies Copilot terminal-marker snapshots stay anchored to the
    /// completed native file-tool row that triggered them, instead of drifting
    /// forward to a later tool marker across assistant narration.
    #[test]
    fn test_copilot_terminal_marker_snapshot_stays_after_completed_tool() {
        let mut log = TestLog::new("copilot_terminal_marker_snapshot_stays_after_completed_tool");
        let mut state = TerminalState::new_with_scrollback(20, 80, 100);

        state.process_data("● Create test.txt +1\r\n".as_bytes());
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000).with_label("copilot-terminal-marker-0".to_string()),
        );
        state.process_data(b"\r\n");
        state.process_data("● Created test.txt. I will update it now.\r\n".as_bytes());
        state.process_data(b"\r\n");
        state.process_data("● Edit test.txt +1 -1\r\n".as_bytes());

        state.compute_indicator_lines();

        let assistant_line = find_line_containing(&state, "I will update it now");
        let next_tool_line = find_line_containing(&state, "Edit test.txt");
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, assistant={}, next_tool={}, effective={}",
            recorded.line.as_usize(),
            assistant_line.as_usize(),
            next_tool_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, recorded.line);
        assert!(
            state
                .line_content_by_line_index(effective_indicator_line)
                .is_some_and(|content| content.trim().is_empty())
        );
        assert!(effective_indicator_line < assistant_line);
        assert!(effective_indicator_line < next_tool_line);
        assert!(state.has_snapshot_at_line(effective_indicator_line));
        assert!(!state.has_snapshot_at_line(assistant_line));
        assert!(!state.has_snapshot_at_line(next_tool_line));
    }

    /// Verifies Copilot's current two-line native file-tool rendering anchors
    /// terminal-marker snapshots to the nested action/path row that triggered
    /// the snapshot, instead of drifting across assistant narration.
    #[test]
    fn test_copilot_terminal_marker_snapshot_uses_nested_file_tool_detail_row() {
        let mut log =
            TestLog::new("copilot_terminal_marker_snapshot_uses_nested_file_tool_detail_row");
        let mut state = TerminalState::new_with_scrollback(20, 80, 100);

        state.process_data("● Edit \r\n".as_bytes());
        state.process_data("  └ Create test.txt\r\n".as_bytes());
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000).with_label("copilot-terminal-marker-0".to_string()),
        );
        state.process_data(b"\r\n");
        state.process_data("● Created test.txt. I will update it now.\r\n".as_bytes());
        state.process_data(b"\r\n");
        state.process_data("● Edit \r\n".as_bytes());
        state.process_data("  └ Edit test.txt\r\n".as_bytes());

        state.compute_indicator_lines();

        let detail_line = find_line_containing(&state, "Create test.txt");
        let assistant_line = find_line_containing(&state, "I will update it now");
        let next_detail_line = find_line_containing_after(&state, "Edit test.txt", assistant_line);
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, detail={}, assistant={}, next_detail={}, effective={}",
            recorded.line.as_usize(),
            detail_line.as_usize(),
            assistant_line.as_usize(),
            next_detail_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, detail_line + 1);
        assert!(
            state
                .line_content_by_line_index(effective_indicator_line)
                .is_some_and(|content| content.trim().is_empty())
        );
        assert!(effective_indicator_line < assistant_line);
        assert!(effective_indicator_line < next_detail_line);
        assert!(state.has_snapshot_at_line(effective_indicator_line));
        assert!(!state.has_snapshot_at_line(detail_line));
        assert!(!state.has_snapshot_at_line(assistant_line));
        assert!(!state.has_snapshot_at_line(next_detail_line));
    }

    /// Verifies ordinary Codex assistant rows are not mistaken for TUI tool
    /// markers just because the regular TUI prefixes assistant text with `•`.
    #[test]
    fn test_indicator_line_ignores_codex_tui_assistant_bullet() {
        let mut log = TestLog::new("indicator_line_ignores_codex_tui_assistant_bullet");
        let mut state = TerminalState::new_with_scrollback(20, 80, 100);

        state.process_data("• I read the config and will run clippy next.\r\n".as_bytes());
        state.process_data(b"\r\n");
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000).with_label("codex-assistant".to_string()),
        );
        state.process_data("• I will report the result after the command finishes.\r\n".as_bytes());

        state.compute_indicator_lines();

        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();
        log.record(&format!(
            "raw={}, effective={}",
            recorded.line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, recorded.line);
    }

    /// Verifies the regular Codex TUI marker allowlist covers the main tool
    /// cell families while excluding ordinary assistant bullets.
    #[test]
    fn test_codex_tui_tool_marker_labels() {
        for marker in [
            "• Ran cargo test",
            "• Explored",
            "• Edited src/lib.rs (+1 -0)",
            "• Added src/validate.rs (+20 -0)",
            "• Deleted stale.rs",
            "• Called search.find_docs({\"query\":\"ratatui\"})",
            "• Spawned Robie [explorer] (gpt-5 high)",
            "• Sent input to Robie [explorer]",
            "• Finished waiting",
            "• Updated Plan",
            "• Viewed Image",
            "• Generated Image:",
            "• Waited for background terminal",
        ] {
            assert!(TerminalState::is_tool_marker(marker), "{marker:?}");
            assert!(
                TerminalState::is_completed_codex_tui_tool_marker(marker),
                "{marker:?}"
            );
        }

        for active_marker in [
            "• Running cargo clippy",
            "• Calling search.find_docs({\"query\":\"ratatui\"})",
            "• Waiting for Robie [explorer]",
        ] {
            assert!(
                TerminalState::is_tool_marker(active_marker),
                "{active_marker:?}"
            );
            assert!(
                !TerminalState::is_completed_codex_tui_tool_marker(active_marker),
                "{active_marker:?}"
            );
        }

        for assistant_line in [
            "• I read the config and will run clippy next.",
            "• Ranunculus is not a command marker.",
        ] {
            assert!(
                !TerminalState::is_tool_marker(assistant_line),
                "{assistant_line:?}"
            );
            assert!(
                !TerminalState::is_completed_codex_tui_tool_marker(assistant_line),
                "{assistant_line:?}"
            );
        }
    }

    /// Verifies Copilot marker recognition covers native file-tool rows and
    /// shell rows while rejecting ordinary assistant output.
    #[test]
    fn test_copilot_tool_marker_patterns() {
        for marker in [
            "● Create test.txt +1",
            "● Create src/test file.txt +10",
            "● Edit src/lib.rs +2 -1",
            "● Delete stale.txt -3",
            "● git status --short (shell)",
            "  ● npm test -- --runInBand (shell)",
            "  └ Create test.txt",
            "└ Edit src/lib.rs",
            "└ Delete stale.txt",
        ] {
            assert!(TerminalState::is_tool_marker(marker), "{marker:?}");
        }

        for non_marker in [
            "● I'll create the file for you.",
            "● Done. Created test.txt with content hello.",
            "● Create test.txt",
            "● Create +1",
            "● Create test.txt +",
            "● Edit test.txt +1 and explain it",
            "prefix ● Create test.txt +1",
            "● I'll run that in the shell.",
            "└ Create",
            "└ Created test.txt.",
            "└ Read test.txt",
        ] {
            assert!(!TerminalState::is_tool_marker(non_marker), "{non_marker:?}");
        }
    }

    /// Verifies OpenCode marker recognition covers file, grep, and shell rows.
    #[test]
    fn test_opencode_tool_marker_patterns() {
        for marker in [
            "→ Read Cargo.toml [offset=1, limit=30]",
            "→ List src/",
            "→ Find src/",
            "← Write src/strings.rs",
            "← MultiEdit src/strings.rs",
            "✱ Grep \"fn\" in src/ · 2 matches",
            "✱ Glob \"*.rs\"",
            "⠏ Read Cargo.toml [offset=1, limit=30]",
            "⠼ Edit src/strings.rs",
            "⠴ Grep \"fn\" in src/",
            "⠦ Glob \"*.rs\"",
            "⠋ Task Explore failing terminal-state tests",
            "⠙ TodoWrite",
            "⠹ TodoRead",
            "⠸ WebFetch https://example.com/docs",
            "⠼ WebSearch terminal vt100 scrollback",
            "⠦ CodeSearch frame compaction",
            "⠧ LSP diagnostics",
            "⠇ Question confirm the next step",
            "$ cargo clippy -- -D warnings",
            "  $ npm test",
        ] {
            assert!(TerminalState::is_opencode_tool_marker(marker), "{marker:?}");
        }

        for non_marker in [
            "⠏ Thinking about the next step",
            "⠋ Tasked with reviewing frame compaction",
            "⠙ Today I will update the todo list",
            "⠹ Todo list needs cleanup",
            "⠸ Web fetching is useful here",
            "⠼ Search the web for docs",
            "⠼ ",
            "The total cost is $ 10.",
            "$ ",
            "prefix $ cargo test",
            "I will run $ cargo test next.",
        ] {
            assert!(
                !TerminalState::is_opencode_tool_marker(non_marker),
                "{non_marker:?}"
            );
        }
    }

    /// Verifies label-aware OpenCode matching does not let future unknown hook
    /// tool names bind to any nearby known OpenCode marker.
    #[test]
    fn test_opencode_tool_marker_matching_rejects_unknown_tool_names() {
        let mut log = TestLog::new("opencode_tool_marker_matching_rejects_unknown_tool_names");

        for marker in [
            "→ Read Cargo.toml [offset=1, limit=30]",
            "← Write src/strings.rs",
            "✱ Grep \"fn\" in src/ · 2 matches",
            "$ cargo test",
            "⠋ Task Explore failing terminal-state tests",
            "⠙ TodoWrite",
            "⠸ WebFetch https://example.com/docs",
        ] {
            log.record(&format!("checking marker={marker:?}"));
            assert!(
                !TerminalState::opencode_tool_marker_matches_tool_name(marker, "futuretool"),
                "{marker:?}"
            );
        }
    }

    /// Verifies known OpenCode tool labels only match their own marker family,
    /// not another known label that happens to share a prefix/icon shape.
    #[test]
    fn test_opencode_tool_marker_matching_rejects_mismatched_known_labels() {
        let mut log = TestLog::new("opencode_tool_marker_matching_rejects_mismatched_known_labels");

        for (marker, tool_name) in [
            ("→ Read Cargo.toml [offset=1, limit=30]", "find"),
            ("→ Find src/", "glob"),
            ("⠏ Glob \"*.rs\"", "list"),
            ("⠼ Edit src/strings.rs", "multiedit"),
            ("⠹ TodoRead", "todowrite"),
        ] {
            log.record(&format!("checking marker={marker:?} tool={tool_name:?}"));
            assert!(
                !TerminalState::opencode_tool_marker_matches_tool_name(marker, tool_name),
                "marker {marker:?} unexpectedly matched tool {tool_name:?}"
            );
        }
    }

    /// Verifies label-aware OpenCode matching still covers the known labels
    /// rendered by the TUI and the aliases used by ToolResult hook labels.
    #[test]
    fn test_opencode_tool_marker_matching_supports_known_labels() {
        let mut log = TestLog::new("opencode_tool_marker_matching_supports_known_labels");

        for (marker, tool_name) in [
            ("→ Read Cargo.toml [offset=1, limit=30]", "read"),
            ("→ Read Cargo.toml [offset=1, limit=30]", "read_file"),
            ("← Write src/strings.rs", "write"),
            ("← Edit src/strings.rs", "edit"),
            ("← MultiEdit src/strings.rs", "multiedit"),
            ("✱ Grep \"fn\" in src/ · 2 matches", "grep"),
            ("✱ Glob \"*.rs\"", "glob"),
            ("→ List src/", "listdir"),
            ("→ Ls src/", "ls"),
            ("→ Find src/", "find"),
            ("$ cargo test", "bash"),
            ("⠏ $ cargo test", "shell"),
            ("⠋ Task Explore failing terminal-state tests", "task"),
            ("⠙ TodoWrite", "todowrite"),
            ("⠹ TodoRead", "todoread"),
            ("⠸ WebFetch https://example.com/docs", "webfetch"),
            ("⠼ WebSearch terminal vt100 scrollback", "websearch"),
            ("⠦ CodeSearch frame compaction", "codesearch"),
            ("⠧ LSP diagnostics", "lsp"),
            ("⠇ Skill rust", "skill"),
            ("⠇ Question confirm the next step", "question"),
            ("⠼ ApplyPatch src/lib.rs", "apply_patch"),
            ("⠼ apply_patch src/lib.rs", "applypatch"),
            ("⠼ PlanEnter", "plan_enter"),
            ("⠼ plan_exit", "planexit"),
            ("⠼ Batch", "batch"),
        ] {
            log.record(&format!("checking marker={marker:?} tool={tool_name:?}"));
            assert!(
                TerminalState::opencode_tool_marker_matches_tool_name(marker, tool_name),
                "marker {marker:?} did not match tool {tool_name:?}"
            );
        }
    }

    /// Verifies cursor-addressed frame compaction preserves changed tool rows
    /// instead of overwriting them as ordinary spinner/status churn.
    #[test]
    fn test_frame_tool_marker_detection_includes_opencode_shell_rows() {
        let previous = vec![
            "→ Read Cargo.toml [offset=1, limit=30]".to_string(),
            "status".to_string(),
        ];
        let current = vec![
            "→ Read Cargo.toml [offset=1, limit=30]".to_string(),
            "$ cargo test".to_string(),
        ];

        assert_ne!(
            TerminalState::frame_tool_markers(&previous),
            TerminalState::frame_tool_markers(&current)
        );
        assert_eq!(
            TerminalState::frame_tool_markers(&current),
            vec![
                "→ Read Cargo.toml [offset=1, limit=30]".to_string(),
                "$ cargo test".to_string()
            ]
        );

        let assistant_spinner = vec!["⠏ Thinking about the next step".to_string()];
        assert!(
            TerminalState::frame_tool_markers(&assistant_spinner).is_empty(),
            "assistant spinner prose must not become a frame tool marker"
        );
    }

    /// Verifies frame compaction only treats marker keys as equivalent when
    /// both lines are recognized markers.
    #[test]
    fn test_frame_line_equivalence_requires_marker_keys_on_both_lines() {
        assert!(TerminalState::frame_lines_equivalent_for_compaction(
            "Frame 1 line 1",
            "Frame 1 line 1"
        ));
        assert!(!TerminalState::frame_lines_equivalent_for_compaction(
            "Frame 1 line 1",
            "Frame 2 line 1"
        ));
        assert!(TerminalState::frame_lines_equivalent_for_compaction(
            "⠙ Read Cargo.toml [limit=30]",
            "⠏ Read Cargo.toml [limit=30]"
        ));
        assert!(!TerminalState::frame_lines_equivalent_for_compaction(
            "⠙ Read Cargo.toml [limit=30]",
            "status"
        ));
    }

    /// Verifies Goose marker recognition covers generalized developer tool
    /// names without matching ordinary output that happens to mention the
    /// prefix.
    #[test]
    fn test_goose_developer_tool_marker_patterns() {
        let mut log = TestLog::new("goose_developer_tool_marker_patterns");
        for marker in [
            "developer__shell: ls -la",
            "developer__text_editor: {\"command\":\"write\"}",
            "  developer__custom_tool_2: args",
            "─── shell | developer ──────────────────────────",
            "─── text_editor | developer ───────────────────",
            "▸ shell developer",
            "  ▸ tree developer",
            "▸ write developer",
            "▸ edit developer",
            // Goose 1.50.1 drops the extension label from the header row.
            "▸ shell",
            "  ▸ tree",
            "▸ write",
            "▸ edit",
        ] {
            log.record(&format!("accepted marker: {marker:?}"));
            assert!(TerminalState::is_tool_marker(marker), "{marker:?}");
        }

        for (marker, expected_tool_name) in [
            ("▸ shell developer", "shell"),
            ("  ▸ tree developer", "tree"),
            ("▸ shell", "shell"),
            ("  ▸ tree", "tree"),
            (
                "─── text_editor | developer ───────────────────",
                "text_editor",
            ),
        ] {
            let parsed = TerminalState::goose_text_tool_header_tool_name(marker);
            log.record(&format!(
                "parsed header: {marker:?} -> {parsed:?} (expected {expected_tool_name:?})"
            ));
            assert_eq!(parsed, Some(expected_tool_name), "{marker:?}");
        }

        for non_marker in [
            "developer__",
            "developer__: missing suffix",
            "developer__shell",
            "Output mentions developer__shell: but is not a marker",
            "─── shell | browser ──────────────────────────",
            "prefix ─── shell | developer ───────────────",
            "▸ shell browser",
            "prefix ▸ shell developer",
            "▸ shell developer trailing",
            "▸ developer",
            "▸ bad/tool developer",
            // The one-token form must not swallow prose or a bad tool name.
            "prefix ▸ shell",
            "▸ bad/tool",
            "▸ ran the shell",
        ] {
            log.record(&format!("rejected marker: {non_marker:?}"));
            assert!(!TerminalState::is_tool_marker(non_marker), "{non_marker:?}");
            assert!(
                TerminalState::goose_text_tool_header_tool_name(non_marker).is_none(),
                "{non_marker:?}"
            );
        }
    }

    /// Verifies Goose snapshots recorded after a shell block settle on the
    /// operation separator before the next developer tool begins.
    #[test]
    fn test_indicator_line_keeps_goose_completed_block_before_next_tool() {
        let mut log = TestLog::new("indicator_line_keeps_goose_completed_block_before_next_tool");
        let mut state = TerminalState::new_with_scrollback(20, 100, 100);

        state.process_data("─── shell | developer ──────────────────────────\r\n".as_bytes());
        state.process_data(b"command: printf '%s\\n' hello > test.txt\r\n");
        let recorded = state
            .record_snapshot(crate::AhrSnapshot::new(1000).with_label("goose-write".to_string()));
        state.process_data(b"\r\n");
        state.process_data("─── shell | developer ──────────────────────────\r\n".as_bytes());
        state.process_data(b"command: printf '%s\\n' goose >> test.txt\r\n");

        state.compute_indicator_lines();

        let first_marker_line = find_line_containing(&state, "hello > test.txt");
        let separator_line = LineIndex(first_marker_line.as_usize() + 1);
        let next_marker_line = find_line_containing(&state, "goose >> test.txt");
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, separator={}, next_marker={}, effective={}",
            recorded.line.as_usize(),
            separator_line.as_usize(),
            next_marker_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, separator_line);
        assert!(state.has_snapshot_at_line(separator_line));
        assert!(!state.has_snapshot_at_line(next_marker_line));
    }

    /// Verifies regular Goose TUI terminal-marker labels anchor by completed
    /// block ordinal, even when the raw snapshot cursor later drifts onto a
    /// following block.
    #[test]
    fn test_goose_terminal_marker_snapshot_anchors_to_block_ordinal() {
        let mut log = TestLog::new("goose_terminal_marker_snapshot_anchors_to_block_ordinal");
        let mut state = TerminalState::new_with_scrollback(20, 100, 100);

        state.process_data("─── shell | developer ──────────────────────────\r\n".as_bytes());
        state.process_data(b"command: printf '%s\\n' hello > test.txt\r\n");
        state.process_data(b"\r\n");
        state.process_data(b"Assistant narration should not receive the indicator.\r\n");
        state.process_data(b"\r\n");
        state.process_data("─── shell | developer ──────────────────────────\r\n".as_bytes());
        state.process_data(b"command: printf '%s\\n' goose >> test.txt\r\n");
        let recorded = state.record_snapshot(
            crate::AhrSnapshot::new(1000).with_label("goose-terminal-marker-1-2000000".to_string()),
        );
        state.process_data(b"\r\n");

        state.compute_indicator_lines();

        let first_detail_line = find_line_containing(&state, "hello > test.txt");
        let first_separator_line = LineIndex(first_detail_line.as_usize() + 1);
        let assistant_line = find_line_containing(&state, "Assistant narration");
        let second_detail_line = find_line_containing(&state, "goose >> test.txt");
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, first_separator={}, assistant={}, second_detail={}, effective={}",
            recorded.line.as_usize(),
            first_separator_line.as_usize(),
            assistant_line.as_usize(),
            second_detail_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, first_separator_line);
        assert!(state.has_snapshot_at_line(first_separator_line));
        assert!(!state.has_snapshot_at_line(assistant_line));
        assert!(!state.has_snapshot_at_line(second_detail_line));
    }

    /// Verifies the final snapshot is not moved backward to the previous tool
    /// when no later tool marker exists.
    #[test]
    fn test_indicator_line_does_not_snap_to_previous_tool_marker() {
        let mut log = TestLog::new("indicator_line_does_not_snap_to_previous_tool_marker");
        let mut state = TerminalState::new_with_scrollback(20, 80, 100);

        state.process_data("← Edit src/lib.rs\r\n".as_bytes());
        state.process_data(b"Edit completed successfully.\r\n");
        let recorded =
            state.record_snapshot(crate::AhrSnapshot::new(1000).with_label("edit".to_string()));

        state.compute_indicator_lines();

        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();
        log.record(&format!(
            "raw={}, effective={}",
            recorded.line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, recorded.line);
    }

    /// Verifies a snapshot recorded before a tool row is written gets moved
    /// after the tool marker arrives on that same terminal line.
    #[test]
    fn test_indicator_line_recomputes_after_tool_marker_data_arrives() {
        let mut log = TestLog::new("indicator_line_recomputes_after_tool_marker_data_arrives");
        let mut state = TerminalState::new_with_scrollback(20, 80, 100);

        state.process_data(b"Assistant text before next tool.\r\n\r\n");
        let recorded =
            state.record_snapshot(crate::AhrSnapshot::new(1000).with_label("read".to_string()));
        state.compute_indicator_lines();
        assert_eq!(
            state.all_snapshots()[0].effective_indicator_line(),
            recorded.line
        );

        state.process_data("→ Read Cargo.toml [offset=1, limit=30]\r\n".as_bytes());
        state.compute_indicator_lines();

        let tool_line = find_line_containing(&state, "Read Cargo.toml");
        let expected_indicator_line = LineIndex(tool_line.as_usize() - 1);
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, expected={}, effective={}",
            recorded.line.as_usize(),
            expected_indicator_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, expected_indicator_line);
    }

    /// Verifies a previously snapped indicator is recomputed after later TUI
    /// output rewrites the visible transcript. This protects Codex redraws from
    /// leaving stale indicators on header rows after tool markers move.
    #[test]
    fn test_indicator_line_clears_stale_snap_after_tui_redraw() {
        let mut log = TestLog::new("indicator_line_clears_stale_snap_after_tui_redraw");
        let mut state = TerminalState::new_with_scrollback(20, 80, 100);

        state.process_data(b"codex\r\n");
        let recorded = state
            .record_snapshot(crate::AhrSnapshot::new(1000).with_label("codex-stale".to_string()));
        state.process_data(b"Clippy passes with no warnings.\r\n");
        state.process_data(b"\r\n");
        state.process_data(b"collab: SpawnAgent\r\n");

        state.snapshots[0].indicator_line = Some(LineIndex(0));
        state.indicator_lines_computed = true;

        state.process_data(b"codex\r\n");
        state.compute_indicator_lines();

        let collab_line = find_line_containing(&state, "collab: SpawnAgent");
        let expected_indicator_line = LineIndex(collab_line.as_usize() - 1);
        let effective_indicator_line = state.all_snapshots()[0].effective_indicator_line();

        log.record(&format!(
            "raw={}, stale=0, expected={}, effective={}",
            recorded.line.as_usize(),
            expected_indicator_line.as_usize(),
            effective_indicator_line.as_usize()
        ));

        assert_eq!(effective_indicator_line, expected_indicator_line);
        assert!(state.has_snapshot_at_line(expected_indicator_line));
        assert!(!state.has_snapshot_at_line(LineIndex(0)));
    }

    /// Verifies snapshot_line_index returns correct line indices for snapshots.
    #[test]
    fn test_snapshot_line_index_accessor() {
        let mut state = TerminalState::new(24, 80);

        // Add some data and record snapshots
        state.process_data(b"Line 1\n");
        state.record_snapshot(crate::AhrSnapshot::new(1000).with_label("snapshot-1".to_string()));

        state.process_data(b"Line 2\n");
        state.record_snapshot(crate::AhrSnapshot::new(2000).with_label("snapshot-2".to_string()));

        state.process_data(b"Line 3\n");
        state.record_snapshot(crate::AhrSnapshot::new(3000).with_label("snapshot-3".to_string()));

        // Test valid snapshot indices
        assert_eq!(state.snapshot_line_index(0), LineIndex(1)); // First snapshot at line 1
        assert_eq!(state.snapshot_line_index(1), LineIndex(2)); // Second snapshot at line 2
        assert_eq!(state.snapshot_line_index(2), LineIndex(3)); // Third snapshot at line 3
    }

    /// Verifies visible line absolute index calculation with scrollback overflow.
    #[test]
    fn test_visible_line_absolute_index_with_scrollback() {
        // Test that get_visible_line_absolute_index works correctly even when
        // lines have fallen out of the scrollback buffer

        // Create a terminal with small scrollback
        let mut state = TerminalState::new_with_scrollback(3, 80, 2); // 3 rows, 2 lines scrollback

        // Add initial lines to establish a baseline
        for i in 0..5 {
            state.process_data(format!("Initial line {}\r\n", i).as_bytes());
        }

        // At this point we have 5 lines written to the terminal, but since the terminal
        // always has one empty line at the end of the screen buffer, the first one should
        // already be gone (since the in-memory capacity is also 5 (screen rows + scrollback lines))
        assert!(state.line_content_by_line_index(LineIndex(0)).is_none());

        for i in 1..5 {
            let line_content = state.line_content_by_line_index(LineIndex(i));
            assert_eq!(line_content.unwrap(), format!("Initial line {}", i));
        }

        let (start_idx, end_idx) = state.get_visible_lines_absolute_indices();

        // The visible lines should correspond to the most recent lines that fit on screen
        // There is always one empty line at the end of the screen buffer, so the total lines
        // should be 6. The indices of the last 3 lines should be 3, 4, and 5.
        assert_eq!(start_idx, LineIndex(3));
        assert_eq!(end_idx, LineIndex(5));

        // Test the individual method
        assert_eq!(
            state.get_visible_line_absolute_index(ScreenLineIndex(0)),
            LineIndex(3)
        );
        assert_eq!(
            state.get_visible_line_absolute_index(ScreenLineIndex(1)),
            LineIndex(4)
        );
        assert_eq!(
            state.get_visible_line_absolute_index(ScreenLineIndex(2)),
            LineIndex(5)
        );

        // Add many more lines to force lines out of scrollback
        for i in 5..25 {
            state.process_data(format!("Additional line {}\r\n", i).as_bytes());
        }

        // Now we have 25 total lines
        // +1 for the empty line at the end of the screen buffer
        assert_eq!(state.total_output_lines(), 25 + 1);

        // Get the new visible line range
        let (start_idx, end_idx) = state.get_visible_lines_absolute_indices();

        assert_eq!(start_idx, LineIndex(23));
        assert_eq!(end_idx, LineIndex(25));

        // Test the individual method
        assert_eq!(
            state.get_visible_line_absolute_index(ScreenLineIndex(0)),
            LineIndex(23)
        );
        assert_eq!(
            state.get_visible_line_absolute_index(ScreenLineIndex(1)),
            LineIndex(24)
        );
        assert_eq!(
            state.get_visible_line_absolute_index(ScreenLineIndex(2)),
            LineIndex(25)
        );

        for i in 21..25 {
            let line_content = state.line_content_by_line_index(LineIndex(i));
            assert_eq!(line_content.unwrap(), format!("Additional line {}", i));
        }
    }

    /// Verifies line counting accounts for word-wrapped long lines.
    #[test]
    fn test_word_wrapping_line_counting() {
        let width = 16;
        // Test that line counting functions work correctly with word-wrapping
        let mut state = TerminalState::new_with_scrollback(5, width as u16, 10); // 5 rows, 20 cols, 10 scrollback

        // Create a line that is longer than the terminal width (20 chars)
        // This should wrap to multiple visual lines
        let long_line = "This is a very long line that should wrap multiple times because it exceeds the terminal width of 20 characters";
        let expected_lines = long_line.len() / width + 1;
        state.process_data(format!("{}\n", long_line).as_bytes());

        // The long line should occupy multiple visual rows due to wrapping
        // Let's check the total lines in memory - this should account for wrapping
        let total_in_memory = state.total_output_lines_in_memory();

        // The screen should have the expected number of wrapped lines plus
        // one empty line at the end of the screen buffer.
        assert!(
            total_in_memory == expected_lines + 1,
            "Should have the expected number of wrapper lines plus one empty line at the end of the screen buffer"
        );

        // The total processed lines should be 1 (we only processed one \n)
        // But there might be an empty line at the end
        let total_processed = state.total_output_lines();
        assert!(
            total_processed >= 1,
            "Should have processed at least 1 line"
        );

        // Test visible line indices
        let (start_idx, end_idx) = state.get_visible_lines_absolute_indices();
        let visible_range = end_idx.as_usize() - start_idx.as_usize() + 1;
        assert_eq!(visible_range, 5, "Should show exactly 5 visible rows");

        // Test individual visible line indices
        for i in 0..5 {
            let idx = state.get_visible_line_absolute_index(ScreenLineIndex(i));
            // All visible lines should have valid indices
            assert!(idx.as_usize() >= start_idx.as_usize());
            assert!(idx.as_usize() <= end_idx.as_usize());
        }
    }

    /// Verifies word-wrapping behavior with scrollback and scrolling.
    #[test]
    fn test_word_wrapping_with_scrollback() {
        // Test word-wrapping behavior when lines scroll out of view
        let mut state = TerminalState::new_with_scrollback(3, 15, 2); // Small terminal: 3 rows, 15 cols, 2 scrollback

        // Add several long lines that will wrap and cause scrolling
        for i in 0..8 {
            let long_line = format!(
                "Line {}: This line is intentionally long to test wrapping behavior",
                i
            );
            state.process_data(format!("{}\n", long_line).as_bytes());
        }

        // Verify basic invariants
        let total_in_memory = state.total_output_lines_in_memory();
        let total_processed = state.total_output_lines();

        // Should have processed 8 lines
        assert!(total_processed >= 8, "Should have processed 8 lines");

        // In-memory lines should be limited by scrollback + screen height
        // Due to wrapping, this might be more than 3 + 2 = 5
        assert!(
            total_in_memory >= 3,
            "Should have at least screen height in memory"
        );

        // Test visible line range
        let (start_idx, end_idx) = state.get_visible_lines_absolute_indices();
        let visible_range = end_idx.as_usize() - start_idx.as_usize() + 1;
        assert_eq!(visible_range, 3, "Should show exactly 3 visible rows");

        // The first visible line should account for fallen scrollback lines
        let screen = state.parser.screen();
        let expected_start = screen.dropped_off_scrollback_lines() + screen.used_scrollback_lines();
        assert_eq!(
            start_idx.as_usize(),
            expected_start,
            "First visible line should account for scrollback"
        );
    }

    /// Verifies snapshot positioning works correctly with word-wrapped lines.
    #[test]
    fn test_word_wrapping_snapshot_positioning() {
        // Test that snapshot positioning works correctly with word-wrapped lines
        let mut state = TerminalState::new_with_scrollback(4, 25, 5); // 4 rows, 25 cols, 5 scrollback

        // Add a long line that will wrap
        let long_line = "This is a very long first line that should wrap across multiple visual rows in the terminal";
        state.process_data(format!("{}\n", long_line).as_bytes());

        // Record a snapshot after processing the long line
        let snapshot = state.record_snapshot(
            crate::AhrSnapshot::new(1000).with_label("wrapped-line-snapshot".to_string()),
        );

        // The snapshot should be positioned correctly
        // Even though the line wraps visually, it should still be associated with the logical line
        // snapshot.line.as_usize() is usize, so it's always >= 0

        // Verify we can retrieve the snapshot
        assert!(
            state.has_snapshot_at_line(snapshot.line),
            "Should be able to find snapshot at recorded line"
        );

        // Add more content to test scrollback behavior with wrapping
        for i in 0..6 {
            let another_long_line = format!(
                "Additional wrapped line {}: This content also wraps to test scrollback",
                i
            );
            state.process_data(format!("{}\n", another_long_line).as_bytes());
        }

        // The snapshot should still be findable even after scrolling
        assert!(
            state.has_snapshot_at_line(snapshot.line),
            "Snapshot should persist through scrolling"
        );

        // Test that the snapshot line is within valid range
        let total_processed = state.total_output_lines();
        assert!(
            snapshot.line.as_usize() < total_processed,
            "Snapshot line should be within processed range"
        );
    }

    /// Verifies dropped_off_scrollback_lines API with word-wrapping.
    #[test]
    fn test_word_wrapping_dropped_lines() {
        // Test the dropped_off_scrollback_lines API with word-wrapping
        let mut state = TerminalState::new_with_scrollback(2, 10, 1); // Very small: 2 rows, 10 cols, 1 scrollback

        // Add many long lines that will definitely cause lines to drop off
        for i in 0..10 {
            let long_line = format!("Line {}: This is long enough to wrap in 10 columns", i);
            state.process_data(format!("{}\n", long_line).as_bytes());
        }

        let screen = state.parser.screen();

        // Check that some lines have been dropped
        let dropped_lines = screen.dropped_off_scrollback_lines();
        assert!(
            dropped_lines > 0,
            "Some lines should have been dropped from scrollback"
        );

        // The total output lines should equal in-memory + dropped
        let total_in_memory = state.total_output_lines_in_memory();
        let total_processed = state.total_output_lines();
        let expected_total = total_in_memory + dropped_lines;

        assert_eq!(
            total_processed, expected_total,
            "Total processed should equal in-memory + dropped"
        );

        // Test that visible lines account for dropped lines
        let (start_idx, _end_idx) = state.get_visible_lines_absolute_indices();
        assert!(
            start_idx.as_usize() >= dropped_lines,
            "Visible lines should account for dropped lines"
        );
    }

    /// Once the scrollback passes its cap, the in-memory line count stops
    /// growing while the absolute numbering keeps counting: an absolute
    /// `LineIndex` is the in-memory index plus the lines that dropped off the
    /// top. The session viewer works in the absolute numbering
    /// (issues/2026-11-03-the-session-viewer-freezes-for-good-once-its-scrollback-passes-its-cap.org).
    #[test]
    fn test_absolute_line_index_is_in_memory_index_plus_dropped_lines_past_the_cap() {
        let _log = TestLog::new("absolute_line_index_past_the_cap");
        let mut state = TerminalState::new_with_scrollback(5, 40, 10);
        for n in 1..=30 {
            state.process_data(format!("line {n}\r\n").as_bytes());
        }
        state.process_data(b"MARKER\r\n$ ");

        // 32 lines output (30 numbered, the marker, the prompt); 10 of
        // scrollback plus 5 screen rows held; the other 17 dropped.
        let in_memory = state.total_output_lines_in_memory();
        let dropped = state.parser.screen().dropped_off_scrollback_lines();
        assert_eq!(in_memory, 15, "scrollback cap plus screen rows");
        assert_eq!(dropped, 17, "lines that fell off the top");
        assert_eq!(state.total_output_lines(), in_memory + dropped);
        assert_eq!(state.first_line_index_in_memory(), LineIndex(dropped));

        // The oldest held line is absolute `dropped`, the newest is
        // absolute `in_memory + dropped - 1`; anything older is gone.
        assert_eq!(
            state.line_index_to_in_memory(LineIndex(dropped)),
            Some(InMemoryLineIndex(0))
        );
        assert_eq!(
            state.line_content_by_line_index(LineIndex(dropped)).as_deref(),
            Some("line 18")
        );
        assert_eq!(
            state.line_content_by_line_index(LineIndex(in_memory + dropped - 2)).as_deref(),
            Some("MARKER")
        );
        assert_eq!(
            state.line_content_by_line_index(LineIndex(dropped - 1)),
            None
        );
        assert_eq!(
            state.line_index_to_in_memory(LineIndex(in_memory + dropped)),
            None
        );

        // The visible screen and recorded moments use the same numbering.
        assert_eq!(
            state.get_visible_line_absolute_index(ScreenLineIndex(0)),
            LineIndex(in_memory + dropped - 5)
        );
        let moment = state.record_snapshot(crate::AhrSnapshot::new(1));
        assert_eq!(moment.line, LineIndex(in_memory + dropped - 1));

        // One more line: the count held stays put, the absolute numbering
        // advances.
        state.process_data(b"\r\nNEXT\r\n$ ");
        assert_eq!(state.total_output_lines_in_memory(), in_memory);
        assert_eq!(state.total_output_lines(), in_memory + dropped + 2);
        assert_eq!(
            state.line_content_by_line_index(LineIndex(in_memory + dropped)).as_deref(),
            Some("NEXT")
        );
    }

    /// Verifies word-wrapping handles extremely long lines and mixed content.
    #[test]
    fn test_word_wrapping_edge_cases() {
        // Test edge cases with word-wrapping
        let mut state = TerminalState::new_with_scrollback(3, 5, 2); // Very narrow terminal: 3 rows, 5 cols, 2 scrollback

        // Test with extremely long lines
        let extremely_long =
            "This line is extremely long and should wrap many times in such a narrow terminal";
        state.process_data(format!("{}\n", extremely_long).as_bytes());

        // Should still work correctly
        let total_in_memory = state.total_output_lines_in_memory();
        let total_processed = state.total_output_lines();

        assert!(total_in_memory > 0, "Should have lines in memory");
        assert!(total_processed > 0, "Should have processed lines");

        // Test with empty lines mixed with long lines
        state.process_data(b"\n"); // Empty line
        state.process_data(b"Short\n"); // Short line
        state.process_data(format!("{}\n", extremely_long).as_bytes()); // Another long line

        // Should still maintain correct counts
        let new_total_in_memory = state.total_output_lines_in_memory();
        let new_total_processed = state.total_output_lines();

        assert!(
            new_total_in_memory >= total_in_memory,
            "Total in memory should not decrease"
        );
        assert!(
            new_total_processed > total_processed,
            "Total processed should increase"
        );

        // Visible range should still be correct
        let (_start_idx, end_idx) = state.get_visible_lines_absolute_indices();
        let visible_range = end_idx.as_usize() - _start_idx.as_usize() + 1;
        assert_eq!(visible_range, 3, "Should still show exactly 3 visible rows");
    }

    // ── Frame scrollback + cursor absolute index regression ─────────────

    /// Regression test: get_visible_line_absolute_index must include frame_scrollback_plain.len()
    /// so that the cursor's LineIndex matches the displayed line indices in the session viewer.
    ///
    /// Without this fix, TUI agents (Codex, Claude Code) that produce frame scrollback had
    /// their cursor_line_index always smaller than any displayed LineIndex, so the cursor
    /// was never positioned and thus invisible.
    #[test]
    fn test_visible_line_absolute_index_includes_frame_scrollback() {
        use std::io::Write;

        let mut log = TestLog::new("visible_line_absolute_index_includes_frame_scrollback");

        // Create a small terminal (5 rows, 40 cols)
        let mut state = TerminalState::new_with_scrollback(5, 40, FRAME_TEST_SCROLLBACK);

        // --- Phase 1: no frame scrollback yet ---
        // Write some content to the first 3 rows using cursor-addressed positioning
        state.process_data(b"\x1b[1;1HFirst frame line 1");
        state.process_data(b"\x1b[2;1HFirst frame line 2");
        state.process_data(b"\x1b[3;1HFirst frame line 3");

        assert_eq!(
            state.frame_scrollback_plain.len(),
            0,
            "No frame scrollback yet (first frame hasn't been superseded)"
        );

        // Without frame scrollback, indices start at 0
        let idx0 = state.get_visible_line_absolute_index(ScreenLineIndex(0));
        assert_eq!(idx0, LineIndex(0));
        writeln!(log, "Phase 1 row 0 index: {:?}", idx0).unwrap();

        // --- Phase 2: trigger frame scrollback capture ---
        // Send a TUI frame boundary (ESC[H = cursor home) + new content.
        // This causes the existing screen to be captured into frame_scrollback
        // before the new frame overwrites it.
        state.process_data(b"\x1b[HSecond frame line 1");
        state.process_data(b"\x1b[2;1HSecond frame line 2");
        state.process_data(b"\x1b[3;1HSecond frame line 3");

        let fs_len = state.frame_scrollback_plain.len();
        writeln!(log, "Frame scrollback lines: {}", fs_len).unwrap();
        assert!(
            fs_len > 0,
            "Frame scrollback should have captured the first frame"
        );

        // Now the absolute index for screen row 0 must include the frame scrollback offset.
        // total_output_lines_in_memory = fs_len + used_scrollback(0) + screen_rows(5)
        // The screen rows start at InMemoryLineIndex(fs_len), so absolute indices
        // (which are InMemoryLineIndex + lines_fallen_out) must be fs_len + row.
        let idx0_after = state.get_visible_line_absolute_index(ScreenLineIndex(0));
        let expected = LineIndex(fs_len);
        writeln!(
            log,
            "Phase 2 row 0 index: {:?}, expected: {:?}",
            idx0_after, expected
        )
        .unwrap();
        assert_eq!(
            idx0_after, expected,
            "Visible line absolute index must include frame_scrollback_plain.len()"
        );

        // Also verify consistency with total_output_lines_in_memory:
        // last visible row should be total_output_lines_in_memory - 1
        let total_in_memory = state.total_output_lines_in_memory();
        let last_row_idx = state.get_visible_line_absolute_index(ScreenLineIndex(4));
        assert_eq!(
            last_row_idx,
            LineIndex(total_in_memory - 1),
            "Last visible row index should be total_output_lines_in_memory - 1"
        );

        // Verify get_visible_lines_absolute_indices is consistent
        let (start, end) = state.get_visible_lines_absolute_indices();
        assert_eq!(start, idx0_after);
        assert_eq!(end, last_row_idx);

        // Verify the cursor position matches a displayed line.
        // Cursor should be at the end of the last process_data call (row 2, some column).
        let (cursor_row, _cursor_col) = state.parser.screen().cursor_position();
        let cursor_abs =
            state.get_visible_line_absolute_index(ScreenLineIndex(cursor_row as usize));
        writeln!(
            log,
            "Cursor row: {}, absolute index: {:?}, first displayed: {:?}, last displayed: {:?}",
            cursor_row, cursor_abs, start, end
        )
        .unwrap();
        assert!(
            cursor_abs.as_usize() >= start.as_usize() && cursor_abs.as_usize() <= end.as_usize(),
            "Cursor absolute index must be within displayed line range"
        );

        writeln!(log, "PASS").unwrap();
    }

    /// Verifies that record_snapshot and get_visible_line_absolute_index produce
    /// consistent line indices when frame scrollback is present.
    #[test]
    fn test_record_snapshot_consistent_with_visible_line_index() {
        use std::io::Write;

        let mut log = TestLog::new("record_snapshot_consistent_with_visible_line_index");

        let mut state = TerminalState::new_with_scrollback(5, 40, FRAME_TEST_SCROLLBACK);

        // Draw initial frame
        state.process_data(b"\x1b[1;1HFrame 1 content");

        // Trigger frame boundary + new frame
        state.process_data(b"\x1b[HFrame 2 content");

        let fs_len = state.frame_scrollback_plain.len();
        writeln!(log, "Frame scrollback: {} lines", fs_len).unwrap();

        // Position cursor at row 0
        state.process_data(b"\x1b[1;1H");

        // Record a snapshot at the current cursor position
        let snapshot =
            state.record_snapshot(crate::AhrSnapshot::new(1000).with_label("test".to_string()));

        // Get the visible line absolute index for the cursor's screen row
        let (cursor_row, _) = state.parser.screen().cursor_position();
        let visible_idx =
            state.get_visible_line_absolute_index(ScreenLineIndex(cursor_row as usize));

        writeln!(
            log,
            "Snapshot line: {:?}, visible_line_index: {:?}, cursor_row: {}",
            snapshot.line, visible_idx, cursor_row
        )
        .unwrap();

        assert_eq!(
            snapshot.line, visible_idx,
            "record_snapshot line must equal get_visible_line_absolute_index for same cursor row"
        );

        writeln!(log, "PASS").unwrap();
    }

    // ── strip_alternate_screen_sequences tests ───────────────────────────

    /// No ESC byte → returned unchanged.
    #[test]
    fn test_strip_alt_screen_no_esc() {
        let data = b"Hello, world!\nLine 2\n";
        let out = strip_alternate_screen_sequences(data);
        assert_eq!(out, data);
    }

    /// Standard `ESC[?1049h` / `ESC[?1049l` are removed.
    #[test]
    fn test_strip_alt_screen_1049() {
        let data = b"\x1b[?1049hHello\x1b[?1049l";
        let out = strip_alternate_screen_sequences(data);
        assert_eq!(out, b"Hello");
    }

    /// Legacy `ESC[?47h` / `ESC[?47l` are removed.
    #[test]
    fn test_strip_alt_screen_47() {
        let data = b"\x1b[?47hContent\x1b[?47l";
        let out = strip_alternate_screen_sequences(data);
        assert_eq!(out, b"Content");
    }

    /// Variant `ESC[?1047h` / `ESC[?1047l` are removed.
    #[test]
    fn test_strip_alt_screen_1047() {
        let data = b"\x1b[?1047hContent\x1b[?1047l";
        let out = strip_alternate_screen_sequences(data);
        assert_eq!(out, b"Content");
    }

    /// Other DECSET sequences (e.g., `ESC[?25h` for cursor) pass through.
    #[test]
    fn test_strip_alt_screen_preserves_other_decset() {
        let data = b"\x1b[?25hVisible\x1b[?25l";
        let out = strip_alternate_screen_sequences(data);
        assert_eq!(out, data);
    }

    /// Mixed alternate screen and regular content.
    #[test]
    fn test_strip_alt_screen_mixed() {
        let data = b"Before\x1b[?1049h\x1b[2JMiddle\x1b[?1049lAfter";
        let out = strip_alternate_screen_sequences(data);
        assert_eq!(out, b"Before\x1b[2JMiddleAfter");
    }

    /// Verifies that stripping alternate screen enables scrollback accumulation
    /// in the vt100 parser.
    #[test]
    fn test_alt_screen_stripped_enables_scrollback() {
        let mut state = TerminalState::new_with_scrollback(5, 40, 100);

        // Simulate a TUI app entering alternate screen + writing content + exiting
        // With the filter, ESC[?1049h/l are stripped, so content goes to main screen.
        let mut data = Vec::new();
        data.extend_from_slice(b"\x1b[?1049h"); // Enter alt screen (stripped)
        for i in 0..20 {
            data.extend_from_slice(format!("Line {}\r\n", i).as_bytes());
        }
        data.extend_from_slice(b"\x1b[?1049l"); // Exit alt screen (stripped)

        state.process_data(&data);

        // Because alt screen sequences were stripped, lines should be in the main
        // screen's scrollback. total_output_lines_in_memory should be > screen height.
        let lines_in_memory = state.total_output_lines_in_memory();
        assert!(
            lines_in_memory > 5,
            "With alternate screen stripped, scrollback should accumulate. \
             Got {lines_in_memory} lines, expected > 5 (screen height)"
        );
    }

    /// The switches are reported in their place in the stream, between the
    /// data around them, and no empty data segment is produced.
    #[test]
    fn split_alternate_screen_sequences_keeps_the_switches_in_order() {
        let data = b"Before\x1b[?1049hMiddle\x1b[?25l\x1b[?47lAfter\x1b[?1047h";
        assert_eq!(
            split_alternate_screen_sequences(data),
            vec![
                AlternateScreenSegment::Data(b"Before"),
                AlternateScreenSegment::Enter,
                AlternateScreenSegment::Data(b"Middle\x1b[?25l"),
                AlternateScreenSegment::Leave,
                AlternateScreenSegment::Data(b"After"),
                AlternateScreenSegment::Enter,
            ]
        );
        assert!(split_alternate_screen_sequences(b"").is_empty());
    }

    /// The visible rows of `state`, trailing blanks trimmed.
    fn visible_rows(state: &TerminalState) -> Vec<String> {
        let screen = state.parser().screen();
        let first = screen.used_scrollback_lines();
        (0..screen.size().0 as usize)
            .map(|row| screen.row_by_global_index(first + row).trim_end().to_string())
            .collect()
    }

    /// FC4 UXFIX 7 (`specs/ah-agent-record.md` § 7.2): agy 1.4.9 draws its
    /// sign-in interstitial on the alternate screen and, once signed in,
    /// leaves it and draws its session on the main screen, clearing only from
    /// the cursor down (these bytes are the shape of its output under the
    /// recorder, abridged). Leaving the alternate screen redraws the main
    /// screen saved at the switch, so the interstitial ("You are currently
    /// not signed in") is not left above the session as if it were current,
    /// and the main screen's earlier line is back; the interstitial stays
    /// reachable in the frame scrollback. Fails if the leave is ignored, as
    /// it was when the switches were only stripped.
    #[test]
    fn leaving_the_alternate_screen_redraws_the_main_screen() {
        let mut state = TerminalState::new_with_scrollback(10, 80, 100);
        state.process_data(b"$ ai --ah-lite agy\r\n");
        state.process_data(
            b"\x1b[>q\x1b[c\x1b[?1049h\x1b[?25l\x1b[H\x1b[2J\n Welcome to the Antigravity CLI. \
              You are currently not signed in.\r\n\n Signing in...",
        );
        assert!(
            visible_rows(&state).iter().any(|row| row.contains("not signed in")),
            "the interstitial is shown while the program is on the alternate screen"
        );
        state.process_data(
            b"\r \x1b[?1049l\x1b[0 q\r\x1b[J\n  Antigravity CLI 1.4.9\r\n  user@example.com\r\n> ",
        );
        let rows = visible_rows(&state);
        assert!(
            !rows
                .iter()
                .any(|row| row.contains("not signed in") || row.contains("Signing in")),
            "the interstitial is gone after the leave: {rows:#?}"
        );
        assert_eq!(
            rows[0], "$ ai --ah-lite agy",
            "the main screen is back: {rows:#?}"
        );
        assert_eq!(rows[2], "  Antigravity CLI 1.4.9", "{rows:#?}");
        assert_eq!(rows[3], "  user@example.com", "{rows:#?}");
        assert!(
            state.parser().screen().hide_cursor(),
            "the cursor stays as the program last set it"
        );
        assert!(
            state.frame_scrollback_plain.iter().any(|line| line.contains("not signed in")),
            "the interstitial is kept in the frame scrollback: {:?}",
            state.frame_scrollback_plain
        );
    }

    /// A switch arriving in its own read, a second enter without a leave and
    /// a leave without an enter are handled as a terminal handles them: the
    /// main screen of the first enter is redrawn once, and a stray leave
    /// changes nothing.
    #[test]
    fn alternate_screen_switches_across_reads_and_unpaired_ones() {
        let mut state = TerminalState::new_with_scrollback(5, 40, 100);
        state.process_data(b"main\r\n");
        state.process_data(b"\x1b[?1049l");
        assert_eq!(
            visible_rows(&state)[0],
            "main",
            "a stray leave changes nothing"
        );
        state.process_data(b"\x1b[?1049h");
        state.process_data(b"\x1b[H\x1b[2Jfirst");
        state.process_data(b"\x1b[?1049h\x1b[H\x1b[2Jsecond");
        state.process_data(b"\x1b[?1049l");
        let rows = visible_rows(&state);
        assert_eq!(
            rows[0], "main",
            "the main screen of the first enter: {rows:#?}"
        );
        assert!(rows.iter().all(|row| !row.contains("first") && !row.contains("second")));
        state.process_data(b"\x1b[?1049l");
        assert_eq!(visible_rows(&state)[0], "main");
    }

    // ── frame scrollback tests (cursor-addressed TUI) ──────────────────

    /// Cursor-addressed TUI apps that use ESC[H (cursor to home) for full-screen redraws
    /// should have their screen content captured into virtual scrollback before each redraw.
    #[test]
    fn test_frame_scrollback_captures_tui_redraws() {
        let _log = TestLog::new("frame_scrollback_captures_tui_redraws");

        // 5-row screen, 40 cols
        let mut state = TerminalState::new_with_scrollback(5, 40, 100);

        // Simulate first frame: cursor to home + write 2 lines of content
        // This writes to rows 0-1, rows 2-4 are blank
        state.process_data(b"\x1b[HFrame 1 line 1\r\nFrame 1 line 2\r\n");

        // Before the second frame: only screen height (5), no frame scrollback
        assert_eq!(
            state.total_output_lines_in_memory(),
            5,
            "Before second frame, only screen height lines should exist"
        );

        // Simulate second frame: captures frame 1 before overwriting
        // Frame 1 has 2 content rows (trailing blanks trimmed)
        state.process_data(b"\x1b[HFrame 2 line 1\r\nFrame 2 line 2\r\n");

        // 2 trimmed scrollback lines + 5 screen lines = 7
        assert_eq!(
            state.total_output_lines_in_memory(),
            7,
            "After second frame: trimmed frame scrollback (2) + screen (5)"
        );

        // First 2 lines are frame 1's content (from frame_scrollback)
        let line0 = state.line_content(InMemoryLineIndex(0));
        assert!(
            line0.contains("Frame 1 line 1"),
            "First scrollback line should be from frame 1, got: '{}'",
            line0
        );
        let line1 = state.line_content(InMemoryLineIndex(1));
        assert!(
            line1.contains("Frame 1 line 2"),
            "Second scrollback line should be from frame 1, got: '{}'",
            line1
        );

        // Line 2 onwards is the current screen (frame 2)
        let line2 = state.line_content(InMemoryLineIndex(2));
        assert!(
            line2.contains("Frame 2 line 1"),
            "First screen line should be from frame 2, got: '{}'",
            line2
        );

        // Simulate third frame
        state.process_data(b"\x1b[HFrame 3 line 1\r\nFrame 3 line 2\r\n");

        // 2 + 2 trimmed scrollback lines + 5 screen lines = 9
        assert_eq!(state.total_output_lines_in_memory(), 9);

        // Line 2 should now be frame 2 (in scrollback)
        let line2 = state.line_content(InMemoryLineIndex(2));
        assert!(
            line2.contains("Frame 2 line 1"),
            "Second frame scrollback should be frame 2, got: '{}'",
            line2
        );

        // Line 4 onwards is frame 3 (current screen)
        let line4 = state.line_content(InMemoryLineIndex(4));
        assert!(
            line4.contains("Frame 3 line 1"),
            "Current screen should be frame 3, got: '{}'",
            line4
        );
    }

    /// Duplicate frames should be deduplicated to save memory.
    /// The first capture always succeeds (no previous frame to compare against).
    /// Subsequent identical frames are suppressed.
    #[test]
    fn test_frame_scrollback_deduplicates_identical_frames() {
        let _log = TestLog::new("frame_scrollback_deduplicates_identical_frames");

        let mut state = TerminalState::new_with_scrollback(3, 40, 100);

        // 3-row screen, content uses 2 rows (trimmed from 3)

        // First frame: screen goes from blank to content (no capture — screen was blank)
        state.process_data(b"\x1b[HSame content\r\nLine 2\r\n");
        assert_eq!(state.total_output_lines_in_memory(), 3);

        // Second frame with SAME content: first capture (no previous frame to dedup)
        // Trimmed capture = 2 rows (rows 0-1 have content, row 2 is blank)
        state.process_data(b"\x1b[HSame content\r\nLine 2\r\n");
        assert_eq!(
            state.total_output_lines_in_memory(),
            5,
            "First capture: 2 trimmed scrollback + 3 screen"
        );

        // Third frame with SAME content: dedup kicks in
        state.process_data(b"\x1b[HSame content\r\nLine 2\r\n");
        assert_eq!(
            state.total_output_lines_in_memory(),
            5,
            "Third identical frame should be deduplicated"
        );

        // Fourth frame with DIFFERENT content: at capture time screen is still "Same content"
        // (identical to last capture), so dedup fires
        state.process_data(b"\x1b[HDifferent content\r\nLine 2 changed\r\n");
        assert_eq!(
            state.total_output_lines_in_memory(),
            5,
            "Screen was still same content at capture time — dedup applies"
        );

        // Fifth frame: screen now has "Different content", differs from last capture
        state.process_data(b"\x1b[HFifth frame\r\n");
        assert_eq!(
            state.total_output_lines_in_memory(),
            7,
            "Changed screen captured: 2 + 2 trimmed scrollback + 3 screen"
        );
    }

    /// Regression: heavily overlapping frames (typical for chat TUIs that auto-scroll)
    /// should be compacted so that scrolling up does not "cycle" through duplicated
    /// full-screen captures.
    #[test]
    fn test_frame_scrollback_compacts_shift_overlaps() {
        let mut log = TestLog::new("frame_scrollback_compacts_shift_overlaps");

        // Use a small screen with all rows populated (no trailing blank trimming).
        let rows = 4;
        let cols = 40;
        let mut state = TerminalState::new_with_scrollback(rows, cols, FRAME_TEST_SCROLLBACK);

        // Frame i shows four consecutive "chat lines". Each subsequent frame shifts up by 1
        // and introduces one new line at the bottom (suffix(prev) == prefix(curr)).
        let frame = |l1: &str, l2: &str, l3: &str, l4: &str| -> Vec<u8> {
            let mut out = Vec::new();
            out.extend_from_slice(b"\x1b[?2026h");
            out.extend_from_slice(format!("\x1b[1;1H{}", l1).as_bytes());
            out.extend_from_slice(format!("\x1b[2;1H{}", l2).as_bytes());
            out.extend_from_slice(format!("\x1b[3;1H{}", l3).as_bytes());
            out.extend_from_slice(format!("\x1b[4;1H{}", l4).as_bytes());
            out.extend_from_slice(b"\x1b[?2026l");
            out
        };

        // Keep each line the same length to avoid leftovers on the terminal rows.
        let f1 = frame(
            "L001 ..........",
            "L002 ..........",
            "L003 ..........",
            "L004 ..........",
        );
        let f2 = frame(
            "L002 ..........",
            "L003 ..........",
            "L004 ..........",
            "L005 ..........",
        );
        let f3 = frame(
            "L003 ..........",
            "L004 ..........",
            "L005 ..........",
            "L006 ..........",
        );
        let f4 = frame(
            "L004 ..........",
            "L005 ..........",
            "L006 ..........",
            "L007 ..........",
        );

        state.process_data(&f1);
        state.process_data(&f2); // captures f1
        state.process_data(&f3); // captures f2 (should compact to only append L005)
        state.process_data(&f4); // captures f3 (should compact to only append L006)

        log.record(&format!(
            "frame_scrollback_plain_len={}",
            state.frame_scrollback_plain.len()
        ));
        log.record(&format!(
            "frame_scrollback_plain={:?}",
            state.frame_scrollback_plain
        ));

        // Expected: initial 4 lines + 2 incremental new lines from overlapping captures.
        assert_eq!(
            state.frame_scrollback_plain.len(),
            6,
            "Expected compacted scrollback: L001..L006 (6 lines)"
        );

        let expected = [
            "L001 ..........",
            "L002 ..........",
            "L003 ..........",
            "L004 ..........",
            "L005 ..........",
            "L006 ..........",
        ];
        for (idx, exp) in expected.iter().enumerate() {
            assert_eq!(
                state.frame_scrollback_plain[idx], *exp,
                "Unexpected scrollback content at idx {idx}"
            );
        }
    }

    /// Regression: in-place updates (spinner, counters, streaming edits) should update the
    /// latest captured frame instead of appending near-duplicate full screens.
    #[test]
    fn test_frame_scrollback_compacts_in_place_updates() {
        let mut log = TestLog::new("frame_scrollback_compacts_in_place_updates");

        let rows = 10;
        let cols = 40;
        let mut state = TerminalState::new_with_scrollback(rows, cols, FRAME_TEST_SCROLLBACK);

        let frame = |last_line: &str| -> Vec<u8> {
            let mut out = Vec::new();
            out.extend_from_slice(b"\x1b[?2026h");
            for r in 1..=9 {
                out.extend_from_slice(format!("\x1b[{};1HL{:02} ..........", r, r).as_bytes());
            }
            out.extend_from_slice(format!("\x1b[10;1H{}", last_line).as_bytes());
            out.extend_from_slice(b"\x1b[?2026l");
            out
        };

        let f1 = frame("L10 v1 ..........");
        let f2 = frame("L10 v2 .........."); // same 9/10 lines; in-place update expected
        let f3 = frame("L10 v2 .........."); // boundary to force capture of f2

        state.process_data(&f1);
        state.process_data(&f2); // captures f1 (first capture always appends)
        let len_after_first_capture = state.frame_scrollback_plain.len();
        log.record(&format!(
            "len_after_first_capture={}",
            len_after_first_capture
        ));
        assert_eq!(
            len_after_first_capture, 10,
            "First capture should append full frame (10 lines)"
        );

        state.process_data(&f3); // captures f2; should overwrite, not append
        let len_after_in_place = state.frame_scrollback_plain.len();
        log.record(&format!("len_after_in_place={}", len_after_in_place));
        assert_eq!(
            len_after_in_place, 10,
            "In-place update should not increase scrollback length"
        );

        // Verify scrollback reflects the updated last line.
        let last = state.frame_scrollback_plain[9].clone();
        log.record(&format!("captured_last_line={:?}", last));
        assert_eq!(last, "L10 v2 ..........");
    }

    /// Tool row changes inside cursor-addressed TUI frames should be preserved
    /// as history, while spinner glyph changes for the same OpenCode tool row
    /// remain ordinary in-place updates.
    #[test]
    fn test_frame_scrollback_preserves_changed_opencode_active_tool_rows() {
        let mut log = TestLog::new("frame_scrollback_preserves_changed_opencode_active_tool_rows");

        let rows = 6;
        let cols = 80;
        let mut state = TerminalState::new_with_scrollback(rows, cols, FRAME_TEST_SCROLLBACK);

        let frame = |tool_line: &str| -> Vec<u8> {
            let mut out = Vec::new();
            out.extend_from_slice(b"\x1b[?2026h");
            out.extend_from_slice(b"\x1b[1;1HOpenCode session");
            out.extend_from_slice(b"\x1b[2;1HAssistant text");
            out.extend_from_slice(format!("\x1b[3;1H{}", tool_line).as_bytes());
            out.extend_from_slice(b"\x1b[4;1H");
            out.extend_from_slice(b"\x1b[5;1H  Build  GPT-4o OpenAI");
            out.extend_from_slice(b"\x1b[6;1Hstatus");
            out.extend_from_slice(b"\x1b[?2026l");
            out
        };

        let f1 = frame("⠙ Read Cargo.toml [limit=30]");
        let f2 = frame("⠏ Read Cargo.toml [limit=30]");
        let f3 = frame("⠙ Grep \"fn\" in src/");
        let f4 = frame("⠏ Grep \"fn\" in src/");

        state.process_data(&f1);
        state.process_data(&f2); // captures f1
        assert_eq!(state.frame_scrollback_plain.len(), 6);

        state.process_data(&f3); // captures f2; same semantic marker, so compact in place
        let len_after_spinner_tick = state.frame_scrollback_plain.len();
        log.record(&format!("len_after_spinner_tick={len_after_spinner_tick}"));
        assert_eq!(len_after_spinner_tick, 6);

        state.process_data(&f4); // captures f3; semantic marker changed Read -> Grep
        let len_after_tool_change = state.frame_scrollback_plain.len();
        log.record(&format!("len_after_tool_change={len_after_tool_change}"));
        assert_eq!(len_after_tool_change, 12);
        assert!(state.frame_scrollback_plain.iter().any(|line| line.contains("Read Cargo.toml")));
        assert!(state.frame_scrollback_plain.iter().any(|line| line.contains("Grep \"fn\"")));
    }

    /// Blank screens should not be captured into scrollback.
    #[test]
    fn test_frame_scrollback_skips_blank_screens() {
        let _log = TestLog::new("frame_scrollback_skips_blank_screens");

        let mut state = TerminalState::new_with_scrollback(3, 40, 100);

        // First cursor-to-home on a blank screen — should not capture anything
        state.process_data(b"\x1b[HFirst content\r\n");
        assert_eq!(
            state.total_output_lines_in_memory(),
            3,
            "First frame should not produce scrollback"
        );
    }

    /// Frame scrollback should not trigger for apps that produce natural scrollback
    /// (e.g., shell sessions that scroll content past the bottom of the screen).
    #[test]
    fn test_frame_scrollback_disabled_for_natural_scrollback() {
        let _log = TestLog::new("frame_scrollback_disabled_for_natural_scrollback");

        let mut state = TerminalState::new_with_scrollback(3, 40, 100);

        // Fill screen and produce natural scrollback
        for i in 0..10 {
            state.process_data(format!("Line {}\r\n", i).as_bytes());
        }

        let scrollback_before = state.total_output_lines_in_memory();
        assert!(
            scrollback_before > 3,
            "Should have natural scrollback from shell-like output"
        );

        // Now do a cursor-to-home — should NOT trigger frame capture because
        // the parser already has natural scrollback (used_scrollback_lines > 0)
        state.process_data(b"\x1b[HOverwrite\r\n");

        // frame_scrollback_plain should still be empty
        assert_eq!(
            state.frame_scrollback_plain.len(),
            0,
            "Frame scrollback should not be used when natural scrollback exists"
        );
    }

    /// Formatted content should be preserved in frame scrollback for rendering with colors.
    #[test]
    fn test_frame_scrollback_preserves_ansi_formatting() {
        let _log = TestLog::new("frame_scrollback_preserves_ansi_formatting");

        let mut state = TerminalState::new_with_scrollback(3, 40, 100);

        // First frame with ANSI colors
        state.process_data(b"\x1b[H\x1b[31mRed text\x1b[0m\r\nPlain text\r\n");

        // Second frame triggers capture
        state.process_data(b"\x1b[HNew frame\r\n");

        // The formatted scrollback should contain ANSI codes
        let formatted = state.line_content_formatted(InMemoryLineIndex(0));
        assert!(
            !formatted.is_empty(),
            "Formatted scrollback should not be empty"
        );

        // The plain text version should not contain ANSI codes
        let plain = state.line_content(InMemoryLineIndex(0));
        assert!(
            plain.contains("Red text"),
            "Plain scrollback should contain the text, got: '{}'",
            plain
        );
    }

    /// The formatted line the session viewer renders from carries the agent's
    /// dim (SGR 2) and its end, both for a line on the screen and for one kept
    /// in frame scrollback
    /// (issues/2026-11-03-the-session-viewer-drops-the-dim-attribute-so-claude-codes-suggestions-look-typed.org).
    #[test]
    fn test_formatted_line_keeps_dim() {
        let _log = TestLog::new("formatted_line_keeps_dim");

        let mut state = TerminalState::new_with_scrollback(3, 40, 100);
        state.process_data(b"\x1b[H> \x1b[2mTry \"refactor\"\x1b[0m typed\r\n");

        let has_dim_then_reset = |formatted: &[u8]| {
            let s = String::from_utf8_lossy(formatted);
            let dim = s.find("\x1b[2mTry");
            // vt100 ends attributes with a bare `ESC[m` (SGR 0) or SGR 22.
            let reset = s.find("typed").map(|typed| &s[..typed]).and_then(|head| {
                ["\x1b[m", "\x1b[0m", "\x1b[22m"].iter().filter_map(|sgr| head.rfind(sgr)).max()
            });
            matches!((dim, reset), (Some(d), Some(r)) if r > d)
        };

        let on_screen = state.line_content_by_line_index_formatted(LineIndex(0)).unwrap();
        assert!(
            has_dim_then_reset(&on_screen),
            "screen line: {:?}",
            String::from_utf8_lossy(&on_screen).replace('\x1b', "^[")
        );

        // A new frame moves the line into frame scrollback.
        state.process_data(b"\x1b[HNew frame\r\n");
        let scrolled = state.line_content_formatted(InMemoryLineIndex(0));
        assert!(
            has_dim_then_reset(&scrolled),
            "frame scrollback line: {:?}",
            String::from_utf8_lossy(&scrolled).replace('\x1b', "^[")
        );
    }

    /// `contains_tui_frame_boundary` should detect ESC[H, ESC[1;1H, and ESC[?2026h.
    #[test]
    fn test_contains_tui_frame_boundary() {
        // Cursor-to-home variants
        assert!(contains_tui_frame_boundary(b"\x1b[HContent"));
        assert!(contains_tui_frame_boundary(b"\x1b[1;1HContent"));
        assert!(contains_tui_frame_boundary(b"prefix\x1b[Hsuffix"));
        // Synchronized output (used by Ink/Codex)
        assert!(contains_tui_frame_boundary(
            b"\x1b[?2026hContent\x1b[?2026l"
        ));
        assert!(contains_tui_frame_boundary(b"prefix\x1b[?2026hsuffix"));
        // Negative cases
        assert!(!contains_tui_frame_boundary(b"No escape sequences"));
        assert!(!contains_tui_frame_boundary(b"\x1b[2;1H")); // Not cursor-to-home
        assert!(!contains_tui_frame_boundary(b"\x1b[1;2H")); // Column 2, not home
        assert!(!contains_tui_frame_boundary(b"\x1b[?2026l")); // End sync, not start
    }

    /// Simulates Codex CLI's exact output pattern: synchronized output (`ESC[?2026h` /
    /// `ESC[?2026l`) with per-row cursor positioning (NOT cursor-to-home). Verifies that
    /// frame scrollback accumulates correctly for this pattern.
    #[test]
    fn test_frame_scrollback_with_codex_sync_output() {
        let mut log = TestLog::new("frame_scrollback_with_codex_sync_output");

        // Simulate a 10-row, 40-col terminal (like a small agent pane)
        let mut state = TerminalState::new_with_scrollback(10, 40, 100);

        // First render: Codex draws initial content using sync output + cursor positioning
        // (NOT ESC[H — Codex uses ESC[row;colH for specific rows)
        let mut frame1 = Vec::new();
        frame1.extend_from_slice(b"\x1b[?2026h"); // Begin sync
        frame1.extend_from_slice(b"\x1b[1;1HWelcome to Codex CLI");
        frame1.extend_from_slice(b"\x1b[2;1H> What would you like to do?");
        frame1.extend_from_slice(b"\x1b[3;1H");
        frame1.extend_from_slice(b"\x1b[4;1HResponse: Hello!");
        frame1.extend_from_slice(b"\x1b[10;1H[status bar]");
        frame1.extend_from_slice(b"\x1b[?2026l"); // End sync
        state.process_data(&frame1);

        // After first frame: no scrollback yet (screen was blank before)
        assert_eq!(
            state.total_output_lines_in_memory(),
            10,
            "First frame: only screen height"
        );

        // Second render: Codex updates with new content
        let mut frame2 = Vec::new();
        frame2.extend_from_slice(b"\x1b[?2026h"); // Begin sync
        frame2.extend_from_slice(b"\x1b[1;1HWelcome to Codex CLI");
        frame2.extend_from_slice(b"\x1b[2;1H> What would you like to do?");
        frame2.extend_from_slice(b"\x1b[3;1H");
        frame2.extend_from_slice(b"\x1b[4;1HResponse: Updated content!");
        frame2.extend_from_slice(b"\x1b[5;1HMore details here...");
        frame2.extend_from_slice(b"\x1b[10;1H[status bar v2]");
        frame2.extend_from_slice(b"\x1b[?2026l"); // End sync
        state.process_data(&frame2);

        // After second frame: first frame's content captured in scrollback
        // Frame 1 had content on rows 0-3 and row 9 (status bar) → trimmed to 10 rows
        // (row 9 = "[status bar]" is last non-blank)
        let total = state.total_output_lines_in_memory();
        assert!(
            total > 10,
            "After second frame, should have scrollback. Got {} lines",
            total
        );

        // First scrollback line should be from frame 1
        let line0 = state.line_content(InMemoryLineIndex(0));
        assert!(
            line0.contains("Welcome to Codex CLI"),
            "First scrollback line should be frame 1 content, got: '{}'",
            line0
        );

        // Third render: status bar only update (rows 1-9 unchanged, only row 10)
        let mut frame3 = Vec::new();
        frame3.extend_from_slice(b"\x1b[?2026h");
        frame3.extend_from_slice(b"\x1b[10;1H[status bar v3]");
        frame3.extend_from_slice(b"\x1b[?2026l");
        state.process_data(&frame3);

        // At this point, scrollback has grown because frame 2 was captured before frame 3
        // overwrote it.
        let total_after_status = state.total_output_lines_in_memory();
        log.record(&format!("total_after_status={}", total_after_status));

        // Fourth render: completely new content
        let mut frame4 = Vec::new();
        frame4.extend_from_slice(b"\x1b[?2026h");
        frame4.extend_from_slice(b"\x1b[1;1HNew conversation started");
        frame4.extend_from_slice(b"\x1b[2;1H> Different prompt");
        frame4.extend_from_slice(b"\x1b[3;1H");
        frame4.extend_from_slice(b"\x1b[4;1HDifferent response");
        frame4.extend_from_slice(b"\x1b[10;1H[status bar v4]");
        frame4.extend_from_slice(b"\x1b[?2026l");
        state.process_data(&frame4);

        let total_after_new_screen = state.total_output_lines_in_memory();
        log.record(&format!(
            "total_after_new_screen={}",
            total_after_new_screen
        ));

        // Frame 4 triggers a capture of frame 3. Since frame 3 is almost identical to
        // frame 2 (status bar-only update), we compact it as an in-place update rather
        // than appending a near-duplicate full frame. So total lines should stay stable.
        assert!(
            total_after_new_screen == total_after_status,
            "Status bar-only update should not inflate scrollback. Got {} (was {})",
            total_after_new_screen,
            total_after_status
        );

        // Fifth render: any redraw will now capture frame 4 into scrollback.
        let mut frame5 = Vec::new();
        frame5.extend_from_slice(b"\x1b[?2026h");
        frame5.extend_from_slice(b"\x1b[10;1H[status bar v5]");
        frame5.extend_from_slice(b"\x1b[?2026l");
        state.process_data(&frame5);

        let total_after_capture_new = state.total_output_lines_in_memory();
        log.record(&format!(
            "total_after_capture_new={}",
            total_after_capture_new
        ));
        assert!(
            total_after_capture_new > total_after_new_screen,
            "New conversation frame should be preserved in scrollback after it is superseded. Got {} (was {})",
            total_after_capture_new,
            total_after_new_screen
        );

        let has_new_convo = state
            .frame_scrollback_plain
            .iter()
            .any(|l| l.contains("New conversation started"));
        assert!(
            has_new_convo,
            "Expected to find 'New conversation started' in virtual scrollback"
        );

        // Verify we can read content from deep in scrollback (frame 1)
        let first_line = state.line_content(InMemoryLineIndex(0));
        assert!(
            first_line.contains("Welcome") || first_line.contains("Codex"),
            "Should be able to read frame 1 from scrollback, got: '{}'",
            first_line
        );
    }

    /// Without the strip filter, alternate screen content does NOT accumulate scrollback.
    /// This test verifies the problem that the filter solves.
    #[test]
    fn test_alt_screen_unfiltered_has_no_scrollback() {
        let mut state = TerminalState::new_with_scrollback(5, 40, 100);

        // Feed raw data with alternate screen sequences (bypass process_data to
        // skip the filter).
        let mut data = Vec::new();
        data.extend_from_slice(b"\x1b[?1049h"); // Enter alt screen
        for i in 0..20 {
            data.extend_from_slice(format!("Line {}\r\n", i).as_bytes());
        }
        data.extend_from_slice(b"\x1b[?1049l"); // Exit alt screen

        // Feed directly to parser, bypassing the strip filter
        state.parser.process(&data);

        // On the alternate screen, scrollback is NOT accumulated.
        // After exiting alt screen, we're back on the main screen which is empty.
        let lines_in_memory = state.total_output_lines_in_memory();
        assert_eq!(
            lines_in_memory, 5,
            "Without filter, alt screen content should not accumulate scrollback. \
             Expected exactly screen height (5), got {lines_in_memory}"
        );
    }

    /// The mouse modes a program enables are reported by `term_features()`: the
    /// tracking modes and SGR encoding from the vt100 parser (which never passed
    /// them to the callback, so these flags used to stay `false`), and the
    /// URXVT (`?1015`) and SGR-pixel (`?1016`) encodings, which the parser does
    /// not know, from the callback. The live recorder mirrors them
    /// (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ8).
    #[test]
    fn term_features_report_mouse_tracking_modes_and_encodings() {
        let _log = TestLog::new("mouse_modes");
        let mut state = TerminalState::new(24, 80);
        let f = state.term_features();
        assert!(!f.mouse_1000 && !f.mouse_1002 && !f.mouse_1003 && !f.sgr_mouse_1006);
        assert!(!f.urxvt_mouse_1015 && !f.sgr_pixel_mouse_1016);

        state.process_data(b"\x1b[?1000h\x1b[?1006h");
        let f = state.term_features();
        assert!(f.mouse_1000 && f.sgr_mouse_1006, "{f:?}");

        state.process_data(b"\x1b[?1002h");
        let f = state.term_features();
        assert!(
            f.mouse_1002 && !f.mouse_1000,
            "a later mode replaces the earlier one: {f:?}"
        );

        state.process_data(b"\x1b[?1015h\x1b[?1016h");
        let f = state.term_features();
        assert!(f.urxvt_mouse_1015 && f.sgr_pixel_mouse_1016, "{f:?}");

        state.process_data(b"\x1b[?1002l\x1b[?1006l\x1b[?1015l\x1b[?1016l");
        let f = state.term_features();
        assert!(!f.mouse_1002 && !f.sgr_mouse_1006, "{f:?}");
        assert!(!f.urxvt_mouse_1015 && !f.sgr_pixel_mouse_1016, "{f:?}");
    }

    /// `?1005` (UTF-8) and `?1006` (SGR) are tracked as independent flags,
    /// unlike the vt100 parser's single current encoding: enabling 1005 after
    /// 1006 keeps 1006, resetting one leaves the other, compound parameter
    /// lists count, and a sequence split across two chunks of PTY data is
    /// still seen (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ8: SGR wins when
    /// several are on, which needs both flags).
    #[test]
    fn term_features_track_utf8_and_sgr_mouse_encodings_independently() {
        let _log = TestLog::new("mouse_encodings_independent");
        let mut state = TerminalState::new(24, 80);
        state.process_data(b"\x1b[?1000h\x1b[?1006h\x1b[?1005h");
        let f = state.term_features();
        assert!(f.sgr_mouse_1006 && f.utf8_mouse_1005, "{f:?}");

        state.process_data(b"\x1b[?1006l");
        let f = state.term_features();
        assert!(!f.sgr_mouse_1006 && f.utf8_mouse_1005, "{f:?}");

        state.process_data(b"\x1b[?1005;1006");
        state.process_data(b"l\x1b[?10");
        let f = state.term_features();
        assert!(!f.sgr_mouse_1006 && !f.utf8_mouse_1005, "{f:?}");
        state.process_data(b"06h");
        let f = state.term_features();
        assert!(f.sgr_mouse_1006 && !f.utf8_mouse_1005, "{f:?}");

        // Other DEC modes and other CSI sequences change neither.
        state.process_data(b"\x1b[?25l\x1b[1006h\x1b[?2004h");
        let f = state.term_features();
        assert!(f.sgr_mouse_1006 && !f.utf8_mouse_1005, "{f:?}");
    }

    /// Regression: `term_features().app_cursor_1` must reflect the DECCKM state from the
    /// vt100 parser's built-in tracking (screen.application_cursor()), not from
    /// unhandled_csi callbacks. The parser handles `CSI ? 1 h/l` natively.
    ///
    /// This is critical for key forwarding: when bash enables application cursor mode
    /// via smkx (`ESC[?1h`), arrow keys must be sent as `ESC O A` (not `ESC [ A`)
    /// for readline to recognize them as history navigation.
    #[test]
    fn term_features_reads_decckm_from_parser() {
        let _log = TestLog::new("decckm_parser");

        let mut state = TerminalState::new(24, 80);

        // Initially, application cursor should be off
        assert!(
            !state.term_features().app_cursor_1,
            "DECCKM should be off initially"
        );

        // Simulate bash's smkx: ESC[?1h ESC= (enable DECCKM + numpad app mode)
        state.process_data(b"\x1b[?1h\x1b=");

        // Now application cursor should be on
        assert!(
            state.term_features().app_cursor_1,
            "DECCKM should be on after ESC[?1h"
        );

        // Simulate rmkx: ESC[?1l ESC> (disable DECCKM + numpad normal mode)
        state.process_data(b"\x1b[?1l\x1b>");

        // Now application cursor should be off again
        assert!(
            !state.term_features().app_cursor_1,
            "DECCKM should be off after ESC[?1l"
        );
    }

    /// The program's cursor (`specs/ah-agent-record.md` §6.0.6): its position,
    /// DECTCEM visibility and DECSCUSR shape, which the vt100 parser does not
    /// model and the callbacks track. An undefined shape is ignored and a soft
    /// reset (DECSTR) restores the default.
    #[test]
    fn program_cursor_tracks_position_visibility_and_shape() {
        let _log = TestLog::new("program_cursor");
        let mut state = TerminalState::new(24, 80);
        assert_eq!(
            state.program_cursor(),
            ProgramCursor {
                row: 0,
                col: 0,
                visible: true,
                shape: 0
            }
        );

        state.process_data(b"\x1b[11;5H\x1b[4 q");
        assert_eq!(
            state.program_cursor(),
            ProgramCursor {
                row: 10,
                col: 4,
                visible: true,
                shape: 4
            }
        );

        state.process_data(b"ab\x1b[?25l\x1b[9 q");
        let cursor = state.program_cursor();
        assert_eq!((cursor.row, cursor.col, cursor.visible), (10, 6, false));
        assert_eq!(
            cursor.shape, 4,
            "an undefined DECSCUSR parameter is ignored"
        );

        state.process_data(b"\x1b[?25h\x1b[ q");
        let cursor = state.program_cursor();
        assert!(cursor.visible);
        assert_eq!(
            cursor.shape, 0,
            "DECSCUSR without a parameter is the default"
        );

        state.process_data(b"\x1b[2 q\x1b[!p");
        assert_eq!(state.program_cursor().shape, 0, "DECSTR resets the shape");
    }

    // -----------------------------------------------------------------------
    // C1-C6: Frame scrollback compaction edge case regression tests
    // -----------------------------------------------------------------------

    /// C1: Frames with only 1 content line each. Verify compaction works correctly
    /// when the overlap threshold is at its minimum (min_len=1).
    #[test]
    fn frame_scrollback_single_line_frames() {
        let mut log = TestLog::new("frame_scrollback_single_line_frames");

        // 3-row screen, but each frame only writes 1 row of content (rows 1-2 blank).
        let mut state = TerminalState::new_with_scrollback(3, 40, FRAME_TEST_SCROLLBACK);

        // Frame 1: single content line on row 1.
        state.process_data(b"\x1b[HSingle line A");

        // Frame 2: different single content line → captures frame 1.
        state.process_data(b"\x1b[HSingle line B");

        log.record(&format!(
            "after frame 2: scrollback_len={}, total={}",
            state.frame_scrollback_plain.len(),
            state.total_output_lines_in_memory()
        ));
        // First capture should have 1 trimmed line from frame 1.
        assert_eq!(
            state.frame_scrollback_plain.len(),
            1,
            "First capture: 1 trimmed line from frame 1"
        );
        assert!(
            state.frame_scrollback_plain[0].contains("Single line A"),
            "Scrollback should contain frame 1 content, got: '{}'",
            state.frame_scrollback_plain[0]
        );

        // Frame 3: another different single line → captures frame 2.
        state.process_data(b"\x1b[HSingle line C");
        log.record(&format!(
            "after frame 3: scrollback_len={}",
            state.frame_scrollback_plain.len()
        ));
        // With single-line frames, each new frame should add to scrollback
        // (no overlap possible with different content).
        assert!(
            state.frame_scrollback_plain.len() >= 2,
            "Should have accumulated scrollback from multiple single-line frames"
        );
    }

    /// C2: First frame all blank → second has content → verify blank frame is
    /// skipped and content frame is captured correctly.
    #[test]
    fn frame_scrollback_empty_first_frame_then_content() {
        let _log = TestLog::new("frame_scrollback_empty_first_frame_then_content");

        let mut state = TerminalState::new_with_scrollback(5, 40, FRAME_TEST_SCROLLBACK);

        // First "frame": cursor-home on blank screen → should not capture (blank).
        state.process_data(b"\x1b[H");
        assert_eq!(
            state.frame_scrollback_plain.len(),
            0,
            "Blank screen should not be captured"
        );

        // Second "frame": still blank screen, cursor-home again.
        state.process_data(b"\x1b[H");
        assert_eq!(
            state.frame_scrollback_plain.len(),
            0,
            "Still blank — no capture"
        );

        // Third frame: now write actual content.
        state.process_data(b"\x1b[HReal content line 1\r\nReal content line 2");

        // Fourth frame: triggers capture of the content frame.
        state.process_data(b"\x1b[HNew frame content");

        // Should have captured 2 trimmed lines from the content frame.
        assert!(
            state.frame_scrollback_plain.len() >= 2,
            "Content frame should be captured, got {} lines",
            state.frame_scrollback_plain.len()
        );
        assert!(
            state.frame_scrollback_plain.iter().any(|l| l.contains("Real content line 1")),
            "Scrollback should contain 'Real content line 1', got: {:?}",
            state.frame_scrollback_plain
        );
    }

    /// C3: 500 frames with incrementally shifting content. Verify compaction keeps
    /// line count bounded (not 500 × height). The shift-overlap compaction should
    /// detect the suffix/prefix pattern and only append new lines.
    #[test]
    fn frame_scrollback_stress_500_frames() {
        let mut log = TestLog::new("frame_scrollback_stress_500_frames");

        let rows: u16 = 4;
        let cols: u16 = 30;
        let mut state = TerminalState::new_with_scrollback(rows, cols, FRAME_TEST_SCROLLBACK);

        // Each frame shows 4 consecutive lines shifting up by 1.
        // Frame i shows lines [i, i+1, i+2, i+3].
        // suffix(frame_i) overlaps prefix(frame_{i+1}) by 3 lines.
        let num_frames: usize = 500;
        for i in 0..num_frames {
            let mut frame = Vec::new();
            frame.extend_from_slice(b"\x1b[?2026h");
            for r in 0..rows {
                let line_num = i + r as usize;
                let label = format!("L{:04}", line_num);
                // Pad to fixed width to avoid leftover chars on terminal row.
                let padded = format!("{:<width$}", label, width = cols as usize);
                frame.extend_from_slice(format!("\x1b[{};1H{}", r + 1, padded).as_bytes());
            }
            frame.extend_from_slice(b"\x1b[?2026l");
            state.process_data(&frame);
        }

        let scrollback_len = state.frame_scrollback_plain.len();
        let total = state.total_output_lines_in_memory();
        log.record(&format!(
            "scrollback_len={}, total={}, naive_max={}",
            scrollback_len,
            total,
            num_frames * rows as usize
        ));

        // Without compaction: 500 frames × 4 rows = 2000 lines.
        // With shift-overlap compaction: ~503 lines (initial 4 + 499 incremental).
        // Allow generous bounds but verify it's well below the naive maximum.
        let naive_max = num_frames * rows as usize;
        assert!(
            scrollback_len < naive_max / 2,
            "Compaction should keep scrollback well below naive maximum. \
             Got {} lines (naive max={})",
            scrollback_len,
            naive_max
        );
    }

    /// C4: Streaming text: each frame adds characters to the last line (in-place
    /// update pattern). Verify scrollback length stays constant after initial capture.
    ///
    /// Uses 10-row frames (9 fixed header + 1 streaming) to ensure same_pos_ratio
    /// is 9/10=0.90, which exceeds the 0.85 threshold for in-place compaction.
    #[test]
    fn frame_scrollback_in_place_update_streaming() {
        let mut log = TestLog::new("frame_scrollback_in_place_update_streaming");

        let rows: u16 = 10;
        let cols: u16 = 60;
        let mut state = TerminalState::new_with_scrollback(rows, cols, FRAME_TEST_SCROLLBACK);

        // Build a frame with 9 fixed header rows and one streaming row at the bottom.
        // same_pos_ratio = 9/10 = 0.90 >= 0.85 threshold.
        let make_frame = |streaming_text: &str| -> Vec<u8> {
            let mut out = Vec::new();
            out.extend_from_slice(b"\x1b[?2026h");
            for r in 1..=9 {
                let line = format!("Header row {:02}", r);
                let padded = format!("{:<width$}", line, width = cols as usize);
                out.extend_from_slice(format!("\x1b[{};1H{}", r, padded).as_bytes());
            }
            let padded = format!("{:<width$}", streaming_text, width = cols as usize);
            out.extend_from_slice(format!("\x1b[10;1H{}", padded).as_bytes());
            out.extend_from_slice(b"\x1b[?2026l");
            out
        };

        // First frame: streaming line starts with "S: H"
        state.process_data(&make_frame("S: H"));

        // Second frame: streaming line grows → captures frame 1.
        state.process_data(&make_frame("S: He"));
        let len_after_first_capture = state.frame_scrollback_plain.len();
        log.record(&format!(
            "len_after_first_capture={}",
            len_after_first_capture
        ));
        assert_eq!(
            len_after_first_capture, 10,
            "First capture should append full frame (10 lines)"
        );

        // Subsequent frames: streaming line keeps growing. Each should trigger
        // in-place update (same 9 header lines, only last line differs).
        for suffix in &["Hel", "Hell", "Hello", "Hello!", "Hello! W", "Hello! Wo"] {
            state.process_data(&make_frame(&format!("S: {}", suffix)));
        }

        let len_after_streaming = state.frame_scrollback_plain.len();
        log.record(&format!("len_after_streaming={}", len_after_streaming));
        assert_eq!(
            len_after_streaming, len_after_first_capture,
            "In-place updates should not inflate scrollback"
        );

        // Verify the last line reflects the latest streaming content.
        let last_line = &state.frame_scrollback_plain[len_after_streaming - 1];
        log.record(&format!("last_scrollback_line={:?}", last_line));
        assert!(
            last_line.contains("S: Hello! W"),
            "Last scrollback line should reflect latest in-place update, got: '{}'",
            last_line
        );
    }

    /// C5: Line-oriented agent (no frame boundaries) → `frame_scrollback_line_count() == 0`.
    #[test]
    fn frame_scrollback_line_count_zero_for_line_oriented() {
        let _log = TestLog::new("frame_scrollback_line_count_zero_for_line_oriented");

        let mut state = TerminalState::new_with_scrollback(10, 80, 1000);

        // Simulate a shell-like agent that outputs lines without cursor addressing.
        for i in 0..50 {
            state.process_data(format!("Line {}\r\n", i).as_bytes());
        }

        assert_eq!(
            state.frame_scrollback_line_count(),
            0,
            "Line-oriented output should produce no frame scrollback"
        );
        // But natural scrollback should exist.
        assert!(
            state.total_output_lines_in_memory() > 10,
            "Natural scrollback should accumulate"
        );
    }

    /// C6: TUI agent with frame boundaries → `frame_scrollback_line_count() > 0`.
    #[test]
    fn frame_scrollback_line_count_nonzero_after_capture() {
        let _log = TestLog::new("frame_scrollback_line_count_nonzero_after_capture");

        let mut state = TerminalState::new_with_scrollback(5, 40, FRAME_TEST_SCROLLBACK);

        // First frame: write content.
        state.process_data(b"\x1b[HTUI content row 1\r\nTUI content row 2");

        // Second frame: triggers capture of frame 1.
        state.process_data(b"\x1b[HNew TUI frame");

        assert!(
            state.frame_scrollback_line_count() > 0,
            "TUI agent with frame boundaries should have frame scrollback"
        );
        assert!(
            state.frame_scrollback_line_count() <= 5,
            "Frame scrollback should be trimmed to non-blank rows"
        );
    }

    // -----------------------------------------------------------------------
    // RC1 + RC2 regression tests: multi-boundary splitting & chrome-aware compaction
    // -----------------------------------------------------------------------

    /// RC1 regression: when multiple synchronized output frames arrive in a single
    /// `process_data` call (common with large PTY reads), every intermediate frame
    /// must be captured to scrollback. Previously, only one capture happened per call.
    #[test]
    fn test_multiple_frame_boundaries_in_single_process_data() {
        let mut log = TestLog::new("multiple_frame_boundaries_sync");

        let rows: u16 = 4;
        let cols: u16 = 40;
        let mut state = TerminalState::new_with_scrollback(rows, cols, FRAME_TEST_SCROLLBACK);

        // Build 10 sync-output frames in a single byte buffer.
        // Each frame writes 4 rows using ESC[?2026h / ESC[?2026l.
        let mut big_chunk = Vec::new();
        for i in 0..10u32 {
            big_chunk.extend_from_slice(b"\x1b[?2026h");
            for r in 1..=rows {
                let label = format!("F{:02}R{}", i, r);
                let padded = format!("{:<width$}", label, width = cols as usize);
                big_chunk.extend_from_slice(format!("\x1b[{};1H{}", r, padded).as_bytes());
            }
            big_chunk.extend_from_slice(b"\x1b[?2026l");
        }

        log.record(&format!("chunk_size={}", big_chunk.len()));

        // Process the entire multi-frame chunk in one call.
        state.process_data(&big_chunk);

        let scrollback_len = state.frame_scrollback_plain.len();
        log.record(&format!("scrollback_len={}", scrollback_len));
        log.record(&format!("scrollback={:?}", state.frame_scrollback_plain));

        // Frames 0-8 should be captured (frame 9 is on the current screen).
        // Each frame has 4 rows, but shift-overlap compaction applies from frame 1 onwards
        // (suffix of frame i-1 overlaps prefix of frame i by 3 lines).
        // Expected: 4 (initial) + 9 * 1 (one new row per shift) = 13 lines.
        // But the first capture (frame 0) happens only after frame 1's boundary is seen,
        // and frames 0..8 are captured. That's 9 captures total.
        //
        // Be somewhat lenient: the key invariant is that ALL intermediate frame content
        // is present in scrollback. Check that frames 0 through 8 have at least their
        // unique row present.
        for i in 0..9u32 {
            let marker = format!("F{:02}R1", i);
            let found = state.frame_scrollback_plain.iter().any(|l| l.contains(&marker));
            assert!(
                found,
                "Frame {} (marker '{}') should appear in scrollback. \
                 scrollback_len={}, content={:?}",
                i, marker, scrollback_len, state.frame_scrollback_plain
            );
        }

        // Frame 9 should be on the current screen (not in scrollback).
        let screen_line = state.line_content(InMemoryLineIndex(scrollback_len));
        assert!(
            screen_line.contains("F09R1"),
            "Frame 9 should be on the current screen, got: '{}'",
            screen_line
        );
    }

    /// RC1 regression: same as above but using ESC[H (cursor-to-home) boundaries
    /// instead of synchronized output, matching the Claude Code pattern.
    #[test]
    fn test_multiple_esc_h_boundaries_in_single_process_data() {
        let mut log = TestLog::new("multiple_esc_h_boundaries");

        let rows: u16 = 3;
        let cols: u16 = 30;
        let mut state = TerminalState::new_with_scrollback(rows, cols, FRAME_TEST_SCROLLBACK);

        // Build 5 ESC[H frames in one chunk.
        let mut big_chunk = Vec::new();
        for i in 0..5u32 {
            big_chunk.extend_from_slice(b"\x1b[H");
            for r in 1..=rows {
                let label = format!("E{:02}R{}", i, r);
                let padded = format!("{:<width$}", label, width = cols as usize);
                big_chunk.extend_from_slice(format!("\x1b[{};1H{}", r, padded).as_bytes());
            }
        }

        state.process_data(&big_chunk);

        let scrollback_len = state.frame_scrollback_plain.len();
        log.record(&format!("scrollback_len={}", scrollback_len));
        log.record(&format!("scrollback={:?}", state.frame_scrollback_plain));

        // Frames 0-3 should be captured; frame 4 is on the current screen.
        for i in 0..4u32 {
            let marker = format!("E{:02}R1", i);
            let found = state.frame_scrollback_plain.iter().any(|l| l.contains(&marker));
            assert!(
                found,
                "Frame {} (marker '{}') should appear in scrollback. content={:?}",
                i, marker, state.frame_scrollback_plain
            );
        }
    }

    /// RC2 regression: Codex-style frames with fixed chrome (separator, prompt, shortcuts,
    /// status) at the bottom. The chrome-aware compaction should strip identical trailing
    /// chrome and compact the content portion via shift-overlap.
    #[test]
    fn test_frame_scrollback_compacts_with_codex_chrome() {
        let mut log = TestLog::new("frame_scrollback_compacts_codex_chrome");

        // 8-row screen: 5 content rows + 3 chrome rows (separator, prompt, shortcuts)
        let rows: u16 = 8;
        let cols: u16 = 40;
        let mut state = TerminalState::new_with_scrollback(rows, cols, FRAME_TEST_SCROLLBACK);

        // Chrome lines that appear at the bottom of every Codex frame.
        let chrome = [
            "────────────────────────────────────────",
            "> Enter a prompt                        ",
            "Ctrl+C to exit                          ",
        ];

        // Build frames where content scrolls up by 1 line and chrome stays fixed.
        // Frame i shows content lines [i, i+1, i+2, i+3, i+4] + 3 chrome rows.
        let make_frame = |start: usize| -> Vec<u8> {
            let mut out = Vec::new();
            out.extend_from_slice(b"\x1b[?2026h");
            for r in 0..5usize {
                let label = format!("C{:04}", start + r);
                let padded = format!("{:<width$}", label, width = cols as usize);
                out.extend_from_slice(format!("\x1b[{};1H{}", r + 1, padded).as_bytes());
            }
            for (ci, chrome_line) in chrome.iter().enumerate() {
                out.extend_from_slice(format!("\x1b[{};1H{}", 6 + ci, chrome_line).as_bytes());
            }
            out.extend_from_slice(b"\x1b[?2026l");
            out
        };

        // Process 6 frames: content shifts up by 1 each time.
        for i in 0..6usize {
            state.process_data(&make_frame(i));
        }

        let scrollback_len = state.frame_scrollback_plain.len();
        log.record(&format!("scrollback_len={}", scrollback_len));
        log.record(&format!("scrollback={:?}", state.frame_scrollback_plain));

        // Without chrome-aware compaction, each of the 5 captures would append all 8 rows
        // (8 initial + 4 * 8 = 40 lines). With compaction, content should be compacted
        // and chrome should be stripped.

        // Naive maximum: 5 captures × 8 rows = 40 lines
        let naive_max = 5 * 8;
        assert!(
            scrollback_len < naive_max,
            "Chrome-aware compaction should reduce scrollback below naive max. \
             Got {} (naive max={})",
            scrollback_len,
            naive_max
        );

        // Verify all content lines from frames 0-4 (captured frames) are present.
        // The last frame (frame 5) is on the current screen.
        for content_num in 0..9usize {
            // Content lines C0000 through C0008 should be in scrollback
            // (frame 0 has C0000-C0004, frame 1 adds C0005, ..., frame 4 adds C0008)
            let marker = format!("C{:04}", content_num);
            let found = state.frame_scrollback_plain.iter().any(|l| l.contains(&marker));
            assert!(
                found,
                "Content line '{}' should appear in scrollback. content={:?}",
                marker, state.frame_scrollback_plain
            );
        }

        // Chrome lines should NOT be duplicated in scrollback (they live on the current
        // screen). At most the initial capture includes them.
        let separator_count =
            state.frame_scrollback_plain.iter().filter(|l| l.starts_with("────")).count();
        assert!(
            separator_count <= 1,
            "Chrome separator should appear at most once in scrollback (from initial capture), \
             found {} times",
            separator_count
        );
    }

    /// Unit test for `find_frame_boundary_positions`.
    #[test]
    fn test_find_frame_boundary_positions() {
        let _log = TestLog::new("find_frame_boundary_positions");

        // No boundaries
        assert!(find_frame_boundary_positions(b"Hello world").is_empty());

        // Single ESC[H
        let data = b"\x1b[HContent";
        let pos = find_frame_boundary_positions(data);
        assert_eq!(pos, vec![0], "ESC[H at position 0");

        // ESC[H in the middle
        let data = b"prefix\x1b[Hsuffix";
        let pos = find_frame_boundary_positions(data);
        assert_eq!(pos, vec![6], "ESC[H at position 6");

        // ESC[1;1H
        let data = b"\x1b[1;1HContent";
        let pos = find_frame_boundary_positions(data);
        assert_eq!(pos, vec![0], "ESC[1;1H at position 0");

        // ESC[?2026h
        let data = b"\x1b[?2026hContent\x1b[?2026l";
        let pos = find_frame_boundary_positions(data);
        assert_eq!(
            pos,
            vec![0],
            "ESC[?2026h at position 0 (ESC[?2026l is not a boundary)"
        );

        // Multiple boundaries of different types
        let data = b"\x1b[HFirst\x1b[?2026hSecond\x1b[1;1HThird";
        let pos = find_frame_boundary_positions(data);
        assert_eq!(pos.len(), 3, "Should find 3 boundaries");
        assert_eq!(pos[0], 0); // ESC[H
        assert_eq!(pos[1], 8); // ESC[?2026h (after "First" = 5 chars + ESC[H = 3)
        assert_eq!(pos[2], 22); // ESC[1;1H (after "Second" = 6 + ESC[?2026h = 8)

        // Two ESC[?2026h in sequence (simulating batched sync output)
        let data = b"\x1b[?2026hFrame1\x1b[?2026l\x1b[?2026hFrame2\x1b[?2026l";
        let pos = find_frame_boundary_positions(data);
        assert_eq!(pos.len(), 2, "Should find 2 sync output boundaries");

        // No false positives: ESC[?2026l (end sync) is NOT a boundary
        let data = b"\x1b[?2026l";
        assert!(find_frame_boundary_positions(data).is_empty());

        // No false positives: ESC[2;1H (not cursor-to-home) is NOT a boundary
        assert!(find_frame_boundary_positions(b"\x1b[2;1H").is_empty());
    }

    /// Unit test for `common_trailing_lines`.
    #[test]
    fn test_common_trailing_lines() {
        let _log = TestLog::new("common_trailing_lines");

        // No common trailing lines
        let prev = vec!["a".to_string(), "b".to_string()];
        let curr = vec!["c".to_string(), "d".to_string()];
        assert_eq!(common_trailing_lines(&prev, &curr), 0);

        // All lines identical
        let prev = vec!["a".to_string(), "b".to_string()];
        let curr = vec!["a".to_string(), "b".to_string()];
        assert_eq!(common_trailing_lines(&prev, &curr), 2);

        // Last 2 lines identical (chrome pattern)
        let prev = vec![
            "content1".to_string(),
            "chrome1".to_string(),
            "chrome2".to_string(),
        ];
        let curr = vec![
            "content2".to_string(),
            "chrome1".to_string(),
            "chrome2".to_string(),
        ];
        assert_eq!(common_trailing_lines(&prev, &curr), 2);

        // Different lengths: only trailing lines of the shorter can match
        let prev = vec!["x".to_string(), "a".to_string(), "b".to_string()];
        let curr = vec!["a".to_string(), "b".to_string()];
        assert_eq!(common_trailing_lines(&prev, &curr), 2);

        // Single trailing line match
        let prev = vec!["foo".to_string(), "bar".to_string()];
        let curr = vec!["baz".to_string(), "bar".to_string()];
        assert_eq!(common_trailing_lines(&prev, &curr), 1);

        // Empty slices
        let empty: Vec<String> = vec![];
        assert_eq!(common_trailing_lines(&empty, &empty), 0);
        assert_eq!(common_trailing_lines(&empty, &["a".to_string()]), 0);
    }

    /// End-to-end regression: simulate 100 Codex frames (numbers 1-100) with chrome,
    /// batched into large chunks. All 100 numbers must appear in scrollback or on the
    /// current screen. This exercises both RC1 (multi-boundary splitting) and RC2
    /// (chrome-aware compaction).
    #[test]
    fn test_codex_numbers_1_to_100_all_preserved() {
        let mut log = TestLog::new("codex_numbers_1_to_100");

        // Simulate a 10-row terminal: 5 content rows + 5 chrome rows
        let rows: u16 = 10;
        let cols: u16 = 50;
        let mut state = TerminalState::new_with_scrollback(rows, cols, FRAME_TEST_SCROLLBACK);

        let chrome_lines = [
            "──────────────────────────────────────────────────",
            "› codex                                           ",
            "──────────────────────────────────────────────────",
            "Esc to interrupt  • for shortcuts                 ",
            "[tokens: 1234 | cost: $0.01]                      ",
        ];

        // Generate 100 frames. Each frame shows the last 5 numbers as content.
        // Frame i shows numbers [max(1, i-3), ..., i] in the content area.
        let make_frame = |num: usize| -> Vec<u8> {
            let mut out = Vec::new();
            out.extend_from_slice(b"\x1b[?2026h");
            let start = if num >= 5 { num - 4 } else { 1 };
            for r in 0..5usize {
                let content_num = start + r;
                let label = if content_num <= num {
                    format!("Number: {}", content_num)
                } else {
                    String::new()
                };
                let padded = format!("{:<width$}", label, width = cols as usize);
                out.extend_from_slice(format!("\x1b[{};1H{}", r + 1, padded).as_bytes());
            }
            for (ci, chrome_line) in chrome_lines.iter().enumerate() {
                out.extend_from_slice(format!("\x1b[{};1H{}", 6 + ci, chrome_line).as_bytes());
            }
            out.extend_from_slice(b"\x1b[?2026l");
            out
        };

        // Batch frames into ~6KB chunks to simulate realistic PTY reads.
        let mut chunk = Vec::new();
        for num in 1..=100usize {
            let frame = make_frame(num);
            chunk.extend_from_slice(&frame);
            // Flush when chunk exceeds 6KB or at end.
            if chunk.len() > 6000 || num == 100 {
                state.process_data(&chunk);
                chunk.clear();
            }
        }

        let scrollback_len = state.frame_scrollback_plain.len();
        let total = state.total_output_lines_in_memory();
        log.record(&format!(
            "scrollback_len={}, total={}",
            scrollback_len, total
        ));

        // Collect all text from scrollback + current screen.
        let mut all_text = String::new();
        for i in 0..total {
            let line = state.line_content(InMemoryLineIndex(i));
            all_text.push_str(&line);
            all_text.push('\n');
        }
        log.record(&format!("total_text_len={}", all_text.len()));

        // Every number from 1 to 100 must appear somewhere.
        for num in 1..=100usize {
            let marker = format!("Number: {}", num);
            assert!(
                all_text.contains(&marker),
                "Number {} ('{}') should appear in scrollback or current screen. \
                 scrollback_len={}, total={}",
                num,
                marker,
                scrollback_len,
                total
            );
        }

        // Verify compaction: without compaction, 100 frames × 10 rows = 1000 lines.
        // With compaction, should be significantly less.
        let naive_max = 100 * rows as usize;
        assert!(
            scrollback_len < naive_max / 2,
            "Compaction should keep scrollback well below naive max. \
             Got {} (naive max={})",
            scrollback_len,
            naive_max
        );

        log.record("PASS: all 100 numbers preserved with compaction");
    }

    /// Verifies that record_snapshot computes terminal_line_index on the returned Snapshot.
    #[test]
    fn test_snapshot_has_terminal_line_index() {
        let mut state = TerminalState::new(24, 80);

        // Feed some PTY data with explicit newlines
        state.process_data(b"Line 1\r\nLine 2\r\nLine 3\r\n");

        // Record a snapshot
        let ahr_snapshot = crate::AhrSnapshot::new(1234567890)
            .with_label("test-line-index".to_string())
            .with_pty_byte_offset(27);
        let recorded = state.record_snapshot(ahr_snapshot);

        // The cursor should be on line 3 (0-indexed: lines 0, 1, 2 are the three
        // output lines; after the last \r\n the cursor is at the start of line 3)
        assert_eq!(recorded.line, LineIndex(3));
        assert_eq!(recorded.anchor_byte, 27);

        // Also verify via the stored snapshots list
        let all = state.all_snapshots();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].line, LineIndex(3));
        assert_eq!(all[0].anchor_byte, 27);
    }

    /// Verifies that terminal_line_index is set correctly for multiple snapshots
    /// at different cursor positions.
    #[test]
    fn test_multiple_snapshots_have_correct_line_indices() {
        let mut state = TerminalState::new(24, 80);

        state.process_data(b"Line 0\r\n");
        let snap1 =
            state.record_snapshot(crate::AhrSnapshot::new(1000).with_label("snap-1".to_string()));
        assert_eq!(snap1.line, LineIndex(1));

        state.process_data(b"Line 1\r\nLine 2\r\n");
        let snap2 =
            state.record_snapshot(crate::AhrSnapshot::new(2000).with_label("snap-2".to_string()));
        assert_eq!(snap2.line, LineIndex(3));

        state.process_data(b"Line 3\r\nLine 4\r\nLine 5\r\n");
        let snap3 =
            state.record_snapshot(crate::AhrSnapshot::new(3000).with_label("snap-3".to_string()));
        assert_eq!(snap3.line, LineIndex(6));

        // All three snapshots should be stored with correct positions
        let all = state.all_snapshots();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].line, LineIndex(1));
        assert_eq!(all[1].line, LineIndex(3));
        assert_eq!(all[2].line, LineIndex(6));
    }

    // ── Frame scrollback past the scrollback cap (§7.7) ─────────────────

    /// Every held line's content, keyed by its absolute `LineIndex`.
    fn held_lines_by_absolute_index(state: &TerminalState) -> Vec<(usize, String)> {
        let first = state.first_line_index_in_memory().as_usize();
        (first..state.total_output_lines())
            .map(|abs| {
                let content = state
                    .line_content_by_line_index(LineIndex(abs))
                    .expect("a line between the oldest held and the newest is held");
                (abs, content)
            })
            .collect()
    }

    /// Fails if `state` now shows content at an absolute index that held other
    /// content before, i.e. if some line's absolute number shifted. Only lines
    /// above the screen are compared: screen rows are still being drawn.
    fn assert_absolute_numbering_stable(
        log: &mut TestLog,
        seen: &mut std::collections::BTreeMap<usize, String>,
        state: &TerminalState,
        step: &str,
    ) {
        let first_screen_row = state.get_visible_line_absolute_index(ScreenLineIndex(0));
        for (abs, content) in held_lines_by_absolute_index(state) {
            if abs >= first_screen_row.as_usize() {
                break;
            }
            let trimmed = content.trim_end().to_string();
            if let Some(earlier) = seen.get(&abs) {
                if earlier != &trimmed {
                    log.record(&format!(
                        "{step}: LineIndex({abs}) {earlier:?} -> {trimmed:?}"
                    ));
                }
                assert_eq!(
                    earlier, &trimmed,
                    "{step}: LineIndex({abs}) held {earlier:?} earlier and {trimmed:?} now; \
                     the absolute numbering of section 7.7 must never shift"
                );
            } else {
                seen.insert(abs, trimmed);
            }
        }
    }

    /// Shedding the frame scrollback (PMB-AREQ6 step 2) drops every frame line
    /// but the last frame's, and the lines still held keep their absolute
    /// numbers (§7.7); the next frames are captured after them as before.
    #[test]
    fn shedding_the_frame_scrollback_keeps_the_last_frame_and_the_numbering() {
        let mut log = TestLog::new("shed_frame_scrollback");
        let mut state = TerminalState::new_with_scrollback(4, 40, 1_000);
        let mut seen = std::collections::BTreeMap::new();
        state.process_data(b"\x1b[?1049h");
        for frame in 0..20 {
            state.process_data(
                format!("\x1b[H\x1b[2Jframe {frame} line A\r\nframe {frame} line B").as_bytes(),
            );
        }
        assert_absolute_numbering_stable(&mut log, &mut seen, &state, "frames");
        let held = state.frame_scrollback_line_count();
        let total = state.total_output_lines();
        assert!(held > 4, "the frames were captured: {held}");

        let dropped = state.shed_frame_scrollback();
        log.record(&format!("held {held}, dropped {dropped}"));
        assert!(dropped > 0 && dropped < held, "dropped {dropped} of {held}");
        assert_eq!(state.frame_scrollback_line_count(), held - dropped);
        assert_eq!(
            state.total_output_lines(),
            total,
            "no line is lost from the count"
        );
        assert_eq!(state.first_line_index_in_memory(), LineIndex(dropped));
        assert_absolute_numbering_stable(&mut log, &mut seen, &state, "after the shed");
        assert_eq!(state.shed_frame_scrollback(), 0, "nothing more to shed");

        for frame in 20..25 {
            state.process_data(
                format!("\x1b[H\x1b[2Jframe {frame} line A\r\nframe {frame} line B").as_bytes(),
            );
            assert_absolute_numbering_stable(&mut log, &mut seen, &state, "frames after");
        }
        assert!(state.frame_scrollback_line_count() > held - dropped);
    }

    /// A full-screen agent's frames, captured into the frame scrollback on the
    /// alternate screen, keep their absolute line numbers once the main
    /// scrollback passes its cap and starts dropping lines (§7.7: the absolute
    /// numbering never shifts). Fails if the frame lines are numbered after
    /// the lines dropped from the main scrollback.
    #[test]
    fn frame_scrollback_lines_keep_their_absolute_index_past_the_cap() {
        let mut log = TestLog::new("frame_scrollback_absolute_index_past_cap");
        const CAP: usize = 10;
        let mut state = TerminalState::new_with_scrollback(4, 40, CAP);
        let mut seen = std::collections::BTreeMap::new();

        // A full-screen agent draws three distinct frames on the alternate
        // screen, then leaves it.
        state.process_data(b"\x1b[?1049h");
        for frame in 0..3 {
            state.process_data(
                format!("\x1b[H\x1b[2Jframe {frame} line A\r\nframe {frame} line B").as_bytes(),
            );
            assert_absolute_numbering_stable(&mut log, &mut seen, &state, "frames");
        }
        state.process_data(b"\x1b[?1049l");
        assert_absolute_numbering_stable(&mut log, &mut seen, &state, "leave");
        log.record(&format!(
            "frame scrollback lines: {}",
            state.frame_scrollback_line_count()
        ));
        assert_eq!(
            state.line_content_by_line_index(LineIndex(0)).as_deref(),
            Some("frame 0 line A"),
            "the first captured frame line is the session's first line"
        );

        // The agent then prints on the main screen until the main scrollback
        // has passed its cap, one line at a time ...
        for n in 0..(CAP * 2) {
            state.process_data(format!("main {n}\r\n").as_bytes());
            let step = format!(
                "main line {n} (oldest held {}, frame scrollback {})",
                state.first_line_index_in_memory(),
                state.frame_scrollback_line_count()
            );
            assert_absolute_numbering_stable(&mut log, &mut seen, &state, &step);
        }
        // ... and then many times over in one chunk.
        let chunk: String = ((CAP * 2)..(CAP * 4)).map(|n| format!("main {n}\r\n")).collect();
        state.process_data(chunk.as_bytes());
        assert_absolute_numbering_stable(&mut log, &mut seen, &state, "one chunk past the cap");
        assert_eq!(
            state.line_content_by_line_index(LineIndex(6 + CAP * 4 - 1)).as_deref(),
            Some(format!("main {}", CAP * 4 - 1).as_str()),
            "the last main line follows the six frame lines in the absolute numbering"
        );
        assert!(
            state.first_line_index_in_memory().as_usize() > 0,
            "the main scrollback passed its cap and dropped lines"
        );
    }

    /// The frame scrollback of a full-screen agent that keeps redrawing is
    /// bounded like the main scrollback: frame lines count toward the same cap
    /// and only the oldest lines are discarded (§7.7). Fails if the frame
    /// scrollback grows without limit.
    #[test]
    fn frame_scrollback_is_bounded_by_the_scrollback_cap() {
        let mut log = TestLog::new("frame_scrollback_bounded_by_cap");
        const CAP: usize = 10;
        const ROWS: usize = 4;
        const FRAMES: usize = 100;
        let mut state = TerminalState::new_with_scrollback(ROWS as u16, 40, CAP);
        let mut seen = std::collections::BTreeMap::new();

        state.process_data(b"\x1b[?1049h");
        for frame in 0..FRAMES {
            state.process_data(
                format!("\x1b[H\x1b[2Jframe {frame} line A\r\nframe {frame} line B").as_bytes(),
            );
            let held = state.total_output_lines_in_memory();
            log.record(&format!(
                "frame {frame}: frame scrollback {} held {held} oldest held {}",
                state.frame_scrollback_line_count(),
                state.first_line_index_in_memory()
            ));
            assert!(
                held <= CAP + ROWS,
                "frame {frame}: {held} lines held, more than the cap {CAP} plus the \
                 {ROWS}-row screen (frame scrollback {})",
                state.frame_scrollback_line_count()
            );
            assert_absolute_numbering_stable(&mut log, &mut seen, &state, "frames");
        }

        // Frames 0..FRAMES-1 were captured (two lines each, in order); the
        // last one is still on the screen. Only the oldest lines were dropped.
        let newest_captured = FRAMES - 2;
        assert_eq!(
            state.line_content_by_line_index(LineIndex(2 * newest_captured)).as_deref(),
            Some(format!("frame {newest_captured} line A").as_str()),
            "the newest captured frame keeps its absolute index"
        );
        assert_eq!(
            state.total_output_lines(),
            2 * (FRAMES - 1) + ROWS,
            "every captured frame line counts in the absolute numbering"
        );
        let oldest_held = state.first_line_index_in_memory().as_usize();
        assert_eq!(
            state.total_output_lines() - oldest_held,
            state.total_output_lines_in_memory(),
            "the held lines are the absolute range from the oldest held line"
        );
        assert_eq!(
            state.line_content_by_line_index(LineIndex(oldest_held - 1)),
            None,
            "a line older than the oldest held one has no content"
        );
    }

    /// A redraw whose segment scrolls the main screen ends frame capture for the
    /// rest of its chunk, as it does for later chunks: frames are captured only
    /// while the main scrollback is empty, so every frame line is older than
    /// every main scrollback line (7.7). Fails if the next redraw in the same
    /// chunk captures the screen into the frame scrollback, which numbers that
    /// copy ahead of the older main lines and makes the held lines depend on how
    /// the PTY reads were split.
    #[test]
    fn redraw_after_main_scrollback_in_one_chunk_captures_no_frame() {
        let mut log = TestLog::new("redraw_after_main_scrollback_in_one_chunk");
        const CAP: usize = 10;
        const ROWS: u16 = 4;

        // A redraw that prints eight lines down a four-row screen, so five of
        // them scroll into the main scrollback, then a second redraw.
        let mut scrolling_redraw = b"\x1b[H".to_vec();
        for n in 0..8 {
            scrolling_redraw.extend_from_slice(format!("main {n}\r\n").as_bytes());
        }
        let next_redraw: &[u8] = b"\x1b[Hredraw";

        let mut one_chunk = TerminalState::new_with_scrollback(ROWS, 40, CAP);
        one_chunk.process_data(&[scrolling_redraw.as_slice(), next_redraw].concat());

        let mut two_chunks = TerminalState::new_with_scrollback(ROWS, 40, CAP);
        two_chunks.process_data(&scrolling_redraw);
        two_chunks.process_data(next_redraw);

        let trimmed = |state: &TerminalState| -> Vec<(usize, String)> {
            held_lines_by_absolute_index(state)
                .into_iter()
                .map(|(abs, content)| (abs, content.trim_end().to_string()))
                .collect()
        };
        let held = trimmed(&one_chunk);
        log.record(&format!(
            "one chunk: frame scrollback {} held {held:?}",
            one_chunk.frame_scrollback_line_count()
        ));
        assert_eq!(
            one_chunk.frame_scrollback_line_count(),
            0,
            "no frame is captured once the main scrollback holds lines"
        );
        let printed: Vec<(usize, String)> = (0..5).map(|n| (n, format!("main {n}"))).collect();
        assert_eq!(
            held[..5],
            printed[..],
            "the main lines keep the absolute indices they were printed at"
        );
        assert_eq!(
            held,
            trimmed(&two_chunks),
            "the held lines do not depend on how the output was split into reads"
        );
    }

    // ── Full reset (RIS, `ESC c`) (§7.7) ────────────────────────────────

    /// [`held_lines_by_absolute_index`] with each line's trailing blanks trimmed.
    fn trimmed_held_lines(state: &TerminalState) -> Vec<(usize, String)> {
        held_lines_by_absolute_index(state)
            .into_iter()
            .map(|(abs, content)| (abs, content.trim_end().to_string()))
            .collect()
    }

    /// The absolute index of the held line whose content is `text`.
    fn absolute_index_of(state: &TerminalState, text: &str) -> usize {
        trimmed_held_lines(state)
            .into_iter()
            .find(|(_, content)| content == text)
            .map(|(abs, _)| abs)
            .unwrap_or_else(|| panic!("no held line is {text:?}"))
    }

    /// Feed `data` to `state` and fail if the absolute numbering went
    /// backwards: neither the count of lines output nor the oldest held line
    /// may decrease (§7.7).
    fn process_keeping_numbering(
        log: &mut TestLog,
        state: &mut TerminalState,
        data: &[u8],
        step: &str,
    ) {
        let total_before = state.total_output_lines();
        let oldest_before = state.first_line_index_in_memory();
        state.process_data(data);
        log.record(&format!(
            "{step}: total {total_before} -> {}, oldest held {oldest_before} -> {}, \
             frame scrollback {}",
            state.total_output_lines(),
            state.first_line_index_in_memory(),
            state.frame_scrollback_line_count()
        ));
        assert!(
            state.total_output_lines() >= total_before,
            "{step}: total_output_lines went back from {total_before} to {}",
            state.total_output_lines()
        );
        assert!(
            state.first_line_index_in_memory() >= oldest_before,
            "{step}: the oldest held line went back from {oldest_before} to {}",
            state.first_line_index_in_memory()
        );
    }

    /// Fails unless every line of `before` is still held with the same content
    /// or has dropped off the top (is older than the oldest held line): an
    /// absolute index never comes to mean another line (§7.7).
    fn assert_lines_kept_or_dropped(
        log: &mut TestLog,
        before: &[(usize, String)],
        state: &TerminalState,
        step: &str,
    ) {
        let oldest_held = state.first_line_index_in_memory().as_usize();
        for (abs, text) in before {
            if *abs < oldest_held {
                continue;
            }
            let now = state.line_content_by_line_index(LineIndex(*abs));
            let now = now.as_deref().map(str::trim_end);
            if now != Some(text.as_str()) {
                log.record(&format!("{step}: LineIndex({abs}) {text:?} -> {now:?}"));
            }
            assert_eq!(
                now,
                Some(text.as_str()),
                "{step}: LineIndex({abs}) held {text:?} before the reset; it must keep \
                 it or be reported as dropped (oldest held {oldest_held})"
            );
        }
    }

    /// A full reset as the first thing a model is fed keeps nothing: there is
    /// nothing drawn to keep. A terminal follower is painted from a screen
    /// snapshot that begins with one; keeping the blank grid it started with
    /// put a screenful of empty lines above the agent's screen
    /// (2026-11-05, `ah session view`).
    #[test]
    fn a_full_reset_of_a_model_nothing_was_drawn_on_keeps_no_lines() {
        let mut state = TerminalState::new_with_scrollback(40, 120, 1000);
        state.resize(100, 29);
        state.process_data(b"\x1bc\x1b[HFIRST-ROW\x1b[3;10HTHIRD-ROW");
        assert_eq!(
            state.frame_scrollback_line_count(),
            0,
            "no blank history kept"
        );
        assert_eq!(state.total_output_lines_in_memory(), 29, "just the screen");
        assert_eq!(
            state.line_content(InMemoryLineIndex(0)).trim_end(),
            "FIRST-ROW",
            "the first line held is the screen's first row"
        );

        // Once something was drawn, a reset keeps it as before (section 7.7).
        state.process_data(b"\x1bcafter");
        assert_eq!(
            state.frame_scrollback_line_count(),
            29,
            "the drawn screen is kept"
        );
    }

    /// A full reset (`ESC c`) clears the screen the agent sees but keeps the
    /// lines recorded before it, at their absolute indices, and numbers the
    /// lines after it past them (§7.7). Fails if the reset empties the held
    /// scrollback and restarts the numbering, as the parser's own reset does.
    #[test]
    fn full_reset_keeps_the_lines_recorded_before_it() {
        let mut log = TestLog::new("full_reset_keeps_lines");
        let mut state = TerminalState::new_with_scrollback(4, 40, 100);

        let before: String = (0..8).map(|n| format!("before {n}\r\n")).collect();
        process_keeping_numbering(&mut log, &mut state, before.as_bytes(), "before");
        process_keeping_numbering(&mut log, &mut state, b"moment line", "moment line");
        let moment = state
            .record_snapshot(crate::AhrSnapshot::new(1000).with_label("before-reset".to_string()));
        process_keeping_numbering(&mut log, &mut state, b"\r\n", "newline");
        let held_before = trimmed_held_lines(&state);
        let newest_before = state.total_output_lines();
        log.record(&format!("held before the reset: {held_before:?}"));

        process_keeping_numbering(&mut log, &mut state, b"\x1bcafter 0\r\nafter 1", "reset");
        assert_lines_kept_or_dropped(&mut log, &held_before, &state, "reset");
        assert_eq!(
            state.parser().screen().contents().trim_end(),
            "after 0\nafter 1",
            "the reset cleared the screen the agent sees"
        );

        let after: String = (2..12).map(|n| format!("\r\nafter {n}")).collect();
        process_keeping_numbering(&mut log, &mut state, after.as_bytes(), "after");
        assert_lines_kept_or_dropped(&mut log, &held_before, &state, "after");
        assert_eq!(
            state.line_content_by_line_index(moment.line).as_deref().map(str::trim_end),
            Some("moment line"),
            "the moment recorded before the reset still finds its line"
        );
        assert_eq!(
            absolute_index_of(&state, "after 0"),
            newest_before,
            "the first line after the reset follows every line output before it"
        );
    }

    /// A full reset after the scrollback cap has dropped lines keeps the count
    /// of dropped lines: the oldest held line does not move back, a moment
    /// whose line had dropped off stays reported as dropped, and one whose
    /// line is held still finds it (§7.7).
    #[test]
    fn full_reset_past_the_cap_keeps_the_dropped_count() {
        let mut log = TestLog::new("full_reset_past_cap");
        const CAP: usize = 10;
        let mut state = TerminalState::new_with_scrollback(4, 40, CAP);

        process_keeping_numbering(&mut log, &mut state, b"early moment", "early");
        let early =
            state.record_snapshot(crate::AhrSnapshot::new(1000).with_label("early".to_string()));
        let lines: String = (0..30).map(|n| format!("\r\nline {n}")).collect();
        process_keeping_numbering(&mut log, &mut state, lines.as_bytes(), "past the cap");
        process_keeping_numbering(&mut log, &mut state, b"\r\nlate moment", "late");
        let late =
            state.record_snapshot(crate::AhrSnapshot::new(2000).with_label("late".to_string()));
        let oldest_before = state.first_line_index_in_memory();
        assert!(
            oldest_before > early.line,
            "the early moment's line has dropped off before the reset"
        );
        process_keeping_numbering(&mut log, &mut state, b"\r\n", "newline");
        let held_before = trimmed_held_lines(&state);
        let newest_before = state.total_output_lines();

        process_keeping_numbering(&mut log, &mut state, b"\x1bcafter 0", "reset");
        assert_lines_kept_or_dropped(&mut log, &held_before, &state, "reset");
        let after: String = (1..6).map(|n| format!("\r\nafter {n}")).collect();
        process_keeping_numbering(&mut log, &mut state, after.as_bytes(), "after");
        assert_lines_kept_or_dropped(&mut log, &held_before, &state, "after");

        assert!(
            !state.is_line_index_in_memory(early.line),
            "the early moment's line stays reported as dropped"
        );
        assert_eq!(
            state.line_content_by_line_index(late.line).as_deref().map(str::trim_end),
            Some("late moment"),
            "the late moment still finds its line"
        );
        assert_eq!(absolute_index_of(&state, "after 0"), newest_before);
        assert!(
            state.total_output_lines_in_memory() <= CAP + 4,
            "the lines kept across the reset count toward the cap"
        );
    }

    /// `ESC c` cut between two PTY reads is a full reset all the same (the
    /// parser keeps the `ESC` until the next read), so it keeps the held lines
    /// as one in a single read does. Fails if only a reset within one read is
    /// noticed.
    #[test]
    fn full_reset_split_across_reads_keeps_the_lines() {
        let mut log = TestLog::new("full_reset_split_across_reads");
        let lines: String = (0..8).map(|n| format!("line {n}\r\n")).collect();

        let mut one_read = TerminalState::new_with_scrollback(4, 40, 100);
        one_read.process_data(lines.as_bytes());
        one_read.process_data(b"\x1bcafter");

        let mut two_reads = TerminalState::new_with_scrollback(4, 40, 100);
        process_keeping_numbering(&mut log, &mut two_reads, lines.as_bytes(), "lines");
        let held_before = trimmed_held_lines(&two_reads);
        process_keeping_numbering(&mut log, &mut two_reads, b"\x1b", "ESC");
        process_keeping_numbering(&mut log, &mut two_reads, b"cafter", "c");
        assert_lines_kept_or_dropped(&mut log, &held_before, &two_reads, "split reset");
        assert_eq!(
            trimmed_held_lines(&two_reads),
            trimmed_held_lines(&one_read),
            "the held lines do not depend on where the reads split the reset"
        );
    }

    /// Sequences that end in `c` without being `ESC c` are not a full reset:
    /// Device Attributes (`CSI c`, `CSI > c`), an OSC string holding a `c`, and
    /// an escape with an intermediate byte (`ESC # c`). They leave the parser's
    /// scrollback where it is.
    #[test]
    fn sequences_ending_in_c_are_not_a_full_reset() {
        for data in [
            &b"\x1b[c"[..],
            b"\x1b[>c",
            b"\x1b[1c",
            b"\x1b]0;c\x07",
            b"\x1b]0;\x1b\\c",
            b"\x1b#c",
        ] {
            let mut state = TerminalState::new_with_scrollback(4, 40, 100);
            let lines: String = (0..8).map(|n| format!("line {n}\r\n")).collect();
            state.process_data(lines.as_bytes());
            let held_before = trimmed_held_lines(&state);
            state.process_data(data);
            assert_eq!(
                state.frame_scrollback_line_count(),
                0,
                "{data:?} moved no line into the frame scrollback"
            );
            assert_eq!(
                trimmed_held_lines(&state)[..5],
                held_before[..5],
                "{data:?} left the scrollback in place"
            );
        }
    }

    /// A full-screen agent that resets the terminal on the alternate screen
    /// keeps its frames, including the one on the screen at the reset. The
    /// reset also returns a terminal to its main screen, so leaving the
    /// alternate screen afterwards does not bring back the main screen saved
    /// before it. Fails if the frame on the screen is lost, or if the saved
    /// main screen is drawn over the agent's output.
    #[test]
    fn full_reset_on_the_alternate_screen_keeps_the_frames() {
        let mut log = TestLog::new("full_reset_on_the_alternate_screen");
        let mut state = TerminalState::new_with_scrollback(4, 40, FRAME_TEST_SCROLLBACK);

        process_keeping_numbering(&mut log, &mut state, b"$ agent", "prompt");
        process_keeping_numbering(&mut log, &mut state, b"\x1b[?1049h", "enter");
        for frame in 0..3 {
            process_keeping_numbering(
                &mut log,
                &mut state,
                format!("\x1b[H\x1b[2Jframe {frame} line A\r\nframe {frame} line B").as_bytes(),
                "frame",
            );
        }
        let held_before = trimmed_held_lines(&state);
        log.record(&format!("held before the reset: {held_before:?}"));
        process_keeping_numbering(&mut log, &mut state, b"\x1bc", "reset");
        process_keeping_numbering(
            &mut log,
            &mut state,
            b"\x1b[H\x1b[2Jafter reset",
            "frame after the reset",
        );
        assert_lines_kept_or_dropped(&mut log, &held_before, &state, "reset");
        assert_eq!(
            absolute_index_of(&state, "frame 2 line A"),
            absolute_index_of(&state, "frame 1 line B") + 1,
            "the frame on the screen at the reset is kept after the earlier ones"
        );

        process_keeping_numbering(&mut log, &mut state, b"\x1b[?1049l", "leave");
        assert_lines_kept_or_dropped(&mut log, &held_before, &state, "leave");
        assert_eq!(
            state.parser().screen().contents().trim_end(),
            "after reset",
            "the main screen saved before the reset is not drawn again"
        );
    }

    /// The bytes a full reset is found at agree with the parser byte for byte
    /// (`vte` 0.15's state machine): the scan and the parser are fed the same
    /// bytes one at a time, and each must perform a reset on exactly the same
    /// byte. The cases cover every way into and out of the parser's escape
    /// state: an `ESC` ending a CSI sequence or a DCS, OSC or APC string,
    /// `ESC ESC`, C0 controls, `DEL` and bytes from 0x80 (an 8-bit CSI or a
    /// UTF-8 continuation, which `vte` ignores there) between `ESC` and `c`,
    /// `CAN` and `SUB` cancelling the escape, an 8-bit CSI (`vte` executes
    /// 0x9b as a C1 control, so the `c` after it is printed) and a `c` that is
    /// a sequence's final byte or a string's content. Fails if the scan finds
    /// a reset the parser does not perform, or misses one it does.
    #[test]
    fn full_reset_is_found_where_the_parser_performs_it() {
        let mut log = TestLog::new("full_reset_found_where_the_parser_performs_it");
        let lines: String = (0..8).map(|n| format!("line {n}\r\n")).collect();
        for data in [
            &b"\x1bc"[..],
            b"\x1b[c",
            b"\x1b[>c",
            b"\x1b[1c",
            b"\x1b[1;\x1bc",
            b"\x1b]0;c\x07",
            b"\x1b]0;\x1b\\c",
            b"\x1b]0;title\x1bc",
            b"\x1b#c",
            b"\x1b c",
            b"\x1bPc",
            b"\x1bP1$qm\x1bc",
            b"\x1b_c",
            b"\x1b_apc\x1bc",
            b"\x1b^pm\x1bc",
            b"\x1b\x1bc",
            b"\x1b\x18c",
            b"\x1b\x1ac",
            b"\x1b\nc",
            b"\x1b\x7fc",
            b"\x9bc",
            b"\x1b\x9bc",
            b"\x1b\x80c",
            b"\xe2\x82\x1bc",
            b"\x1b\xe2\x82\xacc",
            b"\x1b\x1b[c",
        ] {
            let mut parser = vt100::Parser::new(4, 40, 100);
            parser.process(lines.as_bytes());
            let mut scan = FullResetScan::default();
            let mut parser_resets = Vec::new();
            let mut scan_resets = Vec::new();
            for (i, &byte) in data.iter().enumerate() {
                let scrollback_before = parser.screen().used_scrollback_lines();
                if scan.completes_full_reset(byte) {
                    scan_resets.push(i);
                }
                parser.process(&[byte]);
                if scrollback_before > 0 && parser.screen().used_scrollback_lines() == 0 {
                    parser_resets.push(i);
                    parser.process(lines.as_bytes());
                }
            }
            log.record(&format!(
                "{data:?}: parser resets at {parser_resets:?}, scan at {scan_resets:?}"
            ));
            assert_eq!(
                scan_resets, parser_resets,
                "{data:?}: the scan finds a full reset on the bytes the parser performs one on"
            );

            let mut state = TerminalState::new_with_scrollback(4, 40, 100);
            state.process_data(lines.as_bytes());
            state.process_data(data);
            assert_eq!(
                state.frame_scrollback_line_count() > 0,
                !parser_resets.is_empty(),
                "{data:?}: the held lines are kept across a reset, and only across one"
            );
        }
    }

    /// A full-screen agent that resets the terminal and draws its next frame
    /// in the same PTY read keeps the frame on the screen at the reset once,
    /// as when the reset comes in a read of its own. Fails if the frame
    /// capture before the next frame copies the screen the reset is about to
    /// clear, which the reset has already kept.
    #[test]
    fn full_reset_and_the_next_frame_in_one_read_keep_the_frames_once() {
        let mut log = TestLog::new("full_reset_and_next_frame_in_one_read");
        let held_after = |reads: &[&[u8]]| {
            let mut state = TerminalState::new_with_scrollback(4, 40, FRAME_TEST_SCROLLBACK);
            state.process_data(b"\x1b[?1049h");
            for frame in 0..3 {
                state.process_data(
                    format!("\x1b[H\x1b[2Jframe {frame} line A\r\nframe {frame} line B").as_bytes(),
                );
            }
            for read in reads {
                state.process_data(read);
            }
            trimmed_held_lines(&state)
        };
        let separate = held_after(&[b"\x1bc", b"\x1b[H\x1b[2Jafter reset"]);
        let together = held_after(&[b"\x1bc\x1b[H\x1b[2Jafter reset"]);
        log.record(&format!("separate reads: {separate:?}"));
        log.record(&format!("one read: {together:?}"));
        assert_eq!(
            together, separate,
            "the frames held do not depend on whether the reset shares a read with the next frame"
        );
        assert_eq!(
            together.iter().filter(|(_, content)| content == "frame 2 line A").count(),
            1,
            "the frame on the screen at the reset is held once"
        );
    }

    /// The row `row` of the screen, one string per cell (a wide character's
    /// second cell is `"<wide>"`), the first `cols` cells.
    fn cells(state: &TerminalState, row: u16, cols: u16) -> Vec<String> {
        let screen = state.parser().screen();
        (0..cols)
            .map(|col| {
                let cell = screen.cell(row, col).expect("cell on screen");
                if cell.is_wide_continuation() {
                    "<wide>".to_string()
                } else {
                    cell.contents().to_string()
                }
            })
            .collect()
    }

    /// `specs/ah-agent-record.md` § 7.2, "Where the parser follows xterm":
    /// after a character in the last column (a pending wrap), `CSI A` and
    /// `CSI B` leave the cursor in the last column of the row they move to,
    /// as tmux 3.6 does with these bytes, so the next character is printed
    /// there. The fork kept the cursor past the last column, and the next
    /// character wrapped onto column 1 of the row below the target row.
    #[test]
    fn a_vertical_move_ends_the_pending_wrap_in_the_last_column() {
        let mut log = TestLog::new("a_vertical_move_ends_the_pending_wrap_in_the_last_column");
        let full = "abcdefghijklmnopqrst";
        for (name, reads, row) in [
            ("down", vec![format!("\x1b[3;1H{full}\x1b[1BY")], 3u16),
            ("up", vec![format!("\x1b[3;1H{full}\x1b[1AY")], 1),
            ("down by two", vec![format!("\x1b[3;1H{full}\x1b[2BY")], 4),
            ("default count", vec![format!("\x1b[3;1H{full}\x1b[BY")], 3),
            // The move cut between two reads.
            (
                "down, cut",
                vec![format!("\x1b[3;1H{full}\x1b["), "1BY".to_string()],
                3,
            ),
        ] {
            let mut state = TerminalState::new_with_scrollback(8, 20, 100);
            for read in &reads {
                state.process_data(read.as_bytes());
            }
            let rows = visible_rows(&state);
            log.record(&format!("{name}: {rows:?}"));
            let mut expected = vec![String::new(); 8];
            expected[2] = full.to_string();
            expected[usize::from(row)] = format!("{}Y", " ".repeat(19));
            assert_eq!(
                rows, expected,
                "{name}: Y is in the last column of the row moved to"
            );
            assert_eq!(
                state.parser().screen().cursor_position(),
                (row, 20),
                "{name}: the cursor waits after Y in the last column"
            );
        }
        // A move that does not follow a last-column character changes nothing.
        let mut state = TerminalState::new_with_scrollback(8, 20, 100);
        state.process_data(b"\x1b[3;1Habc\x1b[1BY");
        assert_eq!(visible_rows(&state)[3], "   Y");
    }

    /// `specs/ah-agent-record.md` § 7.2, "Where the parser follows xterm":
    /// IND (`ESC D`) moves the cursor down one row and keeps its column, and
    /// NEL (`ESC E`) also returns it to column 1, as tmux 3.6a does with
    /// these bytes on an 8x20 screen. After a character in the last column
    /// IND, like LF, keeps the cursor waiting to wrap, so the next character
    /// wraps one row further; NEL's carriage return ends the wait. The fork
    /// ignored both, so the next character was printed on the same row, or
    /// wrapped onto the row right below a last-column character.
    #[test]
    fn ind_and_nel_move_down_as_in_tmux() {
        let mut log = TestLog::new("ind_and_nel_move_down_as_in_tmux");
        let full = "abcdefghijklmnopqrst";
        for (name, bytes, expected_rows, cursor) in [
            (
                "IND, middle",
                "\x1b[3;5Hab\x1bDX".to_string(),
                vec![(2, "    ab".to_string()), (3, "      X".to_string())],
                (3u16, 7u16),
            ),
            (
                "IND, after a last-column character",
                format!("\x1b[3;1H{full}\x1bDX"),
                vec![(2, full.to_string()), (4, "X".to_string())],
                (4, 1),
            ),
            (
                "NEL, middle",
                "\x1b[3;5Hab\x1bEX".to_string(),
                vec![(2, "    ab".to_string()), (3, "X".to_string())],
                (3, 1),
            ),
            (
                "NEL, after a last-column character",
                format!("\x1b[3;1H{full}\x1bEX"),
                vec![(2, full.to_string()), (3, "X".to_string())],
                (3, 1),
            ),
        ] {
            let mut state = TerminalState::new_with_scrollback(8, 20, 100);
            state.process_data(bytes.as_bytes());
            let rows = visible_rows(&state);
            let position = state.parser().screen().cursor_position();
            log.record(&format!("{name}: {rows:?}, cursor {position:?}"));
            let mut expected = vec![String::new(); 8];
            for (row, text) in expected_rows {
                expected[row] = text;
            }
            assert_eq!(rows, expected, "{name}: the screen tmux shows");
            assert_eq!(position, cursor, "{name}: the cursor where tmux has it");
        }
    }

    /// `specs/ah-agent-record.md` § 7.2, "Where the parser follows xterm":
    /// an emoji base with VARIATION SELECTOR-16 is two columns wide, as in
    /// tmux 3.6, Claude Code and `unicode-width`: the text after it starts
    /// two columns on. The parser makes it a wide cell, so text taken from
    /// the screen has it once, with no blank after it. A character that is
    /// already wide, or one that with the selector is not an emoji
    /// presentation sequence (`a` U+FE0F), keeps its width, and so does a
    /// character in the last column.
    #[test]
    fn a_character_with_vs16_takes_two_columns() {
        let mut log = TestLog::new("a_character_with_vs16_takes_two_columns");
        let mut state = TerminalState::new_with_scrollback(6, 20, 100);
        // Stale text under the second column must not survive.
        state.process_data(b"\x1b[1;1HZZZZZZ\x1b[1;1H");
        state.process_data("\u{26a0}\u{fe0f}X".as_bytes());
        let row = cells(&state, 0, 4);
        log.record(&format!("warning sign: {row:?}"));
        assert_eq!(row, ["\u{26a0}\u{fe0f}", "<wide>", "X", "Z"]);
        assert!(state.parser().screen().cell(0, 0).expect("cell").is_wide());
        assert_eq!(state.parser().screen().cursor_position(), (0, 3));
        assert_eq!(visible_rows(&state)[0], "\u{26a0}\u{fe0f}XZZZ");

        // The selector cut from its base between two reads, and cut inside
        // its own UTF-8 bytes.
        let bytes = "\u{2714}\u{fe0f}X".as_bytes();
        let mut state = TerminalState::new_with_scrollback(6, 20, 100);
        state.process_data(&bytes[..3]);
        state.process_data(&bytes[3..5]);
        state.process_data(&bytes[5..]);
        let row = cells(&state, 0, 3);
        log.record(&format!("check mark, cut: {row:?}"));
        assert_eq!(row, ["\u{2714}\u{fe0f}", "<wide>", "X"]);

        // Already wide: no extra column.
        let mut state = TerminalState::new_with_scrollback(6, 20, 100);
        state.process_data("\u{1f600}\u{fe0f}X".as_bytes());
        assert_eq!(cells(&state, 0, 3), ["\u{1f600}\u{fe0f}", "<wide>", "X"]);

        // Not an emoji presentation sequence: one column, as unicode-width
        // counts it. tmux 3.6 makes it two columns; the recorder keeps one
        // on purpose, so the viewer's line is not shifted
        // (`specs/ah-agent-record.md` § 7.2).
        let mut state = TerminalState::new_with_scrollback(6, 20, 100);
        state.process_data("a\u{fe0f}X".as_bytes());
        assert_eq!(cells(&state, 0, 2), ["a\u{fe0f}", "X"]);

        // Second-to-last column: the cursor waits after the second column.
        let mut state = TerminalState::new_with_scrollback(6, 20, 100);
        state.process_data("\x1b[1;19H\u{26a0}\u{fe0f}X".as_bytes());
        let rows = visible_rows(&state);
        log.record(&format!("second-to-last column: {rows:?}"));
        assert_eq!(rows[1], "X", "X wraps to the next row");

        // Last column: no second column. tmux 3.6 keeps the character there
        // one column wide and ends the pending wrap: the cursor stays on it,
        // and the next character is printed over it, not on the next row.
        let mut state = TerminalState::new_with_scrollback(6, 20, 100);
        state.process_data("\x1b[1;20H\u{26a0}\u{fe0f}".as_bytes());
        assert_eq!(cells(&state, 0, 20)[19], "\u{26a0}\u{fe0f}");
        assert_eq!(state.parser().screen().cursor_position(), (0, 19));
        state.process_data(b"X");
        let rows = visible_rows(&state);
        log.record(&format!("last column: {rows:?}"));
        assert_eq!(cells(&state, 0, 20)[19], "X", "X is printed over the sign");
        assert_eq!(rows[1], "", "nothing wraps to the next row");

        // In an OSC string (a window title), the selector draws nothing.
        let mut state = TerminalState::new_with_scrollback(6, 20, 100);
        state.process_data("\u{26a0}\u{fe0f}\x1b]0;t\u{26a0}\u{fe0f}\x07X".as_bytes());
        assert_eq!(cells(&state, 0, 3), ["\u{26a0}\u{fe0f}", "<wide>", "X"]);
    }

    /// `specs/ah-agent-record.md` § 7.2, "Where the parser follows xterm":
    /// an emoji ZWJ sequence, an emoji with a skin-tone modifier and a flag
    /// are each one extended grapheme cluster, two columns wide as a whole
    /// in tmux 3.6a and in `unicode-width`, by which the viewer lays the
    /// line out. The parser puts each in one wide cell, so the text after
    /// it starts two columns on; it gave every emoji in them a cell of its
    /// own (four or six columns). A flag in the last column stays one
    /// column wide there, as a character with VS16 does. Characters that
    /// UAX #29 does not join, or whose cluster `unicode-width` measures
    /// wider than two columns, keep their cells.
    #[test]
    fn an_emoji_cluster_takes_two_columns() {
        let mut log = TestLog::new("an_emoji_cluster_takes_two_columns");
        for cluster in [
            "\u{2764}\u{fe0f}\u{200d}\u{1f525}",
            "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}",
            "\u{1f3f3}\u{fe0f}\u{200d}\u{1f308}",
            "\u{1f44d}\u{1f3fd}",
            "\u{1f1e7}\u{1f1ec}",
        ] {
            let mut state = TerminalState::new_with_scrollback(6, 20, 100);
            // Stale text under the second column must not survive.
            state.process_data(b"\x1b[1;1HZZZZZZ\x1b[1;1H");
            // Cut between two reads, inside the cluster's UTF-8 bytes.
            let bytes = format!("{cluster}X").into_bytes();
            let cut = bytes.len() / 2;
            state.process_data(&bytes[..cut]);
            state.process_data(&bytes[cut..]);
            let row = cells(&state, 0, 4);
            log.record(&format!("{cluster:?}: {row:?}"));
            assert_eq!(row, [cluster, "<wide>", "X", "Z"], "{cluster:?}");
            assert_eq!(
                state.parser().screen().cursor_position(),
                (0, 3),
                "{cluster:?}"
            );
            assert_eq!(visible_rows(&state)[0], format!("{cluster}XZZZ"));
        }

        // Second-to-last column: the cursor waits after the second column.
        let mut state = TerminalState::new_with_scrollback(6, 20, 100);
        state.process_data("\x1b[1;19H\u{2764}\u{fe0f}\u{200d}\u{1f525}X".as_bytes());
        let rows = visible_rows(&state);
        log.record(&format!("second-to-last column: {rows:?}"));
        assert_eq!(rows[1], "X", "X wraps to the next row");

        // A flag from the last column: one column wide, and the next
        // character is printed over it, as tmux 3.6a does.
        let mut state = TerminalState::new_with_scrollback(6, 20, 100);
        state.process_data("\x1b[1;20H\u{1f1e7}\u{1f1ec}".as_bytes());
        assert_eq!(cells(&state, 0, 20)[19], "\u{1f1e7}\u{1f1ec}");
        assert_eq!(state.parser().screen().cursor_position(), (0, 19));
        state.process_data(b"X");
        let rows = visible_rows(&state);
        log.record(&format!("flag in the last column: {rows:?}"));
        assert_eq!(cells(&state, 0, 20)[19], "X");
        assert_eq!(rows[1], "", "nothing wraps to the next row");

        // Not joined: a ZWJ between two characters that are not emoji, and
        // a heart without VS16 before the ZWJ (three columns in
        // unicode-width, more than a cell holds).
        let mut state = TerminalState::new_with_scrollback(6, 20, 100);
        state.process_data("a\u{200d}bX".as_bytes());
        assert_eq!(cells(&state, 0, 3), ["a\u{200d}", "b", "X"]);
        let mut state = TerminalState::new_with_scrollback(6, 20, 100);
        state.process_data("\u{2764}\u{200d}\u{1f525}X".as_bytes());
        assert_eq!(
            cells(&state, 0, 4),
            ["\u{2764}\u{200d}", "\u{1f525}", "<wide>", "X"]
        );
    }

    /// `specs/ah-agent-record.md` § 7.2, "Alternate screen": a switch is
    /// recognised wherever the PTY reads cut it. Cut between two reads, the
    /// enter used to reach the parser, which switched to its own alternate
    /// grid: what the program drew there stopped reaching the frame
    /// scrollback, and the leave did not redraw the saved main screen.
    #[test]
    fn alternate_screen_switches_cut_between_reads_are_recognised() {
        let mut log = TestLog::new("alternate_screen_switches_cut_between_reads_are_recognised");
        let enter = b"\x1b[?1049h\x1b[H\x1b[2Jon the alternate screen";
        let leave = b"\x1b[?1049l";
        for cut in 1..8 {
            let mut state = TerminalState::new_with_scrollback(6, 40, 100);
            state.process_data(b"main screen line\r\n");
            state.process_data(&enter[..cut]);
            state.process_data(&enter[cut..]);
            assert!(
                !state.parser().screen().alternate_screen(),
                "enter cut after {cut} bytes: the parser stays on its one screen"
            );
            assert_eq!(visible_rows(&state)[0], "on the alternate screen");
            state.process_data(&leave[..cut]);
            state.process_data(&leave[cut..]);
            let rows = visible_rows(&state);
            log.record(&format!("cut after {cut}: {rows:?}"));
            assert_eq!(
                rows[0], "main screen line",
                "leave cut after {cut}: main screen redrawn"
            );
        }
        // A held-back start that turns out to be something else reaches the
        // parser unchanged.
        let mut state = TerminalState::new_with_scrollback(6, 40, 100);
        state.process_data(b"ab\x1b[?10");
        state.process_data(b"49x\x1b[1;5Hc");
        assert_eq!(visible_rows(&state)[0], "ab  c");
        let mut state = TerminalState::new_with_scrollback(6, 40, 100);
        state.process_data(b"ab\x1b[");
        state.process_data(b"Kc");
        assert_eq!(visible_rows(&state)[0], "abc");
    }

    /// An agent's terminal can be one row high (a tmux pane shrunk to its
    /// last row). A line that wraps there scrolls the row it wrapped from
    /// into the scrollback, as tmux 3.6a does, and the next character is
    /// printed in the first column. The vt100 fork panicked on that wrap, in
    /// release builds too (`issues/2026-11-09-the-session-viewers-line-parser-panics-on-a-row-wider-than-1000-columns.org`).
    #[test]
    fn a_line_wraps_in_a_terminal_one_row_high() {
        let mut log = TestLog::new("a_line_wraps_in_a_terminal_one_row_high");
        let mut state = TerminalState::new_with_scrollback(1, 10, 100);
        state.process_data(b"abcdefghijKLMNOPQRSTuv");
        let rows = visible_rows(&state);
        log.record(&format!("rows: {rows:?}"));
        assert_eq!(rows, ["uv"]);
        assert_eq!(state.parser().screen().cursor_position(), (0, 2));
        let lines: Vec<String> = (0..3).map(|i| state.line_content(InMemoryLineIndex(i))).collect();
        log.record(&format!("lines: {lines:?}"));
        assert_eq!(lines, ["abcdefghij", "KLMNOPQRST", "uv"]);
    }

    /// A line of the frame scrollback keeps the width the terminal had when
    /// it was captured: a consumer that parses it again (the session viewer)
    /// needs a parser that wide, or the line wraps and its start is lost.
    /// After a full reset (`ESC c`) keeps a 1400-column line formatted 1500
    /// columns wide, and the terminal narrows to 1200, the line is still
    /// 1500 columns wide, and the parser rebuilds it whole.
    #[test]
    fn a_frame_scrollback_line_keeps_the_width_it_was_formatted_at() {
        let mut log = TestLog::new("a_frame_scrollback_line_keeps_the_width_it_was_formatted_at");
        let mut state = TerminalState::new_with_scrollback(3, 1500, 100);
        let line: String = (0..1400).map(|i| char::from(b'a' + (i % 26) as u8)).collect();
        state.process_data(line.as_bytes());
        state.process_data(b"\x1bc");
        state.resize(1200, 3);
        let held = InMemoryLineIndex(0);
        assert_eq!(state.line_content(held), line);
        assert_eq!(state.line_formatted_cols(held), 1500);
        let formatted = state.line_content_formatted(held);
        let mut parser = vt100::Parser::new(1, state.line_formatted_cols(held), 0);
        parser.process(&formatted);
        let rebuilt = parser.screen().contents();
        log.record(&format!("rebuilt {} chars", rebuilt.len()));
        assert_eq!(rebuilt, line);
        // A line on the screen has the terminal's width now.
        let first_on_screen = InMemoryLineIndex(state.total_output_lines_in_memory() - 3);
        assert_eq!(state.line_formatted_cols(first_on_screen), 1200);
    }

    /// A snapshot replayed into a parser as wide as the terminal is now has
    /// one row per held line, although lines of the frame scrollback were
    /// captured wider: each is cut to the width now, as the viewer draws it,
    /// and the rows after it stay in place. A wide character whose second
    /// column falls past the cut is left out; one that ends at the cut is
    /// kept. Before, the snapshot printed each line whole, so a wider line
    /// wrapped into an extra row
    /// (`issues/2026-11-09-the-terminal-snapshot-replays-wrap-a-frame-scrollback-line-wider-than-the-terminal-now.org`).
    #[test]
    fn a_snapshot_cuts_a_frame_line_wider_than_the_terminal_now() {
        let mut log = TestLog::new("a_snapshot_cuts_a_frame_line_wider_than_the_terminal_now");
        let mut state = TerminalState::new_with_scrollback(3, 40, 100);
        // In 40 columns: `中` in columns 19 and 20, across the cut at 20, and
        // in columns 18 and 19, ending at it.
        let across = format!("{}\u{4e2d}{}", "a".repeat(19), "b".repeat(19));
        let ending = format!("{}\u{4e2d}{}", "c".repeat(18), "d".repeat(20));
        state.process_data(format!("{across}\r\n{ending}\r\nshort").as_bytes());
        // A full reset keeps the frame in the frame scrollback, at 40 columns.
        state.process_data(b"\x1bc");
        state.resize(20, 3);
        state.process_data(b"after");
        let total = state.total_output_lines_in_memory();
        let held: Vec<(String, u16)> = (0..total)
            .map(|i| {
                let idx = InMemoryLineIndex(i);
                (state.line_content(idx), state.line_formatted_cols(idx))
            })
            .collect();
        log.record(&format!("held lines: {held:?}"));
        assert_eq!(
            held[..3],
            [
                (across.clone(), 40),
                (ending.clone(), 40),
                ("short".to_string(), 40)
            ],
            "the frame is held at the width it was captured at; log {}",
            log.path.display()
        );
        let snapshot = state.snapshot_formatted();
        log.record(&format!(
            "snapshot: {:?}",
            String::from_utf8_lossy(&snapshot)
        ));
        let mut parser = vt100::Parser::new(u16::try_from(total).unwrap(), 20, 0);
        parser.process(&snapshot);
        let rows: Vec<String> = parser.screen().rows(0, 20).collect();
        log.record(&format!("replayed rows: {rows:?}"));
        let mut expected = vec![
            "a".repeat(19),
            format!("{}\u{4e2d}", "c".repeat(18)),
            "short".to_string(),
        ];
        // The lines after the frame are 20 columns wide already.
        expected.extend(held[3..].iter().map(|(line, _)| line.clone()));
        assert_eq!(
            rows,
            expected,
            "one row per held line; log {}",
            log.path.display()
        );
        assert_eq!(rows[3], "after", "the screen starts right after the frame");
    }

    /// The formatter writes a line's attributes as changes from the defaults
    /// and leaves the last ones set, so a snapshot resets them after each
    /// line: otherwise the next line's cells with the default attributes
    /// would be replayed in the colours a line ended in. A line of the frame
    /// scrollback cut inside coloured text ends in them, and so does a line
    /// as wide as the terminal whose last cells are coloured.
    #[test]
    fn a_snapshot_resets_the_attributes_after_each_line() {
        let mut log = TestLog::new("a_snapshot_resets_the_attributes_after_each_line");
        let mut state = TerminalState::new_with_scrollback(3, 40, 100);
        // A 40-column frame of three lines: red on blue, cut at 20 below,
        // then two plain lines.
        state.process_data(
            format!("\x1b[31;44m{}\x1b[m\r\nplain\r\nend", "r".repeat(40)).as_bytes(),
        );
        state.process_data(b"\x1bc");
        state.resize(20, 3);
        // A line of the screen 20 columns wide ending on blue, then a plain line.
        state.process_data(format!("\x1b[44m{}\x1b[m\r\nafter", "b".repeat(20)).as_bytes());
        let total = state.total_output_lines_in_memory();
        let held: Vec<String> =
            (0..total).map(|i| state.line_content(InMemoryLineIndex(i))).collect();
        log.record(&format!("held lines: {held:?}"));
        assert_eq!(
            held[..5],
            [
                "r".repeat(40),
                "plain".to_string(),
                "end".to_string(),
                "b".repeat(20),
                "after".to_string()
            ]
        );
        let snapshot = state.snapshot_formatted();
        log.record(&format!(
            "snapshot: {:?}",
            String::from_utf8_lossy(&snapshot)
        ));
        let mut parser = vt100::Parser::new(u16::try_from(total).unwrap(), 20, 0);
        parser.process(&snapshot);
        let screen = parser.screen();
        let rows: Vec<String> = screen.rows(0, 20).collect();
        log.record(&format!("replayed rows: {rows:?}"));
        assert_eq!(
            rows[..5],
            held[..5]
                .iter()
                .map(|l| l.chars().take(20).collect::<String>())
                .collect::<Vec<_>>()
        );
        for (row, colours) in [
            (0, (vt100::Color::Idx(1), vt100::Color::Idx(4))),
            (3, (vt100::Color::Default, vt100::Color::Idx(4))),
        ] {
            for col in [0, 19] {
                let cell = screen.cell(row, col).unwrap();
                assert_eq!(
                    (cell.fgcolor(), cell.bgcolor()),
                    colours,
                    "row {row} col {col} keeps its colours; log {}",
                    log.path.display()
                );
            }
        }
        // The plain lines after them: their text and the blank cells past it.
        for row in [1, 4] {
            for col in [0, 10, 19] {
                let cell = screen.cell(row, col).unwrap();
                log.record(&format!(
                    "row {row} col {col}: fg {:?} bg {:?}",
                    cell.fgcolor(),
                    cell.bgcolor()
                ));
                assert_eq!(
                    (cell.fgcolor(), cell.bgcolor()),
                    (vt100::Color::Default, vt100::Color::Default),
                    "row {row} col {col} has the default colours; log {}",
                    log.path.display()
                );
            }
        }
    }

    /// At one column the cut keeps a frame line's first character, and
    /// leaves out a wide one, which does not fit: the snapshot still has one
    /// row per held line.
    #[test]
    fn a_snapshot_cut_to_one_column_leaves_out_a_wide_character() {
        let mut log = TestLog::new("a_snapshot_cut_to_one_column_leaves_out_a_wide_character");
        let mut state = TerminalState::new_with_scrollback(3, 10, 100);
        state.process_data("\u{4e2d}abc\r\nxyz".as_bytes());
        state.process_data(b"\x1bc");
        state.resize(1, 3);
        let total = state.total_output_lines_in_memory();
        let snapshot = state.snapshot_formatted();
        log.record(&format!(
            "snapshot: {:?}",
            String::from_utf8_lossy(&snapshot)
        ));
        let mut parser = vt100::Parser::new(u16::try_from(total).unwrap(), 1, 0);
        parser.process(&snapshot);
        let rows: Vec<String> = parser.screen().rows(0, 1).collect();
        log.record(&format!("replayed rows: {rows:?}"));
        let mut expected = vec![String::new(), "x".to_string()];
        expected.extend((2..total).map(|_| String::new()));
        assert_eq!(
            rows,
            expected,
            "one row per held line; log {}",
            log.path.display()
        );
    }

    /// A line holding an emoji cell the program kept apart from the cell
    /// before it (a skin-tone modifier written before its base) is formatted
    /// as a row on its own, and the formatter prints the base by moving back
    /// along the row. That move named the row's own index (row 1), so in the
    /// snapshot, replayed many rows high, the rest of the line was drawn
    /// over the first row and its own row was left short. Each line now
    /// stays on its row
    /// (`issues/2026-11-10-a-terminal-snapshot-replays-an-emoji-cell-kept-apart-onto-its-first-row.org`).
    #[test]
    fn a_snapshot_keeps_an_emoji_cell_kept_apart_on_its_own_row() {
        let mut log = TestLog::new("a_snapshot_keeps_an_emoji_cell_kept_apart_on_its_own_row");
        let mut state = TerminalState::new_with_scrollback(3, 20, 100);
        state.process_data("first\r\nsecond\r\n\x1b[3G\u{1f3fd}\x1b[1G\u{1f44d}".as_bytes());
        let total = state.total_output_lines_in_memory();
        let held: Vec<String> =
            (0..total).map(|i| state.line_content(InMemoryLineIndex(i))).collect();
        log.record(&format!("held lines: {held:?}"));
        assert_eq!(held, ["first", "second", "\u{1f44d}\u{1f3fd}"]);
        let snapshot = state.snapshot_formatted();
        log.record(&format!(
            "snapshot: {:?}",
            String::from_utf8_lossy(&snapshot)
        ));
        let mut parser = vt100::Parser::new(u16::try_from(total).unwrap(), 20, 0);
        parser.process(&snapshot);
        let rows: Vec<String> = parser.screen().rows(0, 20).collect();
        log.record(&format!("replayed rows: {rows:?}"));
        assert_eq!(
            rows,
            held,
            "one row per held line; log {}",
            log.path.display()
        );
        // The two cells stay apart on the replayed row, as on the screen.
        let cells: Vec<(String, bool)> = (0..4)
            .filter_map(|col| parser.screen().cell(2, col))
            .map(|cell| (cell.contents().to_string(), cell.is_wide()))
            .collect();
        assert_eq!(
            cells,
            [
                ("\u{1f44d}".to_string(), true),
                (String::new(), false),
                ("\u{1f3fd}".to_string(), true),
                (String::new(), false),
            ],
            "the base and the modifier apart; log {}",
            log.path.display()
        );
    }

    /// Antigravity CLI (`agy`) under `TERM=tmux-256color` emits ECMA-48
    /// `HPA` (`CSI Ps \``), `REP` (`CSI Ps b`), and `CBT` (`CSI Ps Z`) for
    /// banner alignment, markdown table padding, and cursor-back differential
    /// repaints. Dropping them desynchronizes the terminal model's cursor from
    /// the real terminal so subsequent relative repaints wrap across the right
    /// margin and corrupt rows.
    #[test]
    fn agy_cbt_hpa_and_rep_sequences_preserve_cursor_and_layout() {
        let mut log = TestLog::new("agy_cbt_hpa_and_rep_sequences_preserve_cursor_and_layout");
        let mut state = TerminalState::new_with_scrollback(10, 80, 100);

        state.process_data(
            concat!(
                "\x1b[6`\u{2584}\u{2580}\u{2580}\u{2584} \x1b[7bAntigravity CLI\r\n",
                "\x1b[5`\u{2580}\u{2580}\u{2580}\u{2580}\u{2580}\u{2580} \x1b[6buser@example.com\r\n",
                "| Item | \x1b[9b| Status |\r\n",
            )
            .as_bytes(),
        );

        state.process_data(
            concat!(
                "0123456789012345678901234567890123456789012345678901234567890123456789",
                "\x1b[9Z",
                "\x1b[2KRewritten cleanly at column 0 without wrapping",
                "\r\nNext line on row 4",
            )
            .as_bytes(),
        );

        state.process_data(
            concat!(
                "\r\n",
                "prefix: ..............................................................",
                "\x1b[8Z",
                "REPLACED",
            )
            .as_bytes(),
        );

        let rows: Vec<String> = state
            .parser()
            .screen()
            .rows(0, 80)
            .take(6)
            .map(|r| r.trim_end().to_string())
            .collect();
        log.record(&format!("rendered rows: {rows:#?}"));

        assert_eq!(
            rows[0],
            "     \u{2584}\u{2580}\u{2580}\u{2584}        Antigravity CLI",
            "HPA + REP align the first banner row; log {}",
            log.path.display()
        );
        assert_eq!(
            rows[1],
            "    \u{2580}\u{2580}\u{2580}\u{2580}\u{2580}\u{2580}       user@example.com",
            "HPA + REP align the second banner row; log {}",
            log.path.display()
        );
        assert_eq!(
            rows[2],
            "| Item |          | Status |",
            "REP pads markdown table columns; log {}",
            log.path.display()
        );
        assert_eq!(
            rows[3],
            "Rewritten cleanly at column 0 without wrapping",
            "CBT returns cursor to col 0 so repaint does not wrap; log {}",
            log.path.display()
        );
        assert_eq!(
            rows[4],
            "Next line on row 4",
            "subsequent row stays at row 4 without wrap shift; log {}",
            log.path.display()
        );
        assert_eq!(
            rows[5],
            "prefix: REPLACED......................................................",
            "CBT from col 70 lands on tab stop 8; log {}",
            log.path.display()
        );
    }
}
