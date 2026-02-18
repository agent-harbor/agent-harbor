// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pure decision functions for event routing in the session viewer/recorder.
//!
//! The session viewer event loop (record.rs) handles crossterm events and
//! routes them to one of several destinations:
//!
//! 1. **Session viewer**: scroll, search, key shortcuts handled locally
//! 2. **Agent PTY**: interactive input forwarded to the agent process
//! 3. **Task entry overlay**: instruction editing when overlay is visible
//!
//! This module extracts the *decision logic* into pure, testable functions
//! that are independent of async runtime, terminal state, and PTY handles.
//! The event loop in record.rs calls these functions and then executes the
//! resulting action.

/// Where a scroll event should be routed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollRouting {
    /// The session viewer has captured frame scrollback — scroll through
    /// the viewer's internal buffer. `is_up` indicates the direction.
    LocalViewer { is_up: bool },

    /// No local scrollback exists (TUI agent manages its own viewport).
    /// Forward the scroll as PageUp/PageDown to the agent PTY.
    ForwardToPty { is_up: bool },
}

/// Determine where a scroll event (mouse wheel or Ctrl+Up/Down from tmux
/// WheelUpPane/WheelDownPane) should be routed.
///
/// When the session viewer has accumulated scrollback beyond the visible
/// viewport (from frame boundary captures), scrolling is handled locally.
/// When there's no scrollback (fresh TUI agent before any frame boundaries),
/// the scroll is forwarded to the agent PTY as PageUp/PageDown so the agent
/// can scroll internally.
///
/// # Arguments
///
/// * `total_output_lines` - Total lines in the session viewer's memory
///   (including frame scrollback). From `TerminalState::total_output_lines_in_memory()`.
/// * `terminal_rows` - Visible rows in the session viewer viewport.
/// * `is_up` - Direction: `true` for scroll up / Ctrl+Up, `false` for down.
pub fn route_scroll(total_output_lines: usize, terminal_rows: u16, is_up: bool) -> ScrollRouting {
    let has_local_scrollback = total_output_lines > terminal_rows as usize;
    if has_local_scrollback {
        ScrollRouting::LocalViewer { is_up }
    } else {
        ScrollRouting::ForwardToPty { is_up }
    }
}

/// The byte sequence to send to the agent PTY when forwarding a scroll event.
///
/// Maps scroll direction to standard ANSI escape sequences:
/// - Up → PageUp (ESC[5~)
/// - Down → PageDown (ESC[6~)
pub fn scroll_forward_sequence(is_up: bool) -> &'static [u8] {
    if is_up {
        b"\x1b[5~" // PageUp
    } else {
        b"\x1b[6~" // PageDown
    }
}

/// Recognized navigation escape sequences for headless stdin forwarding.
///
/// In headless mode (non-interactive arena), the session viewer has no
/// crossterm event reader. tmux's WheelUpPane/WheelDownPane bindings
/// send Ctrl+Up/Down which arrives as raw bytes on stdin. This parser
/// extracts only recognized navigation sequences, discarding everything
/// else to prevent arbitrary input injection.
///
/// References:
/// - Ctrl+Up:   ESC[1;5A  (xterm modified key, modifier 5 = Ctrl)
/// - Ctrl+Down: ESC[1;5B
/// - PageUp:    ESC[5~    (standard vt220)
/// - PageDown:  ESC[6~
pub const CTRL_UP: &[u8] = b"\x1b[1;5A";
pub const CTRL_DOWN: &[u8] = b"\x1b[1;5B";
pub const PAGE_UP: &[u8] = b"\x1b[5~";
pub const PAGE_DOWN: &[u8] = b"\x1b[6~";

/// Maximum length of any recognized escape sequence. Used to determine
/// when a partial ESC at the end of a read buffer might still complete.
const MAX_SEQ_LEN: usize = 6; // ESC[1;5A = 6 bytes

/// Extract recognized navigation escape sequences from a raw byte buffer.
///
/// Scans `buf` for known navigation sequences (Ctrl+Up, Ctrl+Down,
/// PageUp, PageDown) and returns them in order. Non-matching bytes
/// are silently discarded.
///
/// Returns `(sequences, consumed)` where:
/// - `sequences`: list of matched escape sequences as byte slices
/// - `consumed`: number of bytes consumed from the front of `buf`.
///   Bytes after `consumed` may be a partial escape sequence that needs
///   more data — the caller should retain them for the next read.
///
/// # Example
///
/// ```
/// use ah_tui::event_routing::{extract_navigation_sequences, CTRL_UP, PAGE_DOWN};
///
/// let buf = b"\x1b[1;5Ajunk\x1b[6~";
/// let (seqs, consumed) = extract_navigation_sequences(buf);
/// assert_eq!(seqs, vec![CTRL_UP, PAGE_DOWN]);
/// assert_eq!(consumed, buf.len());
/// ```
pub fn extract_navigation_sequences(buf: &[u8]) -> (Vec<&'static [u8]>, usize) {
    let mut sequences = Vec::new();
    let mut i = 0;

    while i < buf.len() {
        let remaining = &buf[i..];

        let matched = if remaining.starts_with(CTRL_UP) {
            Some(CTRL_UP)
        } else if remaining.starts_with(CTRL_DOWN) {
            Some(CTRL_DOWN)
        } else if remaining.starts_with(PAGE_UP) {
            Some(PAGE_UP)
        } else if remaining.starts_with(PAGE_DOWN) {
            Some(PAGE_DOWN)
        } else {
            None
        };

        if let Some(seq) = matched {
            sequences.push(seq);
            i += seq.len();
        } else if remaining[0] == 0x1b && remaining.len() < MAX_SEQ_LEN {
            // Possible partial escape sequence at end of buffer.
            // Stop consuming — caller should retain remaining bytes
            // and append more data before re-scanning.
            break;
        } else {
            // Not a recognized sequence; skip this byte.
            i += 1;
        }
    }

    (sequences, i)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::SystemTime;

    struct TestLog {
        file: std::fs::File,
        path: std::path::PathBuf,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let mut dir = std::env::temp_dir();
            dir.push("ah_tui_logs");
            std::fs::create_dir_all(&dir).expect("create log directory");

            let timestamp =
                SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("valid time");
            let file_name = format!(
                "{}_{}_{}.log",
                test_name,
                std::process::id(),
                timestamp.as_nanos()
            );
            dir.push(file_name);
            let file = std::fs::File::create(&dir).expect("create log file");
            Self { file, path: dir }
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log: {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    // ---- route_scroll tests ----

    /// DS-086: When the session viewer has frame scrollback beyond the visible
    /// viewport, scroll events must be routed to the local viewer.
    #[test]
    fn scroll_routes_locally_when_scrollback_exceeds_viewport() {
        let mut log = TestLog::new("scroll_routes_locally_when_scrollback_exceeds_viewport");
        // 100 lines of output, 24 rows visible → scrollback exists
        let result = route_scroll(100, 24, true);
        let _ = writeln!(log.file, "result={result:?}");
        assert_eq!(result, ScrollRouting::LocalViewer { is_up: true });

        let result_down = route_scroll(100, 24, false);
        let _ = writeln!(log.file, "result_down={result_down:?}");
        assert_eq!(result_down, ScrollRouting::LocalViewer { is_up: false });
    }

    /// DS-086: When there's no scrollback (TUI agent managing its own viewport),
    /// scroll events must be forwarded to the agent PTY as PageUp/PageDown.
    #[test]
    fn scroll_forwards_to_pty_when_no_scrollback() {
        let mut log = TestLog::new("scroll_forwards_to_pty_when_no_scrollback");
        // 20 lines of output, 24 rows visible → no scrollback
        let result = route_scroll(20, 24, true);
        let _ = writeln!(log.file, "result={result:?}");
        assert_eq!(result, ScrollRouting::ForwardToPty { is_up: true });

        let result_down = route_scroll(20, 24, false);
        let _ = writeln!(log.file, "result_down={result_down:?}");
        assert_eq!(result_down, ScrollRouting::ForwardToPty { is_up: false });
    }

    /// Boundary: when output lines exactly equal viewport rows, there's no
    /// scrollback — all content fits on screen.
    #[test]
    fn scroll_at_exact_boundary_forwards_to_pty() {
        let mut log = TestLog::new("scroll_at_exact_boundary_forwards_to_pty");
        let result = route_scroll(24, 24, true);
        let _ = writeln!(log.file, "result={result:?}");
        assert_eq!(result, ScrollRouting::ForwardToPty { is_up: true });
    }

    /// Boundary: when output lines are one more than viewport rows, scrollback
    /// exists and scrolling should be handled locally.
    #[test]
    fn scroll_at_one_past_boundary_routes_locally() {
        let mut log = TestLog::new("scroll_at_one_past_boundary_routes_locally");
        let result = route_scroll(25, 24, true);
        let _ = writeln!(log.file, "result={result:?}");
        assert_eq!(result, ScrollRouting::LocalViewer { is_up: true });
    }

    /// Edge case: zero output lines (agent hasn't produced any output yet).
    #[test]
    fn scroll_with_zero_output_forwards_to_pty() {
        let mut log = TestLog::new("scroll_with_zero_output_forwards_to_pty");
        let result = route_scroll(0, 24, true);
        let _ = writeln!(log.file, "result={result:?}");
        assert_eq!(result, ScrollRouting::ForwardToPty { is_up: true });
    }

    /// Edge case: zero terminal rows (degenerate viewport).
    #[test]
    fn scroll_with_zero_terminal_rows_routes_locally() {
        let mut log = TestLog::new("scroll_with_zero_terminal_rows_routes_locally");
        // Even 1 line of output > 0 rows → scrollback exists
        let result = route_scroll(1, 0, true);
        let _ = writeln!(log.file, "result={result:?}");
        assert_eq!(result, ScrollRouting::LocalViewer { is_up: true });
    }

    // ---- scroll_forward_sequence tests ----

    #[test]
    fn scroll_forward_up_is_page_up() {
        let mut log = TestLog::new("scroll_forward_up_is_page_up");
        let seq = scroll_forward_sequence(true);
        let _ = writeln!(log.file, "seq={seq:?}");
        assert_eq!(seq, b"\x1b[5~");
    }

    #[test]
    fn scroll_forward_down_is_page_down() {
        let mut log = TestLog::new("scroll_forward_down_is_page_down");
        let seq = scroll_forward_sequence(false);
        let _ = writeln!(log.file, "seq={seq:?}");
        assert_eq!(seq, b"\x1b[6~");
    }

    // ---- extract_navigation_sequences tests ----

    /// Single recognized sequence in the buffer.
    #[test]
    fn extract_single_ctrl_up() {
        let mut log = TestLog::new("extract_single_ctrl_up");
        let buf = b"\x1b[1;5A";
        let (seqs, consumed) = extract_navigation_sequences(buf);
        let _ = writeln!(log.file, "seqs={seqs:?}, consumed={consumed}");
        assert_eq!(seqs, vec![CTRL_UP]);
        assert_eq!(consumed, 6);
    }

    #[test]
    fn extract_single_ctrl_down() {
        let mut log = TestLog::new("extract_single_ctrl_down");
        let buf = b"\x1b[1;5B";
        let (seqs, consumed) = extract_navigation_sequences(buf);
        let _ = writeln!(log.file, "seqs={seqs:?}, consumed={consumed}");
        assert_eq!(seqs, vec![CTRL_DOWN]);
        assert_eq!(consumed, 6);
    }

    #[test]
    fn extract_single_page_up() {
        let mut log = TestLog::new("extract_single_page_up");
        let buf = b"\x1b[5~";
        let (seqs, consumed) = extract_navigation_sequences(buf);
        let _ = writeln!(log.file, "seqs={seqs:?}, consumed={consumed}");
        assert_eq!(seqs, vec![PAGE_UP]);
        assert_eq!(consumed, 4);
    }

    #[test]
    fn extract_single_page_down() {
        let mut log = TestLog::new("extract_single_page_down");
        let buf = b"\x1b[6~";
        let (seqs, consumed) = extract_navigation_sequences(buf);
        let _ = writeln!(log.file, "seqs={seqs:?}, consumed={consumed}");
        assert_eq!(seqs, vec![PAGE_DOWN]);
        assert_eq!(consumed, 4);
    }

    /// Multiple recognized sequences concatenated.
    #[test]
    fn extract_multiple_sequences() {
        let mut log = TestLog::new("extract_multiple_sequences");
        // Ctrl+Up + PageDown + Ctrl+Down
        let mut buf = Vec::new();
        buf.extend_from_slice(CTRL_UP);
        buf.extend_from_slice(PAGE_DOWN);
        buf.extend_from_slice(CTRL_DOWN);
        let (seqs, consumed) = extract_navigation_sequences(&buf);
        let _ = writeln!(log.file, "seqs={seqs:?}, consumed={consumed}");
        assert_eq!(seqs, vec![CTRL_UP, PAGE_DOWN, CTRL_DOWN]);
        assert_eq!(consumed, buf.len());
    }

    /// Junk bytes between recognized sequences are skipped.
    #[test]
    fn extract_skips_junk_between_sequences() {
        let mut log = TestLog::new("extract_skips_junk_between_sequences");
        let mut buf = Vec::new();
        buf.extend_from_slice(b"garbage");
        buf.extend_from_slice(CTRL_UP);
        buf.extend_from_slice(b"more junk");
        buf.extend_from_slice(PAGE_DOWN);
        let (seqs, consumed) = extract_navigation_sequences(&buf);
        let _ = writeln!(log.file, "seqs={seqs:?}, consumed={consumed}");
        assert_eq!(seqs, vec![CTRL_UP, PAGE_DOWN]);
        assert_eq!(consumed, buf.len());
    }

    /// Empty buffer produces no sequences.
    #[test]
    fn extract_empty_buffer() {
        let mut log = TestLog::new("extract_empty_buffer");
        let buf: &[u8] = b"";
        let (seqs, consumed) = extract_navigation_sequences(buf);
        let _ = writeln!(log.file, "seqs={seqs:?}, consumed={consumed}");
        assert!(seqs.is_empty());
        assert_eq!(consumed, 0);
    }

    /// Pure junk (no escape sequences) — consumed entirely, no sequences.
    #[test]
    fn extract_pure_junk() {
        let mut log = TestLog::new("extract_pure_junk");
        let buf = b"hello world 12345";
        let (seqs, consumed) = extract_navigation_sequences(buf);
        let _ = writeln!(log.file, "seqs={seqs:?}, consumed={consumed}");
        assert!(seqs.is_empty());
        assert_eq!(consumed, buf.len());
    }

    /// Partial escape sequence at end of buffer — retained for next read.
    #[test]
    fn extract_partial_escape_at_end_retained() {
        let mut log = TestLog::new("extract_partial_escape_at_end_retained");
        // Ctrl+Up (complete) followed by partial ESC[1;5 (5 bytes of a 6-byte sequence)
        let mut buf = Vec::new();
        buf.extend_from_slice(CTRL_UP);
        buf.extend_from_slice(b"\x1b[1;5"); // partial Ctrl+Down missing final 'B'
        let (seqs, consumed) = extract_navigation_sequences(&buf);
        let _ = writeln!(
            log.file,
            "seqs={seqs:?}, consumed={consumed}, buf_len={}",
            buf.len()
        );
        assert_eq!(seqs, vec![CTRL_UP]);
        // Only the complete sequence is consumed; the partial 5 bytes remain
        assert_eq!(consumed, 6);
    }

    /// Partial ESC alone at end of buffer — retained.
    #[test]
    fn extract_lone_esc_at_end_retained() {
        let mut log = TestLog::new("extract_lone_esc_at_end_retained");
        let buf = b"\x1b";
        let (seqs, consumed) = extract_navigation_sequences(buf);
        let _ = writeln!(log.file, "seqs={seqs:?}, consumed={consumed}");
        assert!(seqs.is_empty());
        assert_eq!(consumed, 0);
    }

    /// Unrecognized escape sequence (e.g., ESC[A without modifier) is skipped.
    #[test]
    fn extract_unrecognized_escape_skipped() {
        let mut log = TestLog::new("extract_unrecognized_escape_skipped");
        // ESC[A = plain Up arrow (no modifier) — 3 bytes, won't match partial check
        // since len(3) < MAX_SEQ_LEN(6), BUT it starts with ESC and remaining.len() < 6
        // Wait, ESC[A is 3 bytes. remaining.len() = 3 which IS < 6. So it would be
        // treated as partial if at end. But if it's followed by more data, it won't
        // match any sequence and will be skipped byte by byte.
        let mut buf = Vec::new();
        buf.extend_from_slice(b"\x1b[A"); // plain Up
        buf.extend_from_slice(CTRL_UP); // recognized
        let (seqs, consumed) = extract_navigation_sequences(&buf);
        let _ = writeln!(
            log.file,
            "seqs={seqs:?}, consumed={consumed}, buf_len={}",
            buf.len()
        );
        // The ESC[A is 3 bytes. At offset 0: starts with ESC, remaining.len()=9 >= 6,
        // doesn't match any sequence → skip byte 0 (ESC).
        // At offset 1: '[' → not ESC → skip.
        // At offset 2: 'A' → not ESC → skip.
        // At offset 3: ESC[1;5A → matches CTRL_UP.
        assert_eq!(seqs, vec![CTRL_UP]);
        assert_eq!(consumed, buf.len());
    }

    /// Simulate multi-read accumulation: first read has partial, second completes it.
    #[test]
    fn extract_multi_read_accumulation() {
        let mut log = TestLog::new("extract_multi_read_accumulation");

        // First read: Ctrl+Up + partial Ctrl+Down (first 4 of 6 bytes)
        let mut accum = Vec::new();
        accum.extend_from_slice(CTRL_UP);
        accum.extend_from_slice(&CTRL_DOWN[..4]); // ESC[1;

        let (seqs1, consumed1) = extract_navigation_sequences(&accum);
        let _ = writeln!(log.file, "read1: seqs={seqs1:?}, consumed={consumed1}");
        assert_eq!(seqs1, vec![CTRL_UP]);
        assert_eq!(consumed1, 6); // only the complete seq consumed

        // Drain consumed bytes, simulating the caller's buffer management
        accum.drain(..consumed1);
        assert_eq!(accum.len(), 4); // partial remains

        // Second read: append remaining bytes of Ctrl+Down
        accum.extend_from_slice(&CTRL_DOWN[4..]); // 5B

        let (seqs2, consumed2) = extract_navigation_sequences(&accum);
        let _ = writeln!(log.file, "read2: seqs={seqs2:?}, consumed={consumed2}");
        assert_eq!(seqs2, vec![CTRL_DOWN]);
        assert_eq!(consumed2, 6);
    }

    /// Rapid scroll: many Ctrl+Up sequences back-to-back.
    #[test]
    fn extract_rapid_scroll_burst() {
        let mut log = TestLog::new("extract_rapid_scroll_burst");
        let mut buf = Vec::new();
        for _ in 0..20 {
            buf.extend_from_slice(CTRL_UP);
        }
        let (seqs, consumed) = extract_navigation_sequences(&buf);
        let _ = writeln!(log.file, "seqs_count={}, consumed={consumed}", seqs.len());
        assert_eq!(seqs.len(), 20);
        assert!(seqs.iter().all(|s| *s == CTRL_UP));
        assert_eq!(consumed, buf.len());
    }

    /// Mixed directions in a single buffer.
    #[test]
    fn extract_alternating_directions() {
        let mut log = TestLog::new("extract_alternating_directions");
        let mut buf = Vec::new();
        buf.extend_from_slice(CTRL_UP);
        buf.extend_from_slice(CTRL_DOWN);
        buf.extend_from_slice(PAGE_UP);
        buf.extend_from_slice(PAGE_DOWN);
        buf.extend_from_slice(CTRL_UP);
        let (seqs, consumed) = extract_navigation_sequences(&buf);
        let _ = writeln!(log.file, "seqs={seqs:?}, consumed={consumed}");
        assert_eq!(seqs, vec![CTRL_UP, CTRL_DOWN, PAGE_UP, PAGE_DOWN, CTRL_UP]);
        assert_eq!(consumed, buf.len());
    }

    /// Binary data (non-ASCII, non-ESC) is discarded.
    #[test]
    fn extract_binary_noise_discarded() {
        let mut log = TestLog::new("extract_binary_noise_discarded");
        let buf: Vec<u8> = (0..255).filter(|&b| b != 0x1b).collect();
        let (seqs, consumed) = extract_navigation_sequences(&buf);
        let _ = writeln!(log.file, "seqs_count={}, consumed={consumed}", seqs.len());
        assert!(seqs.is_empty());
        assert_eq!(consumed, buf.len());
    }
}
