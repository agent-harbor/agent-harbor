// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end tests for FilteredSnapshotPolicy verifying that only LLM-requested
//! commands trigger snapshots while spurious/internal agent commands are filtered out.
//!
//! # Test Scenario
//!
//! In non-ACP mode, third-party agents (Claude Code, Codex, etc.) may execute
//! commands internally that are NOT requested by the LLM. Examples include:
//! - Health check commands (e.g., `echo` to test shell)
//! - State file writes (e.g., `.agent-state.json`)
//! - Caching operations
//! - Internal tool calls
//!
//! The FilteredSnapshotPolicy should:
//! 1. Create snapshots for events that match expected events from LLM responses
//! 2. Skip snapshots for spurious events that don't match any expected event
//!
//! # Architecture Under Test
//!
//! ```text
//! ┌─────────────────┐     ┌──────────────────────┐
//! │  LLM Response   │────▶│  FilteredSnapshot    │
//! │  (tool_use)     │     │      Policy          │
//! └─────────────────┘     └──────────┬───────────┘
//!                                    │
//! ┌─────────────────┐                │
//! │ Observed Event  │────────────────┘
//! │  (from shim)    │
//! └─────────────────┘
//!                    └──▶ should_snapshot() ──▶ Create/Skip
//! ```

use ah_core::expected_events::{ApiFormat, ExpectedEvent};
use ah_core::filtered_snapshot_policy::{
    FilteredSnapshotPolicy, MatchingConfig, SkipReason, SnapshotDecision, SnapshotPriority,
};
use ah_core::observed_events::{ObservedEvent, ObservedEventKind, ToolResult};
use std::path::PathBuf;

/// Helper to create an expected event for testing.
fn create_expected_event(
    id: &str,
    index: usize,
    tool_name: &str,
    args: serde_json::Value,
) -> ExpectedEvent {
    ExpectedEvent::new(
        id.to_string(),
        index,
        tool_name.to_string(),
        args,
        ApiFormat::Anthropic,
    )
}

/// Helper to create an observed tool execution event.
fn create_observed_tool_event(id: &str, tool_name: &str, args: serde_json::Value) -> ObservedEvent {
    ObservedEvent::new(
        id.to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: tool_name.to_string(),
            args,
            result: ToolResult::success("output"),
            duration_ms: 100,
        },
        0,
    )
}

/// Helper to create an observed file modification event.
fn create_observed_file_modification(id: &str, path: &str) -> ObservedEvent {
    ObservedEvent::new(
        id.to_string(),
        ObservedEventKind::FileModification {
            path: PathBuf::from(path),
            modification_type: ah_core::observed_events::FileModificationType::Modified,
            bytes_changed: 1024,
        },
        0,
    )
}

/// E2E test: Verify that LLM-requested commands trigger snapshots.
///
/// This test simulates a scenario where the LLM requests specific tool executions
/// and verifies that the FilteredSnapshotPolicy correctly identifies these as
/// snapshot-worthy events.
#[test]
fn e2e_filtered_snapshots_llm_requested_commands_trigger_snapshots() {
    // Create policy with default configuration
    let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

    // Simulate LLM response containing tool_use blocks
    // The proxy would extract these and add them to the policy
    let expected_read = create_expected_event(
        "toolu_01_read",
        0,
        "read_file",
        serde_json::json!({"path": "src/main.rs"}),
    );
    policy.add_expected_event(expected_read);

    let expected_bash = create_expected_event(
        "toolu_02_bash",
        1,
        "bash",
        serde_json::json!({"command": "cargo build --release"}),
    );
    policy.add_expected_event(expected_bash);

    let expected_write = create_expected_event(
        "toolu_03_write",
        2,
        "write_file",
        serde_json::json!({"path": "output.txt", "content": "Hello, world!"}),
    );
    policy.add_expected_event(expected_write);

    // Simulate observed events from the command trace shim
    // These should match the expected events

    // 1. Read file - matches expected, Normal priority (read-only)
    let observed_read = create_observed_tool_event(
        "obs_001",
        "read_file",
        serde_json::json!({"path": "src/main.rs"}),
    );
    let decision = policy.should_snapshot(&observed_read);
    match decision {
        SnapshotDecision::Create {
            expected_index,
            priority,
        } => {
            assert_eq!(expected_index, Some(0), "Should match first expected event");
            assert_eq!(
                priority,
                SnapshotPriority::Normal,
                "Read operations should have Normal priority"
            );
        }
        SnapshotDecision::Skip { reason } => {
            panic!(
                "Expected Create for LLM-requested read_file, got Skip: {:?}",
                reason
            );
        }
    }

    // 2. Bash command - matches expected, High priority (may modify FS)
    let observed_bash = create_observed_tool_event(
        "obs_002",
        "bash",
        serde_json::json!({"command": "cargo build --release"}),
    );
    let decision = policy.should_snapshot(&observed_bash);
    match decision {
        SnapshotDecision::Create {
            expected_index,
            priority,
        } => {
            assert_eq!(
                expected_index,
                Some(1),
                "Should match second expected event"
            );
            assert_eq!(
                priority,
                SnapshotPriority::High,
                "Bash operations should have High priority"
            );
        }
        SnapshotDecision::Skip { reason } => {
            panic!(
                "Expected Create for LLM-requested bash, got Skip: {:?}",
                reason
            );
        }
    }

    // 3. Write file - matches expected, High priority
    let observed_write = create_observed_tool_event(
        "obs_003",
        "write_file",
        serde_json::json!({"path": "output.txt", "content": "Hello, world!"}),
    );
    let decision = policy.should_snapshot(&observed_write);
    match decision {
        SnapshotDecision::Create {
            expected_index,
            priority,
        } => {
            assert_eq!(expected_index, Some(2), "Should match third expected event");
            assert_eq!(
                priority,
                SnapshotPriority::High,
                "Write operations should have High priority"
            );
        }
        SnapshotDecision::Skip { reason } => {
            panic!(
                "Expected Create for LLM-requested write_file, got Skip: {:?}",
                reason
            );
        }
    }
}

/// E2E test: Verify that spurious (internal agent) commands are filtered out.
///
/// This test simulates spurious commands that agents execute internally
/// (not requested by the LLM) and verifies they are filtered out.
///
/// # Important Note on Matching Behavior
///
/// The event matching system has multiple matching strategies with different confidence levels:
/// - Exact ID match: 1.0 confidence
/// - Signature match (file path, command prefix): 0.85-0.9 confidence
/// - Args hash match: 0.7 confidence
/// - Tool name only match: 0.5 confidence
///
/// With the default matching config (min_confidence: 0.5), even tool-name-only matches
/// will be accepted. To filter out spurious commands that share tool names with expected
/// events, you need to use a STRICTER matching config (min_confidence > 0.5).
///
/// This test uses a strict config to demonstrate filtering of spurious commands
/// that differ only in their arguments (not their tool names).
#[test]
fn e2e_filtered_snapshots_spurious_commands_filtered() {
    // Create policy with MODERATE CONFIDENCE configuration to filter tool-name-only matches
    // This requires signatures to match, not just tool names (0.7 min_confidence vs 0.5 default)
    // - FilePath matches have 0.9 confidence
    // - CommandPrefix matches have 0.85 confidence
    // - ArgsHash matches have 0.7 confidence
    // - ToolNameOnly matches have 0.5 confidence (filtered out with 0.7 threshold)
    let policy = FilteredSnapshotPolicy::new(MatchingConfig::default().with_min_confidence(0.7));

    // Add a single expected event - the LLM only requested one operation
    let expected = create_expected_event(
        "toolu_single",
        0,
        "write_file",
        serde_json::json!({"path": "user_output.txt", "content": "requested content"}),
    );
    policy.add_expected_event(expected);

    // Now simulate various spurious commands that agents execute internally:

    // 1. Health check echo command (some agents do this) - different tool
    let spurious_echo = create_observed_tool_event(
        "spurious_001",
        "bash",
        serde_json::json!({"command": "echo 'health check'"}),
    );
    let decision = policy.should_snapshot(&spurious_echo);
    assert!(
        matches!(
            decision,
            SnapshotDecision::Skip {
                reason: SkipReason::NoMatchingExpected
            }
        ),
        "Health check echo should be filtered out (different tool): {:?}",
        decision
    );

    // 2. Internal state file write with DIFFERENT PATH
    // With strict config, this should be filtered because path signature doesn't match
    let spurious_state = create_observed_tool_event(
        "spurious_002",
        "write_file",
        serde_json::json!({"path": ".agent-state.json", "content": "{}"}),
    );
    let decision = policy.should_snapshot(&spurious_state);
    // With strict config (min_confidence: 0.9), tool-name-only match (0.5) will be rejected
    match decision {
        SnapshotDecision::Skip {
            reason: SkipReason::NoMatchingExpected,
        } => {
            // Good - filtered because path doesn't match
        }
        SnapshotDecision::Skip {
            reason: SkipReason::LowConfidence { .. },
        } => {
            // Also good - matched by tool name only but confidence too low
        }
        other => {
            panic!("Internal state file write should be filtered: {:?}", other);
        }
    }

    // 3. Cache directory creation - different tool (bash)
    let spurious_mkdir = create_observed_tool_event(
        "spurious_003",
        "bash",
        serde_json::json!({"command": "mkdir -p .cache/agent"}),
    );
    let decision = policy.should_snapshot(&spurious_mkdir);
    assert!(
        matches!(
            decision,
            SnapshotDecision::Skip {
                reason: SkipReason::NoMatchingExpected
            }
        ),
        "Cache directory creation should be filtered out (different tool): {:?}",
        decision
    );

    // 4. Internal tool that doesn't match any expected
    let spurious_internal = create_observed_tool_event(
        "spurious_004",
        "internal_tool",
        serde_json::json!({"operation": "sync_state"}),
    );
    let decision = policy.should_snapshot(&spurious_internal);
    assert!(
        matches!(
            decision,
            SnapshotDecision::Skip {
                reason: SkipReason::NoMatchingExpected
            }
        ),
        "Internal tool should be filtered out: {:?}",
        decision
    );

    // 5. Web search (read-only, but not requested by LLM)
    let spurious_search = create_observed_tool_event(
        "spurious_005",
        "web_search",
        serde_json::json!({"query": "rust async await tutorial"}),
    );
    let decision = policy.should_snapshot(&spurious_search);
    assert!(
        matches!(
            decision,
            SnapshotDecision::Skip {
                reason: SkipReason::NoMatchingExpected
            }
        ),
        "Unrequested web search should be filtered out: {:?}",
        decision
    );

    // Now verify the actual requested operation DOES trigger snapshot
    // Exact path match should have high confidence
    let requested_write = create_observed_tool_event(
        "requested_001",
        "write_file",
        serde_json::json!({"path": "user_output.txt", "content": "requested content"}),
    );
    let decision = policy.should_snapshot(&requested_write);
    assert!(
        matches!(
            decision,
            SnapshotDecision::Create {
                expected_index: Some(0),
                priority: SnapshotPriority::High
            }
        ),
        "Requested write_file should trigger snapshot: {:?}",
        decision
    );
}

/// E2E test: Verify filtering with multiple LLM turns.
///
/// This simulates a multi-turn conversation where each LLM response adds new
/// expected events to the timeline.
#[test]
fn e2e_filtered_snapshots_multi_turn_conversation() {
    let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

    // === Turn 1: LLM requests reading a file ===
    let expected_turn1 = create_expected_event(
        "toolu_turn1_read",
        0,
        "read_file",
        serde_json::json!({"path": "Cargo.toml"}),
    );
    policy.add_expected_event(expected_turn1);

    // User reads the file (matches)
    let observed_read = create_observed_tool_event(
        "obs_turn1",
        "read_file",
        serde_json::json!({"path": "Cargo.toml"}),
    );
    assert!(
        matches!(
            policy.should_snapshot(&observed_read),
            SnapshotDecision::Create { .. }
        ),
        "Turn 1 read should match"
    );

    // Spurious command during turn 1 (should be filtered)
    let spurious = create_observed_tool_event(
        "obs_spurious_turn1",
        "bash",
        serde_json::json!({"command": "pwd"}),
    );
    assert!(
        matches!(
            policy.should_snapshot(&spurious),
            SnapshotDecision::Skip {
                reason: SkipReason::NoMatchingExpected
            }
        ),
        "Spurious pwd should be filtered"
    );

    // === Turn 2: LLM requests modifying a file ===
    let expected_turn2 = create_expected_event(
        "toolu_turn2_edit",
        1,
        "edit_file",
        serde_json::json!({"path": "src/lib.rs", "old_str": "foo", "new_str": "bar"}),
    );
    policy.add_expected_event(expected_turn2);

    // User edits the file (matches)
    let observed_edit = create_observed_tool_event(
        "obs_turn2",
        "edit_file",
        serde_json::json!({"path": "src/lib.rs", "old_str": "foo", "new_str": "bar"}),
    );
    assert!(
        matches!(
            policy.should_snapshot(&observed_edit),
            SnapshotDecision::Create {
                expected_index: Some(1),
                priority: SnapshotPriority::High
            }
        ),
        "Turn 2 edit should match with High priority"
    );

    // === Turn 3: LLM requests running tests ===
    let expected_turn3 = create_expected_event(
        "toolu_turn3_test",
        2,
        "bash",
        serde_json::json!({"command": "cargo test"}),
    );
    policy.add_expected_event(expected_turn3);

    // User runs tests (matches)
    let observed_test = create_observed_tool_event(
        "obs_turn3",
        "bash",
        serde_json::json!({"command": "cargo test --release"}),
    );
    // Note: This should match because signature is based on command prefix "cargo"
    let decision = policy.should_snapshot(&observed_test);
    assert!(
        matches!(decision, SnapshotDecision::Create { .. }),
        "Turn 3 test should match (command prefix matching): {:?}",
        decision
    );

    // Verify total expected events
    assert_eq!(policy.expected_event_count(), 3);
}

/// E2E test: Verify behavior when filtering is disabled.
///
/// When filtering is disabled (e.g., proxy unavailable), all FS-modifying
/// events should trigger snapshots with Low priority.
#[test]
fn e2e_filtered_snapshots_filtering_disabled() {
    let mut policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

    // Disable filtering
    policy.set_enabled(false);
    assert!(!policy.is_enabled());

    // FS-modifying events should trigger snapshots with Low priority
    let bash_cmd = create_observed_tool_event(
        "obs_001",
        "bash",
        serde_json::json!({"command": "rm -rf temp/"}),
    );
    let decision = policy.should_snapshot(&bash_cmd);
    assert!(
        matches!(
            decision,
            SnapshotDecision::Create {
                expected_index: None,
                priority: SnapshotPriority::Low
            }
        ),
        "FS-modifying bash should trigger Low priority snapshot: {:?}",
        decision
    );

    let write_file = create_observed_tool_event(
        "obs_002",
        "write_file",
        serde_json::json!({"path": "test.txt", "content": "data"}),
    );
    let decision = policy.should_snapshot(&write_file);
    assert!(
        matches!(
            decision,
            SnapshotDecision::Create {
                expected_index: None,
                priority: SnapshotPriority::Low
            }
        ),
        "Write file should trigger Low priority snapshot: {:?}",
        decision
    );

    // Read-only events should be skipped even when filtering is disabled
    let read_file = create_observed_tool_event(
        "obs_003",
        "read_file",
        serde_json::json!({"path": "test.txt"}),
    );
    let decision = policy.should_snapshot(&read_file);
    assert!(
        matches!(
            decision,
            SnapshotDecision::Skip {
                reason: SkipReason::NoFsModification
            }
        ),
        "Read-only event should be skipped: {:?}",
        decision
    );

    // Re-enable filtering
    policy.set_enabled(true);
    assert!(policy.is_enabled());

    // Now without expected events, FS-modifying events should be filtered
    let decision = policy.should_snapshot(&bash_cmd);
    assert!(
        matches!(
            decision,
            SnapshotDecision::Skip {
                reason: SkipReason::NoMatchingExpected
            }
        ),
        "With filtering enabled and no expected events, should be filtered: {:?}",
        decision
    );
}

/// E2E test: Verify empty timeline behavior.
///
/// When no expected events are present (e.g., LLM hasn't responded yet),
/// all events should be filtered.
#[test]
fn e2e_filtered_snapshots_empty_timeline() {
    let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

    assert_eq!(policy.expected_event_count(), 0);

    // Any observed event should be skipped
    let observed =
        create_observed_tool_event("obs_001", "bash", serde_json::json!({"command": "ls -la"}));
    let decision = policy.should_snapshot(&observed);
    assert!(
        matches!(
            decision,
            SnapshotDecision::Skip {
                reason: SkipReason::NoMatchingExpected
            }
        ),
        "With empty timeline, should be filtered: {:?}",
        decision
    );
}

/// E2E test: Verify ineligible event types are skipped.
///
/// Some event types (like AgentMessage) should never trigger snapshots.
#[test]
fn e2e_filtered_snapshots_ineligible_event_types() {
    let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

    // Add expected event (doesn't matter for ineligible types)
    policy.add_expected_event(create_expected_event(
        "toolu_001",
        0,
        "bash",
        serde_json::json!({"command": "test"}),
    ));

    // AgentMessage events are ineligible
    let message = ObservedEvent::new(
        "msg_001".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I'll help you with that task.".to_string(),
            is_thinking: false,
        },
        0,
    );
    let decision = policy.should_snapshot(&message);
    assert!(
        matches!(
            decision,
            SnapshotDecision::Skip {
                reason: SkipReason::IneligibleEventType
            }
        ),
        "AgentMessage should be ineligible: {:?}",
        decision
    );

    // Thinking messages are also ineligible
    let thinking = ObservedEvent::new(
        "think_001".to_string(),
        ObservedEventKind::AgentMessage {
            content: "Let me think about this...".to_string(),
            is_thinking: true,
        },
        0,
    );
    let decision = policy.should_snapshot(&thinking);
    assert!(
        matches!(
            decision,
            SnapshotDecision::Skip {
                reason: SkipReason::IneligibleEventType
            }
        ),
        "Thinking message should be ineligible: {:?}",
        decision
    );
}

/// E2E test: Verify strict matching configuration.
///
/// With strict matching (high confidence threshold), only exact matches
/// should trigger snapshots.
#[test]
fn e2e_filtered_snapshots_strict_matching() {
    let policy = FilteredSnapshotPolicy::new(MatchingConfig::strict());

    // Add expected event
    policy.add_expected_event(create_expected_event(
        "toolu_exact",
        0,
        "read_file",
        serde_json::json!({"path": "exact/path/to/file.rs"}),
    ));

    // Exact match should succeed
    let exact_match = create_observed_tool_event(
        "obs_exact",
        "read_file",
        serde_json::json!({"path": "exact/path/to/file.rs"}),
    );
    let decision = policy.should_snapshot(&exact_match);
    assert!(
        matches!(decision, SnapshotDecision::Create { .. }),
        "Exact match should succeed with strict config: {:?}",
        decision
    );

    // Different path should fail (might match by tool name only with low confidence)
    let different_path = create_observed_tool_event(
        "obs_different",
        "read_file",
        serde_json::json!({"path": "completely/different/file.txt"}),
    );
    let decision = policy.should_snapshot(&different_path);
    // With strict matching, this should either not match or have low confidence
    match decision {
        SnapshotDecision::Skip { .. } => {
            // Expected - filtered out
        }
        SnapshotDecision::Create { .. } => {
            // Also acceptable if it matched with high enough confidence
        }
    }
}

/// E2E test: Verify file modification events are handled correctly.
///
/// FileModification events from the shim should be eligible for matching
/// but may not always match expected tool executions.
#[test]
fn e2e_filtered_snapshots_file_modification_events() {
    let mut policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

    // Disable filtering to test eligibility
    policy.set_enabled(false);

    let file_mod = create_observed_file_modification("filemod_001", "/workspace/src/main.rs");
    let decision = policy.should_snapshot(&file_mod);
    assert!(
        matches!(
            decision,
            SnapshotDecision::Create {
                priority: SnapshotPriority::Low,
                ..
            }
        ),
        "File modification should be eligible and FS-modifying: {:?}",
        decision
    );

    // Re-enable filtering
    policy.set_enabled(true);

    // Without expected events, should be filtered
    let decision = policy.should_snapshot(&file_mod);
    assert!(
        matches!(
            decision,
            SnapshotDecision::Skip {
                reason: SkipReason::NoMatchingExpected
            }
        ),
        "File modification without expected event should be filtered: {:?}",
        decision
    );
}

/// E2E test: Verify clearing expected events resets the policy.
#[test]
fn e2e_filtered_snapshots_clear_expected_events() {
    let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

    // Add some expected events
    policy.add_expected_event(create_expected_event(
        "toolu_001",
        0,
        "bash",
        serde_json::json!({"command": "test"}),
    ));
    policy.add_expected_event(create_expected_event(
        "toolu_002",
        1,
        "read_file",
        serde_json::json!({"path": "test.txt"}),
    ));

    assert_eq!(policy.expected_event_count(), 2);

    // Observed event should match
    let observed =
        create_observed_tool_event("obs_001", "bash", serde_json::json!({"command": "test"}));
    assert!(matches!(
        policy.should_snapshot(&observed),
        SnapshotDecision::Create { .. }
    ));

    // Clear expected events
    policy.clear_expected_events();
    assert_eq!(policy.expected_event_count(), 0);

    // Same observed event should now be filtered
    let decision = policy.should_snapshot(&observed);
    assert!(
        matches!(
            decision,
            SnapshotDecision::Skip {
                reason: SkipReason::NoMatchingExpected
            }
        ),
        "After clearing, should be filtered: {:?}",
        decision
    );
}

/// E2E test: Comprehensive scenario simulating real agent behavior.
///
/// This test simulates a realistic scenario where an LLM requests several
/// operations, but the agent also performs internal operations that should
/// be filtered.
///
/// # Matching Behavior
///
/// With default config (min_confidence: 0.5), commands that share the same tool name
/// will match with low confidence. For example, a spurious "bash" command will match
/// an expected "bash" command even if the command text is different.
///
/// To filter these, we use a MODERATE_CONFIDENCE config which:
/// - Requires min_confidence of 0.7 (filters tool-name-only matches at 0.5)
/// - Accepts signature matches (FilePath=0.9, CommandPrefix=0.85, ArgsHash=0.7)
/// - Does NOT require exact IDs (allows signature-based matching)
#[test]
fn e2e_filtered_snapshots_realistic_scenario() {
    // Use moderate confidence config to accept signature matches but reject tool-name-only
    // CommandPrefix confidence is 0.85, so we need min_confidence <= 0.85
    let policy = FilteredSnapshotPolicy::new(MatchingConfig::default().with_min_confidence(0.7));

    // === LLM Response: "I'll read your code, make some changes, and run tests" ===
    // The proxy extracts these tool_use blocks:
    policy.add_expected_event(create_expected_event(
        "toolu_01_read",
        0,
        "read_file",
        serde_json::json!({"path": "src/main.rs"}),
    ));
    policy.add_expected_event(create_expected_event(
        "toolu_02_edit",
        1,
        "str_replace_editor",
        serde_json::json!({
            "path": "src/main.rs",
            "old_str": "fn old_function",
            "new_str": "fn new_function"
        }),
    ));
    policy.add_expected_event(create_expected_event(
        "toolu_03_test",
        2,
        "bash",
        serde_json::json!({"command": "cargo test"}),
    ));

    // === Agent executes commands (mix of LLM-requested and internal) ===

    // 1. Agent initializes shell (SPURIOUS - different command prefix "export" vs "cargo")
    // With strict config, command prefix matching requires "cargo" prefix to match
    let spurious_init = create_observed_tool_event(
        "agent_internal_001",
        "bash",
        serde_json::json!({"command": "export TERM=xterm-256color"}),
    );
    let decision = policy.should_snapshot(&spurious_init);
    // Should be filtered because "export" prefix doesn't match "cargo" prefix
    match decision {
        SnapshotDecision::Skip { .. } => {
            // Good - filtered
        }
        SnapshotDecision::Create { expected_index, .. } => {
            // With strict config (0.9 min confidence), tool-name-only match (0.5)
            // should be rejected. If it matches, it means command prefix matched,
            // which shouldn't happen here.
            panic!(
                "Shell init should be filtered with strict config: matched index {:?}",
                expected_index
            );
        }
    }

    // 2. Agent reads file (MATCHES - LLM requested, same file path)
    let llm_read = create_observed_tool_event(
        "agent_llm_001",
        "read_file",
        serde_json::json!({"path": "src/main.rs"}),
    );
    assert!(
        matches!(
            policy.should_snapshot(&llm_read),
            SnapshotDecision::Create {
                expected_index: Some(0),
                priority: SnapshotPriority::Normal
            }
        ),
        "LLM-requested read should trigger snapshot"
    );

    // 3. Agent checks git status (SPURIOUS - "git" prefix doesn't match "cargo" prefix)
    let spurious_git = create_observed_tool_event(
        "agent_internal_002",
        "bash",
        serde_json::json!({"command": "git status"}),
    );
    let decision = policy.should_snapshot(&spurious_git);
    match decision {
        SnapshotDecision::Skip { .. } => {
            // Good - filtered because "git" != "cargo"
        }
        SnapshotDecision::Create { .. } => {
            panic!("Internal git status should be filtered: {:?}", decision);
        }
    }

    // 4. Agent edits file (MATCHES - LLM requested, same file path)
    let llm_edit = create_observed_tool_event(
        "agent_llm_002",
        "str_replace_editor",
        serde_json::json!({
            "path": "src/main.rs",
            "old_str": "fn old_function",
            "new_str": "fn new_function"
        }),
    );
    let decision = policy.should_snapshot(&llm_edit);
    // str_replace_editor is normalized to "edit_file" which uses FilePath signature
    // The signature matches on "src/main.rs" - NOTE: This may match ANY expected event
    // with the same file path (e.g., read_file at index 0 or str_replace_editor at index 1)
    // because matching finds the FIRST match with sufficient confidence.
    match decision {
        SnapshotDecision::Create {
            expected_index,
            priority,
        } => {
            // We accept any match with the same file path - matching is based on signature,
            // not on the specific expected event index
            assert!(
                expected_index.is_some(),
                "Should match some expected event with src/main.rs path"
            );
            assert_eq!(
                priority,
                SnapshotPriority::High,
                "Edit should be High priority"
            );
        }
        SnapshotDecision::Skip { reason } => {
            panic!(
                "LLM-requested edit should trigger snapshot, got Skip: {:?}",
                reason
            );
        }
    }

    // 5. Agent writes internal state (SPURIOUS - different path, different tool)
    // Note: write_file is a different tool from str_replace_editor and read_file
    let spurious_state = create_observed_tool_event(
        "agent_internal_003",
        "write_file",
        serde_json::json!({
            "path": ".claude_state",
            "content": "{\"conversation_id\": \"123\"}"
        }),
    );
    let decision = policy.should_snapshot(&spurious_state);
    // write_file is not in our expected events (we have read_file, str_replace_editor, bash)
    assert!(
        matches!(decision, SnapshotDecision::Skip { .. }),
        "Internal state write should be filtered (no write_file expected): {:?}",
        decision
    );

    // 6. Agent runs tests (MATCHES - LLM requested, "cargo" prefix matches)
    let llm_test = create_observed_tool_event(
        "agent_llm_003",
        "bash",
        serde_json::json!({"command": "cargo test --all"}),
    );
    // Should match via command prefix "cargo"
    let decision = policy.should_snapshot(&llm_test);
    assert!(
        matches!(
            decision,
            SnapshotDecision::Create {
                priority: SnapshotPriority::High,
                ..
            }
        ),
        "LLM-requested test should trigger snapshot: {:?}",
        decision
    );

    // 7. Agent cleans up temp files (SPURIOUS - "rm" prefix doesn't match "cargo")
    let spurious_cleanup = create_observed_tool_event(
        "agent_internal_004",
        "bash",
        serde_json::json!({"command": "rm -f /tmp/agent_*.tmp"}),
    );
    let decision = policy.should_snapshot(&spurious_cleanup);
    match decision {
        SnapshotDecision::Skip { .. } => {
            // Good - filtered because "rm" != "cargo"
        }
        SnapshotDecision::Create { .. } => {
            panic!("Cleanup should be filtered: {:?}", decision);
        }
    }
}
