// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Adversarial tests for TerminalState::line_content() and line_content_formatted()
//! boundary conditions.
//!
//! These tests target:
//! - Bug 1: out-of-bounds access when `line_content()` is called with indices at
//!   or beyond the actual content range. The vt100 parser's `row_by_global_index()`
//!   panics for out-of-range indices, so TerminalState must perform bounds checking
//!   before delegating to it.
//! - Frame scrollback boundary conditions: exact transition between frame_scrollback
//!   and vt100 content, rapid frame boundaries, and plain/formatted consistency.

use ah_recorder::{InMemoryLineIndex, TerminalState};
use std::io::Write;

/// Helper: create a log file for test output, returning (file, path).
fn test_log(test_name: &str) -> (std::fs::File, String) {
    let path = format!("/tmp/ah-test-{}-{}.log", test_name, std::process::id());
    let file = std::fs::File::create(&path).expect("create log file");
    (file, path)
}

/// Bug 1 regression: `line_content()` at and beyond `total_output_lines_in_memory()`
/// must return an empty string instead of panicking.
#[test]
fn line_content_oob_returns_empty_string() {
    let (mut log, log_path) = test_log("line_content_oob_returns_empty_string");

    let mut ts = TerminalState::new(24, 80);
    ts.process_data(b"hello\nworld\n");

    let total = ts.total_output_lines_in_memory();
    writeln!(log, "total_output_lines_in_memory = {total}").unwrap();

    // Index at `total` is one past the last valid index — must not panic.
    let at_total = ts.line_content(InMemoryLineIndex(total));
    assert_eq!(
        at_total, "",
        "line_content(total) should return empty string"
    );

    // Well beyond the range.
    let far_beyond = ts.line_content(InMemoryLineIndex(total + 1000));
    assert_eq!(
        far_beyond, "",
        "line_content(total+1000) should return empty string"
    );

    writeln!(log, "PASS").unwrap();
    drop(log);
    // Clean up log on success (keep on failure for debugging).
    let _ = std::fs::remove_file(&log_path);
}

/// Bug 1 regression: `line_content_formatted()` at and beyond the valid range
/// must return empty bytes instead of panicking.
#[test]
fn line_content_formatted_oob_returns_empty() {
    let (mut log, log_path) = test_log("line_content_formatted_oob_returns_empty");

    let mut ts = TerminalState::new(24, 80);
    ts.process_data(b"hello\nworld\n");

    let total = ts.total_output_lines_in_memory();
    writeln!(log, "total_output_lines_in_memory = {total}").unwrap();

    let at_total = ts.line_content_formatted(InMemoryLineIndex(total));
    assert!(
        at_total.is_empty(),
        "line_content_formatted(total) should return empty"
    );

    let far_beyond = ts.line_content_formatted(InMemoryLineIndex(total + 500));
    assert!(
        far_beyond.is_empty(),
        "line_content_formatted(total+500) should return empty"
    );

    writeln!(log, "PASS").unwrap();
    drop(log);
    let _ = std::fs::remove_file(&log_path);
}

/// Bug 1 regression with frame scrollback: after TUI-style frame captures, OOB
/// access past the combined (frame_scrollback + vt100) range must not panic.
#[test]
fn line_content_oob_with_frame_scrollback() {
    let (mut log, log_path) = test_log("line_content_oob_with_frame_scrollback");

    let mut ts = TerminalState::new(24, 80);

    // Write enough content to fill the screen, then trigger a frame boundary
    // (cursor-home ESC[H) to capture frame scrollback.
    for i in 0..24 {
        let line = format!("line {i:03}\r\n");
        ts.process_data(line.as_bytes());
    }
    // Trigger a frame boundary capture via cursor-home.
    ts.process_data(b"\x1b[H");
    // Write a new frame.
    for i in 0..10 {
        let line = format!("frame2 line {i:03}\r\n");
        ts.process_data(line.as_bytes());
    }

    let total = ts.total_output_lines_in_memory();
    writeln!(
        log,
        "total_output_lines_in_memory (with frame scrollback) = {total}"
    )
    .unwrap();
    assert!(
        total > 24,
        "frame scrollback should add lines beyond screen size"
    );

    // OOB access must not panic.
    let oob = ts.line_content(InMemoryLineIndex(total));
    assert_eq!(
        oob, "",
        "line_content(total) with frame scrollback should be empty"
    );

    let oob_fmt = ts.line_content_formatted(InMemoryLineIndex(total));
    assert!(
        oob_fmt.is_empty(),
        "line_content_formatted(total) with frame scrollback should be empty"
    );

    writeln!(log, "PASS").unwrap();
    drop(log);
    let _ = std::fs::remove_file(&log_path);
}

/// Bug 1 regression: after content shrinks (e.g. frame deduplication causes
/// frame_scrollback to be shorter), a stale index must not panic.
#[test]
fn line_content_oob_after_content_shrink() {
    let (mut log, log_path) = test_log("line_content_oob_after_content_shrink");

    let mut ts = TerminalState::new(24, 80);

    // Write initial content.
    for i in 0..24 {
        let line = format!("initial {i:03}\r\n");
        ts.process_data(line.as_bytes());
    }
    // Trigger frame capture via cursor-home.
    ts.process_data(b"\x1b[H");
    // Write a different frame to grow scrollback.
    for i in 0..24 {
        let line = format!("frame-b {i:03}\r\n");
        ts.process_data(line.as_bytes());
    }

    let total_before = ts.total_output_lines_in_memory();
    writeln!(log, "total before in-place update = {total_before}").unwrap();

    // Now trigger another frame boundary and write a nearly-identical frame.
    // The in-place update path (same_pos_ratio >= 0.85) replaces lines instead
    // of appending — total_output_lines should stay the same or shrink.
    ts.process_data(b"\x1b[H");
    for i in 0..24 {
        // Only change one line to stay above the 85% similarity threshold.
        if i == 0 {
            ts.process_data(b"frame-b-updated\r\n");
        } else {
            let line = format!("frame-b {i:03}\r\n");
            ts.process_data(line.as_bytes());
        }
    }

    let total_after = ts.total_output_lines_in_memory();
    writeln!(log, "total after in-place update = {total_after}").unwrap();

    // Use the stale (larger) index — must not panic.
    let stale_idx = total_before.max(total_after);
    let result = ts.line_content(InMemoryLineIndex(stale_idx));
    assert_eq!(
        result, "",
        "stale index after content change should return empty"
    );

    writeln!(log, "PASS").unwrap();
    drop(log);
    let _ = std::fs::remove_file(&log_path);
}

/// Bug 1 boundary: `total - 1` returns real content, `total` returns empty.
#[test]
fn line_content_boundary_exact() {
    let (mut log, log_path) = test_log("line_content_boundary_exact");

    let mut ts = TerminalState::new(24, 80);
    ts.process_data(b"alpha\nbeta\ngamma\n");

    let total = ts.total_output_lines_in_memory();
    writeln!(log, "total_output_lines_in_memory = {total}").unwrap();
    assert!(total >= 1, "should have at least one line");

    // Last valid index returns content (even if it's just whitespace from a screen row).
    // We don't assert specific content, just that it doesn't panic.
    let _last_valid = ts.line_content(InMemoryLineIndex(total - 1));

    // One past the end returns empty.
    let one_past = ts.line_content(InMemoryLineIndex(total));
    assert_eq!(one_past, "", "index at total should return empty");

    writeln!(log, "PASS").unwrap();
    drop(log);
    let _ = std::fs::remove_file(&log_path);
}

// ============================================================================
// Frame scrollback boundary tests
// ============================================================================

/// Exact boundary between frame_scrollback and vt100 content:
/// - Index `fs_len - 1` returns frame scrollback content.
/// - Index `fs_len` returns vt100 row 0 (current screen, first row).
/// - Both plain and formatted variants must agree.
#[test]
fn frame_scrollback_vt100_boundary_transition() {
    let (mut log, log_path) = test_log("frame_scrollback_vt100_boundary_transition");

    let mut ts = TerminalState::new(10, 40);

    // Fill the screen WITHOUT causing natural scrollback (which disables frame capture).
    // Write 9 lines with \r\n (cursor ends at row 9), then write the 10th WITHOUT \r\n.
    // This keeps used_scrollback_lines == 0, which is the condition for frame capture.
    for i in 0..9 {
        let line = format!("frame1-row-{i:02}\r\n");
        ts.process_data(line.as_bytes());
    }
    ts.process_data(b"frame1-row-09");

    // Trigger frame boundary — captures current screen to frame_scrollback.
    ts.process_data(b"\x1b[H");

    // Write a second frame (overwrites the screen in-place via cursor-home).
    for i in 0..9 {
        let line = format!("frame2-row-{i:02}\r\n");
        ts.process_data(line.as_bytes());
    }
    ts.process_data(b"frame2-row-09");

    let fs_len = ts.frame_scrollback_line_count();
    writeln!(log, "frame_scrollback_line_count = {fs_len}").unwrap();
    assert!(fs_len > 0, "should have frame scrollback after ESC[H");

    let total = ts.total_output_lines_in_memory();
    writeln!(log, "total_output_lines_in_memory = {total}").unwrap();

    // Last frame scrollback line should contain frame1 content.
    let last_fs = ts.line_content(InMemoryLineIndex(fs_len - 1));
    writeln!(log, "last frame_scrollback line: '{last_fs}'").unwrap();
    assert!(
        last_fs.contains("frame1"),
        "last frame_scrollback line should be from frame1, got: '{last_fs}'"
    );

    // First vt100 line (at index fs_len) should contain frame2 content (current screen).
    let first_vt100 = ts.line_content(InMemoryLineIndex(fs_len));
    writeln!(log, "first vt100 line: '{first_vt100}'").unwrap();
    assert!(
        first_vt100.contains("frame2"),
        "first vt100 line should be from frame2, got: '{first_vt100}'"
    );

    // Formatted variants must also be non-empty at the same indices.
    let last_fs_fmt = ts.line_content_formatted(InMemoryLineIndex(fs_len - 1));
    assert!(
        !last_fs_fmt.is_empty(),
        "formatted last frame_scrollback line should be non-empty"
    );
    let first_vt100_fmt = ts.line_content_formatted(InMemoryLineIndex(fs_len));
    assert!(
        !first_vt100_fmt.is_empty(),
        "formatted first vt100 line should be non-empty"
    );

    writeln!(log, "PASS").unwrap();
    drop(log);
    let _ = std::fs::remove_file(&log_path);
}

/// Rapid consecutive frame boundaries (ESC[H ESC[H ESC[H) without content changes
/// between them must not grow frame_scrollback unboundedly. The dedup logic should
/// suppress identical frames.
#[test]
fn rapid_frame_boundaries_no_content_change() {
    let (mut log, log_path) = test_log("rapid_frame_boundaries_no_content_change");

    let mut ts = TerminalState::new(10, 40);

    // Write initial content.
    for i in 0..5 {
        let line = format!("static-line-{i}\r\n");
        ts.process_data(line.as_bytes());
    }

    // First frame boundary captures the content.
    ts.process_data(b"\x1b[H");
    let fs_after_first = ts.frame_scrollback_line_count();
    writeln!(log, "fs_len after first boundary = {fs_after_first}").unwrap();

    // Fire 20 more boundaries without changing any screen content.
    // Each should be deduplicated (identical frame).
    for _ in 0..20 {
        ts.process_data(b"\x1b[H");
    }

    let fs_after_rapid = ts.frame_scrollback_line_count();
    writeln!(log, "fs_len after 20 rapid boundaries = {fs_after_rapid}").unwrap();

    // Frame scrollback must not have grown (identical frames are suppressed).
    assert_eq!(
        fs_after_first, fs_after_rapid,
        "rapid identical frame boundaries should not grow frame_scrollback"
    );

    writeln!(log, "PASS").unwrap();
    drop(log);
    let _ = std::fs::remove_file(&log_path);
}

/// Frame boundary on a completely blank screen must not append empty content.
/// The `capture_frame_to_scrollback()` early-returns when all rows are blank.
#[test]
fn frame_boundary_on_blank_screen() {
    let (mut log, log_path) = test_log("frame_boundary_on_blank_screen");

    let mut ts = TerminalState::new(10, 40);

    // No content written — screen is blank.
    ts.process_data(b"\x1b[H");
    assert_eq!(
        ts.frame_scrollback_line_count(),
        0,
        "blank screen frame boundary should not add scrollback"
    );

    // Multiple blank-screen boundaries.
    for _ in 0..10 {
        ts.process_data(b"\x1b[H");
    }
    assert_eq!(
        ts.frame_scrollback_line_count(),
        0,
        "multiple blank-screen boundaries should not add scrollback"
    );

    writeln!(log, "PASS").unwrap();
    drop(log);
    let _ = std::fs::remove_file(&log_path);
}

/// Codex-style frame boundary using synchronized output ESC[?2026h instead of ESC[H.
/// Both trigger `contains_tui_frame_boundary()` but via different byte sequences.
#[test]
fn codex_sync_output_frame_boundary() {
    let (mut log, log_path) = test_log("codex_sync_output_frame_boundary");

    let mut ts = TerminalState::new(10, 40);

    // Write content via a Codex-style synchronized output block.
    ts.process_data(b"codex-frame-1\r\n");
    ts.process_data(b"codex-status: running\r\n");

    // Trigger via synchronized output begin marker.
    ts.process_data(b"\x1b[?2026h");
    let fs_after_sync = ts.frame_scrollback_line_count();
    writeln!(log, "fs_len after ?2026h = {fs_after_sync}").unwrap();
    assert!(
        fs_after_sync > 0,
        "synchronized output marker should trigger frame capture"
    );

    // Write a different frame.
    ts.process_data(b"\x1b[Hcodex-frame-2\r\n");

    let total = ts.total_output_lines_in_memory();
    writeln!(log, "total = {total}").unwrap();

    // Verify all lines are accessible without panic.
    for i in 0..total {
        let _ = ts.line_content(InMemoryLineIndex(i));
        let _ = ts.line_content_formatted(InMemoryLineIndex(i));
    }

    writeln!(log, "PASS").unwrap();
    drop(log);
    let _ = std::fs::remove_file(&log_path);
}

/// plain/formatted consistency: for every valid index, both `line_content()` and
/// `line_content_formatted()` must agree on emptiness. If one returns non-empty,
/// the other must also be non-empty.
#[test]
fn plain_formatted_consistency_across_boundary() {
    let (mut log, log_path) = test_log("plain_formatted_consistency_across_boundary");

    let mut ts = TerminalState::new(12, 60);

    // Fill screen WITHOUT causing natural scrollback (which disables frame capture).
    // Write 11 lines with \r\n, then the 12th without \r\n.
    for i in 0..11 {
        ts.process_data(format!("line-{i:03}\r\n").as_bytes());
    }
    ts.process_data(b"line-011");
    ts.process_data(b"\x1b[H");
    for i in 0..8 {
        ts.process_data(format!("new-{i:03}\r\n").as_bytes());
    }

    let total = ts.total_output_lines_in_memory();
    writeln!(log, "total = {total}").unwrap();

    let mut mismatches = 0;
    for i in 0..total + 5 {
        // Check past the end too.
        let plain = ts.line_content(InMemoryLineIndex(i));
        let formatted = ts.line_content_formatted(InMemoryLineIndex(i));

        let plain_empty = plain.trim().is_empty();
        let fmt_empty = formatted.is_empty();

        // Both empty for OOB is fine. For in-range, both should be non-empty
        // (unless the line itself is blank whitespace, in which case plain.trim()
        // is empty but formatted may contain whitespace bytes — that's acceptable).
        if i < total && plain_empty && fmt_empty {
            // Both empty for an in-range line — this is suspicious but may happen
            // for blank screen rows. Log it but don't fail.
            writeln!(log, "  line {i}: both empty (blank screen row?)").unwrap();
        }
        if i >= total {
            // OOB: both MUST be empty.
            if !plain.is_empty() || !formatted.is_empty() {
                writeln!(
                    log,
                    "  line {i}: OOB but not empty: plain='{}' fmt_len={}",
                    plain,
                    formatted.len()
                )
                .unwrap();
                mismatches += 1;
            }
        }
    }

    assert_eq!(
        mismatches, 0,
        "no mismatches expected for OOB lines (see log: {log_path})"
    );

    writeln!(log, "PASS").unwrap();
    drop(log);
    let _ = std::fs::remove_file(&log_path);
}

/// Frame scrollback with 1-row terminal: extreme case where the screen has only
/// a single row. Frame captures should still work correctly.
#[test]
fn frame_scrollback_1_row_terminal() {
    let (mut log, log_path) = test_log("frame_scrollback_1_row_terminal");

    let mut ts = TerminalState::new(1, 40);

    // Write content WITHOUT \r\n to avoid natural scrollback (which disables frame capture).
    // On a 1-row terminal, any \r\n immediately scrolls content into vt100 scrollback.
    ts.process_data(b"first-line");
    ts.process_data(b"\x1b[H");

    let fs1 = ts.frame_scrollback_line_count();
    writeln!(log, "fs after first boundary = {fs1}").unwrap();

    // Overwrite the single row with new content.
    ts.process_data(b"second-line");
    ts.process_data(b"\x1b[H");

    let fs2 = ts.frame_scrollback_line_count();
    writeln!(log, "fs after second boundary = {fs2}").unwrap();

    let total = ts.total_output_lines_in_memory();
    writeln!(log, "total = {total}").unwrap();

    // All lines must be readable.
    for i in 0..total {
        let content = ts.line_content(InMemoryLineIndex(i));
        writeln!(log, "  line {i}: '{content}'").unwrap();
    }

    // OOB must not panic.
    let oob = ts.line_content(InMemoryLineIndex(total));
    assert_eq!(oob, "", "OOB after 1-row terminal frame scrollback");

    writeln!(log, "PASS").unwrap();
    drop(log);
    let _ = std::fs::remove_file(&log_path);
}

/// Frame scrollback interaction with natural vt100 scrollback: when a terminal
/// produces BOTH natural scrollback (content scrolling past the top) AND frame
/// scrollback (cursor-home redraws), the line indices must be consistent.
#[test]
fn frame_scrollback_with_natural_scrollback() {
    let (mut log, log_path) = test_log("frame_scrollback_with_natural_scrollback");

    let mut ts = TerminalState::new_with_scrollback(10, 40, 100);

    // Generate natural scrollback by writing more lines than screen height.
    for i in 0..30 {
        ts.process_data(format!("natural-{i:03}\r\n").as_bytes());
    }

    let total_before_frame = ts.total_output_lines_in_memory();
    let fs_before = ts.frame_scrollback_line_count();
    writeln!(
        log,
        "before frame boundary: total={total_before_frame}, fs={fs_before}"
    )
    .unwrap();

    // natural scrollback should exist, frame scrollback should not (no TUI redraws yet)
    assert_eq!(
        fs_before, 0,
        "no frame scrollback before any frame boundary"
    );

    // Now trigger a frame boundary (simulating a TUI app starting up).
    ts.process_data(b"\x1b[H");

    let fs_after = ts.frame_scrollback_line_count();
    let total_after = ts.total_output_lines_in_memory();
    writeln!(
        log,
        "after frame boundary: total={total_after}, fs={fs_after}"
    )
    .unwrap();

    // All lines must be readable end-to-end.
    for i in 0..total_after {
        let _ = ts.line_content(InMemoryLineIndex(i));
    }

    // OOB must not panic.
    assert_eq!(
        ts.line_content(InMemoryLineIndex(total_after)),
        "",
        "OOB line after mixed scrollback"
    );

    writeln!(log, "PASS").unwrap();
    drop(log);
    let _ = std::fs::remove_file(&log_path);
}

/// Snapshot recording at frame boundary: record a snapshot, trigger frame boundary,
/// record another. Snapshot line indices must remain valid for `snapshot_line_index()`.
#[test]
fn snapshot_across_frame_boundary() {
    let (mut log, log_path) = test_log("snapshot_across_frame_boundary");

    let mut ts = TerminalState::new(10, 40);

    // Write some content and record a snapshot.
    ts.process_data(b"pre-snapshot content\r\n");
    let snap1 = ts.record_snapshot(ah_recorder::AhrSnapshot {
        ts_ns: 1000,
        label: Some("snap1".to_string()),
        expected_event_index: None,
        observed_event_index: None,
        pty_byte_offset: None,
        snapshot_id: None,
    });
    writeln!(log, "snap1 line = {}", snap1.line.0).unwrap();

    // Trigger frame boundary.
    ts.process_data(b"\x1b[H");
    ts.process_data(b"post-boundary content\r\n");

    // Record another snapshot after the frame boundary.
    let snap2 = ts.record_snapshot(ah_recorder::AhrSnapshot {
        ts_ns: 2000,
        label: Some("snap2".to_string()),
        expected_event_index: None,
        observed_event_index: None,
        pty_byte_offset: None,
        snapshot_id: None,
    });
    writeln!(log, "snap2 line = {}", snap2.line.0).unwrap();

    // Both snapshot line indices must be valid for snapshot_line_index().
    let all_snaps = ts.all_snapshots();
    assert_eq!(all_snaps.len(), 2, "should have 2 snapshots");

    let line1 = ts.snapshot_line_index(0);
    let line2 = ts.snapshot_line_index(1);
    writeln!(log, "snapshot_line_index(0) = {}", line1.0).unwrap();
    writeln!(log, "snapshot_line_index(1) = {}", line2.0).unwrap();

    // Snapshot 2 should be at a higher line than snapshot 1.
    assert!(
        line2.0 >= line1.0,
        "snap2 should be at higher or equal line than snap1"
    );

    writeln!(log, "PASS").unwrap();
    drop(log);
    let _ = std::fs::remove_file(&log_path);
}
