// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Predictive local echo for `show-sandbox-execution`.
//!
//! The reducer is intentionally byte-oriented and conservative. The follower
//! does not own the remote PTY's termios state, so "cooked mode" prediction is
//! limited to input bytes that are safe for a normal line editor to echo:
//! printable ASCII outside escape/control sequences and outside bracketed
//! paste. See the xterm bracketed paste sequences:
//! <https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h2-Bracketed-Paste-Mode>

use std::collections::VecDeque;
use std::time::Duration;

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
    created_at: Duration,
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
    escape_sequence: Vec<u8>,
    bracketed_paste: bool,
}

impl PredictiveEcho {
    /// Create a reducer. A disabled reducer passes server bytes through and
    /// never emits local prediction bytes.
    pub fn new(enabled: bool, config: PredictiveEchoConfig) -> Self {
        Self {
            enabled,
            config,
            pending: VecDeque::new(),
            escape_sequence: Vec::new(),
            bracketed_paste: false,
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
            if self.consume_escape_byte(byte) {
                continue;
            }

            if byte == ESC {
                self.escape_sequence.push(byte);
                continue;
            }

            if self.bracketed_paste {
                continue;
            }

            if byte == BACKSPACE || byte == DELETE {
                if self.pending.pop_back().is_some() {
                    out.extend_from_slice(ERASE_PREVIOUS_CELL);
                }
                continue;
            }

            if is_predictable_printable_ascii(byte) {
                self.pending.push_back(PendingPrediction {
                    byte,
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
    /// predicted position. On the first mismatch or stale prediction, all
    /// remaining predictions are erased and the server bytes are rendered
    /// unchanged.
    pub fn reconcile_server_bytes(&mut self, bytes: &[u8], now: Duration) -> Vec<u8> {
        if !self.enabled || self.pending.is_empty() {
            return bytes.to_vec();
        }

        let mut out = Vec::new();
        let mut index = 0;
        while index < bytes.len() {
            if self.pending.is_empty() {
                out.extend_from_slice(&bytes[index..]);
                break;
            }

            let expected = self.pending.front().expect("pending checked above before reconcile");
            let age = now.saturating_sub(expected.created_at);
            if expected.byte == bytes[index] && age <= self.config.max_prediction_age {
                out.extend(self.promote_head_prediction());
                index += 1;
            } else {
                out.extend(self.flush_pending_predictions());
                out.extend_from_slice(&bytes[index..]);
                break;
            }
        }

        out
    }

    fn consume_escape_byte(&mut self, byte: u8) -> bool {
        if self.escape_sequence.is_empty() {
            return false;
        }

        self.escape_sequence.push(byte);
        if escape_sequence_complete(&self.escape_sequence) {
            if self.escape_sequence == BRACKETED_PASTE_START {
                self.bracketed_paste = true;
            } else if self.escape_sequence == BRACKETED_PASTE_END {
                self.bracketed_paste = false;
            }
            self.escape_sequence.clear();
        }
        true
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

    #[test]
    fn printable_ascii_renders_immediately_and_tracks_timestamp() {
        let mut echo = reducer();
        let now = Duration::from_millis(42);

        assert_eq!(echo.handle_local_input(b"a", now), predicted(b'a'));
        assert_eq!(echo.pending.len(), 1);
        assert_eq!(
            echo.pending.front(),
            Some(&PendingPrediction {
                byte: b'a',
                created_at: now
            })
        );
    }

    #[test]
    fn control_escape_arrow_and_bracketed_paste_bytes_are_not_predicted() {
        let mut echo = reducer();
        let now = Duration::from_millis(1);

        assert!(echo.handle_local_input(b"\n\t", now).is_empty());
        assert!(echo.handle_local_input(b"\x1b[D", now).is_empty());
        assert!(echo.handle_local_input(b"\x1b[200~pasted\x1b[201~", now).is_empty());
        assert!(echo.pending.is_empty());
    }

    #[test]
    fn backspace_removes_last_pending_prediction() {
        let mut echo = reducer();
        let now = Duration::from_millis(1);

        let _ = echo.handle_local_input(b"ab", now);
        assert_eq!(echo.handle_local_input(&[DELETE], now), ERASE_PREVIOUS_CELL);
        assert_eq!(echo.pending.len(), 1);
        assert_eq!(echo.pending.back().map(|p| p.byte), Some(b'a'));
    }

    #[test]
    fn matching_server_echo_promotes_prediction_without_duplication() {
        let mut echo = reducer();
        let now = Duration::from_millis(1);

        let _ = echo.handle_local_input(b"a", now);
        assert_eq!(echo.reconcile_server_bytes(b"a", now), b"\x08a");
        assert!(echo.pending.is_empty());
    }

    #[test]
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
