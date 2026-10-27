// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Text Utilities for Agent Message Detection
//!
//! This module provides shared utilities for processing terminal output text:
//! - ANSI escape code stripping
//! - Multi-line message buffering and assembly
//! - Unicode-aware text processing
//!
//! # ANSI Escape Codes
//!
//! Terminal output commonly contains ANSI escape sequences for:
//! - Colors (SGR - Select Graphic Rendition)
//! - Cursor movement
//! - Screen clearing
//! - Other terminal control
//!
//! These must be stripped to get clean message content for storage and comparison.
//!
//! # Multi-line Messages
//!
//! Agent messages often span multiple terminal lines due to:
//! - Long messages wrapping
//! - Streaming output (partial lines)
//! - Deliberate multi-paragraph formatting
//!
//! The [`MessageBuffer`] helps accumulate partial lines and detect message boundaries.

use std::borrow::Cow;

/// Strips ANSI escape codes from a string.
///
/// This handles the common ANSI escape sequences found in terminal output:
/// - CSI (Control Sequence Introducer) sequences: `ESC [` followed by parameters
/// - SGR (Select Graphic Rendition) for colors: `ESC [0m`, `ESC [31m`, etc.
/// - Cursor movement: `ESC [H`, `ESC [2J`, etc.
/// - OSC (Operating System Command) sequences: `ESC ]` ... `BEL` or `ESC \`
///
/// # Arguments
///
/// * `input` - The input string potentially containing ANSI codes
///
/// # Returns
///
/// A string with all ANSI escape sequences removed. Returns a `Cow<str>` to
/// avoid allocation when the input contains no escape sequences.
///
/// # Example
///
/// ```rust
/// use ah_agents::output_matchers::strip_ansi_codes;
///
/// let colored = "\x1b[31mRed text\x1b[0m";
/// assert_eq!(strip_ansi_codes(colored), "Red text");
///
/// let plain = "No escape codes";
/// assert_eq!(strip_ansi_codes(plain), "No escape codes");
/// ```
///
/// # References
///
/// - ECMA-48: Control Functions for Coded Character Sets
///   <https://www.ecma-international.org/publications-and-standards/standards/ecma-48/>
/// - XTerm Control Sequences
///   <https://invisible-island.net/xterm/ctlseqs/ctlseqs.html>
pub fn strip_ansi_codes(input: &str) -> Cow<'_, str> {
    // Fast path: if no escape character, return as-is
    if !input.contains('\x1b') {
        return Cow::Borrowed(input);
    }

    let mut result = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        if c == '\x1b' {
            // Start of an escape sequence
            match chars.peek() {
                Some('[') => {
                    // CSI sequence: ESC [ ... final_byte
                    chars.next(); // consume '['
                    // Skip parameter bytes (0x30-0x3F) and intermediate bytes (0x20-0x2F)
                    // until we hit the final byte (0x40-0x7E)
                    loop {
                        match chars.peek() {
                            Some(&ch) if ('\x40'..='\x7e').contains(&ch) => {
                                chars.next(); // consume final byte
                                break;
                            }
                            Some(_) => {
                                chars.next(); // skip parameter/intermediate byte
                            }
                            None => break, // malformed sequence
                        }
                    }
                }
                Some(']') => {
                    // OSC sequence: ESC ] ... (ST or BEL)
                    // ST is ESC \ and BEL is \x07
                    chars.next(); // consume ']'
                    loop {
                        match chars.next() {
                            Some('\x07') => break, // BEL terminates
                            Some('\x1b') => {
                                // Check for ST (ESC \)
                                if chars.peek() == Some(&'\\') {
                                    chars.next();
                                    break;
                                }
                            }
                            None => break, // malformed sequence
                            _ => continue, // skip OSC content
                        }
                    }
                }
                Some('(') | Some(')') | Some('*') | Some('+') => {
                    // Character set designation: ESC ( X, ESC ) X, etc.
                    chars.next(); // consume designation char
                    chars.next(); // consume character set specifier
                }
                Some(c) if ('\x40'..='\x5f').contains(c) => {
                    // Fe escape sequences (C1 control codes): ESC X where X is 0x40-0x5F
                    chars.next(); // consume the C1 code
                }
                _ => {
                    // Unknown escape sequence, just skip the ESC
                }
            }
        } else {
            result.push(c);
        }
    }

    Cow::Owned(result)
}

/// Buffer for accumulating multi-line agent messages.
///
/// Terminal output arrives as a stream of bytes/lines, and agent messages
/// may span multiple lines. This buffer helps:
/// 1. Accumulate partial lines until a complete message is available
/// 2. Detect message boundaries (empty lines, tool starts, etc.)
/// 3. Handle streaming output where lines arrive character-by-character
///
/// # Example
///
/// ```rust
/// use ah_agents::output_matchers::MessageBuffer;
///
/// let mut buffer = MessageBuffer::new();
///
/// // Accumulate lines
/// buffer.push_line("I'll help you with that.");
/// buffer.push_line("Let me create the file.");
///
/// // Check if we have content
/// assert!(!buffer.is_empty());
///
/// // Get and clear the accumulated message
/// let message = buffer.take();
/// assert_eq!(message, "I'll help you with that.\nLet me create the file.");
/// ```
#[derive(Debug, Clone, Default)]
pub struct MessageBuffer {
    /// Accumulated lines of the current message
    lines: Vec<String>,
    /// Whether we're currently accumulating a message
    in_message: bool,
}

impl MessageBuffer {
    /// Create a new empty message buffer.
    pub fn new() -> Self {
        Self {
            lines: Vec::new(),
            in_message: false,
        }
    }

    /// Push a line to the buffer.
    ///
    /// The line should already have ANSI codes stripped if clean content is desired.
    pub fn push_line(&mut self, line: &str) {
        self.lines.push(line.to_string());
        self.in_message = true;
    }

    /// Check if the buffer is empty.
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Check if we're currently accumulating a message.
    pub fn is_in_message(&self) -> bool {
        self.in_message
    }

    /// Get the number of lines in the buffer.
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// Take the accumulated message, clearing the buffer.
    ///
    /// Returns the lines joined with newlines.
    pub fn take(&mut self) -> String {
        let result = self.lines.join("\n");
        self.lines.clear();
        self.in_message = false;
        result
    }

    /// Peek at the accumulated content without clearing.
    pub fn peek(&self) -> String {
        self.lines.join("\n")
    }

    /// Clear the buffer without returning the content.
    pub fn clear(&mut self) {
        self.lines.clear();
        self.in_message = false;
    }

    /// Mark the message as complete (boundary detected).
    ///
    /// This sets `in_message` to false without clearing the buffer,
    /// indicating that the current message is complete and ready to be taken.
    pub fn mark_complete(&mut self) {
        self.in_message = false;
    }
}

/// Represents a detected agent message with metadata.
///
/// This struct is intended for use in M7 (Real-time PTY Stream Processing)
/// where the AgentMessageDetector will emit DetectedMessage events for
/// the ObservedEventTimeline.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedMessage {
    /// The clean text content of the message
    pub content: String,
    /// Whether this appears to be a "thinking" message (internal reasoning)
    pub is_thinking: bool,
    /// The starting line index (if known)
    pub start_line: Option<usize>,
    /// The ending line index (if known)
    pub end_line: Option<usize>,
}

#[allow(dead_code)]
impl DetectedMessage {
    /// Create a new detected message with just content.
    pub fn new(content: String) -> Self {
        Self {
            content,
            is_thinking: false,
            start_line: None,
            end_line: None,
        }
    }

    /// Create a new detected message with thinking flag.
    pub fn with_thinking(content: String, is_thinking: bool) -> Self {
        Self {
            content,
            is_thinking,
            start_line: None,
            end_line: None,
        }
    }

    /// Set the line range for this message.
    pub fn with_line_range(mut self, start: usize, end: usize) -> Self {
        self.start_line = Some(start);
        self.end_line = Some(end);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ============================================================================
    // ANSI Escape Code Stripping Tests
    // ============================================================================

    /// Test stripping basic SGR (color) codes.
    #[test]
    #[serial_test::parallel(env)]
    fn test_strip_ansi_sgr_codes() {
        // Red text
        assert_eq!(strip_ansi_codes("\x1b[31mRed\x1b[0m"), "Red");

        // Bold green
        assert_eq!(
            strip_ansi_codes("\x1b[1;32mBold Green\x1b[0m"),
            "Bold Green"
        );

        // Multiple colors in one string
        assert_eq!(
            strip_ansi_codes("\x1b[31mRed\x1b[0m and \x1b[32mGreen\x1b[0m"),
            "Red and Green"
        );

        // 256-color mode
        assert_eq!(strip_ansi_codes("\x1b[38;5;196mColor\x1b[0m"), "Color");

        // True color (24-bit)
        assert_eq!(
            strip_ansi_codes("\x1b[38;2;255;0;0mTrue Red\x1b[0m"),
            "True Red"
        );
    }

    /// Test stripping cursor movement codes.
    #[test]
    #[serial_test::parallel(env)]
    fn test_strip_ansi_cursor_codes() {
        // Cursor up
        assert_eq!(strip_ansi_codes("\x1b[AText"), "Text");

        // Cursor down with count
        assert_eq!(strip_ansi_codes("\x1b[5BText"), "Text");

        // Cursor position
        assert_eq!(strip_ansi_codes("\x1b[10;20HText"), "Text");

        // Cursor home
        assert_eq!(strip_ansi_codes("\x1b[HText"), "Text");
    }

    /// Test stripping screen clearing codes.
    #[test]
    #[serial_test::parallel(env)]
    fn test_strip_ansi_clear_codes() {
        // Clear screen
        assert_eq!(strip_ansi_codes("\x1b[2JText"), "Text");

        // Clear line
        assert_eq!(strip_ansi_codes("\x1b[2KText"), "Text");

        // Clear to end of line
        assert_eq!(strip_ansi_codes("\x1b[KText"), "Text");
    }

    /// Test stripping OSC (Operating System Command) sequences.
    #[test]
    #[serial_test::parallel(env)]
    fn test_strip_ansi_osc_codes() {
        // Set window title (terminated by BEL)
        assert_eq!(strip_ansi_codes("\x1b]0;Window Title\x07Text"), "Text");

        // Set window title (terminated by ST)
        assert_eq!(strip_ansi_codes("\x1b]0;Window Title\x1b\\Text"), "Text");

        // Hyperlink
        assert_eq!(
            strip_ansi_codes("\x1b]8;;https://example.com\x07Link\x1b]8;;\x07"),
            "Link"
        );
    }

    /// Test that strings without ANSI codes are returned unchanged.
    #[test]
    #[serial_test::parallel(env)]
    fn test_strip_ansi_no_codes() {
        let plain = "Just plain text";
        let result = strip_ansi_codes(plain);

        // Should return borrowed reference (no allocation)
        assert!(matches!(result, Cow::Borrowed(_)));
        assert_eq!(result, plain);
    }

    /// Test handling of malformed or edge-case escape sequences.
    #[test]
    #[serial_test::parallel(env)]
    fn test_strip_ansi_malformed() {
        // Incomplete CSI sequence - note that 'T' (0x54) is a valid final byte (SD - Scroll Down)
        // so ESC [ T is technically a complete sequence, consuming the T
        assert_eq!(strip_ansi_codes("\x1b[Text"), "ext");

        // CSI with explicit parameters then text
        assert_eq!(strip_ansi_codes("\x1b[0mText"), "Text");

        // Escape without sequence introducer - the next char is checked
        // 'T' is in the Fe range (0x40-0x5F) so it's consumed as a C1 code
        assert_eq!(strip_ansi_codes("\x1bText"), "ext");

        // Double escape - each ESC looks for a sequence
        assert_eq!(strip_ansi_codes("\x1b\x1bText"), "ext");

        // ESC followed by lowercase - not a valid sequence, ESC skipped but text preserved
        assert_eq!(strip_ansi_codes("\x1babc"), "abc");
    }

    /// Test with unicode content.
    #[test]
    #[serial_test::parallel(env)]
    fn test_strip_ansi_unicode() {
        // Emoji with color codes
        assert_eq!(
            strip_ansi_codes("\x1b[33m\u{2728} Sparkles\x1b[0m"),
            "\u{2728} Sparkles"
        );

        // CJK characters
        assert_eq!(
            strip_ansi_codes("\x1b[31m\u{4e2d}\u{6587}\x1b[0m"),
            "\u{4e2d}\u{6587}"
        );

        // RTL text (Hebrew)
        assert_eq!(
            strip_ansi_codes("\x1b[32m\u{05e9}\u{05dc}\u{05d5}\u{05dd}\x1b[0m"),
            "\u{05e9}\u{05dc}\u{05d5}\u{05dd}"
        );
    }

    /// Test stripping Claude Code specific symbols with ANSI codes.
    #[test]
    #[serial_test::parallel(env)]
    fn test_strip_ansi_claude_symbols() {
        // Activity indicator with color
        assert_eq!(
            strip_ansi_codes("\x1b[34m\u{23fa}\x1b[0m I'll help you"),
            "\u{23fa} I'll help you"
        );

        // Tool indicator with color
        assert_eq!(
            strip_ansi_codes("\x1b[33m\u{2726}\x1b[0m Write(file.txt)"),
            "\u{2726} Write(file.txt)"
        );

        // Success indicator
        assert_eq!(
            strip_ansi_codes("\x1b[32m\u{2713}\x1b[0m Done"),
            "\u{2713} Done"
        );

        // Error indicator
        assert_eq!(
            strip_ansi_codes("\x1b[31m\u{2717}\x1b[0m Failed"),
            "\u{2717} Failed"
        );
    }

    // ============================================================================
    // MessageBuffer Tests
    // ============================================================================

    /// Test basic buffer operations.
    #[test]
    #[serial_test::parallel(env)]
    fn test_message_buffer_basic() {
        let mut buffer = MessageBuffer::new();

        assert!(buffer.is_empty());
        assert!(!buffer.is_in_message());

        buffer.push_line("First line");
        assert!(!buffer.is_empty());
        assert!(buffer.is_in_message());
        assert_eq!(buffer.line_count(), 1);

        buffer.push_line("Second line");
        assert_eq!(buffer.line_count(), 2);

        let content = buffer.take();
        assert_eq!(content, "First line\nSecond line");
        assert!(buffer.is_empty());
        assert!(!buffer.is_in_message());
    }

    /// Test peek operation.
    #[test]
    #[serial_test::parallel(env)]
    fn test_message_buffer_peek() {
        let mut buffer = MessageBuffer::new();

        buffer.push_line("Line 1");
        buffer.push_line("Line 2");

        let peeked = buffer.peek();
        assert_eq!(peeked, "Line 1\nLine 2");

        // Buffer should still have content after peek
        assert!(!buffer.is_empty());
        assert_eq!(buffer.line_count(), 2);

        // Take should still work
        let taken = buffer.take();
        assert_eq!(taken, "Line 1\nLine 2");
        assert!(buffer.is_empty());
    }

    /// Test clear operation.
    #[test]
    #[serial_test::parallel(env)]
    fn test_message_buffer_clear() {
        let mut buffer = MessageBuffer::new();

        buffer.push_line("Content");
        assert!(!buffer.is_empty());

        buffer.clear();
        assert!(buffer.is_empty());
        assert!(!buffer.is_in_message());
    }

    /// Test mark_complete operation.
    #[test]
    #[serial_test::parallel(env)]
    fn test_message_buffer_mark_complete() {
        let mut buffer = MessageBuffer::new();

        buffer.push_line("Message content");
        assert!(buffer.is_in_message());

        buffer.mark_complete();
        assert!(!buffer.is_in_message());
        assert!(!buffer.is_empty()); // Content still there

        let content = buffer.take();
        assert_eq!(content, "Message content");
    }

    /// Test with multi-line message simulation.
    #[test]
    #[serial_test::parallel(env)]
    fn test_message_buffer_multiline_message() {
        let mut buffer = MessageBuffer::new();

        // Simulate a multi-paragraph agent message
        buffer.push_line("I'll help you with that task.");
        buffer.push_line("");
        buffer.push_line("First, let me read the file to understand its contents.");
        buffer.push_line("Then I'll make the necessary changes.");

        assert_eq!(buffer.line_count(), 4);

        let content = buffer.take();
        assert!(content.contains("I'll help you"));
        assert!(content.contains("First, let me read"));
    }

    // ============================================================================
    // DetectedMessage Tests
    // ============================================================================

    /// Test DetectedMessage creation and accessors.
    #[test]
    #[serial_test::parallel(env)]
    fn test_detected_message_creation() {
        let msg = DetectedMessage::new("Test message".to_string());
        assert_eq!(msg.content, "Test message");
        assert!(!msg.is_thinking);
        assert!(msg.start_line.is_none());
        assert!(msg.end_line.is_none());
    }

    /// Test DetectedMessage with thinking flag.
    #[test]
    #[serial_test::parallel(env)]
    fn test_detected_message_thinking() {
        let msg = DetectedMessage::with_thinking("Thinking...".to_string(), true);
        assert_eq!(msg.content, "Thinking...");
        assert!(msg.is_thinking);
    }

    /// Test DetectedMessage with line range.
    #[test]
    #[serial_test::parallel(env)]
    fn test_detected_message_line_range() {
        let msg = DetectedMessage::new("Content".to_string()).with_line_range(5, 10);

        assert_eq!(msg.start_line, Some(5));
        assert_eq!(msg.end_line, Some(10));
    }
}
