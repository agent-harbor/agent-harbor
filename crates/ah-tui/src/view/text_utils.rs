// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Text sanitization utilities for safe display in the TUI
//!
//! This module provides utilities to sanitize text content that may contain
//! escape sequences, control characters, or other problematic content that
//! could break terminal rendering or cause visual artifacts.

/// Sanitize text for display in the TUI by removing/escaping problematic sequences
///
/// This function handles:
/// - ANSI escape sequences (color codes, cursor control, etc.)
/// - Other escape sequences (ESC, CSI, OSC, etc.)
/// - Control characters (except newlines and tabs)
/// - Overlong lines (truncates with ellipsis if needed)
///
/// The goal is to ensure that text displayed in activity feeds and other UI
/// elements doesn't break the terminal layout or cause visual corruption.
///
/// # Arguments
/// * `text` - The raw text that may contain escape sequences
/// * `max_length` - Optional maximum length; text will be truncated with "..." if longer
///
/// # Returns
/// Sanitized text safe for display in Ratatui widgets
///
/// # Examples
/// ```
/// use ah_tui::view::text_utils::sanitize_display_text;
///
/// // Strip ANSI color codes
/// let colored = "\x1b[31mRed text\x1b[0m";
/// assert_eq!(sanitize_display_text(colored, None), "Red text");
///
/// // Handle control characters
/// let with_control = "Hello\x07World";
/// assert_eq!(sanitize_display_text(with_control, None), "HelloWorld");
///
/// // Truncate long lines by display width
/// let long = "a".repeat(200);
/// let result = sanitize_display_text(&long, Some(50));
/// assert!(unicode_width::UnicodeWidthStr::width(result.as_str()) <= 53); // 50 + "..."
/// ```
pub fn sanitize_display_text(text: &str, max_length: Option<usize>) -> String {
    // First pass: strip ANSI escape sequences and control characters.
    // Returns Cow::Borrowed when no stripping was needed (zero alloc).
    let cleaned = strip_problematic_sequences(text);

    // Second pass: handle line length if specified
    if let Some(max_len) = max_length {
        truncate_with_ellipsis(&cleaned, max_len)
    } else {
        cleaned.into_owned()
    }
}

/// Strip common agent output prefixes that shouldn't appear in the UI
///
/// Many agents (especially MCP-based ones) write their debug/trace logs to stderr
/// with prefixes like "Error: " that get captured as thoughts. These prefixes
/// are misleading in the UI context and should be removed.
///
/// This function strips known problematic prefixes while preserving the actual content.
///
/// # Common Prefixes
/// - `"Error: "` - Common in agent stderr output, even for non-error thoughts
/// - `"Warning: "` - Similar to Error, often used for logging
/// - `"Debug: "` - Debug logging that leaks into thoughts
/// - `"INFO: "` - Information logging prefix
///
/// # Arguments
/// * `text` - The text that may contain prefixes
///
/// # Returns
/// Text with common prefixes removed (if present)
///
/// # Examples
/// ```
/// use ah_tui::view::text_utils::sanitize_single_line;
///
/// let text = "Error: Analyzing the code structure";
/// let clean = sanitize_single_line(text, None);
/// assert_eq!(clean, "Analyzing the code structure");
/// ```
fn strip_common_prefixes(text: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;

    // List of prefixes to strip, in order of preference
    // We check case-insensitively and strip the exact match
    let prefixes = [
        "Error: ",
        "ERROR: ",
        "Warning: ",
        "WARNING: ",
        "Debug: ",
        "DEBUG: ",
        "INFO: ",
        "Info: ",
        "WARN: ",
        "Warn: ",
    ];

    for prefix in &prefixes {
        if let Some(stripped) = text.strip_prefix(prefix) {
            return Cow::Owned(stripped.to_string());
        }
    }

    // No prefix found — borrow without allocating
    Cow::Borrowed(text)
}

/// Strip ANSI escape sequences and control characters from text
///
/// This is a comprehensive implementation that handles:
/// - CSI sequences: `ESC [ ... letter`
/// - OSC sequences: `ESC ] ... BEL` or `ESC ] ... ESC \`
/// - Other escape sequences: `ESC letter`
/// - Control characters (0x00-0x1F except \n and \t)
///
/// # Technical Details
///
/// ANSI/VT escape sequence formats:
/// - CSI (Control Sequence Introducer): `\x1b[` followed by parameters and command
///   Examples: `\x1b[31m` (red), `\x1b[2J` (clear screen), `\x1b[1;1H` (cursor position)
/// - OSC (Operating System Command): `\x1b]` followed by text and terminator
///   Examples: `\x1b]0;Title\x07` (set window title)
/// - Simple escapes: `\x1b` followed by single character
///   Examples: `\x1bM` (reverse line feed), `\x1bD` (line feed)
///
/// See: https://en.wikipedia.org/wiki/ANSI_escape_code
fn strip_problematic_sequences(text: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow;

    // Fast path: if no bytes < 0x20 (except \n and \t) exist, the text is
    // clean — no escape sequences or control characters to strip. This
    // covers the common case of agent output that has already been sanitized,
    // avoiding a full allocation + char-by-char copy.
    let needs_stripping = text.bytes().any(|b| b < 0x20 && b != b'\n' && b != b'\t');
    if !needs_stripping {
        return strip_common_prefixes(text);
    }

    // Slow path: strip ANSI escape sequences and control characters
    let mut result = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            // Handle ESC character - start of escape sequence
            '\x1b' => {
                // Look at the next character to determine sequence type
                match chars.peek() {
                    Some('[') => {
                        // CSI sequence: \x1b[ ... letter
                        chars.next(); // consume '['
                        // Skip all parameters (digits, semicolons, question marks, etc.)
                        while let Some(&next_ch) = chars.peek() {
                            if next_ch.is_ascii_alphabetic() || next_ch == '@' {
                                // Found the command letter - consume it and stop
                                chars.next();
                                break;
                            } else if next_ch.is_ascii_control()
                                && next_ch != '\n'
                                && next_ch != '\t'
                            {
                                // Malformed sequence - stop here
                                break;
                            } else {
                                // Part of parameters - skip it
                                chars.next();
                            }
                        }
                    }
                    Some(']') => {
                        // OSC sequence: \x1b] ... (BEL or ESC\)
                        chars.next(); // consume ']'
                        // Skip until we find BEL (\x07) or ESC\ terminator
                        let mut found_terminator = false;
                        while let Some(next_ch) = chars.next() {
                            if next_ch == '\x07' {
                                // BEL terminator
                                found_terminator = true;
                                break;
                            } else if next_ch == '\x1b' {
                                // Might be ESC\ terminator
                                if chars.peek() == Some(&'\\') {
                                    chars.next(); // consume '\'
                                    found_terminator = true;
                                    break;
                                }
                            }
                            // Safety: stop if we've consumed too many chars (broken sequence)
                            if result.len() > text.len() + 1000 {
                                break;
                            }
                        }
                        if !found_terminator {
                            // Malformed OSC sequence - just continue
                        }
                    }
                    Some('(') | Some(')') => {
                        // Character set selection: \x1b( or \x1b)
                        chars.next(); // consume '(' or ')'
                        chars.next(); // consume the charset identifier
                    }
                    Some(_) => {
                        // Other escape sequences: \x1b followed by a single character
                        chars.next(); // consume the next character
                    }
                    None => {
                        // ESC at end of string - ignore it
                    }
                }
            }
            // Preserve newlines and tabs
            '\n' | '\t' => {
                result.push(ch);
            }
            // Filter out other control characters (0x00-0x1F)
            ch if ch.is_ascii_control() => {
                // Skip control characters like BEL, BS, etc.
                // These can cause terminal corruption or unwanted behavior
            }
            // Normal printable characters
            _ => {
                result.push(ch);
            }
        }
    }

    // After stripping escape sequences, strip common agent output prefixes.
    // We already have an owned String from the slow path. strip_common_prefixes
    // may return Borrowed (no prefix found) — in that case keep our existing
    // `result`. If it returns Owned (prefix was stripped), use that instead.
    let prefixed = strip_common_prefixes(&result);
    Cow::Owned(match prefixed {
        Cow::Borrowed(_) => result,
        Cow::Owned(stripped) => stripped,
    })
}

/// Truncate text to a maximum display width with ellipsis.
///
/// If the text's display width exceeds `max_width`, it will be truncated and "..."
/// will be appended. The total display width will be at most `max_width` + 3.
///
/// This function uses unicode display width (not char count) so CJK double-width
/// characters and emoji are measured correctly and won't overflow containers.
fn truncate_with_ellipsis(text: &str, max_width: usize) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

    if text.width() <= max_width {
        text.to_string()
    } else {
        let mut result = String::with_capacity(max_width + 3);
        let mut w = 0usize;
        for ch in text.chars() {
            let ch_w = ch.width().unwrap_or(0);
            if w + ch_w > max_width {
                break;
            }
            result.push(ch);
            w += ch_w;
        }
        result.push_str("...");
        result
    }
}

/// Sanitize a single line of text for display (convenience wrapper)
///
/// This is a convenience function that sanitizes text and ensures it's a single line
/// by replacing any remaining newlines with spaces.
pub fn sanitize_single_line(text: &str, max_length: Option<usize>) -> String {
    let sanitized = sanitize_display_text(text, max_length);
    // Replace any remaining newlines and tabs with spaces to ensure single line
    sanitized.replace(['\n', '\t'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verifies CSI escape sequences (colors, cursor, clear) are stripped.
    #[test]
    fn test_strip_csi_sequences() {
        // Common color codes
        assert_eq!(
            strip_problematic_sequences("\x1b[31mRed text\x1b[0m"),
            "Red text"
        );
        assert_eq!(
            strip_problematic_sequences("\x1b[1;32mBold green\x1b[0m"),
            "Bold green"
        );

        // Cursor positioning
        assert_eq!(strip_problematic_sequences("\x1b[1;1HHello"), "Hello");

        // Clear screen
        assert_eq!(
            strip_problematic_sequences("Before\x1b[2JAfter"),
            "BeforeAfter"
        );
    }

    /// Verifies OSC sequences (window titles) with BEL and ESC terminators are stripped.
    #[test]
    fn test_strip_osc_sequences() {
        // Window title with BEL terminator
        assert_eq!(
            strip_problematic_sequences("\x1b]0;Window Title\x07Text"),
            "Text"
        );

        // Window title with ESC\ terminator
        assert_eq!(
            strip_problematic_sequences("\x1b]0;Window Title\x1b\\Text"),
            "Text"
        );
    }

    /// Verifies control characters are stripped while preserving newlines and tabs.
    #[test]
    fn test_strip_control_characters() {
        // Bell character
        assert_eq!(strip_problematic_sequences("Hello\x07World"), "HelloWorld");

        // Backspace
        assert_eq!(strip_problematic_sequences("Hello\x08World"), "HelloWorld");

        // Preserve newlines and tabs
        assert_eq!(strip_problematic_sequences("Hello\nWorld"), "Hello\nWorld");
        assert_eq!(strip_problematic_sequences("Hello\tWorld"), "Hello\tWorld");
    }

    /// Verifies plain text without escape sequences passes through unchanged.
    #[test]
    fn test_plain_text() {
        let plain = "Just plain text";
        assert_eq!(strip_problematic_sequences(plain), plain);
    }

    /// Verifies multiple different escape sequence types are all stripped.
    #[test]
    fn test_mixed_sequences() {
        let mixed = "\x1b[31mRed\x1b[0m Normal \x1b]0;Title\x07 \x1b[1mBold\x1b[0m";
        assert_eq!(strip_problematic_sequences(mixed), "Red Normal  Bold");
    }

    /// Verifies text truncation adds ellipsis when exceeding max length.
    #[test]
    fn test_truncate_with_ellipsis() {
        assert_eq!(truncate_with_ellipsis("Short", 10), "Short");
        assert_eq!(truncate_with_ellipsis("Exactly ten", 11), "Exactly ten");
        assert_eq!(
            truncate_with_ellipsis("This is a very long string", 10),
            "This is a ..."
        );
    }

    /// Verifies truncation handles Unicode characters without breaking them.
    #[test]
    fn test_truncate_unicode() {
        // Unicode characters should be handled correctly
        let emoji_text = "Hello 👋 World 🌍";
        let result = truncate_with_ellipsis(emoji_text, 10);
        // Should not break in the middle of emoji
        assert!(result.starts_with("Hello 👋 W") || result.starts_with("Hello 👋 Wo"));
    }

    /// Verifies display text sanitization strips sequences and optionally truncates.
    #[test]
    fn test_sanitize_display_text() {
        // Combined test
        let input = "\x1b[31mRed\x1b[0m with \x07 control";
        assert_eq!(sanitize_display_text(input, None), "Red with  control");

        // With truncation
        let long = "\x1b[31m".to_string() + &"a".repeat(100) + "\x1b[0m";
        let result = sanitize_display_text(&long, Some(10));
        assert_eq!(result.len(), 13); // 10 chars + "..."
    }

    /// Verifies single line sanitization removes newlines and escape sequences.
    #[test]
    fn test_sanitize_single_line() {
        let multiline = "Line 1\nLine 2\tTab";
        assert_eq!(sanitize_single_line(multiline, None), "Line 1 Line 2 Tab");

        let with_escape = "\x1b[31mRed\ntext\x1b[0m";
        assert_eq!(sanitize_single_line(with_escape, None), "Red text");
    }

    /// Verifies malformed and incomplete escape sequences are handled gracefully.
    #[test]
    fn test_malformed_sequences() {
        // Incomplete CSI sequence (no terminator)
        assert_eq!(strip_problematic_sequences("\x1b[31"), "");

        // ESC at end of string
        assert_eq!(strip_problematic_sequences("Text\x1b"), "Text");

        // Just ESC followed by [
        assert_eq!(strip_problematic_sequences("Text\x1b["), "Text");
    }

    /// Verifies real-world git diff and shell prompt outputs are cleaned correctly.
    #[test]
    fn test_real_world_examples() {
        // Git diff output with colors
        let git_diff = "\x1b[32m+Added line\x1b[0m\n\x1b[31m-Removed line\x1b[0m";
        assert_eq!(
            strip_problematic_sequences(git_diff),
            "+Added line\n-Removed line"
        );

        // Shell prompt with colors and cursor positioning
        let shell = "\x1b]0;user@host\x07\x1b[1;32muser@host\x1b[0m:\x1b[1;34m~\x1b[0m$ ";
        assert_eq!(strip_problematic_sequences(shell), "user@host:~$ ");
    }

    /// Verifies "Error:" prefix is stripped from output text.
    #[test]
    fn test_strip_error_prefix() {
        // Test stripping "Error: " prefix
        let text = "Error: Analyzing the code structure";
        let result = sanitize_single_line(text, None);
        assert_eq!(result, "Analyzing the code structure");

        // Case variations
        assert_eq!(
            sanitize_single_line("ERROR: Something happened", None),
            "Something happened"
        );
    }

    /// Verifies Warning, Debug, and Info prefixes are stripped from text.
    #[test]
    fn test_strip_various_prefixes() {
        // Warning prefix
        assert_eq!(
            sanitize_single_line("Warning: File not found", None),
            "File not found"
        );

        // Debug prefix
        assert_eq!(
            sanitize_single_line("Debug: Processing input", None),
            "Processing input"
        );

        // Info prefix
        assert_eq!(
            sanitize_single_line("INFO: Task started", None),
            "Task started"
        );

        // Text without prefix should remain unchanged
        assert_eq!(
            sanitize_single_line("Just a normal thought", None),
            "Just a normal thought"
        );
    }

    /// Verifies prefix stripping works correctly with embedded escape sequences.
    #[test]
    fn test_prefix_stripping_with_escape_sequences() {
        // Real-world case: agent output with both escape sequences and Error prefix
        let text = "Error: \x1b[31mFile not found\x1b[0m in directory";
        let result = sanitize_single_line(text, None);
        assert_eq!(result, "File not found in directory");

        // Escape sequences before prefix
        let text2 = "\x1b[31mError: \x1b[0mSomething went wrong";
        let result2 = sanitize_single_line(text2, None);
        // Should strip escape sequences first, then Error prefix
        assert_eq!(result2, "Something went wrong");
    }

    /// Verifies prefixes are only stripped from the start, not mid-text.
    #[test]
    fn test_prefix_only_at_start() {
        // "Error:" in the middle of text should not be stripped
        let text = "The Error: was in the logs";
        let result = sanitize_single_line(text, None);
        assert_eq!(result, "The Error: was in the logs");

        // Multiple occurrences - only strip the first
        let text2 = "Error: Found Error: in output";
        let result2 = sanitize_single_line(text2, None);
        assert_eq!(result2, "Found Error: in output");
    }
}
