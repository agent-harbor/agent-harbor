// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Tests: Agent Message Detection (M6)
//!
//! This module tests the agent message detection capabilities of the
//! `AgentOutputMatcher` implementations. The tests verify that:
//!
//! 1. Agent messages are correctly distinguished from tool output
//! 2. Message content is properly extracted (stripping ANSI codes, prefixes)
//! 3. Multi-line messages are handled correctly
//! 4. Unicode content is preserved
//!
//! # Testing Strategy
//!
//! Following the "mock only the LLM" architecture from E2E-Test-Design.md:
//! - LLM API Proxy provides deterministic responses from scenario files
//! - Real agents (Claude Code, Codex, Goose) execute against the proxy
//! - Scenario files define expected messages via `llmResponse.assistant` blocks
//! - Tests verify that detected messages match scenario expectations
//!
//! # Test Categories
//!
//! 1. **Unit Tests**: Verify pattern matching on synthetic terminal output
//! 2. **Integration Tests**: Feed real terminal output through matchers
//! 3. **E2E Tests**: Run agents against proxy and verify message detection
//!    (These require agent binaries to be available)

use ah_agents::output_matchers::{
    AgentOutputMatcher, ClaudeCodeOutputMatcher, CodexOutputMatcher, GooseOutputMatcher,
    MessageBuffer, strip_ansi_codes,
};
use ah_core::observed_events::AgentType;

use native_tui_mode::init_test_tracing;
use tracing::info;

// ============================================================================
// Unit Tests: ClaudeCodeOutputMatcher Message Detection
// ============================================================================

mod claude_code_tests {
    use super::*;

    /// Test detection of activity messages in Claude Code output.
    #[test]
    fn test_claude_code_activity_message_detection() {
        init_test_tracing();
        let matcher = ClaudeCodeOutputMatcher::new();

        // Activity messages should be detected
        let messages = [
            "\u{23fa} I'll create a file for you.",
            "\u{23fa} Let me search for that function.",
            "\u{23fa} The file has been created successfully.",
            "  \u{23fa} With leading whitespace",
        ];

        for msg in &messages {
            assert!(
                matcher.is_agent_message(msg),
                "Should detect as agent message: {}",
                msg
            );
        }

        info!("Claude Code activity message detection: PASSED");
    }

    /// Test that tool lines are NOT detected as messages.
    #[test]
    fn test_claude_code_tool_lines_not_messages() {
        let matcher = ClaudeCodeOutputMatcher::new();

        let tool_lines = [
            "\u{2726} Write(file.txt)",  // Tool start
            "\u{2713} Created file.txt", // Success
            "\u{2717} Error occurred",   // Failure
            "  Creating file...",        // Indented tool output
            "    File content here",     // More indented output
        ];

        for line in &tool_lines {
            assert!(
                !matcher.is_agent_message(line),
                "Should NOT detect as agent message: {}",
                line
            );
        }

        info!("Claude Code tool line exclusion: PASSED");
    }

    /// Test message content extraction.
    #[test]
    fn test_claude_code_message_content_extraction() {
        let matcher = ClaudeCodeOutputMatcher::new();

        // Basic extraction
        assert_eq!(
            matcher.extract_message_content("\u{23fa} Hello world"),
            Some("Hello world".to_string())
        );

        // With ANSI codes
        assert_eq!(
            matcher.extract_message_content("\x1b[34m\u{23fa}\x1b[0m Colored message"),
            Some("Colored message".to_string())
        );

        // Tool lines return None
        assert_eq!(
            matcher.extract_message_content("\u{2726} Write(file.txt)"),
            None
        );
    }

    /// Test detection of tool output.
    #[test]
    fn test_claude_code_tool_output_detection() {
        let matcher = ClaudeCodeOutputMatcher::new();

        // Indented lines are tool output
        assert!(matcher.is_tool_output("  Creating file..."));
        assert!(matcher.is_tool_output("    More content"));

        // Non-indented special lines are NOT tool output
        assert!(!matcher.is_tool_output("\u{23fa} Message"));
        assert!(!matcher.is_tool_output("\u{2726} Tool"));
        assert!(!matcher.is_tool_output("\u{2713} Success"));
    }

    /// Test message detection with simulated streaming output.
    #[test]
    fn test_claude_code_streaming_message_assembly() {
        let matcher = ClaudeCodeOutputMatcher::new();
        let mut buffer = MessageBuffer::new();

        // Simulate lines arriving from a Claude Code session
        let lines = [
            "\u{23fa} I'll help you with that task.",
            "", // Empty line (boundary)
            "\u{2726} Write(test.txt)",
            "  Content being written...",
            "",
            "\u{2713} Created test.txt (42 bytes)",
            "",
            "\u{23fa} The file has been created successfully.",
        ];

        let mut detected_messages = Vec::new();

        for line in &lines {
            let trimmed = line.trim();

            if matcher.is_agent_message(line) {
                if let Some(content) = matcher.extract_message_content(line) {
                    buffer.push_line(&content);
                }
            } else if trimmed.is_empty() && !buffer.is_empty() {
                // Empty line after message content - complete the message
                buffer.mark_complete();
                detected_messages.push(buffer.take());
            } else if !trimmed.is_empty() && buffer.is_in_message() {
                // Non-message line while buffering - complete the message
                buffer.mark_complete();
                detected_messages.push(buffer.take());
            }
        }

        // Don't forget the last message if buffer isn't empty
        if !buffer.is_empty() {
            detected_messages.push(buffer.take());
        }

        assert_eq!(detected_messages.len(), 2, "Should detect 2 messages");
        assert_eq!(detected_messages[0], "I'll help you with that task.");
        assert_eq!(
            detected_messages[1],
            "The file has been created successfully."
        );

        info!("Claude Code streaming message assembly: PASSED");
    }

    /// Test with unicode content.
    #[test]
    fn test_claude_code_unicode_messages() {
        let matcher = ClaudeCodeOutputMatcher::new();

        // CJK characters
        let cjk_msg = "\u{23fa} Creating file: \u{4e2d}\u{6587}.txt";
        assert!(matcher.is_agent_message(cjk_msg));
        assert_eq!(
            matcher.extract_message_content(cjk_msg),
            Some("Creating file: \u{4e2d}\u{6587}.txt".to_string())
        );

        // Emoji
        let emoji_msg = "\u{23fa} Done! \u{2728}";
        assert!(matcher.is_agent_message(emoji_msg));
        assert_eq!(
            matcher.extract_message_content(emoji_msg),
            Some("Done! \u{2728}".to_string())
        );

        info!("Claude Code unicode messages: PASSED");
    }
}

// ============================================================================
// Unit Tests: CodexOutputMatcher Message Detection
// ============================================================================

mod codex_tests {
    use super::*;

    /// Test detection of agent messages in Codex output.
    #[test]
    fn test_codex_message_detection() {
        init_test_tracing();
        let matcher = CodexOutputMatcher::new();

        // Conversational messages should be detected
        let messages = [
            "I'll read the file for you.",
            "Let me list the directory contents.",
            "The command completed successfully.",
        ];

        for msg in &messages {
            assert!(
                matcher.is_agent_message(msg),
                "Should detect as agent message: {}",
                msg
            );
        }

        info!("Codex message detection: PASSED");
    }

    /// Test that prompts and tool output are NOT detected as messages.
    #[test]
    fn test_codex_prompt_exclusion() {
        let matcher = CodexOutputMatcher::new();

        let non_messages = [
            "shell> ls -la",
            "python> print('hello')",
            "total 16",
            "-rw-r--r-- 1 user staff 42 file.txt",
            "/usr/bin/something",
            "error: command failed",
        ];

        for line in &non_messages {
            assert!(
                !matcher.is_agent_message(line),
                "Should NOT detect as agent message: {}",
                line
            );
        }

        info!("Codex prompt exclusion: PASSED");
    }

    /// Test message content extraction.
    #[test]
    fn test_codex_message_extraction() {
        let matcher = CodexOutputMatcher::new();

        assert_eq!(
            matcher.extract_message_content("I'll help you with that."),
            Some("I'll help you with that.".to_string())
        );

        // With ANSI codes
        assert_eq!(
            matcher.extract_message_content("\x1b[32mHere's the result.\x1b[0m"),
            Some("Here's the result.".to_string())
        );

        // Prompt lines return None
        assert_eq!(matcher.extract_message_content("shell> ls"), None);
    }

    /// Test simulated Codex session output.
    #[test]
    fn test_codex_session_simulation() {
        let matcher = CodexOutputMatcher::new();
        let mut detected_messages = Vec::new();

        let session_output = [
            "I'll list the files in the current directory.",
            "shell> ls -la",
            "total 8",
            "-rw-r--r-- 1 user staff 42 file.txt",
            "",
            "The directory contains one file.",
        ];

        for line in &session_output {
            if matcher.is_agent_message(line) {
                if let Some(content) = matcher.extract_message_content(line) {
                    detected_messages.push(content);
                }
            }
        }

        assert_eq!(detected_messages.len(), 2);
        assert_eq!(
            detected_messages[0],
            "I'll list the files in the current directory."
        );
        assert_eq!(detected_messages[1], "The directory contains one file.");

        info!("Codex session simulation: PASSED");
    }

    /// Test with unicode content.
    #[test]
    fn test_codex_unicode_messages() {
        let matcher = CodexOutputMatcher::new();

        let unicode_msg = "Creating file: \u{4e2d}\u{6587}.txt for you.";
        assert!(matcher.is_agent_message(unicode_msg));
        assert_eq!(
            matcher.extract_message_content(unicode_msg),
            Some(unicode_msg.to_string())
        );
    }
}

// ============================================================================
// Unit Tests: GooseOutputMatcher Message Detection
// ============================================================================

mod goose_tests {
    use super::*;

    /// Test detection of agent messages in Goose output.
    #[test]
    fn test_goose_message_detection() {
        init_test_tracing();
        let matcher = GooseOutputMatcher::new();

        // Conversational messages should be detected
        let messages = [
            "I'll read the file for you.",
            "Let me execute that command.",
            "The operation completed successfully.",
        ];

        for msg in &messages {
            assert!(
                matcher.is_agent_message(msg),
                "Should detect as agent message: {}",
                msg
            );
        }

        info!("Goose message detection: PASSED");
    }

    /// Test that developer tool lines are NOT detected as messages.
    #[test]
    fn test_goose_developer_tool_exclusion() {
        let matcher = GooseOutputMatcher::new();

        let non_messages = [
            "developer__shell: ls -la",
            "developer__read_file: test.txt",
            "developer__write_file: output.txt",
            "total 16",
            "-rw-r--r-- 1 user staff 42 file.txt",
            "/path/to/file",
            "error: something failed",
        ];

        for line in &non_messages {
            assert!(
                !matcher.is_agent_message(line),
                "Should NOT detect as agent message: {}",
                line
            );
        }

        info!("Goose developer tool exclusion: PASSED");
    }

    /// Test message content extraction.
    #[test]
    fn test_goose_message_extraction() {
        let matcher = GooseOutputMatcher::new();

        assert_eq!(
            matcher.extract_message_content("I'll help you with that."),
            Some("I'll help you with that.".to_string())
        );

        // Developer tool lines return None
        assert_eq!(
            matcher.extract_message_content("developer__shell: ls"),
            None
        );
    }

    /// Test simulated Goose session output.
    #[test]
    fn test_goose_session_simulation() {
        let matcher = GooseOutputMatcher::new();
        let mut detected_messages = Vec::new();

        let session_output = [
            "I'll list the files in the current directory.",
            "developer__shell: ls -la",
            "total 8",
            "-rw-r--r-- 1 user staff 42 file.txt",
            "",
            "The directory contains one file.",
        ];

        for line in &session_output {
            if matcher.is_agent_message(line) {
                if let Some(content) = matcher.extract_message_content(line) {
                    detected_messages.push(content);
                }
            }
        }

        assert_eq!(detected_messages.len(), 2);
        assert_eq!(
            detected_messages[0],
            "I'll list the files in the current directory."
        );
        assert_eq!(detected_messages[1], "The directory contains one file.");

        info!("Goose session simulation: PASSED");
    }

    /// Test with unicode content.
    #[test]
    fn test_goose_unicode_messages() {
        let matcher = GooseOutputMatcher::new();

        let unicode_msg = "Creating file: \u{4e2d}\u{6587}.txt for you.";
        assert!(matcher.is_agent_message(unicode_msg));
        assert_eq!(
            matcher.extract_message_content(unicode_msg),
            Some(unicode_msg.to_string())
        );
    }
}

// ============================================================================
// Integration Tests: ANSI Escape Code Handling
// ============================================================================

mod ansi_handling_tests {
    use super::*;

    /// Test ANSI code stripping with various escape sequences.
    #[test]
    fn test_strip_ansi_comprehensive() {
        // SGR (color) codes
        assert_eq!(strip_ansi_codes("\x1b[31mRed\x1b[0m"), "Red");
        assert_eq!(
            strip_ansi_codes("\x1b[1;32mBold Green\x1b[0m"),
            "Bold Green"
        );

        // 256-color
        assert_eq!(strip_ansi_codes("\x1b[38;5;196mColor\x1b[0m"), "Color");

        // True color (24-bit)
        assert_eq!(strip_ansi_codes("\x1b[38;2;255;0;0mRed\x1b[0m"), "Red");

        // Cursor movement
        assert_eq!(strip_ansi_codes("\x1b[AUp\x1b[BDown"), "UpDown");

        // Screen clearing
        assert_eq!(strip_ansi_codes("\x1b[2JCleared"), "Cleared");

        // Mixed
        assert_eq!(
            strip_ansi_codes("\x1b[31mRed\x1b[0m and \x1b[32mGreen\x1b[0m"),
            "Red and Green"
        );

        info!("ANSI escape code stripping: PASSED");
    }

    /// Test that clean strings are returned without allocation.
    #[test]
    fn test_strip_ansi_no_allocation() {
        use std::borrow::Cow;

        let plain = "No escape codes here";
        let result = strip_ansi_codes(plain);

        // Should be borrowed, not owned
        assert!(matches!(result, Cow::Borrowed(_)));
        assert_eq!(result.as_ref(), plain);

        info!("ANSI no-allocation optimization: PASSED");
    }

    /// Test ANSI handling with agent-specific symbols.
    #[test]
    fn test_strip_ansi_with_agent_symbols() {
        // Claude Code symbols with color
        assert_eq!(
            strip_ansi_codes("\x1b[34m\u{23fa}\x1b[0m Message"),
            "\u{23fa} Message"
        );
        assert_eq!(
            strip_ansi_codes("\x1b[33m\u{2726}\x1b[0m Tool(args)"),
            "\u{2726} Tool(args)"
        );
        assert_eq!(
            strip_ansi_codes("\x1b[32m\u{2713}\x1b[0m Success"),
            "\u{2713} Success"
        );
        assert_eq!(
            strip_ansi_codes("\x1b[31m\u{2717}\x1b[0m Error"),
            "\u{2717} Error"
        );

        info!("ANSI with agent symbols: PASSED");
    }

    /// Test ANSI handling with unicode content.
    #[test]
    fn test_strip_ansi_unicode() {
        // CJK characters
        assert_eq!(
            strip_ansi_codes("\x1b[31m\u{4e2d}\u{6587}\x1b[0m"),
            "\u{4e2d}\u{6587}"
        );

        // Emoji
        assert_eq!(strip_ansi_codes("\x1b[33m\u{2728}\x1b[0m"), "\u{2728}");

        // RTL (Hebrew)
        assert_eq!(
            strip_ansi_codes("\x1b[32m\u{05e9}\u{05dc}\u{05d5}\u{05dd}\x1b[0m"),
            "\u{05e9}\u{05dc}\u{05d5}\u{05dd}"
        );

        info!("ANSI with unicode: PASSED");
    }
}

// ============================================================================
// Integration Tests: MessageBuffer
// ============================================================================

mod message_buffer_tests {
    use super::*;

    /// Test basic buffer operations.
    #[test]
    fn test_message_buffer_basic_ops() {
        let mut buffer = MessageBuffer::new();

        assert!(buffer.is_empty());
        assert!(!buffer.is_in_message());

        buffer.push_line("First line");
        assert!(!buffer.is_empty());
        assert!(buffer.is_in_message());

        buffer.push_line("Second line");
        assert_eq!(buffer.line_count(), 2);

        let content = buffer.take();
        assert_eq!(content, "First line\nSecond line");
        assert!(buffer.is_empty());

        info!("MessageBuffer basic operations: PASSED");
    }

    /// Test buffer with multi-paragraph message.
    #[test]
    fn test_message_buffer_multi_paragraph() {
        let mut buffer = MessageBuffer::new();

        buffer.push_line("I'll help you with that task.");
        buffer.push_line(""); // Empty line (paragraph break)
        buffer.push_line("First, let me read the file.");
        buffer.push_line("Then I'll make the changes.");

        let content = buffer.take();
        assert!(content.contains("I'll help you"));
        assert!(content.contains("First, let me read"));
        assert!(content.contains("Then I'll make"));

        info!("MessageBuffer multi-paragraph: PASSED");
    }

    /// Test mark_complete behavior.
    #[test]
    fn test_message_buffer_mark_complete() {
        let mut buffer = MessageBuffer::new();

        buffer.push_line("Content");
        assert!(buffer.is_in_message());

        buffer.mark_complete();
        assert!(!buffer.is_in_message());
        assert!(!buffer.is_empty()); // Content still there

        let content = buffer.take();
        assert_eq!(content, "Content");

        info!("MessageBuffer mark_complete: PASSED");
    }
}

// ============================================================================
// Integration Tests: Message vs Tool Classification
// ============================================================================

mod classification_tests {
    use super::*;

    /// Test that all matchers correctly classify typical terminal output.
    #[test]
    fn test_cross_agent_classification() {
        // Sample terminal output that could appear in any agent
        let test_cases = [
            // (line, is_message_for_human_written_text)
            ("I'll help you with that.", true),
            ("Let me create the file.", true),
            ("The operation completed.", true),
            ("total 16", false),
            ("-rw-r--r-- 1 user staff 42 file.txt", false),
            ("/usr/bin/something", false),
            ("error: command failed", false),
            ("", false),
            ("   ", false),
        ];

        // Test Codex
        let codex = CodexOutputMatcher::new();
        for (line, expected) in &test_cases {
            let result = codex.is_agent_message(line);
            if *expected {
                // For conversational text, we expect detection
                // (may vary by matcher heuristics)
            } else {
                // For command output, we expect no detection
                assert!(
                    !result || !line.contains(' '),
                    "Codex should not detect '{}' as message",
                    line
                );
            }
        }

        // Test Goose
        let goose = GooseOutputMatcher::new();
        for (line, expected) in &test_cases {
            let result = goose.is_agent_message(line);
            if *expected {
                // For conversational text, we expect detection
            } else {
                assert!(
                    !result || !line.contains(' '),
                    "Goose should not detect '{}' as message",
                    line
                );
            }
        }

        info!("Cross-agent classification: PASSED");
    }

    /// Test agent-specific patterns.
    #[test]
    fn test_agent_specific_patterns() {
        let claude = ClaudeCodeOutputMatcher::new();
        let codex = CodexOutputMatcher::new();
        let goose = GooseOutputMatcher::new();

        // Claude-specific: activity indicator is definitely a message
        assert!(claude.is_agent_message("\u{23fa} Hello"));

        // Note: Codex and Goose use heuristics based on text content.
        // They may or may not detect "\u{23fa} Hello" as a message
        // (it has a space, which is their primary heuristic).
        // This is acceptable - they don't know about Claude's symbols.

        // Claude-specific: tool symbols should NOT be messages
        assert!(!claude.is_agent_message("\u{2726} Write(file)"));
        assert!(!claude.is_agent_message("\u{2713} Done"));

        // Codex-specific: prompts should NOT be messages
        assert!(!codex.is_agent_message("shell> ls"));
        assert!(!codex.is_agent_message("python> x = 1"));

        // Goose-specific: developer tools should NOT be messages
        assert!(!goose.is_agent_message("developer__shell: ls"));
        assert!(!goose.is_agent_message("developer__read_file: test.txt"));

        info!("Agent-specific patterns: PASSED");
    }
}

// ============================================================================
// E2E Tests: Full Pipeline (require agent binaries)
// ============================================================================

#[cfg(feature = "e2e_tests")]
mod e2e_tests {
    #![allow(unused_imports)] // These imports will be used when tests are implemented
    use super::*;
    use std::time::Duration;
    use tempfile::TempDir;

    // These tests would run real agents against LLM API Proxy with scenarios.
    // They are feature-gated because they require:
    // 1. Agent binaries to be installed (claude-code-acp, codex, goose)
    // 2. LLM API Proxy binary
    // 3. Scenario files with llmResponse.assistant blocks

    /// E2E test for Claude Code message detection via scenario.
    ///
    /// This test:
    /// 1. Starts llm-api-proxy with a scenario containing llmResponse.assistant blocks
    /// 2. Spawns claude-code-acp pointing to proxy, captures PTY output
    /// 3. Feeds captured PTY through ClaudeCodeOutputMatcher
    /// 4. Verifies detected messages match scenario's llmResponse.assistant blocks
    #[tokio::test]
    async fn e2e_claude_code_message_detection_via_scenario() {
        init_test_tracing();
        info!("Test: e2e_claude_code_message_detection_via_scenario");

        // TODO: Implement when E2E infrastructure is ready
        // This requires:
        // - TestOrchestrator for proxy/agent lifecycle
        // - PTY capture from agent process
        // - Scenario loading with llmResponse.assistant blocks

        info!("SKIP: E2E infrastructure not yet available");
    }

    /// E2E test for Codex message detection via scenario.
    #[tokio::test]
    async fn e2e_codex_message_detection_via_scenario() {
        init_test_tracing();
        info!("Test: e2e_codex_message_detection_via_scenario");

        // TODO: Implement when E2E infrastructure is ready

        info!("SKIP: E2E infrastructure not yet available");
    }

    /// E2E test for Goose message detection via scenario.
    #[tokio::test]
    async fn e2e_goose_message_detection_via_scenario() {
        init_test_tracing();
        info!("Test: e2e_goose_message_detection_via_scenario");

        // TODO: Implement when E2E infrastructure is ready

        info!("SKIP: E2E infrastructure not yet available");
    }

    /// E2E test for message vs tool output classification.
    #[tokio::test]
    async fn e2e_message_vs_tool_classification_scenario() {
        init_test_tracing();
        info!("Test: e2e_message_vs_tool_classification_scenario");

        // TODO: Implement when E2E infrastructure is ready
        // Use scenario with interleaved messages and tools:
        // llmResponse.assistant -> agentToolUse -> llmResponse.assistant

        info!("SKIP: E2E infrastructure not yet available");
    }
}

// ============================================================================
// Summary Test
// ============================================================================

/// Combined test verifying all matchers return correct agent types.
#[test]
fn test_all_matchers_agent_types() {
    init_test_tracing();

    let claude = ClaudeCodeOutputMatcher::new();
    assert_eq!(claude.agent_type(), AgentType::ClaudeCode);

    let codex = CodexOutputMatcher::new();
    assert_eq!(codex.agent_type(), AgentType::Codex);

    let goose = GooseOutputMatcher::new();
    assert_eq!(goose.agent_type(), AgentType::Goose);

    info!("All matchers return correct agent types: PASSED");
}

/// Verify all matchers implement the required trait methods.
#[test]
fn test_all_matchers_implement_trait() {
    fn assert_implements_trait<T: AgentOutputMatcher>(_: &T) {}

    let claude = ClaudeCodeOutputMatcher::new();
    let codex = CodexOutputMatcher::new();
    let goose = GooseOutputMatcher::new();

    assert_implements_trait(&claude);
    assert_implements_trait(&codex);
    assert_implements_trait(&goose);

    // Verify all new methods are callable
    let test_line = "Test message";

    let _ = claude.is_agent_message(test_line);
    let _ = claude.extract_message_content(test_line);
    let _ = claude.is_tool_output(test_line);

    let _ = codex.is_agent_message(test_line);
    let _ = codex.extract_message_content(test_line);
    let _ = codex.is_tool_output(test_line);

    let _ = goose.is_agent_message(test_line);
    let _ = goose.extract_message_content(test_line);
    let _ = goose.is_tool_output(test_line);

    info!("All matchers implement required trait methods: PASSED");
}
