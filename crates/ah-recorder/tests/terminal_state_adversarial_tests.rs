// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Adversarial tests for TerminalState::line_content() and line_content_formatted()
//! boundary conditions.
//!
//! These tests target Bug 1: out-of-bounds access when `line_content()` is called
//! with indices at or beyond the actual content range. The vt100 parser's
//! `row_by_global_index()` panics for out-of-range indices, so TerminalState must
//! perform bounds checking before delegating to it.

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
