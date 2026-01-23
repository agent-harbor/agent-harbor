// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Event sequence assertions for Agent Activity TUI integration tests.
//!
//! This module provides helper functions and macros for asserting that
//! sequences of SessionEvents match expected patterns. It supports:
//!
//! - Exact sequence matching
//! - Pattern-based matching (ignoring timestamps and IDs)
//! - Partial sequence matching
//! - Order-independent presence checks
//!
//! # Usage
//!
//! ```rust,ignore
//! use agent_activity_integration::event_assertions::*;
//!
//! // Assert exact sequence of event types
//! assert_event_sequence(&events, &[
//!     EventPattern::Thought,
//!     EventPattern::ToolUse { tool_name: "cargo" },
//!     EventPattern::ToolResult,
//! ]);
//!
//! // Assert specific event exists
//! assert_contains_event(&events, EventPattern::Thought);
//! ```

use ah_core::{SessionEvent, TaskState};
use ah_domain_types::task::{LogLevel, ToolStatus};

/// Pattern for matching SessionEvent variants without exact field matching.
///
/// This enum mirrors SessionEvent but uses Option fields to allow
/// partial matching. Fields set to None will match any value.
#[derive(Debug, Clone)]
pub enum EventPattern {
    /// Matches SessionEvent::UserInput
    UserInput {
        /// If Some, content must contain this string
        content_contains: Option<String>,
        /// If Some, author must equal this
        author: Option<String>,
    },
    /// Matches SessionEvent::Thought
    Thought {
        /// If Some, thought must contain this string
        thought_contains: Option<String>,
    },
    /// Matches SessionEvent::ToolUse
    ToolUse {
        /// If Some, tool_name must equal this
        tool_name: Option<String>,
        /// If Some, status must equal this
        status: Option<ToolStatus>,
    },
    /// Matches SessionEvent::ToolResult
    ToolResult {
        /// If Some, tool_name must equal this
        tool_name: Option<String>,
        /// If Some, status must equal this
        status: Option<ToolStatus>,
    },
    /// Matches SessionEvent::FileEdit
    FileEdit {
        /// If Some, file_path must equal this
        file_path: Option<String>,
    },
    /// Matches SessionEvent::FileRead
    FileRead {
        /// If Some, file_path must equal this
        file_path: Option<String>,
    },
    /// Matches SessionEvent::Log
    Log {
        /// If Some, message must contain this string
        message_contains: Option<String>,
        /// If Some, level must equal this
        level: Option<LogLevel>,
    },
    /// Matches SessionEvent::Status
    Status {
        /// If Some, status must equal this TaskState
        state: Option<TaskState>,
    },
    /// Matches SessionEvent::CommandStart (from command trace shim)
    CommandStart {
        /// If Some, executable must equal this
        executable: Option<String>,
        /// If Some, exit code must equal this
        exit_code: Option<i32>,
    },
    /// Matches SessionEvent::CommandChunk (from command trace shim)
    CommandChunk {
        /// If Some, data must contain this string (after UTF-8 conversion)
        data_contains: Option<String>,
        /// If Some, is_stderr must equal this
        is_stderr: Option<bool>,
    },
    /// Matches SessionEvent::CommandEnd (from command trace shim)
    CommandEnd {
        /// If Some, exit_code must equal this
        exit_code: Option<i32>,
        /// If Some, signal must equal this
        signal: Option<i32>,
    },
    /// Matches any event (wildcard)
    Any,
}

impl EventPattern {
    /// Creates a pattern that matches any UserInput event.
    pub fn any_user_input() -> Self {
        Self::UserInput {
            content_contains: None,
            author: None,
        }
    }

    /// Creates a pattern matching UserInput with specific content.
    pub fn user_input_with_content(content: impl Into<String>) -> Self {
        Self::UserInput {
            content_contains: Some(content.into()),
            author: None,
        }
    }

    /// Creates a pattern that matches any Thought event.
    pub fn any_thought() -> Self {
        Self::Thought {
            thought_contains: None,
        }
    }

    /// Creates a pattern matching Thought with specific content.
    pub fn thought_with_content(content: impl Into<String>) -> Self {
        Self::Thought {
            thought_contains: Some(content.into()),
        }
    }

    /// Creates a pattern that matches any ToolUse event.
    pub fn any_tool_use() -> Self {
        Self::ToolUse {
            tool_name: None,
            status: None,
        }
    }

    /// Creates a pattern matching ToolUse with specific tool name.
    pub fn tool_use_named(name: impl Into<String>) -> Self {
        Self::ToolUse {
            tool_name: Some(name.into()),
            status: None,
        }
    }

    /// Creates a pattern matching ToolUse with specific status.
    pub fn tool_use_with_status(status: ToolStatus) -> Self {
        Self::ToolUse {
            tool_name: None,
            status: Some(status),
        }
    }

    /// Creates a pattern that matches any ToolResult event.
    pub fn any_tool_result() -> Self {
        Self::ToolResult {
            tool_name: None,
            status: None,
        }
    }

    /// Creates a pattern matching ToolResult with specific tool name.
    pub fn tool_result_named(name: impl Into<String>) -> Self {
        Self::ToolResult {
            tool_name: Some(name.into()),
            status: None,
        }
    }

    /// Creates a pattern that matches any FileEdit event.
    pub fn any_file_edit() -> Self {
        Self::FileEdit { file_path: None }
    }

    /// Creates a pattern matching FileEdit with specific path.
    pub fn file_edit_path(path: impl Into<String>) -> Self {
        Self::FileEdit {
            file_path: Some(path.into()),
        }
    }

    /// Creates a pattern that matches any FileRead event.
    pub fn any_file_read() -> Self {
        Self::FileRead { file_path: None }
    }

    /// Creates a pattern matching FileRead with specific path.
    pub fn file_read_path(path: impl Into<String>) -> Self {
        Self::FileRead {
            file_path: Some(path.into()),
        }
    }

    /// Creates a pattern that matches any Log event.
    pub fn any_log() -> Self {
        Self::Log {
            message_contains: None,
            level: None,
        }
    }

    /// Creates a pattern matching Log with specific content.
    pub fn log_with_message(message: impl Into<String>) -> Self {
        Self::Log {
            message_contains: Some(message.into()),
            level: None,
        }
    }

    /// Creates a pattern matching Log with specific level.
    pub fn log_with_level(level: LogLevel) -> Self {
        Self::Log {
            message_contains: None,
            level: Some(level),
        }
    }

    /// Creates a pattern that matches any Status event.
    pub fn any_status() -> Self {
        Self::Status { state: None }
    }

    /// Creates a pattern matching Status with specific state.
    pub fn status_with_state(state: TaskState) -> Self {
        Self::Status { state: Some(state) }
    }

    /// Creates a pattern that matches any CommandStart event.
    pub fn any_command_start() -> Self {
        Self::CommandStart {
            executable: None,
            exit_code: None,
        }
    }

    /// Creates a pattern matching CommandStart with specific executable name.
    pub fn command_start(executable: impl Into<String>) -> Self {
        Self::CommandStart {
            executable: Some(executable.into()),
            exit_code: None,
        }
    }

    /// Creates a pattern that matches any CommandChunk event.
    pub fn any_command_chunk() -> Self {
        Self::CommandChunk {
            data_contains: None,
            is_stderr: None,
        }
    }

    /// Creates a pattern matching CommandChunk with specific content.
    pub fn command_chunk_with_content(content: impl Into<String>) -> Self {
        Self::CommandChunk {
            data_contains: Some(content.into()),
            is_stderr: None,
        }
    }

    /// Creates a pattern matching CommandChunk on stderr.
    pub fn command_chunk_stderr() -> Self {
        Self::CommandChunk {
            data_contains: None,
            is_stderr: Some(true),
        }
    }

    /// Creates a pattern matching CommandChunk on stdout.
    pub fn command_chunk_stdout() -> Self {
        Self::CommandChunk {
            data_contains: None,
            is_stderr: Some(false),
        }
    }

    /// Creates a pattern that matches any CommandEnd event.
    pub fn any_command_end() -> Self {
        Self::CommandEnd {
            exit_code: None,
            signal: None,
        }
    }

    /// Creates a pattern matching CommandEnd with specific exit code.
    pub fn command_end_with_code(exit_code: i32) -> Self {
        Self::CommandEnd {
            exit_code: Some(exit_code),
            signal: None,
        }
    }

    /// Creates a pattern matching CommandEnd with a signal.
    pub fn command_end_with_signal(signal: i32) -> Self {
        Self::CommandEnd {
            exit_code: None,
            signal: Some(signal),
        }
    }

    /// Checks if this pattern matches the given event.
    pub fn matches(&self, event: &SessionEvent) -> bool {
        match (self, event) {
            (EventPattern::Any, _) => true,

            (
                EventPattern::UserInput {
                    content_contains,
                    author,
                },
                SessionEvent::UserInput {
                    content: event_content,
                    author: event_author,
                    ..
                },
            ) => {
                let content_match =
                    content_contains.as_ref().map(|c| event_content.contains(c)).unwrap_or(true);
                let author_match = author.as_ref().map(|a| event_author == a).unwrap_or(true);
                content_match && author_match
            }

            (
                EventPattern::Thought { thought_contains },
                SessionEvent::Thought {
                    thought: event_thought,
                    ..
                },
            ) => thought_contains.as_ref().map(|t| event_thought.contains(t)).unwrap_or(true),

            (
                EventPattern::ToolUse { tool_name, status },
                SessionEvent::ToolUse {
                    tool_name: event_tool_name,
                    status: event_status,
                    ..
                },
            ) => {
                let name_match = tool_name.as_ref().map(|n| event_tool_name == n).unwrap_or(true);
                let status_match = status.as_ref().map(|s| event_status == s).unwrap_or(true);
                name_match && status_match
            }

            (
                EventPattern::ToolResult { tool_name, status },
                SessionEvent::ToolResult {
                    tool_name: event_tool_name,
                    status: event_status,
                    ..
                },
            ) => {
                let name_match = tool_name.as_ref().map(|n| event_tool_name == n).unwrap_or(true);
                let status_match = status.as_ref().map(|s| event_status == s).unwrap_or(true);
                name_match && status_match
            }

            (
                EventPattern::FileEdit { file_path },
                SessionEvent::FileEdit {
                    file_path: event_path,
                    ..
                },
            ) => file_path.as_ref().map(|p| event_path == p).unwrap_or(true),

            (
                EventPattern::FileRead { file_path },
                SessionEvent::FileRead {
                    file_path: event_path,
                    ..
                },
            ) => file_path.as_ref().map(|p| event_path == p).unwrap_or(true),

            (
                EventPattern::Log {
                    message_contains,
                    level,
                },
                SessionEvent::Log {
                    message: event_message,
                    level: event_level,
                    ..
                },
            ) => {
                let message_match =
                    message_contains.as_ref().map(|m| event_message.contains(m)).unwrap_or(true);
                let level_match = level.as_ref().map(|l| event_level == l).unwrap_or(true);
                message_match && level_match
            }

            (
                EventPattern::Status { state },
                SessionEvent::Status {
                    status: event_state,
                    ..
                },
            ) => state.as_ref().map(|s| event_state == s).unwrap_or(true),

            (
                EventPattern::CommandStart {
                    executable,
                    exit_code: _,
                },
                SessionEvent::CommandStart {
                    executable: event_executable,
                    ..
                },
            ) => executable.as_ref().map(|e| event_executable == e).unwrap_or(true),

            (
                EventPattern::CommandChunk {
                    data_contains,
                    is_stderr,
                },
                SessionEvent::CommandChunk {
                    data: event_data,
                    is_stderr: event_is_stderr,
                    ..
                },
            ) => {
                let data_match = data_contains
                    .as_ref()
                    .map(|d| String::from_utf8_lossy(event_data).contains(d))
                    .unwrap_or(true);
                let stderr_match = is_stderr.map(|s| *event_is_stderr == s).unwrap_or(true);
                data_match && stderr_match
            }

            (
                EventPattern::CommandEnd { exit_code, signal },
                SessionEvent::CommandEnd {
                    exit_code: event_exit_code,
                    signal: event_signal,
                    ..
                },
            ) => {
                let code_match = exit_code.map(|c| *event_exit_code == Some(c)).unwrap_or(true);
                let signal_match = signal.map(|s| *event_signal == Some(s)).unwrap_or(true);
                code_match && signal_match
            }

            _ => false,
        }
    }
}

/// Result of an event sequence assertion.
#[derive(Debug)]
pub struct SequenceMatchResult {
    /// Whether the sequence matched
    pub matched: bool,
    /// Index of first mismatch (if any)
    pub mismatch_index: Option<usize>,
    /// Description of the mismatch
    pub mismatch_description: Option<String>,
    /// Actual events that were checked
    pub actual_events: Vec<String>,
    /// Expected patterns
    pub expected_patterns: Vec<String>,
}

impl SequenceMatchResult {
    /// Creates a successful match result.
    pub fn success() -> Self {
        Self {
            matched: true,
            mismatch_index: None,
            mismatch_description: None,
            actual_events: Vec::new(),
            expected_patterns: Vec::new(),
        }
    }

    /// Creates a failed match result.
    pub fn failure(
        index: usize,
        description: String,
        actual: Vec<String>,
        expected: Vec<String>,
    ) -> Self {
        Self {
            matched: false,
            mismatch_index: Some(index),
            mismatch_description: Some(description),
            actual_events: actual,
            expected_patterns: expected,
        }
    }
}

/// Checks if an event sequence matches a pattern sequence exactly.
///
/// The events and patterns must be the same length and match in order.
///
/// # Arguments
///
/// * `events` - The actual events to check
/// * `patterns` - The expected patterns in order
///
/// # Returns
///
/// A SequenceMatchResult indicating success or failure.
pub fn check_event_sequence(
    events: &[SessionEvent],
    patterns: &[EventPattern],
) -> SequenceMatchResult {
    if events.len() != patterns.len() {
        return SequenceMatchResult::failure(
            0,
            format!(
                "Length mismatch: got {} events, expected {} patterns",
                events.len(),
                patterns.len()
            ),
            events.iter().map(event_description).collect(),
            patterns.iter().map(pattern_description).collect(),
        );
    }

    for (i, (event, pattern)) in events.iter().zip(patterns.iter()).enumerate() {
        if !pattern.matches(event) {
            return SequenceMatchResult::failure(
                i,
                format!(
                    "At index {}: expected {}, got {}",
                    i,
                    pattern_description(pattern),
                    event_description(event)
                ),
                events.iter().map(event_description).collect(),
                patterns.iter().map(pattern_description).collect(),
            );
        }
    }

    SequenceMatchResult::success()
}

/// Asserts that an event sequence matches a pattern sequence exactly.
///
/// # Panics
///
/// Panics if the sequences don't match, with a detailed error message.
pub fn assert_event_sequence(events: &[SessionEvent], patterns: &[EventPattern]) {
    let result = check_event_sequence(events, patterns);
    if !result.matched {
        panic!(
            "Event sequence mismatch:\n{}\n\nActual events:\n{}\n\nExpected patterns:\n{}",
            result.mismatch_description.unwrap_or_default(),
            result.actual_events.join("\n"),
            result.expected_patterns.join("\n")
        );
    }
}

/// Checks if the event sequence contains a specific pattern anywhere.
///
/// # Arguments
///
/// * `events` - The events to search
/// * `pattern` - The pattern to find
///
/// # Returns
///
/// True if any event matches the pattern.
pub fn contains_event(events: &[SessionEvent], pattern: &EventPattern) -> bool {
    events.iter().any(|e| pattern.matches(e))
}

/// Asserts that the event sequence contains a specific pattern.
///
/// # Panics
///
/// Panics if no event matches the pattern.
pub fn assert_contains_event(events: &[SessionEvent], pattern: &EventPattern) {
    if !contains_event(events, pattern) {
        panic!(
            "Expected to find event matching {} in:\n{}",
            pattern_description(pattern),
            events.iter().map(event_description).collect::<Vec<_>>().join("\n")
        );
    }
}

/// Checks if the event sequence contains all given patterns (in any order).
///
/// # Arguments
///
/// * `events` - The events to search
/// * `patterns` - The patterns that must all be present
///
/// # Returns
///
/// True if all patterns are found.
pub fn contains_all_events(events: &[SessionEvent], patterns: &[EventPattern]) -> bool {
    patterns.iter().all(|p| contains_event(events, p))
}

/// Asserts that the event sequence contains all given patterns.
///
/// # Panics
///
/// Panics if any pattern is not found.
pub fn assert_contains_all_events(events: &[SessionEvent], patterns: &[EventPattern]) {
    for pattern in patterns {
        assert_contains_event(events, pattern);
    }
}

/// Counts how many events match a given pattern.
///
/// # Arguments
///
/// * `events` - The events to count in
/// * `pattern` - The pattern to count matches for
///
/// # Returns
///
/// The number of matching events.
pub fn count_events(events: &[SessionEvent], pattern: &EventPattern) -> usize {
    events.iter().filter(|e| pattern.matches(e)).count()
}

/// Asserts that exactly N events match a pattern.
///
/// # Panics
///
/// Panics if the count doesn't match.
pub fn assert_event_count(events: &[SessionEvent], pattern: &EventPattern, expected_count: usize) {
    let actual_count = count_events(events, pattern);
    if actual_count != expected_count {
        panic!(
            "Expected {} events matching {}, found {}",
            expected_count,
            pattern_description(pattern),
            actual_count
        );
    }
}

/// Finds the first event matching a pattern.
///
/// # Arguments
///
/// * `events` - The events to search
/// * `pattern` - The pattern to find
///
/// # Returns
///
/// Option containing the index and event reference if found.
pub fn find_event<'a>(
    events: &'a [SessionEvent],
    pattern: &EventPattern,
) -> Option<(usize, &'a SessionEvent)> {
    events.iter().enumerate().find(|(_, e)| pattern.matches(e))
}

/// Finds all events matching a pattern.
///
/// # Arguments
///
/// * `events` - The events to search
/// * `pattern` - The pattern to find
///
/// # Returns
///
/// Vector of (index, event) pairs for all matches.
pub fn find_all_events<'a>(
    events: &'a [SessionEvent],
    pattern: &EventPattern,
) -> Vec<(usize, &'a SessionEvent)> {
    events.iter().enumerate().filter(|(_, e)| pattern.matches(e)).collect()
}

/// Checks if events appear in a specific order (not necessarily consecutive).
///
/// # Arguments
///
/// * `events` - The events to check
/// * `patterns` - The patterns that must appear in order
///
/// # Returns
///
/// True if all patterns are found in the specified order.
pub fn events_in_order(events: &[SessionEvent], patterns: &[EventPattern]) -> bool {
    let mut event_iter = events.iter();

    for pattern in patterns {
        // Find the next matching event
        if !event_iter.any(|e| pattern.matches(e)) {
            return false;
        }
    }

    true
}

/// Asserts that events appear in a specific order.
///
/// # Panics
///
/// Panics if the events don't appear in order.
pub fn assert_events_in_order(events: &[SessionEvent], patterns: &[EventPattern]) {
    if !events_in_order(events, patterns) {
        panic!(
            "Events not in expected order.\nExpected order:\n{}\n\nActual events:\n{}",
            patterns.iter().map(pattern_description).collect::<Vec<_>>().join("\n"),
            events.iter().map(event_description).collect::<Vec<_>>().join("\n")
        );
    }
}

/// Returns a human-readable description of a SessionEvent.
fn event_description(event: &SessionEvent) -> String {
    match event {
        SessionEvent::UserInput {
            content, author, ..
        } => {
            format!(
                "UserInput(author={}, content='{}')",
                author,
                truncate(content, 30)
            )
        }
        SessionEvent::Thought { thought, .. } => {
            format!("Thought('{}')", truncate(thought, 40))
        }
        SessionEvent::ToolUse {
            tool_name, status, ..
        } => {
            format!("ToolUse(name={}, status={:?})", tool_name, status)
        }
        SessionEvent::ToolResult {
            tool_name, status, ..
        } => {
            format!("ToolResult(name={}, status={:?})", tool_name, status)
        }
        SessionEvent::FileEdit { file_path, .. } => {
            format!("FileEdit(path={})", file_path)
        }
        SessionEvent::FileRead { file_path, .. } => {
            format!("FileRead(path={})", file_path)
        }
        SessionEvent::Log { message, level, .. } => {
            format!("Log(level={:?}, msg='{}')", level, truncate(message, 30))
        }
        SessionEvent::Status { status, .. } => {
            format!("Status({:?})", status)
        }
        SessionEvent::CommandStart {
            executable, pid, ..
        } => {
            format!("CommandStart(executable={}, pid={})", executable, pid)
        }
        SessionEvent::CommandChunk {
            execution_id,
            is_stderr,
            data,
            ..
        } => {
            let stream = if *is_stderr { "stderr" } else { "stdout" };
            format!(
                "CommandChunk(id={}, stream={}, bytes={})",
                execution_id,
                stream,
                data.len()
            )
        }
        SessionEvent::CommandEnd {
            execution_id,
            exit_code,
            signal,
            ..
        } => {
            let exit_info = match (exit_code, signal) {
                (Some(code), _) => format!("exit={}", code),
                (None, Some(sig)) => format!("signal={}", sig),
                (None, None) => "unknown".to_string(),
            };
            format!("CommandEnd(id={}, {})", execution_id, exit_info)
        }
        _ => format!("{:?}", std::mem::discriminant(event)),
    }
}

/// Returns a human-readable description of an EventPattern.
fn pattern_description(pattern: &EventPattern) -> String {
    match pattern {
        EventPattern::Any => "Any".to_string(),
        EventPattern::UserInput {
            content_contains,
            author,
        } => {
            let mut parts = vec!["UserInput"];
            if let Some(c) = content_contains {
                parts.push(c);
            }
            if let Some(a) = author {
                parts.push(a);
            }
            parts.join(": ")
        }
        EventPattern::Thought { thought_contains } => match thought_contains {
            Some(t) => format!("Thought containing '{}'", t),
            None => "Thought".to_string(),
        },
        EventPattern::ToolUse { tool_name, status } => {
            let mut desc = "ToolUse".to_string();
            if let Some(n) = tool_name {
                desc.push_str(&format!(" name={}", n));
            }
            if let Some(s) = status {
                desc.push_str(&format!(" status={:?}", s));
            }
            desc
        }
        EventPattern::ToolResult { tool_name, status } => {
            let mut desc = "ToolResult".to_string();
            if let Some(n) = tool_name {
                desc.push_str(&format!(" name={}", n));
            }
            if let Some(s) = status {
                desc.push_str(&format!(" status={:?}", s));
            }
            desc
        }
        EventPattern::FileEdit { file_path } => match file_path {
            Some(p) => format!("FileEdit path={}", p),
            None => "FileEdit".to_string(),
        },
        EventPattern::FileRead { file_path } => match file_path {
            Some(p) => format!("FileRead path={}", p),
            None => "FileRead".to_string(),
        },
        EventPattern::Log {
            message_contains,
            level,
        } => {
            let mut desc = "Log".to_string();
            if let Some(m) = message_contains {
                desc.push_str(&format!(" containing '{}'", m));
            }
            if let Some(l) = level {
                desc.push_str(&format!(" level={:?}", l));
            }
            desc
        }
        EventPattern::Status { state } => match state {
            Some(s) => format!("Status({:?})", s),
            None => "Status".to_string(),
        },
        EventPattern::CommandStart {
            executable,
            exit_code,
        } => {
            let mut desc = "CommandStart".to_string();
            if let Some(e) = executable {
                desc.push_str(&format!(" executable={}", e));
            }
            if let Some(c) = exit_code {
                desc.push_str(&format!(" exit_code={}", c));
            }
            desc
        }
        EventPattern::CommandChunk {
            data_contains,
            is_stderr,
        } => {
            let mut desc = "CommandChunk".to_string();
            if let Some(d) = data_contains {
                desc.push_str(&format!(" containing '{}'", d));
            }
            if let Some(s) = is_stderr {
                let stream = if *s { "stderr" } else { "stdout" };
                desc.push_str(&format!(" stream={}", stream));
            }
            desc
        }
        EventPattern::CommandEnd { exit_code, signal } => {
            let mut desc = "CommandEnd".to_string();
            if let Some(c) = exit_code {
                desc.push_str(&format!(" exit_code={}", c));
            }
            if let Some(s) = signal {
                desc.push_str(&format!(" signal={}", s));
            }
            desc
        }
    }
}

/// Truncates a string to a maximum length, adding "..." if truncated.
fn truncate(s: &str, max_len: usize) -> String {
    if s.len() <= max_len {
        s.to_string()
    } else {
        format!("{}...", &s[..max_len.saturating_sub(3)])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use serde_json::json;

    fn sample_events() -> Vec<SessionEvent> {
        vec![
            SessionEvent::UserInput {
                author: "alice".into(),
                content: "Fix the bug".into(),
                ts: Utc::now(),
            },
            SessionEvent::Thought {
                thought: "Analyzing the issue".into(),
                reasoning: None,
                ts: Utc::now(),
            },
            SessionEvent::ToolUse {
                tool_name: "grep".into(),
                tool_execution_id: "exec1".into(),
                tool_args: json!({}),
                status: ToolStatus::Started,
                ts: Utc::now(),
            },
            SessionEvent::ToolResult {
                tool_name: "grep".into(),
                tool_execution_id: "exec1".into(),
                tool_output: "found".into(),
                status: ToolStatus::Completed,
                ts: Utc::now(),
            },
        ]
    }

    #[test]
    fn test_pattern_matches_user_input() {
        let event = SessionEvent::UserInput {
            author: "alice".into(),
            content: "Fix the bug".into(),
            ts: Utc::now(),
        };

        assert!(EventPattern::any_user_input().matches(&event));
        assert!(EventPattern::user_input_with_content("bug").matches(&event));
        assert!(!EventPattern::user_input_with_content("feature").matches(&event));
    }

    #[test]
    fn test_pattern_matches_thought() {
        let event = SessionEvent::Thought {
            thought: "Analyzing the code".into(),
            reasoning: None,
            ts: Utc::now(),
        };

        assert!(EventPattern::any_thought().matches(&event));
        assert!(EventPattern::thought_with_content("code").matches(&event));
        assert!(!EventPattern::thought_with_content("bug").matches(&event));
    }

    #[test]
    fn test_pattern_matches_tool_use() {
        let event = SessionEvent::ToolUse {
            tool_name: "cargo".into(),
            tool_execution_id: "exec1".into(),
            tool_args: json!({}),
            status: ToolStatus::Started,
            ts: Utc::now(),
        };

        assert!(EventPattern::any_tool_use().matches(&event));
        assert!(EventPattern::tool_use_named("cargo").matches(&event));
        assert!(!EventPattern::tool_use_named("npm").matches(&event));
        assert!(EventPattern::tool_use_with_status(ToolStatus::Started).matches(&event));
        assert!(!EventPattern::tool_use_with_status(ToolStatus::Completed).matches(&event));
    }

    #[test]
    fn test_pattern_any_matches_everything() {
        let events = sample_events();
        for event in &events {
            assert!(EventPattern::Any.matches(event));
        }
    }

    #[test]
    fn test_check_event_sequence_success() {
        let events = sample_events();
        let patterns = vec![
            EventPattern::any_user_input(),
            EventPattern::any_thought(),
            EventPattern::any_tool_use(),
            EventPattern::any_tool_result(),
        ];

        let result = check_event_sequence(&events, &patterns);
        assert!(result.matched);
    }

    #[test]
    fn test_check_event_sequence_failure_mismatch() {
        let events = sample_events();
        let patterns = vec![
            EventPattern::any_thought(), // Wrong - should be UserInput
            EventPattern::any_thought(),
            EventPattern::any_tool_use(),
            EventPattern::any_tool_result(),
        ];

        let result = check_event_sequence(&events, &patterns);
        assert!(!result.matched);
        assert_eq!(result.mismatch_index, Some(0));
    }

    #[test]
    fn test_check_event_sequence_failure_length() {
        let events = sample_events();
        let patterns = vec![EventPattern::any_user_input()];

        let result = check_event_sequence(&events, &patterns);
        assert!(!result.matched);
    }

    #[test]
    fn test_contains_event() {
        let events = sample_events();

        assert!(contains_event(&events, &EventPattern::any_thought()));
        assert!(contains_event(
            &events,
            &EventPattern::tool_use_named("grep")
        ));
        assert!(!contains_event(
            &events,
            &EventPattern::tool_use_named("npm")
        ));
    }

    #[test]
    fn test_contains_all_events() {
        let events = sample_events();

        let patterns = vec![
            EventPattern::any_user_input(),
            EventPattern::any_tool_result(),
        ];

        assert!(contains_all_events(&events, &patterns));

        let patterns_with_missing = vec![
            EventPattern::any_user_input(),
            EventPattern::any_status(), // Status events are not in sample_events
        ];

        assert!(!contains_all_events(&events, &patterns_with_missing));
    }

    #[test]
    fn test_count_events() {
        let events = sample_events();

        assert_eq!(count_events(&events, &EventPattern::any_user_input()), 1);
        assert_eq!(count_events(&events, &EventPattern::any_thought()), 1);
        assert_eq!(count_events(&events, &EventPattern::any_status()), 0);
    }

    #[test]
    fn test_find_event() {
        let events = sample_events();

        let result = find_event(&events, &EventPattern::any_tool_use());
        assert!(result.is_some());
        let (idx, _) = result.unwrap();
        assert_eq!(idx, 2);

        let not_found = find_event(&events, &EventPattern::any_status());
        assert!(not_found.is_none());
    }

    #[test]
    fn test_events_in_order() {
        let events = sample_events();

        // Correct order
        assert!(events_in_order(
            &events,
            &[
                EventPattern::any_user_input(),
                EventPattern::any_tool_use(),
                EventPattern::any_tool_result(),
            ]
        ));

        // Wrong order
        assert!(!events_in_order(
            &events,
            &[
                EventPattern::any_tool_result(),
                EventPattern::any_user_input(),
            ]
        ));
    }

    #[test]
    fn test_truncate() {
        assert_eq!(truncate("short", 10), "short");
        assert_eq!(truncate("this is a long string", 10), "this is...");
    }
}
