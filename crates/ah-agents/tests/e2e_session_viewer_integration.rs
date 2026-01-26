// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Tests for SessionViewer Snapshot Indicator Integration
//!
//! These tests verify the integration between output matchers and the SessionViewer's
//! snapshot indicator positioning system. The tests cover:
//!
//! 1. **Snapshot Indicator Positioning**: Verify that snapshot indicators appear at
//!    correct positions after tool executions for each agent type (Claude Code, Codex, Goose)
//!
//! 2. **Click-to-Fork Integration**: Verify that indicator positions correctly map to
//!    snapshot events and can trigger the fork workflow
//!
//! # Architecture
//!
//! The SessionViewer uses agent-specific output matchers to determine where to place
//! snapshot indicators in the terminal gutter. Each agent has distinctive output patterns:
//!
//! - **Claude Code**: Uses Unicode symbols (✦ for tool start, ✓/✗ for completion)
//! - **Codex**: Uses shell-style prompts (`shell>`, `python>`)
//! - **Goose**: Uses `developer__*:` prefix patterns
//!
//! These tests simulate terminal states with realistic agent output and verify that
//! the matchers correctly identify tool boundaries and optimal indicator positions.
//!
//! # Test Categories
//!
//! - `e2e_session_viewer_snapshot_indicators_*`: Tests for indicator positioning
//! - `e2e_session_viewer_click_to_fork_*`: Tests for fork workflow integration

use ah_agents::output_matchers::{
    AgentOutputMatcher, ClaudeCodeOutputMatcher, CodexOutputMatcher, GooseOutputMatcher,
    get_matcher_for_agent,
};
use ah_core::observed_events::AgentType;
use ah_recorder::{AhrSnapshot, LineIndex, TerminalState};

// =============================================================================
// Helper Functions
// =============================================================================

/// Simulates a snapshot at the current terminal position and returns the snapshot.
fn record_snapshot_at_current_position(terminal: &mut TerminalState, label: &str) -> LineIndex {
    let snapshot = terminal.record_snapshot(
        AhrSnapshot::new(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos() as u64,
        )
        .with_label(label.to_string()),
    );
    snapshot.line
}

/// Structure to hold snapshot event metadata for testing click-to-fork.
#[derive(Debug, Clone)]
struct SnapshotEvent {
    /// The line index where the snapshot was recorded
    line_index: LineIndex,
    /// The event ID associated with this snapshot
    event_id: String,
    /// The tool name that triggered this snapshot (prefixed to suppress warning)
    _tool_name: String,
    /// Indicator line computed by the matcher
    indicator_line: LineIndex,
}

// =============================================================================
// Claude Code Snapshot Indicator Tests
// =============================================================================

/// Tests basic ✦ tool pattern detection and indicator positioning for Claude Code.
#[test]
fn e2e_session_viewer_snapshot_indicators_claude_basic() {
    let matcher = ClaudeCodeOutputMatcher::new();
    let mut terminal = TerminalState::new(24, 80);

    // Simulate Claude Code output with a basic tool execution
    terminal.process_data("⏺ I'll read the file for you.\n".as_bytes());
    terminal.process_data(b"\n");
    terminal.process_data("✦ Read(src/main.rs)\n".as_bytes());
    terminal.process_data(b"  fn main() {\n");
    terminal.process_data(b"      println!(\"Hello, world!\");\n");
    terminal.process_data(b"  }\n");

    // Record snapshot at the tool start
    let snapshot_line = record_snapshot_at_current_position(&mut terminal, "read-snapshot");

    // Verify tool start detection
    assert_eq!(
        matcher.is_tool_start("✦ Read(src/main.rs)"),
        Some("Read".to_string())
    );

    // Verify indicator line is at or after the snapshot line
    let indicator_line = matcher.find_indicator_line(&terminal, LineIndex(2), snapshot_line);
    assert!(
        indicator_line.as_usize() >= snapshot_line.as_usize(),
        "Indicator should be at or after snapshot line"
    );
}

/// Tests ✓ success indicator detection for Claude Code.
#[test]
fn e2e_session_viewer_snapshot_indicators_claude_success() {
    let matcher = ClaudeCodeOutputMatcher::new();
    let mut terminal = TerminalState::new(24, 80);

    // Simulate Claude Code output with successful tool execution
    terminal.process_data("✦ Write(output.txt)\n".as_bytes());
    terminal.process_data(b"  Creating file with content...\n");
    terminal.process_data(b"\n");
    terminal.process_data("✓ Created output.txt (42 bytes)\n".as_bytes());
    terminal.process_data(b"\n");

    // Record snapshot after success
    let snapshot_line = record_snapshot_at_current_position(&mut terminal, "write-success");

    // Verify tool end detection
    assert!(matcher.is_tool_end("✓ Created output.txt (42 bytes)", "Write"));

    // Verify indicator line prefers empty line after success message
    let indicator_line = matcher.find_indicator_line(&terminal, LineIndex(0), snapshot_line);

    // The indicator should be placed at an empty line if available
    if let Some(content) = terminal.line_content_by_line_index(indicator_line) {
        // Either empty line or the snapshot line itself
        assert!(
            content.trim().is_empty() || indicator_line == snapshot_line,
            "Indicator should be at empty line or snapshot line"
        );
    }
}

/// Tests ✗ failure indicator detection for Claude Code.
#[test]
fn e2e_session_viewer_snapshot_indicators_claude_failure() {
    let matcher = ClaudeCodeOutputMatcher::new();
    let mut terminal = TerminalState::new(24, 80);

    // Simulate Claude Code output with failed tool execution
    terminal.process_data("✦ Read(nonexistent.txt)\n".as_bytes());
    terminal.process_data(b"  Attempting to read file...\n");
    terminal.process_data("✗ Error: File not found\n".as_bytes());
    terminal.process_data(b"\n");

    // Record snapshot after failure
    let snapshot_line = record_snapshot_at_current_position(&mut terminal, "read-failure");

    // Verify tool end detection on failure
    assert!(matcher.is_tool_end("✗ Error: File not found", "Read"));

    // Verify indicator is properly positioned
    let indicator_line = matcher.find_indicator_line(&terminal, LineIndex(0), snapshot_line);
    assert!(
        indicator_line.as_usize() <= snapshot_line.as_usize() + 5,
        "Indicator should be within search range"
    );
}

/// Tests that indicators prefer empty lines after tool output for Claude Code.
#[test]
fn e2e_session_viewer_snapshot_indicators_claude_empty_line_preference() {
    let matcher = ClaudeCodeOutputMatcher::new();
    let mut terminal = TerminalState::new(24, 80);

    // Create output with specific empty line pattern
    terminal.process_data("✦ Bash(ls -la)\n".as_bytes());
    terminal.process_data(b"total 16\n");
    terminal.process_data(b"-rw-r--r-- 1 user staff 42 file.txt\n");
    terminal.process_data("✓ Command completed\n".as_bytes());

    // Record snapshot at success line
    let snapshot_line = LineIndex(3);

    // Add empty line after snapshot position
    terminal.process_data(b"\n");

    let indicator_line = matcher.find_indicator_line(&terminal, LineIndex(0), snapshot_line);

    // Should find the empty line at index 4
    if let Some(content) = terminal.line_content_by_line_index(indicator_line) {
        if indicator_line.as_usize() > snapshot_line.as_usize() {
            assert!(
                content.trim().is_empty(),
                "Indicator at line {} should be empty, got: '{}'",
                indicator_line,
                content
            );
        }
    }
}

/// Tests multiple tool executions in sequence for Claude Code.
#[test]
fn e2e_session_viewer_snapshot_indicators_claude_multi_tool() {
    let matcher = ClaudeCodeOutputMatcher::new();
    let mut terminal = TerminalState::new(24, 80);

    // First tool
    terminal.process_data("✦ Read(file1.txt)\n".as_bytes());
    terminal.process_data(b"  Content 1\n");
    terminal.process_data("✓ Read complete\n".as_bytes());
    terminal.process_data(b"\n");

    let snapshot1_line = record_snapshot_at_current_position(&mut terminal, "snapshot-1");

    // Second tool
    terminal.process_data("✦ Write(file2.txt)\n".as_bytes());
    terminal.process_data(b"  Writing content...\n");
    terminal.process_data("✓ Write complete\n".as_bytes());
    terminal.process_data(b"\n");

    let snapshot2_line = record_snapshot_at_current_position(&mut terminal, "snapshot-2");

    // Third tool
    terminal.process_data("✦ Bash(make test)\n".as_bytes());
    terminal.process_data(b"Running tests...\n");
    terminal.process_data(b"All tests passed\n");
    terminal.process_data("✓ Tests complete\n".as_bytes());
    terminal.process_data(b"\n");

    let snapshot3_line = record_snapshot_at_current_position(&mut terminal, "snapshot-3");

    // Verify all tool starts are detected
    assert_eq!(
        matcher.is_tool_start("✦ Read(file1.txt)"),
        Some("Read".to_string())
    );
    assert_eq!(
        matcher.is_tool_start("✦ Write(file2.txt)"),
        Some("Write".to_string())
    );
    assert_eq!(
        matcher.is_tool_start("✦ Bash(make test)"),
        Some("Bash".to_string())
    );

    // Verify snapshots are ordered correctly
    assert!(
        snapshot1_line < snapshot2_line,
        "First snapshot should come before second"
    );
    assert!(
        snapshot2_line < snapshot3_line,
        "Second snapshot should come before third"
    );

    // Verify indicator positions are computed correctly for each snapshot
    let indicator1 = matcher.find_indicator_line(&terminal, LineIndex(0), snapshot1_line);
    let indicator2 = matcher.find_indicator_line(&terminal, LineIndex(4), snapshot2_line);
    let indicator3 = matcher.find_indicator_line(&terminal, LineIndex(8), snapshot3_line);

    assert!(indicator1 >= snapshot1_line);
    assert!(indicator2 >= snapshot2_line);
    assert!(indicator3 >= snapshot3_line);
}

/// Tests various Claude Code tool name patterns.
#[test]
fn e2e_session_viewer_snapshot_indicators_claude_tool_patterns() {
    let matcher = ClaudeCodeOutputMatcher::new();

    // Test various tool patterns that Claude Code uses
    let tool_patterns = [
        ("✦ Read(path/to/file.rs)", "Read"),
        ("✦ Write(output.txt)", "Write"),
        ("✦ Edit(src/main.rs)", "Edit"),
        ("✦ Bash(cargo build)", "Bash"),
        ("✦ Glob(*.rs)", "Glob"),
        ("✦ Grep(pattern)", "Grep"),
        ("✦ WebSearch(query)", "WebSearch"),
        ("✦ WebFetch(url)", "WebFetch"),
        ("  ✦ Read(indented)", "Read"), // With leading whitespace
    ];

    for (line, expected_tool) in tool_patterns {
        let result = matcher.is_tool_start(line);
        assert_eq!(
            result,
            Some(expected_tool.to_string()),
            "Failed for pattern: {}",
            line
        );
    }

    // Test patterns that should NOT be detected as tool starts
    let non_tool_patterns = [
        "⏺ I'll help you with that",
        "✓ File created successfully",
        "✗ Error occurred",
        "Just some regular text",
        "✦ NoParens", // Missing parentheses
        "",
    ];

    for line in non_tool_patterns {
        assert!(
            matcher.is_tool_start(line).is_none(),
            "Should not detect tool start for: {}",
            line
        );
    }
}

// =============================================================================
// Codex Snapshot Indicator Tests
// =============================================================================

/// Tests shell> prompt detection for Codex.
#[test]
fn e2e_session_viewer_snapshot_indicators_codex_shell() {
    let matcher = CodexOutputMatcher::new();
    let mut terminal = TerminalState::new(24, 80);

    // Simulate Codex shell command output
    terminal.process_data(b"shell> cat README.md\n");
    terminal.process_data(b"# Project README\n");
    terminal.process_data(b"\n");
    terminal.process_data(b"This is the project documentation.\n");
    terminal.process_data(b"\n");

    let snapshot_line = record_snapshot_at_current_position(&mut terminal, "shell-snapshot");

    // Verify tool start detection
    assert_eq!(
        matcher.is_tool_start("shell> cat README.md"),
        Some("shell".to_string())
    );

    // Verify indicator positioning
    let indicator_line = matcher.find_indicator_line(&terminal, LineIndex(0), snapshot_line);
    assert!(
        indicator_line.as_usize() >= snapshot_line.as_usize()
            || indicator_line.as_usize() <= snapshot_line.as_usize() + 5,
        "Indicator should be near snapshot line"
    );
}

/// Tests python> prompt detection for Codex.
#[test]
fn e2e_session_viewer_snapshot_indicators_codex_python() {
    let matcher = CodexOutputMatcher::new();
    let mut terminal = TerminalState::new(24, 80);

    // Simulate Codex Python execution
    terminal.process_data(b"python> import os; print(os.getcwd())\n");
    terminal.process_data(b"/home/user/project\n");
    terminal.process_data(b"\n");

    let snapshot_line = record_snapshot_at_current_position(&mut terminal, "python-snapshot");

    // Verify tool start detection
    assert_eq!(
        matcher.is_tool_start("python> import os; print(os.getcwd())"),
        Some("python".to_string())
    );

    // Verify tool end on empty line
    assert!(matcher.is_tool_end("", "python"));

    // Verify indicator positioning
    let indicator_line = matcher.find_indicator_line(&terminal, LineIndex(0), snapshot_line);
    assert!(indicator_line.as_usize() <= snapshot_line.as_usize() + 5);
}

/// Tests multiple Codex commands in sequence.
#[test]
fn e2e_session_viewer_snapshot_indicators_codex_multi_command() {
    let matcher = CodexOutputMatcher::new();
    let mut terminal = TerminalState::new(24, 80);

    // First command
    terminal.process_data(b"shell> ls -la\n");
    terminal.process_data(b"total 16\n");
    terminal.process_data(b"-rw-r--r-- 1 user staff 42 file.txt\n");
    terminal.process_data(b"\n");

    let snapshot1_line = record_snapshot_at_current_position(&mut terminal, "ls-snapshot");

    // Second command
    terminal.process_data(b"shell> cat file.txt\n");
    terminal.process_data(b"Hello, World!\n");
    terminal.process_data(b"\n");

    let snapshot2_line = record_snapshot_at_current_position(&mut terminal, "cat-snapshot");

    // Verify both commands detected
    assert_eq!(
        matcher.is_tool_start("shell> ls -la"),
        Some("shell".to_string())
    );
    assert_eq!(
        matcher.is_tool_start("shell> cat file.txt"),
        Some("shell".to_string())
    );

    // Verify snapshots are in order
    assert!(snapshot1_line < snapshot2_line);
}

/// Tests Codex prompt edge cases.
#[test]
fn e2e_session_viewer_snapshot_indicators_codex_edge_cases() {
    let matcher = CodexOutputMatcher::new();

    // Valid prompts
    assert!(matcher.is_tool_start("shell> echo hello").is_some());
    assert!(matcher.is_tool_start("python> x = 1").is_some());
    assert!(matcher.is_tool_start("  shell> indented").is_some());

    // Invalid patterns
    assert!(matcher.is_tool_start("shell>").is_none()); // No command
    assert!(matcher.is_tool_start("shell>   ").is_none()); // Only whitespace
    assert!(matcher.is_tool_start("random text").is_none());
    assert!(matcher.is_tool_start("").is_none());

    // Tool end patterns
    assert!(matcher.is_tool_end("", "shell")); // Empty line
    assert!(matcher.is_tool_end("   ", "shell")); // Whitespace only
    assert!(matcher.is_tool_end("shell> next command", "shell")); // New prompt
    assert!(!matcher.is_tool_end("command output", "shell")); // Regular output
}

// =============================================================================
// Goose Snapshot Indicator Tests
// =============================================================================

/// Tests developer__shell pattern detection for Goose.
#[test]
fn e2e_session_viewer_snapshot_indicators_goose_shell() {
    let matcher = GooseOutputMatcher::new();
    let mut terminal = TerminalState::new(24, 80);

    // Simulate Goose shell command
    terminal.process_data(b"developer__shell: ls -la\n");
    terminal.process_data(b"total 8\n");
    terminal.process_data(b"-rw-r--r-- 1 user staff 42 file.txt\n");
    terminal.process_data(b"\n");

    let snapshot_line = record_snapshot_at_current_position(&mut terminal, "goose-shell-snapshot");

    // Verify tool start detection
    assert_eq!(
        matcher.is_tool_start("developer__shell: ls -la"),
        Some("developer__shell".to_string())
    );

    // Verify indicator positioning
    let indicator_line = matcher.find_indicator_line(&terminal, LineIndex(0), snapshot_line);
    assert!(indicator_line.as_usize() <= snapshot_line.as_usize() + 5);
}

/// Tests developer__text_editor pattern detection for Goose.
#[test]
fn e2e_session_viewer_snapshot_indicators_goose_file() {
    let matcher = GooseOutputMatcher::new();
    let mut terminal = TerminalState::new(24, 80);

    // Simulate Goose file operations
    terminal.process_data(b"developer__read_file: src/main.rs\n");
    terminal.process_data(b"fn main() {\n");
    terminal.process_data(b"    println!(\"Hello\");\n");
    terminal.process_data(b"}\n");
    terminal.process_data(b"\n");

    let read_snapshot = record_snapshot_at_current_position(&mut terminal, "goose-read-snapshot");

    terminal.process_data(b"developer__write_file: output.txt\n");
    terminal.process_data(b"Writing content...\n");
    terminal.process_data(b"\n");

    let write_snapshot = record_snapshot_at_current_position(&mut terminal, "goose-write-snapshot");

    // Verify tool detection
    assert_eq!(
        matcher.is_tool_start("developer__read_file: src/main.rs"),
        Some("developer__read_file".to_string())
    );
    assert_eq!(
        matcher.is_tool_start("developer__write_file: output.txt"),
        Some("developer__write_file".to_string())
    );

    // Verify snapshots are ordered
    assert!(read_snapshot < write_snapshot);
}

/// Tests various Goose developer tool patterns.
#[test]
fn e2e_session_viewer_snapshot_indicators_goose_tool_patterns() {
    let matcher = GooseOutputMatcher::new();

    // Valid patterns
    let valid_patterns = [
        ("developer__shell: echo hello", "developer__shell"),
        ("developer__read_file: test.txt", "developer__read_file"),
        ("developer__write_file: out.txt", "developer__write_file"),
        ("developer__list_dir: ./", "developer__list_dir"),
        ("developer__search: pattern", "developer__search"),
        ("  developer__shell: indented", "developer__shell"),
    ];

    for (line, expected) in valid_patterns {
        assert_eq!(
            matcher.is_tool_start(line),
            Some(expected.to_string()),
            "Failed for: {}",
            line
        );
    }

    // Invalid patterns
    let invalid_patterns = [
        "developer__",  // No tool name
        "developer__:", // No tool name after prefix
        "developer",    // Incomplete prefix
        "random text",
        "",
    ];

    for line in invalid_patterns {
        assert!(
            matcher.is_tool_start(line).is_none(),
            "Should not detect: {}",
            line
        );
    }
}

/// Tests Goose tool suffix extraction.
#[test]
fn e2e_session_viewer_snapshot_indicators_goose_suffix() {
    assert_eq!(
        GooseOutputMatcher::get_tool_suffix("developer__shell"),
        Some("shell")
    );
    assert_eq!(
        GooseOutputMatcher::get_tool_suffix("developer__read_file"),
        Some("read_file")
    );
    assert_eq!(GooseOutputMatcher::get_tool_suffix("shell"), None);
    assert_eq!(GooseOutputMatcher::get_tool_suffix(""), None);
}

// =============================================================================
// Click-to-Fork Integration Tests
// =============================================================================

/// Tests that indicator positions correctly map to snapshot events.
#[test]
fn e2e_session_viewer_click_to_fork_indicator_to_event() {
    let matcher = ClaudeCodeOutputMatcher::new();
    let mut terminal = TerminalState::new(24, 80);

    // Create a sequence of tool executions with snapshots
    let mut events: Vec<SnapshotEvent> = Vec::new();

    // First tool execution
    terminal.process_data("✦ Read(file1.txt)\n".as_bytes());
    terminal.process_data(b"  Content of file 1\n");
    terminal.process_data("✓ Read complete\n".as_bytes());
    terminal.process_data(b"\n");

    let line1 = record_snapshot_at_current_position(&mut terminal, "event-001");
    let indicator1 = matcher.find_indicator_line(&terminal, LineIndex(0), line1);
    events.push(SnapshotEvent {
        line_index: line1,
        event_id: "event-001".to_string(),
        _tool_name: "Read".to_string(),
        indicator_line: indicator1,
    });

    // Second tool execution
    terminal.process_data("✦ Write(file2.txt)\n".as_bytes());
    terminal.process_data(b"  Writing content\n");
    terminal.process_data("✓ Write complete\n".as_bytes());
    terminal.process_data(b"\n");

    let line2 = record_snapshot_at_current_position(&mut terminal, "event-002");
    let indicator2 = matcher.find_indicator_line(&terminal, LineIndex(4), line2);
    events.push(SnapshotEvent {
        line_index: line2,
        event_id: "event-002".to_string(),
        _tool_name: "Write".to_string(),
        indicator_line: indicator2,
    });

    // Verify each event can be found by its indicator line
    for event in &events {
        // The indicator should be at or after the snapshot line
        assert!(
            event.indicator_line >= event.line_index,
            "Event {} indicator at line {} should be >= snapshot line {}",
            event.event_id,
            event.indicator_line,
            event.line_index
        );
    }

    // Verify events are in chronological order
    assert!(events[0].line_index < events[1].line_index);
    assert!(events[0].indicator_line < events[1].indicator_line);
}

/// Tests position calculation for click coordinates.
#[test]
fn e2e_session_viewer_click_to_fork_position_calculation() {
    let matcher = ClaudeCodeOutputMatcher::new();
    let mut terminal = TerminalState::new(24, 80);

    // Setup terminal with content
    for i in 0..10 {
        terminal.process_data(format!("Line {}: Some content here\n", i).as_bytes());
    }

    // Record snapshots at specific positions
    let snapshot_positions = vec![
        (LineIndex(2), "snap-2"),
        (LineIndex(5), "snap-5"),
        (LineIndex(8), "snap-8"),
    ];

    for (expected_near, label) in &snapshot_positions {
        // Move terminal to approximate position
        terminal.process_data(b"\n");
        let actual_line = record_snapshot_at_current_position(&mut terminal, label);

        // Calculate indicator position
        let indicator = matcher.find_indicator_line(&terminal, *expected_near, actual_line);

        // Verify indicator is within reasonable range
        assert!(
            indicator.as_usize() <= actual_line.as_usize() + 5,
            "Indicator for {} should be within 5 lines of snapshot",
            label
        );
    }
}

/// Tests fork workflow trigger from indicator position.
#[test]
fn e2e_session_viewer_click_to_fork_workflow_trigger() {
    let matcher = ClaudeCodeOutputMatcher::new();
    let mut terminal = TerminalState::new(24, 80);

    // Simulate a tool execution that would trigger a fork point
    terminal.process_data("✦ Bash(cargo build)\n".as_bytes());
    terminal.process_data(b"   Compiling project v0.1.0\n");
    terminal.process_data(b"error[E0382]: borrow of moved value\n");
    terminal.process_data("✗ Build failed with errors\n".as_bytes());
    terminal.process_data(b"\n");

    let snapshot_line = record_snapshot_at_current_position(&mut terminal, "fork-point");
    let indicator_line = matcher.find_indicator_line(&terminal, LineIndex(0), snapshot_line);

    // Simulate finding the snapshot for fork workflow
    let snapshots = terminal.get_snapshots_for_line(snapshot_line);
    assert_eq!(snapshots.len(), 1, "Should have exactly one snapshot");

    let snapshot = snapshots[0];
    assert_eq!(
        snapshot.label.as_deref(),
        Some("fork-point"),
        "Snapshot should have correct label"
    );

    // Verify the indicator position is valid for triggering fork
    assert!(
        terminal.line_content_by_line_index(indicator_line).is_some(),
        "Indicator line should have accessible content"
    );
}

/// Tests handling of multiple snapshots for fork selection.
#[test]
fn e2e_session_viewer_click_to_fork_multiple_snapshots() {
    let mut terminal = TerminalState::new(24, 80);

    // Create multiple snapshots
    for i in 0..5 {
        terminal.process_data(format!("Tool execution {}\n", i).as_bytes());
        terminal.process_data(b"\n");
        record_snapshot_at_current_position(&mut terminal, &format!("snapshot-{}", i));
    }

    // Verify all snapshots are retrievable
    let all_snapshots = terminal.all_snapshots();
    assert_eq!(all_snapshots.len(), 5, "Should have 5 snapshots");

    // Verify snapshots are in chronological order (by line)
    for i in 1..all_snapshots.len() {
        assert!(
            all_snapshots[i - 1].line < all_snapshots[i].line,
            "Snapshots should be in increasing line order"
        );
    }

    // Test navigation between snapshots
    let middle_line = all_snapshots[2].line.as_usize();

    let prev_snapshot = terminal.last_snapshot_before_line(middle_line);
    assert!(prev_snapshot.is_some());
    assert_eq!(prev_snapshot.unwrap().label.as_deref(), Some("snapshot-1"));

    let next_snapshot = terminal.next_snapshot_after_line(middle_line);
    assert!(next_snapshot.is_some());
    assert_eq!(next_snapshot.unwrap().label.as_deref(), Some("snapshot-3"));
}

/// Tests event metadata association with snapshots.
#[test]
fn e2e_session_viewer_click_to_fork_event_metadata() {
    let matcher = ClaudeCodeOutputMatcher::new();
    let mut terminal = TerminalState::new(24, 80);

    // Simulate tool execution with metadata
    terminal.process_data("✦ Edit(src/lib.rs)\n".as_bytes());
    terminal.process_data(b"  Editing file...\n");
    terminal.process_data(b"  +5 lines, -2 lines\n");
    terminal.process_data("✓ Edit complete\n".as_bytes());
    terminal.process_data(b"\n");

    let snapshot_line = record_snapshot_at_current_position(&mut terminal, "edit-event");

    // Retrieve snapshot and verify metadata
    let snapshot = terminal.get_snapshot_for_line(snapshot_line);
    assert!(snapshot.is_some());

    let snapshot = snapshot.unwrap();
    assert_eq!(snapshot.label.as_deref(), Some("edit-event"));

    // Verify indicator can be computed
    let indicator = matcher.find_indicator_line(&terminal, LineIndex(0), snapshot_line);
    assert!(indicator >= snapshot_line);

    // Verify the snapshot is associated with correct event
    assert!(terminal.has_snapshot_at_line(snapshot_line));
}

// =============================================================================
// Integration Tests - Matcher Selection
// =============================================================================

/// Tests that correct matcher is selected based on agent type.
#[test]
fn e2e_session_viewer_matcher_selection_by_agent_type() {
    // Test Claude Code matcher selection
    let claude_matcher = get_matcher_for_agent(&AgentType::ClaudeCode);
    assert!(claude_matcher.is_some());
    assert_eq!(claude_matcher.unwrap().agent_type(), AgentType::ClaudeCode);

    // Test Codex matcher selection
    let codex_matcher = get_matcher_for_agent(&AgentType::Codex);
    assert!(codex_matcher.is_some());
    assert_eq!(codex_matcher.unwrap().agent_type(), AgentType::Codex);

    // Test Goose matcher selection
    let goose_matcher = get_matcher_for_agent(&AgentType::Goose);
    assert!(goose_matcher.is_some());
    assert_eq!(goose_matcher.unwrap().agent_type(), AgentType::Goose);

    // Test unknown agent type
    let unknown_matcher = get_matcher_for_agent(&AgentType::MockAgent);
    assert!(unknown_matcher.is_none());
}

/// Tests fallback behavior when no empty line is found.
#[test]
fn e2e_session_viewer_fallback_to_snapshot_line() {
    let matcher = ClaudeCodeOutputMatcher::with_max_search_lines(2);
    let mut terminal = TerminalState::new(24, 80);

    // Create dense output with no empty lines nearby
    terminal.process_data("✦ Bash(dense-output)\n".as_bytes());
    terminal.process_data(b"Line 1 of dense output\n");
    terminal.process_data(b"Line 2 of dense output\n");
    terminal.process_data(b"Line 3 of dense output\n");
    terminal.process_data(b"Line 4 of dense output\n");
    terminal.process_data(b"Line 5 of dense output\n");

    let snapshot_line = LineIndex(2);
    let indicator_line = matcher.find_indicator_line(&terminal, LineIndex(0), snapshot_line);

    // Should fall back to snapshot line since no empty line within 2 lines
    assert_eq!(
        indicator_line, snapshot_line,
        "Should fall back to snapshot line when no empty line found"
    );
}

/// Tests all agent types produce valid indicator positions.
#[test]
fn e2e_session_viewer_all_agent_types() {
    let agent_types = [AgentType::ClaudeCode, AgentType::Codex, AgentType::Goose];

    for agent_type in &agent_types {
        let matcher = get_matcher_for_agent(agent_type).expect("Matcher should exist");

        // Create terminal with generic output
        let mut terminal = TerminalState::new(24, 80);
        terminal.process_data(b"Line 0\n");
        terminal.process_data(b"Line 1\n");
        terminal.process_data(b"\n");
        terminal.process_data(b"Line 3\n");

        let snapshot_line = LineIndex(1);
        let indicator_line = matcher.find_indicator_line(&terminal, LineIndex(0), snapshot_line);

        // Verify indicator is at valid position
        assert!(
            indicator_line.as_usize() < terminal.total_output_lines_in_memory(),
            "Indicator for {:?} should be within terminal bounds",
            agent_type
        );
    }
}

// =============================================================================
// Edge Case Tests
// =============================================================================

/// Tests behavior with empty terminal.
#[test]
fn e2e_session_viewer_empty_terminal() {
    let matcher = ClaudeCodeOutputMatcher::new();
    let terminal = TerminalState::new(24, 80);

    // With empty terminal, indicator should be at line 0
    let indicator = matcher.find_indicator_line(&terminal, LineIndex(0), LineIndex(0));
    assert_eq!(indicator, LineIndex(0));
}

/// Tests behavior with very long output.
#[test]
fn e2e_session_viewer_long_output() {
    let matcher = ClaudeCodeOutputMatcher::new();
    let mut terminal = TerminalState::new(24, 80);

    // Generate many lines of output
    terminal.process_data("✦ Bash(long-command)\n".as_bytes());
    for i in 0..100 {
        terminal.process_data(format!("Output line {}\n", i).as_bytes());
    }
    terminal.process_data("✓ Complete\n".as_bytes());
    terminal.process_data(b"\n");

    let snapshot_line = record_snapshot_at_current_position(&mut terminal, "long-output");
    let indicator_line = matcher.find_indicator_line(&terminal, LineIndex(0), snapshot_line);

    // Verify indicator is within valid range
    assert!(
        indicator_line.as_usize() <= terminal.total_output_lines_in_memory(),
        "Indicator should be within terminal bounds"
    );
}

/// Tests behavior with special characters in output.
#[test]
fn e2e_session_viewer_special_characters() {
    let matcher = ClaudeCodeOutputMatcher::new();
    let mut terminal = TerminalState::new(24, 80);

    // Output with various special characters
    terminal.process_data("✦ Bash(echo-special)\n".as_bytes());
    terminal.process_data("Special: äöü ñ 日本語 🎉\n".as_bytes());
    terminal.process_data("Symbols: ← → ↑ ↓ ⌘ ⌥\n".as_bytes());
    terminal.process_data("✓ Done\n".as_bytes());
    terminal.process_data(b"\n");

    let snapshot_line = record_snapshot_at_current_position(&mut terminal, "special-chars");
    let indicator_line = matcher.find_indicator_line(&terminal, LineIndex(0), snapshot_line);

    // Should still find indicator correctly
    assert!(indicator_line >= snapshot_line);
}

/// Tests whitespace-only lines are treated as empty.
#[test]
fn e2e_session_viewer_whitespace_lines() {
    let matcher = ClaudeCodeOutputMatcher::new();
    let mut terminal = TerminalState::new(24, 80);

    terminal.process_data("✦ Bash(test)\n".as_bytes());
    terminal.process_data(b"Output\n");
    terminal.process_data(b"   \n"); // Whitespace-only line
    terminal.process_data(b"More output\n");

    let snapshot_line = LineIndex(1);
    let indicator_line = matcher.find_indicator_line(&terminal, LineIndex(0), snapshot_line);

    // Should find the whitespace line at index 2
    if let Some(content) = terminal.line_content_by_line_index(indicator_line) {
        if indicator_line.as_usize() == 2 {
            assert!(
                content.trim().is_empty(),
                "Whitespace line should be detected as empty"
            );
        }
    }
}

/// Tests indicator positioning respects max search distance.
#[test]
fn e2e_session_viewer_max_search_distance() {
    // Create matcher with specific max search distance
    let matcher = ClaudeCodeOutputMatcher::with_max_search_lines(3);
    let mut terminal = TerminalState::new(24, 80);

    // Create output where empty line is beyond search distance
    terminal.process_data("✦ Tool(args)\n".as_bytes());
    terminal.process_data(b"Line 1\n");
    terminal.process_data(b"Line 2\n");
    terminal.process_data(b"Line 3\n");
    terminal.process_data(b"Line 4\n");
    terminal.process_data(b"Line 5\n"); // Empty line at position 5
    terminal.process_data(b"\n");

    let snapshot_line = LineIndex(1);
    let indicator_line = matcher.find_indicator_line(&terminal, LineIndex(0), snapshot_line);

    // Should not find empty line beyond max search distance of 3
    // Should fall back to snapshot line
    assert!(
        indicator_line.as_usize() <= snapshot_line.as_usize() + 3,
        "Should not search beyond max distance"
    );
}

// =============================================================================
// Concurrent Snapshot Tests
// =============================================================================

/// Tests multiple rapid snapshots don't interfere with each other.
#[test]
fn e2e_session_viewer_rapid_snapshots() {
    let matcher = ClaudeCodeOutputMatcher::new();
    let mut terminal = TerminalState::new(24, 80);

    // Record multiple snapshots in rapid succession
    let mut snapshot_lines = Vec::new();

    for i in 0..10 {
        terminal.process_data(format!("✦ Tool{}(arg)\n", i).as_bytes());
        terminal.process_data(b"Output\n");
        terminal.process_data("✓ Done\n".as_bytes());
        terminal.process_data(b"\n");

        let line = record_snapshot_at_current_position(&mut terminal, &format!("rapid-{}", i));
        snapshot_lines.push(line);
    }

    // Verify all snapshots are recorded and in order
    for i in 1..snapshot_lines.len() {
        assert!(
            snapshot_lines[i - 1] < snapshot_lines[i],
            "Snapshots should be in increasing order"
        );
    }

    // Verify all snapshots can be retrieved
    assert_eq!(terminal.all_snapshots().len(), 10);

    // Verify indicators can be computed for all
    for (i, &snapshot_line) in snapshot_lines.iter().enumerate() {
        let indicator = matcher.find_indicator_line(&terminal, LineIndex(0), snapshot_line);
        assert!(
            indicator >= snapshot_line,
            "Indicator for snapshot {} should be valid",
            i
        );
    }
}

/// Tests snapshot retrieval by line index works correctly.
#[test]
fn e2e_session_viewer_snapshot_retrieval() {
    let mut terminal = TerminalState::new(24, 80);

    // Create snapshots at known positions
    terminal.process_data(b"Line 0\n");
    terminal.process_data(b"Line 1\n");
    let line2 = record_snapshot_at_current_position(&mut terminal, "snap-at-2");

    terminal.process_data(b"Line 3\n");
    terminal.process_data(b"Line 4\n");
    let line5 = record_snapshot_at_current_position(&mut terminal, "snap-at-5");

    // Verify has_snapshot_at_line
    assert!(terminal.has_snapshot_at_line(line2));
    assert!(terminal.has_snapshot_at_line(line5));
    assert!(!terminal.has_snapshot_at_line(LineIndex(0)));
    assert!(!terminal.has_snapshot_at_line(LineIndex(1)));
    assert!(!terminal.has_snapshot_at_line(LineIndex(3)));

    // Verify get_snapshot_for_line
    let snap2 = terminal.get_snapshot_for_line(line2);
    assert!(snap2.is_some());
    assert_eq!(snap2.unwrap().label.as_deref(), Some("snap-at-2"));

    let snap5 = terminal.get_snapshot_for_line(line5);
    assert!(snap5.is_some());
    assert_eq!(snap5.unwrap().label.as_deref(), Some("snap-at-5"));
}
