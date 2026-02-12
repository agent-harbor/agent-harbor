// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression tests for paste line ending normalization (DS-132).
//!
//! **Root cause**: tmux converts `\n` to `\r` when pasting into a raw-mode
//! terminal. crossterm's `Event::Paste` preserves the raw `\r` bytes.
//! `tui_textarea::TextArea::insert_str` splits on `\n` only, so `\r`-delimited
//! paste text becomes a single line with embedded carriage returns — each
//! segment overwrites the previous on screen, showing only the last line.
//!
//! **Fix**: Normalize `\r\n` → `\n` and `\r` → `\n` before calling
//! `insert_str`. This matches what the dashboard's `Msg::Paste` handler does.
//!
//! Ref: tmux input.c — paste always sends `\r` for newlines in raw mode.

use std::io::Write;
use tui_textarea::TextArea;

/// Normalize line endings the same way the paste handler does.
/// This is extracted here to keep the test in sync with the actual fix.
fn normalize_paste_line_endings(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Verify that raw `\r` line endings (as sent by tmux) fail without
/// normalization — the textarea treats them as a single line.
#[test]
fn test_cr_only_without_normalization_is_single_line() {
    let log_path = "/tmp/ah-test-paste-cr-only-raw.log";
    let mut log = std::fs::File::create(log_path).unwrap();

    let text = "ALPHA\rBETA\rGAMMA_END";
    let mut textarea = TextArea::default();
    textarea.insert_str(text);

    let lines = textarea.lines();
    writeln!(log, "Lines without normalization: {:?}", lines).unwrap();
    writeln!(log, "Line count: {}", lines.len()).unwrap();

    // Without normalization, \r is NOT treated as a line separator.
    // The entire paste is a single line with embedded \r characters.
    assert_eq!(
        lines.len(),
        1,
        "Without normalization, \\r-only text should be one line"
    );
    assert!(
        lines[0].contains('\r'),
        "The single line should contain embedded \\r characters"
    );

    writeln!(log, "PASS: raw \\r without normalization = 1 line").unwrap();
}

/// Verify that normalizing `\r` → `\n` before insert_str produces correct
/// multi-line content. This is the core regression test for the DS-132 fix.
#[test]
fn test_cr_only_with_normalization_produces_multiple_lines() {
    let log_path = "/tmp/ah-test-paste-cr-normalized.log";
    let mut log = std::fs::File::create(log_path).unwrap();

    // Simulate what tmux sends: \r instead of \n
    let raw_paste = "ALPHA\rBETA\rGAMMA_END";
    let normalized = normalize_paste_line_endings(raw_paste);

    writeln!(log, "Raw paste bytes: {:?}", raw_paste.as_bytes()).unwrap();
    writeln!(log, "Normalized: {:?}", normalized).unwrap();

    let mut textarea = TextArea::default();
    textarea.insert_str(&normalized);

    let lines = textarea.lines();
    writeln!(log, "Lines after normalization: {:?}", lines).unwrap();

    assert_eq!(lines.len(), 3, "Should have 3 lines after normalization");
    assert_eq!(lines[0], "ALPHA");
    assert_eq!(lines[1], "BETA");
    assert_eq!(lines[2], "GAMMA_END");

    // Cursor should be at end of last line
    let (row, col) = textarea.cursor();
    assert_eq!(row, 2, "Cursor row should be on last line");
    assert_eq!(
        col,
        "GAMMA_END".chars().count(),
        "Cursor col should be at end"
    );

    writeln!(log, "PASS: normalized \\r produces 3 correct lines").unwrap();
}

/// Verify that Windows-style `\r\n` line endings are normalized correctly.
/// This handles clipboard content from Windows or cross-platform sources.
#[test]
fn test_crlf_normalization() {
    let log_path = "/tmp/ah-test-paste-crlf.log";
    let mut log = std::fs::File::create(log_path).unwrap();

    let raw_paste = "line1\r\nline2\r\nline3";
    let normalized = normalize_paste_line_endings(raw_paste);

    writeln!(log, "Normalized CRLF: {:?}", normalized).unwrap();
    assert_eq!(normalized, "line1\nline2\nline3");

    let mut textarea = TextArea::default();
    textarea.insert_str(&normalized);

    let lines = textarea.lines();
    writeln!(log, "Lines: {:?}", lines).unwrap();

    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], "line1");
    assert_eq!(lines[1], "line2");
    assert_eq!(lines[2], "line3");

    writeln!(log, "PASS: CRLF normalization produces 3 correct lines").unwrap();
}

/// Verify that Unix-style `\n` line endings (the normal case) still work.
#[test]
fn test_lf_passthrough() {
    let log_path = "/tmp/ah-test-paste-lf.log";
    let mut log = std::fs::File::create(log_path).unwrap();

    let raw_paste = "line1\nline2\nline3";
    let normalized = normalize_paste_line_endings(raw_paste);

    // \n should pass through unchanged
    assert_eq!(normalized, raw_paste);

    let mut textarea = TextArea::default();
    textarea.insert_str(&normalized);

    let lines = textarea.lines();
    writeln!(log, "Lines: {:?}", lines).unwrap();

    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], "line1");
    assert_eq!(lines[1], "line2");
    assert_eq!(lines[2], "line3");

    writeln!(log, "PASS: LF passthrough produces 3 correct lines").unwrap();
}

/// Verify that a large paste (~100 lines) with `\r` line endings works after
/// normalization. Exercises the bulk insert path with realistic payload sizes.
#[test]
fn test_large_paste_with_cr_normalization() {
    let log_path = "/tmp/ah-test-paste-large-cr.log";
    let mut log = std::fs::File::create(log_path).unwrap();

    // Build a 100-line payload with \r line endings (tmux style)
    let lines_vec: Vec<String> = (0..100).map(|i| format!("LINE_{:03}", i)).collect();
    let raw_paste = lines_vec.join("\r");
    let normalized = normalize_paste_line_endings(&raw_paste);

    writeln!(log, "Raw paste length: {} bytes", raw_paste.len()).unwrap();
    writeln!(log, "Normalized length: {} bytes", normalized.len()).unwrap();

    let mut textarea = TextArea::default();
    textarea.insert_str(&normalized);

    let lines = textarea.lines();
    writeln!(log, "Line count: {}", lines.len()).unwrap();

    assert_eq!(lines.len(), 100, "Should have 100 lines");
    assert_eq!(lines[0], "LINE_000", "First line should be LINE_000");
    assert_eq!(lines[49], "LINE_049", "Middle line should be LINE_049");
    assert_eq!(lines[99], "LINE_099", "Last line should be LINE_099");

    // Cursor should be at end of last line
    let (row, col) = textarea.cursor();
    assert_eq!(row, 99);
    assert_eq!(col, "LINE_099".chars().count());

    writeln!(log, "PASS: 100-line paste with \\r normalization").unwrap();
}

/// Verify that trailing `\r` (tmux adds one at the end) is handled correctly.
/// tmux paste buffers typically end with `\r` after the last line.
#[test]
fn test_trailing_cr_produces_trailing_empty_line() {
    let log_path = "/tmp/ah-test-paste-trailing-cr.log";
    let mut log = std::fs::File::create(log_path).unwrap();

    // tmux typically sends: content\r (trailing CR after last line)
    let raw_paste = "ALPHA\rBETA\rGAMMA_END\r";
    let normalized = normalize_paste_line_endings(raw_paste);

    writeln!(log, "Normalized: {:?}", normalized).unwrap();
    assert_eq!(normalized, "ALPHA\nBETA\nGAMMA_END\n");

    let mut textarea = TextArea::default();
    textarea.insert_str(&normalized);

    let lines = textarea.lines();
    writeln!(log, "Lines: {:?}", lines).unwrap();

    // Trailing \n → insert_str splits into ["ALPHA", "BETA", "GAMMA_END", ""]
    // The empty trailing string creates a new empty line
    assert_eq!(lines.len(), 4, "Trailing \\r should create an empty line");
    assert_eq!(lines[0], "ALPHA");
    assert_eq!(lines[1], "BETA");
    assert_eq!(lines[2], "GAMMA_END");
    assert_eq!(lines[3], "", "Trailing line should be empty");

    writeln!(log, "PASS: trailing \\r handled correctly").unwrap();
}

/// Verify that inserting into a textarea that already has content works.
/// This tests the cursor-aware insert path.
#[test]
fn test_paste_into_existing_content() {
    let log_path = "/tmp/ah-test-paste-existing.log";
    let mut log = std::fs::File::create(log_path).unwrap();

    let mut textarea = TextArea::default();
    textarea.insert_str("Hello ");

    // Now paste multiline content with \r (tmux style)
    let raw_paste = "World\rSecond Line";
    let normalized = normalize_paste_line_endings(raw_paste);
    textarea.insert_str(&normalized);

    let lines = textarea.lines();
    writeln!(log, "Lines: {:?}", lines).unwrap();

    assert_eq!(lines.len(), 2);
    assert_eq!(
        lines[0], "Hello World",
        "First line should have existing + pasted text"
    );
    assert_eq!(lines[1], "Second Line");

    writeln!(log, "PASS: paste into existing content works").unwrap();
}

/// Verify that mixed `\r\n` and `\r` in the same paste are handled.
/// This can happen with copy from mixed-platform sources.
#[test]
fn test_mixed_line_endings() {
    let log_path = "/tmp/ah-test-paste-mixed.log";
    let mut log = std::fs::File::create(log_path).unwrap();

    // Mix of \r\n (Windows) and \r (tmux) and \n (Unix)
    let raw_paste = "win_line\r\ntmux_line\runix_line\nlast";
    let normalized = normalize_paste_line_endings(raw_paste);

    writeln!(log, "Normalized: {:?}", normalized).unwrap();
    assert_eq!(normalized, "win_line\ntmux_line\nunix_line\nlast");

    let mut textarea = TextArea::default();
    textarea.insert_str(&normalized);

    let lines = textarea.lines();
    writeln!(log, "Lines: {:?}", lines).unwrap();

    assert_eq!(lines.len(), 4);
    assert_eq!(lines[0], "win_line");
    assert_eq!(lines[1], "tmux_line");
    assert_eq!(lines[2], "unix_line");
    assert_eq!(lines[3], "last");

    writeln!(log, "PASS: mixed line endings handled correctly").unwrap();
}
