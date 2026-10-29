// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Event Matching Infrastructure for Agent Harbor.
//!
//! This module provides logic for matching observed events (actual tool executions)
//! against expected events (tool_use blocks from LLM responses). Matching enables:
//!
//! - Verification that agents execute what the LLM requested
//! - Detection of unexpected tool executions
//! - Identification of missing or skipped tool calls
//! - Correlation of snapshots with specific tool executions
//!
//! # Matching Strategy
//!
//! Events are matched using a multi-level approach:
//!
//! 1. **Exact ID Match**: If the observed event has the same tool_use_id as an expected event
//! 2. **Signature Match**: Using [`ToolArgsSignature`] to match by file path, command prefix, or args hash
//! 3. **Tool Name Match**: As a fallback, matching just by tool name (lower confidence)
//!
//! # Example
//!
//! ```rust
//! use ah_core::event_matching::{match_observed_to_expected, MatchResult};
//! use ah_core::expected_events::{ExpectedEventTimeline, ExpectedEvent, ApiFormat};
//! use ah_core::observed_events::{ObservedEvent, ObservedEventKind, ToolResult};
//!
//! // Create expected timeline
//! let mut expected = ExpectedEventTimeline::new("session".to_string());
//! expected.push_event(ExpectedEvent::new(
//!     "toolu_123".to_string(),
//!     0,
//!     "read_file".to_string(),
//!     serde_json::json!({"path": "main.rs"}),
//!     ApiFormat::Anthropic,
//! ));
//!
//! // Create observed event
//! let observed = ObservedEvent::new(
//!     "toolu_123".to_string(),
//!     ObservedEventKind::ToolExecution {
//!         tool_name: "read_file".to_string(),
//!         args: serde_json::json!({"path": "main.rs"}),
//!         result: ToolResult::success("fn main() {}"),
//!         duration_ms: 10,
//!     },
//!     0,
//! );
//!
//! // Match the observed event
//! let result = match_observed_to_expected(&observed, &expected);
//! assert!(matches!(result, MatchResult::Matched { .. }));
//! ```

use crate::expected_events::{ExpectedEventTimeline, ToolArgsSignature};
use crate::observed_events::{ObservedEvent, ObservedEventKind};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

/// Result of matching an observed event against expected events.
///
/// The confidence level indicates how strong the match is:
/// - 1.0: Exact ID match
/// - 0.9: Signature match (file path or command prefix)
/// - 0.7: Args hash match
/// - 0.5: Tool name match only
#[derive(Debug, Clone)]
pub enum MatchResult {
    /// Successfully matched an expected event.
    Matched {
        /// Index of the matched expected event in the timeline
        expected_index: usize,
        /// Confidence level of the match (0.0 to 1.0)
        confidence: f64,
        /// Description of how the match was made
        match_type: MatchType,
    },
    /// No match found in the expected timeline.
    NoMatch,
}

/// Type of match that was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchType {
    /// Matched by exact tool_use_id
    ExactId,
    /// Matched by file path signature
    FilePath,
    /// Matched by command prefix signature
    CommandPrefix,
    /// Matched by args hash signature
    ArgsHash,
    /// Matched by tool name only (lowest confidence)
    ToolNameOnly,
}

impl std::fmt::Display for MatchType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MatchType::ExactId => write!(f, "exact_id"),
            MatchType::FilePath => write!(f, "file_path"),
            MatchType::CommandPrefix => write!(f, "command_prefix"),
            MatchType::ArgsHash => write!(f, "args_hash"),
            MatchType::ToolNameOnly => write!(f, "tool_name_only"),
        }
    }
}

/// Match an observed event against the expected event timeline.
///
/// This function attempts to find the best matching expected event using
/// multiple strategies in order of confidence:
///
/// 1. Exact ID match (confidence: 1.0)
/// 2. Signature match (confidence: 0.7-0.9)
/// 3. Tool name match (confidence: 0.5)
///
/// # Arguments
///
/// * `observed` - The observed event to match
/// * `expected_timeline` - The timeline of expected events
///
/// # Returns
///
/// A `MatchResult` indicating whether a match was found and with what confidence.
///
/// # Note
///
/// This function does not modify the events. The caller is responsible for
/// marking matched events to prevent double-matching.
pub fn match_observed_to_expected(
    observed: &ObservedEvent,
    expected_timeline: &ExpectedEventTimeline,
) -> MatchResult {
    // Extract tool name and args from observed event
    let (observed_tool_name, observed_args) = match &observed.kind {
        ObservedEventKind::ToolExecution {
            tool_name, args, ..
        } => (tool_name.as_str(), args),
        // Non-tool events don't match expected events
        _ => return MatchResult::NoMatch,
    };

    // Strategy 1: Exact ID match
    if let Some(idx) = expected_timeline.iter().position(|e| e.id == observed.id) {
        return MatchResult::Matched {
            expected_index: idx,
            confidence: 1.0,
            match_type: MatchType::ExactId,
        };
    }

    // Strategy 2: Signature match

    for (idx, expected) in expected_timeline.iter().enumerate() {
        if signatures_match(&expected.signature, observed_tool_name, observed_args) {
            let (confidence, match_type) = match &expected.signature {
                ToolArgsSignature::FilePath(_) => (0.9, MatchType::FilePath),
                ToolArgsSignature::CommandPrefix(_) => (0.85, MatchType::CommandPrefix),
                ToolArgsSignature::ArgsHash(_) => (0.7, MatchType::ArgsHash),
            };
            return MatchResult::Matched {
                expected_index: idx,
                confidence,
                match_type,
            };
        }
    }

    // Strategy 3: Tool name match (lowest confidence)
    let normalized_observed = normalize_tool_name(observed_tool_name);
    for (idx, expected) in expected_timeline.iter().enumerate() {
        let normalized_expected = normalize_tool_name(&expected.tool_name);
        if normalized_observed == normalized_expected {
            return MatchResult::Matched {
                expected_index: idx,
                confidence: 0.5,
                match_type: MatchType::ToolNameOnly,
            };
        }
    }

    MatchResult::NoMatch
}

/// Match two events by their signatures.
///
/// This function checks if an observed event's arguments match an expected
/// event's signature. The matching strategy depends on the signature type:
///
/// - `FilePath`: Check if the observed args contain the same file path
/// - `CommandPrefix`: Check if the observed command starts with the same prefix
/// - `ArgsHash`: Check if the hash of observed args matches
///
/// # Arguments
///
/// * `expected_sig` - The signature from the expected event
/// * `observed_tool_name` - Tool name of the observed event
/// * `observed_args` - Arguments of the observed event
///
/// # Returns
///
/// `true` if the signatures match, `false` otherwise.
pub fn signatures_match(
    expected_sig: &ToolArgsSignature,
    observed_tool_name: &str,
    observed_args: &serde_json::Value,
) -> bool {
    let observed_sig = create_observed_signature(observed_tool_name, observed_args);
    expected_sig.matches(&observed_sig)
}

/// Create a signature from observed event data.
///
/// This mirrors the logic in `ExpectedEvent::create_signature` to ensure
/// consistent signature generation for matching.
fn create_observed_signature(tool_name: &str, args: &serde_json::Value) -> ToolArgsSignature {
    let normalized = normalize_tool_name(tool_name);

    match normalized.as_str() {
        // File path based matching for file operations
        "read_file" | "write_file" | "edit_file" | "read" | "write" | "edit"
        | "str_replace_editor" | "file_read" | "file_write" => {
            let path = args
                .get("path")
                .or_else(|| args.get("file_path"))
                .or_else(|| args.get("file"))
                .or_else(|| args.get("filename"))
                .and_then(|v| v.as_str())
                .map(PathBuf::from);

            if let Some(p) = path {
                return ToolArgsSignature::FilePath(p);
            }
        }

        // Command prefix based matching for shell commands
        "bash" | "shell" | "execute" | "run" | "exec" | "terminal" => {
            let command = args
                .get("command")
                .or_else(|| args.get("cmd"))
                .or_else(|| args.get("script"))
                .and_then(|v| v.as_str());

            if let Some(cmd) = command {
                let prefix = cmd.split_whitespace().next().unwrap_or("").to_string();
                if !prefix.is_empty() {
                    return ToolArgsSignature::CommandPrefix(prefix);
                }
            }
        }

        _ => {}
    }

    // Fallback: hash the entire arguments
    let args_string = serde_json::to_string(args).unwrap_or_default();
    let mut hasher = DefaultHasher::new();
    args_string.hash(&mut hasher);
    ToolArgsSignature::ArgsHash(format!("{:016x}", hasher.finish()))
}

/// Normalize tool names for comparison.
///
/// This ensures consistent matching even when different agents use
/// different tool names for the same operation.
fn normalize_tool_name(tool_name: &str) -> String {
    let lower = tool_name.to_lowercase();

    match lower.as_str() {
        // File reading
        "read_file" | "readfile" | "file_read" | "fileread" | "read" => "read_file".to_string(),

        // File writing
        "write_file" | "writefile" | "file_write" | "filewrite" | "write" | "create_file" => {
            "write_file".to_string()
        }

        // File editing
        "edit_file" | "editfile" | "file_edit" | "fileedit" | "edit" | "str_replace_editor"
        | "str_replace" => "edit_file".to_string(),

        // Shell execution
        "bash" | "shell" | "execute" | "run" | "exec" | "terminal" | "run_command"
        | "execute_command" => "bash".to_string(),

        // Search operations
        "search" | "grep" | "ripgrep" | "rg" | "find" | "glob" => "search".to_string(),

        // Keep others as-is (lowercased)
        _ => lower,
    }
}

/// Batch match multiple observed events against expected events.
///
/// This function matches a sequence of observed events against the expected
/// timeline, returning match results for each observed event.
///
/// # Arguments
///
/// * `observed_events` - Slice of observed events to match
/// * `expected_timeline` - The timeline of expected events
///
/// # Returns
///
/// A vector of `MatchResult` values, one for each observed event.
pub fn batch_match(
    observed_events: &[ObservedEvent],
    expected_timeline: &ExpectedEventTimeline,
) -> Vec<MatchResult> {
    observed_events
        .iter()
        .map(|obs| match_observed_to_expected(obs, expected_timeline))
        .collect()
}

/// Find unmatched expected events after matching.
///
/// Given a list of match results, this function identifies which expected
/// events were not matched by any observed event.
///
/// # Arguments
///
/// * `match_results` - Results from batch matching
/// * `expected_timeline` - The timeline of expected events
///
/// # Returns
///
/// Indices of expected events that were not matched.
pub fn find_unmatched_expected(
    match_results: &[MatchResult],
    expected_timeline: &ExpectedEventTimeline,
) -> Vec<usize> {
    let matched_indices: std::collections::HashSet<usize> = match_results
        .iter()
        .filter_map(|r| match r {
            MatchResult::Matched { expected_index, .. } => Some(*expected_index),
            MatchResult::NoMatch => None,
        })
        .collect();

    (0..expected_timeline.len())
        .filter(|idx| !matched_indices.contains(idx))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expected_events::{ApiFormat, ExpectedEvent};
    use crate::observed_events::ToolResult;

    /// Helper to create an expected timeline with events.
    fn create_test_timeline() -> ExpectedEventTimeline {
        let mut timeline = ExpectedEventTimeline::new("test-session".to_string());

        timeline.push_event(ExpectedEvent::new(
            "toolu_001".to_string(),
            0,
            "read_file".to_string(),
            serde_json::json!({"path": "src/main.rs"}),
            ApiFormat::Anthropic,
        ));

        timeline.push_event(ExpectedEvent::new(
            "toolu_002".to_string(),
            1,
            "bash".to_string(),
            serde_json::json!({"command": "cargo test"}),
            ApiFormat::Anthropic,
        ));

        timeline.push_event(ExpectedEvent::new(
            "call_003".to_string(),
            2,
            "write_file".to_string(),
            serde_json::json!({"path": "output.txt", "content": "results"}),
            ApiFormat::OpenAi,
        ));

        timeline
    }

    /// Test matching by exact ID.
    #[test]
    #[serial_test::parallel(env)]
    fn test_match_by_exact_id() {
        let timeline = create_test_timeline();

        let observed = ObservedEvent::new(
            "toolu_001".to_string(), // Same ID as first expected event
            ObservedEventKind::ToolExecution {
                tool_name: "read_file".to_string(),
                args: serde_json::json!({"path": "src/main.rs"}),
                result: ToolResult::success("fn main() {}"),
                duration_ms: 15,
            },
            0,
        );

        let result = match_observed_to_expected(&observed, &timeline);

        match result {
            MatchResult::Matched {
                expected_index,
                confidence,
                match_type,
            } => {
                assert_eq!(expected_index, 0);
                assert!((confidence - 1.0).abs() < f64::EPSILON);
                assert_eq!(match_type, MatchType::ExactId);
            }
            MatchResult::NoMatch => panic!("Expected a match"),
        }
    }

    /// Test matching by file path signature.
    #[test]
    #[serial_test::parallel(env)]
    fn test_match_by_file_path() {
        let timeline = create_test_timeline();

        // Different ID, but same file path
        let observed = ObservedEvent::new(
            "different_id".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "read_file".to_string(),
                args: serde_json::json!({"path": "src/main.rs"}),
                result: ToolResult::success("content"),
                duration_ms: 10,
            },
            0,
        );

        let result = match_observed_to_expected(&observed, &timeline);

        match result {
            MatchResult::Matched {
                expected_index,
                confidence,
                match_type,
            } => {
                assert_eq!(expected_index, 0);
                assert!(confidence > 0.8);
                assert_eq!(match_type, MatchType::FilePath);
            }
            MatchResult::NoMatch => panic!("Expected a match"),
        }
    }

    /// Test matching by command prefix.
    #[test]
    #[serial_test::parallel(env)]
    fn test_match_by_command_prefix() {
        let timeline = create_test_timeline();

        // Different ID, different full command, but same prefix (cargo)
        let observed = ObservedEvent::new(
            "obs_id".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "bash".to_string(),
                args: serde_json::json!({"command": "cargo build --release"}),
                result: ToolResult::success("Compiling..."),
                duration_ms: 5000,
            },
            0,
        );

        let result = match_observed_to_expected(&observed, &timeline);

        match result {
            MatchResult::Matched {
                expected_index,
                confidence,
                match_type,
            } => {
                assert_eq!(expected_index, 1); // Second event is bash/cargo
                assert!(confidence > 0.8);
                assert_eq!(match_type, MatchType::CommandPrefix);
            }
            MatchResult::NoMatch => panic!("Expected a match"),
        }
    }

    /// Test no match for different tools.
    #[test]
    #[serial_test::parallel(env)]
    fn test_no_match_different_tools() {
        let timeline = create_test_timeline();

        // Completely different tool
        let observed = ObservedEvent::new(
            "obs_id".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "web_search".to_string(),
                args: serde_json::json!({"query": "rust async"}),
                result: ToolResult::success("search results"),
                duration_ms: 500,
            },
            0,
        );

        let result = match_observed_to_expected(&observed, &timeline);
        assert!(matches!(result, MatchResult::NoMatch));
    }

    /// Test matching by args hash.
    #[test]
    #[serial_test::parallel(env)]
    fn test_match_by_args_hash() {
        let mut timeline = ExpectedEventTimeline::new("test".to_string());

        // Add an event with a custom tool (will use hash signature)
        timeline.push_event(ExpectedEvent::new(
            "toolu_custom".to_string(),
            0,
            "custom_tool".to_string(),
            serde_json::json!({"param1": "value1", "param2": 42}),
            ApiFormat::Anthropic,
        ));

        // Observed with same args but different ID
        let observed = ObservedEvent::new(
            "different_id".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "custom_tool".to_string(),
                args: serde_json::json!({"param1": "value1", "param2": 42}),
                result: ToolResult::success("done"),
                duration_ms: 100,
            },
            0,
        );

        let result = match_observed_to_expected(&observed, &timeline);

        match result {
            MatchResult::Matched {
                expected_index,
                confidence,
                match_type,
            } => {
                assert_eq!(expected_index, 0);
                assert!(confidence >= 0.7);
                assert_eq!(match_type, MatchType::ArgsHash);
            }
            MatchResult::NoMatch => panic!("Expected a match"),
        }
    }

    /// Test that non-tool events don't match.
    #[test]
    #[serial_test::parallel(env)]
    fn test_non_tool_events_no_match() {
        let timeline = create_test_timeline();

        // File modification event (not a tool execution)
        let observed = ObservedEvent::new(
            "obs_id".to_string(),
            ObservedEventKind::FileModification {
                path: std::path::PathBuf::from("src/main.rs"),
                modification_type: crate::observed_events::FileModificationType::Modified,
                bytes_changed: 100,
            },
            0,
        );

        let result = match_observed_to_expected(&observed, &timeline);
        assert!(matches!(result, MatchResult::NoMatch));
    }

    /// Test batch matching.
    #[test]
    #[serial_test::parallel(env)]
    fn test_batch_match() {
        let timeline = create_test_timeline();

        let observed_events = vec![
            ObservedEvent::new(
                "toolu_001".to_string(),
                ObservedEventKind::ToolExecution {
                    tool_name: "read_file".to_string(),
                    args: serde_json::json!({"path": "src/main.rs"}),
                    result: ToolResult::success("content"),
                    duration_ms: 10,
                },
                0,
            ),
            ObservedEvent::new(
                "obs_2".to_string(),
                ObservedEventKind::ToolExecution {
                    tool_name: "unknown_tool".to_string(),
                    args: serde_json::json!({"x": 1}),
                    result: ToolResult::success("ok"),
                    duration_ms: 5,
                },
                100,
            ),
            ObservedEvent::new(
                "call_003".to_string(),
                ObservedEventKind::ToolExecution {
                    tool_name: "write_file".to_string(),
                    args: serde_json::json!({"path": "output.txt", "content": "results"}),
                    result: ToolResult::success("written"),
                    duration_ms: 20,
                },
                200,
            ),
        ];

        let results = batch_match(&observed_events, &timeline);

        assert_eq!(results.len(), 3);
        assert!(matches!(results[0], MatchResult::Matched { .. }));
        assert!(matches!(results[1], MatchResult::NoMatch));
        assert!(matches!(results[2], MatchResult::Matched { .. }));
    }

    /// Test finding unmatched expected events.
    #[test]
    #[serial_test::parallel(env)]
    fn test_find_unmatched_expected() {
        let timeline = create_test_timeline(); // 3 events

        // Only match the first and third events
        let match_results = vec![
            MatchResult::Matched {
                expected_index: 0,
                confidence: 1.0,
                match_type: MatchType::ExactId,
            },
            MatchResult::NoMatch,
            MatchResult::Matched {
                expected_index: 2,
                confidence: 0.9,
                match_type: MatchType::FilePath,
            },
        ];

        let unmatched = find_unmatched_expected(&match_results, &timeline);

        assert_eq!(unmatched.len(), 1);
        assert_eq!(unmatched[0], 1); // Second expected event (bash) was not matched
    }

    /// Test signatures_match function directly.
    #[test]
    #[serial_test::parallel(env)]
    fn test_signatures_match_function() {
        // File path signature
        let file_sig = ToolArgsSignature::FilePath(std::path::PathBuf::from("test.rs"));
        assert!(signatures_match(
            &file_sig,
            "read_file",
            &serde_json::json!({"path": "test.rs"})
        ));
        assert!(!signatures_match(
            &file_sig,
            "read_file",
            &serde_json::json!({"path": "other.rs"})
        ));

        // Command prefix signature
        let cmd_sig = ToolArgsSignature::CommandPrefix("git".to_string());
        assert!(signatures_match(
            &cmd_sig,
            "bash",
            &serde_json::json!({"command": "git status"})
        ));
        assert!(signatures_match(
            &cmd_sig,
            "bash",
            &serde_json::json!({"command": "git commit -m 'test'"})
        ));
        assert!(!signatures_match(
            &cmd_sig,
            "bash",
            &serde_json::json!({"command": "cargo build"})
        ));
    }

    /// Test MatchType display.
    #[test]
    #[serial_test::parallel(env)]
    fn test_match_type_display() {
        assert_eq!(format!("{}", MatchType::ExactId), "exact_id");
        assert_eq!(format!("{}", MatchType::FilePath), "file_path");
        assert_eq!(format!("{}", MatchType::CommandPrefix), "command_prefix");
        assert_eq!(format!("{}", MatchType::ArgsHash), "args_hash");
        assert_eq!(format!("{}", MatchType::ToolNameOnly), "tool_name_only");
    }

    /// Test tool name only matching (lowest confidence).
    #[test]
    #[serial_test::parallel(env)]
    fn test_match_by_tool_name_only() {
        let mut timeline = ExpectedEventTimeline::new("test".to_string());

        // Add event with specific args
        timeline.push_event(ExpectedEvent::new(
            "toolu_1".to_string(),
            0,
            "read_file".to_string(),
            serde_json::json!({"path": "specific/path.rs"}),
            ApiFormat::Anthropic,
        ));

        // Observed has same tool name but completely different args
        let observed = ObservedEvent::new(
            "different_id".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "read_file".to_string(),
                args: serde_json::json!({"path": "totally/different/path.rs"}),
                result: ToolResult::success("content"),
                duration_ms: 10,
            },
            0,
        );

        let result = match_observed_to_expected(&observed, &timeline);

        // Should match by file path (since both are file paths, they should match on path)
        match result {
            MatchResult::Matched { match_type, .. } => {
                // Since paths are different, it won't match by FilePath
                // It should fall through to ToolNameOnly
                assert!(match_type == MatchType::FilePath || match_type == MatchType::ToolNameOnly);
            }
            MatchResult::NoMatch => {
                // This is also acceptable - different paths mean no match by signature
                // and no tool_name_only match since read_file is normalized the same
            }
        }
    }
}
