// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Predictive local echo for `show-sandbox-execution`.
//!
//! The reducer keeps a small follower-side terminal model and is intentionally
//! conservative. The follower does not own the remote PTY's termios state, so
//! "cooked mode" prediction is limited to input bytes that are safe for a
//! normal line editor to echo: printable ASCII while the model is on the main
//! screen, outside application/mouse/bracketed-paste modes, outside active
//! escape/control sequences, and on the same modelled input line. See the
//! xterm bracketed paste sequences:
//! <https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h2-Bracketed-Paste-Mode>

use std::collections::VecDeque;
use std::time::Duration;
use vt100::MouseProtocolMode;

/// ANSI SGR used for bytes that exist only as a local prediction.
pub const PREDICTED_STYLE_PREFIX: &[u8] = b"\x1b[2;4m";
/// ANSI SGR reset after a predicted byte.
pub const STYLE_RESET: &[u8] = b"\x1b[0m";
/// Deterministic terminal bytes used to erase one predicted cell.
pub const ERASE_PREVIOUS_CELL: &[u8] = b"\x08 \x08";

const ESC: u8 = 0x1b;
const BEL: u8 = 0x07;
const BACKSPACE: u8 = 0x08;
const DELETE: u8 = 0x7f;
const BRACKETED_PASTE_START: &[u8] = b"\x1b[200~";
const BRACKETED_PASTE_END: &[u8] = b"\x1b[201~";

/// Command-line prediction mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum PredictionMode {
    /// Never render local predictions.
    Never,
    /// Enable predictions immediately, regardless of transport latency.
    Always,
    /// Enable predictions only when the follower is on a measured high-latency
    /// remote tunnel.
    Auto,
}

/// Transport class used by the auto activation gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PredictionTransport {
    /// Direct local session-socket UDS.
    Local,
    /// Daemon-mediated tunnel.
    RemoteViaDaemon,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingPrediction {
    byte: u8,
    position: CursorPosition,
    line_epoch: u64,
    created_at: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CursorPosition {
    row: u16,
    col: u16,
}

impl CursorPosition {
    fn advance_ascii(self, rows: u16, cols: u16) -> Option<Self> {
        if rows == 0 || cols == 0 || self.col.saturating_add(1) >= cols {
            return None;
        }

        Some(Self {
            row: self.row,
            col: self.col + 1,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TerminalModeFlags {
    alternate_screen_1047: bool,
    focus_events_1004: bool,
}

struct TerminalInputModel {
    parser: vt100::Parser,
    server_escape_sequence: Vec<u8>,
    mode_flags: TerminalModeFlags,
    line_epoch: u64,
}

impl std::fmt::Debug for TerminalInputModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalInputModel")
            .field("cursor", &self.cursor_position())
            .field("server_escape_active", &self.server_escape_active())
            .field("mode_flags", &self.mode_flags)
            .field("line_epoch", &self.line_epoch)
            .finish_non_exhaustive()
    }
}

impl TerminalInputModel {
    fn new() -> Self {
        Self {
            parser: vt100::Parser::new(24, 80, 0),
            server_escape_sequence: Vec::new(),
            mode_flags: TerminalModeFlags::default(),
            line_epoch: 0,
        }
    }

    fn process_server_bytes(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            let before = self.cursor_position();
            self.observe_server_escape_byte(byte);
            self.parser.process(&[byte]);
            let after = self.cursor_position();
            if cursor_movement_invalidates_input_line(byte, before, after) {
                self.line_epoch = self.line_epoch.wrapping_add(1);
            }
        }
    }

    fn can_predict_printable_input(&self) -> bool {
        let screen = self.parser.screen();
        !self.server_escape_active()
            && !screen.alternate_screen()
            && !self.mode_flags.alternate_screen_1047
            && !screen.application_cursor()
            && !screen.application_keypad()
            && !screen.hide_cursor()
            && !screen.bracketed_paste()
            && screen.mouse_protocol_mode() == MouseProtocolMode::None
            && !self.mode_flags.focus_events_1004
    }

    fn server_byte_starts_printable_cell(&self, byte: u8) -> bool {
        !self.server_escape_active() && is_predictable_printable_ascii(byte)
    }

    fn cursor_position(&self) -> CursorPosition {
        let (row, col) = self.parser.screen().cursor_position();
        CursorPosition { row, col }
    }

    fn size(&self) -> (u16, u16) {
        self.parser.screen().size()
    }

    fn server_escape_active(&self) -> bool {
        !self.server_escape_sequence.is_empty()
    }

    fn observe_server_escape_byte(&mut self, byte: u8) {
        if self.server_escape_sequence.is_empty() {
            if byte == ESC {
                self.server_escape_sequence.push(byte);
            }
            return;
        }

        self.server_escape_sequence.push(byte);
        if escape_sequence_complete(&self.server_escape_sequence) {
            apply_completed_escape_sequence(&self.server_escape_sequence, &mut self.mode_flags);
            self.server_escape_sequence.clear();
        }
    }
}

/// Configuration for the pure reducer.
#[derive(Clone, Copy, Debug)]
pub struct PredictiveEchoConfig {
    /// Old predictions are treated as stale; a later server byte then wins and
    /// clears them instead of being promoted.
    pub max_prediction_age: Duration,
}

impl Default for PredictiveEchoConfig {
    fn default() -> Self {
        Self {
            max_prediction_age: Duration::from_secs(2),
        }
    }
}

/// Pure predictive-echo reducer.
#[derive(Debug)]
pub struct PredictiveEcho {
    enabled: bool,
    config: PredictiveEchoConfig,
    pending: VecDeque<PendingPrediction>,
    local_escape_sequence: Vec<u8>,
    local_bracketed_paste: bool,
    terminal: TerminalInputModel,
}

impl PredictiveEcho {
    /// Create a reducer. A disabled reducer passes server bytes through and
    /// never emits local prediction bytes.
    pub fn new(enabled: bool, config: PredictiveEchoConfig) -> Self {
        Self {
            enabled,
            config,
            pending: VecDeque::new(),
            local_escape_sequence: Vec::new(),
            local_bracketed_paste: false,
            terminal: TerminalInputModel::new(),
        }
    }

    /// Handle local input bytes before they are forwarded to the server.
    ///
    /// Returns terminal bytes that should be written locally immediately.
    /// The original input bytes must still be forwarded unchanged.
    pub fn handle_local_input(&mut self, bytes: &[u8], now: Duration) -> Vec<u8> {
        if !self.enabled {
            return Vec::new();
        }

        let mut out = Vec::new();
        for &byte in bytes {
            if self.consume_local_escape_byte(byte) {
                continue;
            }

            if byte == ESC {
                out.extend(self.flush_pending_predictions());
                self.local_escape_sequence.push(byte);
                continue;
            }

            if self.local_bracketed_paste {
                continue;
            }

            if byte == BACKSPACE || byte == DELETE {
                if self.pending.pop_back().is_some() {
                    out.extend_from_slice(ERASE_PREVIOUS_CELL);
                }
                continue;
            }

            if is_predictable_printable_ascii(byte) {
                if !self.terminal.can_predict_printable_input() {
                    continue;
                }

                let Some(position) = self.next_prediction_position() else {
                    continue;
                };
                self.pending.push_back(PendingPrediction {
                    byte,
                    position,
                    line_epoch: self.terminal.line_epoch,
                    created_at: now,
                });
                append_predicted_byte(&mut out, byte);
            }
        }
        out
    }

    /// Reconcile server PTY bytes against pending local predictions.
    ///
    /// Matching bytes are consumed and rendered in normal style at their
    /// predicted cursor position. On the first mismatch, wrong-position echo,
    /// or stale prediction, all remaining predictions for the line are erased
    /// and the server bytes are rendered unchanged.
    pub fn reconcile_server_bytes(&mut self, bytes: &[u8], now: Duration) -> Vec<u8> {
        if !self.enabled {
            return bytes.to_vec();
        }

        if self.pending.is_empty() {
            self.terminal.process_server_bytes(bytes);
            return bytes.to_vec();
        }

        let mut out = Vec::new();
        let mut index = 0;
        while index < bytes.len() {
            if self.pending.is_empty() {
                self.terminal.process_server_bytes(&bytes[index..]);
                out.extend_from_slice(&bytes[index..]);
                break;
            }

            let expected = self.pending.front().expect("pending checked above before reconcile");
            let age = now.saturating_sub(expected.created_at);
            let cursor = self.terminal.cursor_position();
            if expected.byte == bytes[index]
                && expected.position == cursor
                && expected.line_epoch == self.terminal.line_epoch
                && age <= self.config.max_prediction_age
                && self.terminal.server_byte_starts_printable_cell(bytes[index])
            {
                out.extend(self.promote_head_prediction());
                self.terminal.process_server_bytes(&bytes[index..index + 1]);
                index += 1;
            } else {
                out.extend(self.flush_pending_predictions());
                self.terminal.process_server_bytes(&bytes[index..]);
                out.extend_from_slice(&bytes[index..]);
                break;
            }
        }

        out
    }

    fn consume_local_escape_byte(&mut self, byte: u8) -> bool {
        if self.local_escape_sequence.is_empty() {
            return false;
        }

        self.local_escape_sequence.push(byte);
        if escape_sequence_complete(&self.local_escape_sequence) {
            if self.local_escape_sequence == BRACKETED_PASTE_START {
                self.local_bracketed_paste = true;
            } else if self.local_escape_sequence == BRACKETED_PASTE_END {
                self.local_bracketed_paste = false;
            }
            self.local_escape_sequence.clear();
        }
        true
    }

    fn next_prediction_position(&self) -> Option<CursorPosition> {
        let (rows, cols) = self.terminal.size();
        let position = if let Some(last) = self.pending.back() {
            last.position.advance_ascii(rows, cols)?
        } else {
            self.terminal.cursor_position()
        };

        position.advance_ascii(rows, cols).map(|_| position)
    }

    fn promote_head_prediction(&mut self) -> Vec<u8> {
        let pending_len = self.pending.len();
        let confirmed = self
            .pending
            .pop_front()
            .expect("promote called only when a prediction is pending");

        let mut out = Vec::new();
        append_backspaces(&mut out, pending_len);
        out.push(confirmed.byte);
        for prediction in &self.pending {
            append_predicted_byte(&mut out, prediction.byte);
        }
        out
    }

    fn flush_pending_predictions(&mut self) -> Vec<u8> {
        let pending_len = self.pending.len();
        self.pending.clear();

        let mut out = Vec::new();
        append_backspaces(&mut out, pending_len);
        out.extend(std::iter::repeat_n(b' ', pending_len));
        append_backspaces(&mut out, pending_len);
        out
    }
}

/// Resolve whether predictions should be active for this follower.
pub fn prediction_enabled_for(
    mode: PredictionMode,
    transport: PredictionTransport,
    measured_rtt: Option<Duration>,
    threshold: Duration,
) -> bool {
    match mode {
        PredictionMode::Never => false,
        PredictionMode::Always => true,
        PredictionMode::Auto => {
            transport == PredictionTransport::RemoteViaDaemon
                && measured_rtt.is_some_and(|rtt| rtt >= threshold)
        }
    }
}

fn append_predicted_byte(out: &mut Vec<u8>, byte: u8) {
    out.extend_from_slice(PREDICTED_STYLE_PREFIX);
    out.push(byte);
    out.extend_from_slice(STYLE_RESET);
}

fn append_backspaces(out: &mut Vec<u8>, count: usize) {
    out.extend(std::iter::repeat_n(b'\x08', count));
}

fn is_predictable_printable_ascii(byte: u8) -> bool {
    (0x20..=0x7e).contains(&byte)
}

fn cursor_movement_invalidates_input_line(
    byte: u8,
    before: CursorPosition,
    after: CursorPosition,
) -> bool {
    matches!(byte, b'\r' | b'\n' | 0x0b | 0x0c) || before.row != after.row || after.col < before.col
}

fn escape_sequence_complete(bytes: &[u8]) -> bool {
    if bytes.len() < 2 || bytes[0] != ESC {
        return false;
    }

    match bytes[1] {
        b'[' => bytes.len() > 2 && (0x40..=0x7e).contains(bytes.last().expect("len > 2")),
        b']' => bytes.last() == Some(&BEL) || bytes.ends_with(b"\x1b\\") || bytes.len() > 128,
        _ => true,
    }
}

fn apply_completed_escape_sequence(bytes: &[u8], mode_flags: &mut TerminalModeFlags) {
    if bytes.len() < 5
        || bytes[0] != ESC
        || bytes[1] != b'['
        || bytes[2] != b'?'
        || !matches!(bytes.last(), Some(b'h' | b'l'))
    {
        return;
    }

    let set = bytes.last() == Some(&b'h');
    for mode in bytes[3..bytes.len() - 1].split(|byte| matches!(byte, b';' | b':')) {
        match parse_u16_ascii(mode) {
            Some(1004) => mode_flags.focus_events_1004 = set,
            Some(1047) => mode_flags.alternate_screen_1047 = set,
            _ => {}
        }
    }
}

fn parse_u16_ascii(bytes: &[u8]) -> Option<u16> {
    if bytes.is_empty() {
        return None;
    }

    let mut value = 0u16;
    for &byte in bytes {
        let digit = byte.checked_sub(b'0')?;
        if digit > 9 {
            return None;
        }
        value = value.checked_mul(10)?.checked_add(u16::from(digit))?;
    }
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reducer() -> PredictiveEcho {
        PredictiveEcho::new(true, PredictiveEchoConfig::default())
    }

    fn predicted(byte: u8) -> Vec<u8> {
        let mut out = Vec::new();
        append_predicted_byte(&mut out, byte);
        out
    }

    fn cursor(row: u16, col: u16) -> CursorPosition {
        CursorPosition { row, col }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn printable_ascii_renders_immediately_and_tracks_timestamp() {
        let mut echo = reducer();
        let now = Duration::from_millis(42);

        assert_eq!(echo.reconcile_server_bytes(b"> ", now), b"> ");
        assert_eq!(echo.handle_local_input(b"a", now), predicted(b'a'));
        assert_eq!(echo.pending.len(), 1);
        assert_eq!(
            echo.pending.front(),
            Some(&PendingPrediction {
                byte: b'a',
                position: cursor(0, 2),
                line_epoch: 0,
                created_at: now
            })
        );
        assert_eq!(echo.terminal.cursor_position(), cursor(0, 2));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn bracketed_paste_escape_and_rawish_modes_do_not_predict() {
        let mut echo = reducer();
        let now = Duration::from_millis(1);

        assert!(echo.handle_local_input(b"\n\t", now).is_empty());
        assert!(echo.handle_local_input(b"\x1b[D", now).is_empty());
        assert!(echo.handle_local_input(b"\x1b[200~pasted\x1b[201~", now).is_empty());
        assert!(echo.pending.is_empty());

        let mut echo = reducer();
        assert_eq!(echo.reconcile_server_bytes(b"\x1b[", now), b"\x1b[");
        assert!(echo.handle_local_input(b"a", now).is_empty());
        assert!(echo.pending.is_empty());

        for sequence in [
            b"\x1b[?1049h".as_slice(),
            b"\x1b[?1047h".as_slice(),
            b"\x1b[?1h".as_slice(),
            b"\x1b[?1000h".as_slice(),
            b"\x1b[?1004h".as_slice(),
            b"\x1b[?2004h".as_slice(),
        ] {
            let mut echo = reducer();
            assert_eq!(echo.reconcile_server_bytes(sequence, now), sequence);
            assert!(
                echo.handle_local_input(b"a", now).is_empty(),
                "sequence {sequence:?} must disable local prediction"
            );
            assert!(echo.pending.is_empty());
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn backspace_removes_last_pending_prediction() {
        let mut echo = reducer();
        let now = Duration::from_millis(1);

        let _ = echo.handle_local_input(b"ab", now);
        assert_eq!(echo.handle_local_input(&[DELETE], now), ERASE_PREVIOUS_CELL);
        assert_eq!(echo.pending.len(), 1);
        assert_eq!(echo.pending.back().map(|p| p.byte), Some(b'a'));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn matching_server_echo_promotes_prediction_without_duplication() {
        let mut echo = reducer();
        let now = Duration::from_millis(1);

        assert_eq!(echo.reconcile_server_bytes(b"> ", now), b"> ");
        let _ = echo.handle_local_input(b"a", now);
        assert_eq!(echo.reconcile_server_bytes(b"a", now), b"\x08a");
        assert!(echo.pending.is_empty());
        assert_eq!(echo.terminal.cursor_position(), cursor(0, 3));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn same_byte_at_different_cursor_position_does_not_confirm_prediction() {
        let mut echo = reducer();
        let now = Duration::from_millis(1);

        let _ = echo.handle_local_input(b"a", now);
        echo.pending.front_mut().expect("prediction was queued").position = cursor(0, 1);

        assert_eq!(echo.reconcile_server_bytes(b"a", now), b"\x08 \x08a");
        assert!(echo.pending.is_empty());
        assert_eq!(echo.terminal.cursor_position(), cursor(0, 1));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn promoting_first_prediction_rerenders_remaining_predictions() {
        let mut echo = reducer();
        let now = Duration::from_millis(1);

        let _ = echo.handle_local_input(b"abc", now);

        let mut expected = b"\x08\x08\x08a".to_vec();
        expected.extend(predicted(b'b'));
        expected.extend(predicted(b'c'));
        assert_eq!(echo.reconcile_server_bytes(b"a", now), expected);
        assert_eq!(
            echo.pending.iter().map(|p| p.byte).collect::<Vec<_>>(),
            b"bc"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn divergence_erases_predictions_and_renders_server_bytes() {
        let mut echo = reducer();
        let now = Duration::from_millis(1);

        let _ = echo.handle_local_input(b"ab", now);
        assert_eq!(
            echo.reconcile_server_bytes(b"x", now),
            b"\x08\x08  \x08\x08x"
        );
        assert!(echo.pending.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn stale_prediction_diverges_even_if_value_matches() {
        let mut echo = PredictiveEcho::new(
            true,
            PredictiveEchoConfig {
                max_prediction_age: Duration::from_millis(10),
            },
        );

        let _ = echo.handle_local_input(b"a", Duration::from_millis(1));
        assert_eq!(
            echo.reconcile_server_bytes(b"a", Duration::from_millis(20)),
            b"\x08 \x08a"
        );
        assert!(echo.pending.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn auto_gate_requires_remote_transport_and_rtt_at_or_above_threshold() {
        let threshold = Duration::from_millis(15);

        assert!(prediction_enabled_for(
            PredictionMode::Always,
            PredictionTransport::Local,
            None,
            threshold
        ));
        assert!(!prediction_enabled_for(
            PredictionMode::Never,
            PredictionTransport::RemoteViaDaemon,
            Some(Duration::from_millis(100)),
            threshold
        ));
        assert!(!prediction_enabled_for(
            PredictionMode::Auto,
            PredictionTransport::Local,
            Some(Duration::from_millis(100)),
            threshold
        ));
        assert!(!prediction_enabled_for(
            PredictionMode::Auto,
            PredictionTransport::RemoteViaDaemon,
            Some(Duration::from_millis(5)),
            threshold
        ));
        assert!(prediction_enabled_for(
            PredictionMode::Auto,
            PredictionTransport::RemoteViaDaemon,
            Some(Duration::from_millis(100)),
            threshold
        ));
    }
}
