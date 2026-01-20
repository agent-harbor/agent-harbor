// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for activity feed text sanitization
//!
//! This test file verifies that the activity feed properly handles
//! escape sequences and control characters that could break the TUI display.

use ah_tui::view::text_utils::{sanitize_display_text, sanitize_single_line};

/// Verifies ANSI color codes and newlines are stripped from git output.
#[test]
fn test_git_colored_output_is_sanitized() {
    // Simulate git diff output with ANSI color codes
    let git_output = "\x1b[32m+Added line\x1b[0m\n\x1b[31m-Removed line\x1b[0m";
    let sanitized = sanitize_single_line(git_output, None);

    // Should remove color codes and convert newlines to spaces
    assert_eq!(sanitized, "+Added line -Removed line");
    assert!(!sanitized.contains('\x1b'));
    assert!(!sanitized.contains('\n'));
}

/// Verifies cursor positioning and screen clear escapes are removed.
#[test]
fn test_terminal_escape_sequences_are_removed() {
    // Simulate terminal output with cursor positioning
    let terminal_output = "\x1b[1;1HPosition cursor\x1b[2Jclear screen";
    let sanitized = sanitize_display_text(terminal_output, None);

    assert_eq!(sanitized, "Position cursorclear screen");
    assert!(!sanitized.contains('\x1b'));
}

/// Verifies terminal title sequences and BEL character are removed.
#[test]
fn test_shell_prompt_with_title_is_sanitized() {
    // Shell prompt that sets terminal title
    let shell_prompt = "\x1b]0;user@host\x07\x1b[1;32muser@host\x1b[0m:\x1b[1;34m~\x1b[0m$ ";
    let sanitized = sanitize_display_text(shell_prompt, None);

    assert_eq!(sanitized, "user@host:~$ ");
    assert!(!sanitized.contains('\x1b'));
    assert!(!sanitized.contains('\x07')); // BEL character
}

/// Verifies BEL, backspace, and other control characters are stripped.
#[test]
fn test_control_characters_are_removed() {
    // Text with various control characters that could break display
    let input = "Hello\x07World\x08!\x01Test\x1f";
    let sanitized = sanitize_display_text(input, None);

    // Control characters should be removed (except newlines/tabs which we preserve)
    assert_eq!(sanitized, "HelloWorld!Test");
    assert!(!sanitized.contains('\x07')); // BEL
    assert!(!sanitized.contains('\x08')); // BS
    assert!(!sanitized.contains('\x01')); // SOH
}

/// Verifies long text is truncated with ellipsis at specified limit.
#[test]
fn test_long_output_is_truncated() {
    // Simulate very long tool output
    let long_output = "x".repeat(200);
    let sanitized = sanitize_single_line(&long_output, Some(50));

    // Should be truncated with ellipsis
    assert!(sanitized.len() <= 53); // 50 + "..."
    assert!(sanitized.ends_with("..."));
}

/// Verifies complex input with multiple escape types is properly sanitized.
#[test]
fn test_mixed_problematic_content() {
    // Complex real-world example with multiple issues
    let input = "\x1b[31mError:\x1b[0m File \x1b]0;/path/to/file\x07not found\nStack trace:\n\x1b[2Kline 1\x07";
    let sanitized = sanitize_single_line(input, Some(100));

    // Should be cleaned, on single line, and "Error:" prefix should be stripped
    assert_eq!(sanitized, "File not found Stack trace: line 1");
    assert!(!sanitized.contains('\x1b'));
    assert!(!sanitized.contains('\n'));
    assert!(!sanitized.contains('\x07'));
}

/// Verifies emoji and Unicode characters are preserved in output.
#[test]
fn test_emoji_and_unicode_preserved() {
    // Unicode and emoji should be preserved
    let input = "✅ Success! 🎉 User: 你好世界";
    let sanitized = sanitize_display_text(input, None);

    assert_eq!(sanitized, input);
}

/// Verifies incomplete or malformed escape sequences do not cause panics.
#[test]
fn test_malformed_escape_sequences_handled_gracefully() {
    // Incomplete or malformed escape sequences shouldn't panic
    let inputs = vec![
        "\x1b[31",      // Incomplete CSI
        "\x1b[",        // Just CSI introducer
        "\x1b]0;title", // OSC without terminator
        "text\x1b",     // ESC at end
    ];

    for input in inputs {
        let result = sanitize_display_text(input, None);
        // Should not panic and should not contain ESC
        assert!(!result.contains('\x1b'), "Failed for input: {:?}", input);
    }
}

/// Verifies sanitize_display_text preserves tabs and newlines.
#[test]
fn test_preserves_tabs_and_newlines_in_display_text() {
    // sanitize_display_text should preserve tabs and newlines
    let input = "Line 1\nLine 2\tTabbed";
    let sanitized = sanitize_display_text(input, None);

    assert_eq!(sanitized, "Line 1\nLine 2\tTabbed");
}

/// Verifies sanitize_single_line converts tabs and newlines to spaces.
#[test]
fn test_removes_tabs_and_newlines_in_single_line() {
    // sanitize_single_line should convert them to spaces
    let input = "Line 1\nLine 2\tTabbed";
    let sanitized = sanitize_single_line(input, None);

    assert_eq!(sanitized, "Line 1 Line 2 Tabbed");
    assert!(!sanitized.contains('\n'));
    assert!(!sanitized.contains('\t'));
}

/// Verifies truncating multi-byte UTF-8 characters does not panic.
#[test]
fn test_unicode_truncation_does_not_panic() {
    // Test that truncating strings with multi-byte UTF-8 characters doesn't panic
    // This simulates the debug logging scenario where we take the first N characters

    // Create a string with the box-drawing character that caused the original panic
    let text = "────────────────────────────────────────────────────────────────────────────────────────────────────";

    // Simulate what the debug logging does: take first 100 characters
    let preview: String = text.chars().take(100).collect();

    // Should succeed without panicking
    assert_eq!(preview.len(), 300); // Each '─' is 3 bytes in UTF-8
    assert_eq!(preview.chars().count(), 100); // But exactly 100 characters

    // Test with mixed content including emoji
    let mixed = "Analyzing ✅ code with 🔍 patterns ─────────────────────────────────────────────";
    let mixed_preview: String = mixed.chars().take(50).collect();
    assert_eq!(mixed_preview.chars().count(), 50);
    assert!(mixed_preview.contains('✅'));
    assert!(mixed_preview.contains('🔍'));
}

/// Verifies real-world MCP stderr with Error prefix and ANSI is sanitized.
#[test]
fn test_agent_stderr_with_error_prefix_real_world() {
    // Real-world case: agent stderr output with Error prefix and ANSI codes
    // This is what we commonly see from MCP-based agents
    let stderr_line = "Error: \x1b[249m────────────────────────────────────────\x1b[0m Analyzing repository structure";
    let result = sanitize_single_line(stderr_line, Some(100));

    // Should strip Error prefix and box-drawing characters (ANSI codes)
    assert!(!result.contains("Error:"));
    assert!(!result.contains('\x1b'));
    assert!(result.contains("Analyzing repository structure"));
}
