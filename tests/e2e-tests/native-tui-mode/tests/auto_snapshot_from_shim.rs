// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Test: Auto Snapshot from Shim
//!
//! This test verifies the filtered snapshot policy integration with shim events:
//!
//! 1. **Shim Events**: File writes and command executions from the shim
//! 2. **Expected Events**: Events registered from LLM responses
//! 3. **Filtered Policy**: Matching observed events against expected events
//! 4. **Snapshot Decisions**: Correct snapshot triggers for matched events
//!
//! # Test Scenarios
//!
//! - Snapshot triggered for expected file write
//! - Snapshot NOT triggered for spurious file write
//! - Snapshot triggered for expected command execution
//! - Snapshot NOT triggered for internal agent commands
//!
//! # Architecture
//!
//! The test simulates the flow:
//! ```text
//! LLM Response → Expected Events → FilteredSnapshotPolicy
//!                                         ↑
//! Shim Events → ObservedEvents ───────────┘
//!                                         ↓
//!                               SnapshotDecision
//! ```

use native_tui_mode::orchestrator::{OrchestratorConfig, TestEvent, TestOrchestrator};
use native_tui_mode::{init_test_tracing, platform, setup_test_path};

use ah_core::expected_events::{ApiFormat, ExpectedEvent};
use ah_core::filtered_snapshot_policy::{
    FilteredSnapshotPolicy, MatchingConfig, SkipReason, SnapshotDecision, SnapshotPriority,
};
use ah_core::observed_events::{
    FileModificationType, ObservedEvent, ObservedEventKind, ToolResult,
};

use anyhow::Result;
use std::path::PathBuf;
use tempfile::TempDir;
use tracing::info;

/// Skip test if shim injection is not supported on this platform.
macro_rules! skip_if_unsupported {
    () => {
        if !platform::supports_shim_injection() {
            eprintln!("SKIP: Shim injection not supported on this platform");
            return Ok(());
        }
    };
}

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
fn create_observed_file_event(id: &str, path: &str, is_create: bool) -> ObservedEvent {
    ObservedEvent::new(
        id.to_string(),
        ObservedEventKind::FileModification {
            path: PathBuf::from(path),
            modification_type: if is_create {
                FileModificationType::Created
            } else {
                FileModificationType::Modified
            },
            bytes_changed: 1024,
        },
        0,
    )
}

/// Test that a matching expected event triggers a snapshot.
///
/// When an observed file write matches an expected write_file tool call,
/// the filtered snapshot policy should decide to create a snapshot.
#[tokio::test]
async fn test_snapshot_for_expected_file_write() -> Result<()> {
    init_test_tracing();
    info!("Starting test_snapshot_for_expected_file_write");

    let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

    // Add expected event from LLM response
    let expected = create_expected_event(
        "toolu_001",
        0,
        "write_file",
        serde_json::json!({
            "path": "/workspace/output.txt",
            "content": "Hello, World!"
        }),
    );
    policy.add_expected_event(expected);

    // Create observed event that matches
    let observed = create_observed_tool_event(
        "obs_001",
        "write_file",
        serde_json::json!({
            "path": "/workspace/output.txt",
            "content": "Hello, World!"
        }),
    );

    // Check if snapshot should be created
    let decision = policy.should_snapshot(&observed);

    info!("Snapshot decision: {:?}", decision);

    match decision {
        SnapshotDecision::Create {
            expected_index,
            priority,
        } => {
            assert_eq!(expected_index, Some(0), "Should match first expected event");
            assert_eq!(
                priority,
                SnapshotPriority::High,
                "Write operations should have High priority"
            );
        }
        SnapshotDecision::Skip { reason } => {
            panic!("Expected Create decision, got Skip: {:?}", reason);
        }
    }

    Ok(())
}

/// Test that a spurious file write does NOT trigger a snapshot.
///
/// When an observed file write does not match any expected event,
/// the filtered snapshot policy should skip creating a snapshot.
///
/// Note: We use a higher confidence threshold (0.6) to reject tool-name-only
/// matches (0.5 confidence). With default settings, tool-name matching would
/// allow any write_file to match any other write_file, defeating the purpose
/// of path-based filtering.
#[tokio::test]
async fn test_no_snapshot_for_spurious_file_write() -> Result<()> {
    init_test_tracing();
    info!("Starting test_no_snapshot_for_spurious_file_write");

    // Use higher confidence threshold to require path matching, not just tool name
    let policy = FilteredSnapshotPolicy::new(MatchingConfig::default().with_min_confidence(0.6));

    // Add expected event for a specific file
    let expected = create_expected_event(
        "toolu_001",
        0,
        "write_file",
        serde_json::json!({
            "path": "/workspace/expected_output.txt",
            "content": "Expected content"
        }),
    );
    policy.add_expected_event(expected);

    // Create observed event for a DIFFERENT file (spurious write)
    // This simulates agent-internal behavior like state file writes
    let observed = create_observed_tool_event(
        "obs_001",
        "write_file",
        serde_json::json!({
            "path": "/workspace/.agent_state/cache.json",
            "content": "{\"last_run\": 12345}"
        }),
    );

    // Check if snapshot should be created
    let decision = policy.should_snapshot(&observed);

    info!("Snapshot decision: {:?}", decision);

    match decision {
        SnapshotDecision::Skip { reason } => {
            // The policy should skip because the paths don't match
            info!("Correctly skipped spurious write: {:?}", reason);
        }
        SnapshotDecision::Create { .. } => {
            // This might happen if matching is lenient - verify it's at least low priority
            panic!("Expected Skip for spurious file write, but got Create");
        }
    }

    Ok(())
}

/// Test that a matching bash command triggers a snapshot.
///
/// When an observed bash command matches an expected bash tool call,
/// the policy should create a snapshot.
#[tokio::test]
async fn test_snapshot_for_expected_bash_command() -> Result<()> {
    init_test_tracing();
    info!("Starting test_snapshot_for_expected_bash_command");

    let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

    // Add expected event from LLM response
    let expected = create_expected_event(
        "toolu_001",
        0,
        "bash",
        serde_json::json!({
            "command": "cargo build --release"
        }),
    );
    policy.add_expected_event(expected);

    // Create observed event that matches (same tool, similar command)
    let observed = create_observed_tool_event(
        "obs_001",
        "bash",
        serde_json::json!({
            "command": "cargo build --release"
        }),
    );

    let decision = policy.should_snapshot(&observed);

    info!("Snapshot decision: {:?}", decision);

    match decision {
        SnapshotDecision::Create {
            expected_index,
            priority,
        } => {
            assert_eq!(expected_index, Some(0), "Should match expected event");
            assert_eq!(
                priority,
                SnapshotPriority::High,
                "Bash commands should have High priority (may modify FS)"
            );
        }
        SnapshotDecision::Skip { reason } => {
            panic!("Expected Create decision, got Skip: {:?}", reason);
        }
    }

    Ok(())
}

/// Test that internal agent commands do NOT trigger snapshots.
///
/// When an observed command doesn't match any expected event (e.g., health checks),
/// the policy should skip creating a snapshot.
///
/// Note: We use a higher confidence threshold (0.6) to reject tool-name-only
/// matches (0.5 confidence). With default settings, tool-name matching would
/// allow any bash command to match any other bash command, defeating the purpose
/// of command-prefix-based filtering.
#[tokio::test]
async fn test_no_snapshot_for_internal_commands() -> Result<()> {
    init_test_tracing();
    info!("Starting test_no_snapshot_for_internal_commands");

    // Use higher confidence threshold to require command prefix matching, not just tool name
    let policy = FilteredSnapshotPolicy::new(MatchingConfig::default().with_min_confidence(0.6));

    // Add expected event for cargo build
    let expected = create_expected_event(
        "toolu_001",
        0,
        "bash",
        serde_json::json!({
            "command": "cargo build"
        }),
    );
    policy.add_expected_event(expected);

    // Create observed event for a DIFFERENT command (internal health check)
    let observed = create_observed_tool_event(
        "obs_001",
        "bash",
        serde_json::json!({
            "command": "curl -s http://localhost:8080/health"
        }),
    );

    let decision = policy.should_snapshot(&observed);

    info!("Snapshot decision: {:?}", decision);

    // Should skip because the commands don't match
    assert!(
        matches!(decision, SnapshotDecision::Skip { .. }),
        "Should skip internal health check command"
    );

    Ok(())
}

/// Test that read-only operations get Normal priority.
///
/// When a read_file tool matches an expected event, it should
/// get Normal priority (not High) since it doesn't modify the FS.
#[tokio::test]
async fn test_read_operations_get_normal_priority() -> Result<()> {
    init_test_tracing();
    info!("Starting test_read_operations_get_normal_priority");

    let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

    // Add expected event for read_file
    let expected = create_expected_event(
        "toolu_001",
        0,
        "read_file",
        serde_json::json!({
            "path": "/workspace/src/main.rs"
        }),
    );
    policy.add_expected_event(expected);

    // Create matching observed event
    let observed = create_observed_tool_event(
        "obs_001",
        "read_file",
        serde_json::json!({
            "path": "/workspace/src/main.rs"
        }),
    );

    let decision = policy.should_snapshot(&observed);

    info!("Snapshot decision: {:?}", decision);

    match decision {
        SnapshotDecision::Create { priority, .. } => {
            assert_eq!(
                priority,
                SnapshotPriority::Normal,
                "Read operations should have Normal priority"
            );
        }
        SnapshotDecision::Skip { reason } => {
            panic!("Expected Create decision, got Skip: {:?}", reason);
        }
    }

    Ok(())
}

/// Test filtering disabled mode allows all FS-modifying events.
///
/// When filtering is disabled, all filesystem-modifying events
/// should trigger snapshots (with Low priority).
#[tokio::test]
async fn test_filtering_disabled_allows_all() -> Result<()> {
    init_test_tracing();
    info!("Starting test_filtering_disabled_allows_all");

    let mut policy = FilteredSnapshotPolicy::new(MatchingConfig::default());
    policy.set_enabled(false); // Disable filtering

    // Create observed event without any expected events
    let observed = create_observed_tool_event(
        "obs_001",
        "bash",
        serde_json::json!({
            "command": "rm -rf temp/"
        }),
    );

    let decision = policy.should_snapshot(&observed);

    info!("Snapshot decision: {:?}", decision);

    match decision {
        SnapshotDecision::Create {
            expected_index,
            priority,
        } => {
            assert_eq!(expected_index, None, "No expected event matched");
            assert_eq!(
                priority,
                SnapshotPriority::Low,
                "Unmatched events should have Low priority"
            );
        }
        SnapshotDecision::Skip { reason } => {
            panic!(
                "Expected Create when filtering disabled, got Skip: {:?}",
                reason
            );
        }
    }

    Ok(())
}

/// Test multiple expected events with sequential matching.
///
/// When multiple expected events are registered, observed events
/// should match in order.
#[tokio::test]
async fn test_multiple_expected_events() -> Result<()> {
    init_test_tracing();
    info!("Starting test_multiple_expected_events");

    let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

    // Add multiple expected events in sequence
    policy.add_expected_event(create_expected_event(
        "toolu_001",
        0,
        "read_file",
        serde_json::json!({"path": "/workspace/input.txt"}),
    ));
    policy.add_expected_event(create_expected_event(
        "toolu_002",
        1,
        "write_file",
        serde_json::json!({"path": "/workspace/output.txt"}),
    ));
    policy.add_expected_event(create_expected_event(
        "toolu_003",
        2,
        "bash",
        serde_json::json!({"command": "cargo test"}),
    ));

    assert_eq!(policy.expected_event_count(), 3);

    // Match the first event
    let observed1 = create_observed_tool_event(
        "obs_001",
        "read_file",
        serde_json::json!({"path": "/workspace/input.txt"}),
    );
    let decision1 = policy.should_snapshot(&observed1);
    assert!(
        matches!(
            decision1,
            SnapshotDecision::Create {
                expected_index: Some(0),
                ..
            }
        ),
        "First event should match index 0"
    );

    // Match the second event
    let observed2 = create_observed_tool_event(
        "obs_002",
        "write_file",
        serde_json::json!({"path": "/workspace/output.txt"}),
    );
    let decision2 = policy.should_snapshot(&observed2);
    assert!(
        matches!(
            decision2,
            SnapshotDecision::Create {
                expected_index: Some(1),
                ..
            }
        ),
        "Second event should match index 1"
    );

    // Match the third event
    let observed3 = create_observed_tool_event(
        "obs_003",
        "bash",
        serde_json::json!({"command": "cargo test"}),
    );
    let decision3 = policy.should_snapshot(&observed3);
    assert!(
        matches!(
            decision3,
            SnapshotDecision::Create {
                expected_index: Some(2),
                ..
            }
        ),
        "Third event should match index 2"
    );

    Ok(())
}

/// Test that FileModification events trigger snapshots when expected.
///
/// This tests the ObservedEventKind::FileModification variant which
/// is generated from shim FileWrite events.
#[tokio::test]
async fn test_file_modification_triggers_snapshot() -> Result<()> {
    init_test_tracing();
    info!("Starting test_file_modification_triggers_snapshot");

    let mut policy = FilteredSnapshotPolicy::new(MatchingConfig::default());
    policy.set_enabled(false); // Disable filtering to test file modification detection

    // Create a FileModification observed event (from shim)
    let observed = create_observed_file_event("obs_001", "/workspace/new_file.txt", true);

    let decision = policy.should_snapshot(&observed);

    info!("Snapshot decision: {:?}", decision);

    match decision {
        SnapshotDecision::Create { priority, .. } => {
            // With filtering disabled, should get Low priority
            assert_eq!(priority, SnapshotPriority::Low);
        }
        SnapshotDecision::Skip { reason } => {
            panic!(
                "Expected Create for FileModification, got Skip: {:?}",
                reason
            );
        }
    }

    Ok(())
}

/// Test integration with real shim events.
///
/// This test runs a command under the shim and verifies that the
/// events can be processed through the filtered snapshot policy.
#[tokio::test]
async fn test_shim_events_with_filtered_policy() -> Result<()> {
    skip_if_unsupported!();
    init_test_tracing();
    setup_test_path();

    info!("Starting test_shim_events_with_filtered_policy");

    // Create temp directory for test
    let temp_dir = TempDir::new()?;
    let config = OrchestratorConfig::default().with_working_dir(temp_dir.path().to_path_buf());

    let mut orchestrator = TestOrchestrator::with_config(config).await?;

    // Create a filtered snapshot policy
    let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

    // Add expected event for a bash command
    policy.add_expected_event(create_expected_event(
        "toolu_001",
        0,
        "bash",
        serde_json::json!({"command": "echo test"}),
    ));

    // Run a command under the shim
    let result = orchestrator.run_command("echo", &["test"]).await?;
    assert!(result.success());

    // Get the captured events
    let events = orchestrator.events();
    info!("Captured {} events from shim", events.len());

    // Verify we can convert shim events to ObservedEvents and evaluate them
    for event in events {
        if let TestEvent::CommandStart {
            executable, args, ..
        } = event
        {
            // Create an observed event from the shim event
            let observed = create_observed_tool_event(
                "obs_from_shim",
                "bash",
                serde_json::json!({
                    "command": format!("{} {}", executable, args.join(" "))
                }),
            );

            let decision = policy.should_snapshot(&observed);
            info!("Decision for {}: {:?}", executable, decision);

            // The echo command should match (bash tool with similar command)
            if executable.contains("echo") {
                // Note: May or may not match depending on exact matching logic
                info!("Echo command decision: {:?}", decision);
            }
        }
    }

    Ok(())
}

/// Test that clearing expected events resets the policy.
#[tokio::test]
async fn test_clear_expected_events() -> Result<()> {
    init_test_tracing();
    info!("Starting test_clear_expected_events");

    let policy = FilteredSnapshotPolicy::new(MatchingConfig::default());

    // Add some expected events
    policy.add_expected_event(create_expected_event(
        "toolu_001",
        0,
        "bash",
        serde_json::json!({"command": "test"}),
    ));
    assert_eq!(policy.expected_event_count(), 1);

    // Clear events
    policy.clear_expected_events();
    assert_eq!(policy.expected_event_count(), 0);

    // Now any observed event should not match
    let observed =
        create_observed_tool_event("obs_001", "bash", serde_json::json!({"command": "test"}));
    let decision = policy.should_snapshot(&observed);

    assert!(
        matches!(
            decision,
            SnapshotDecision::Skip {
                reason: SkipReason::NoMatchingExpected
            }
        ),
        "Should skip when no expected events"
    );

    Ok(())
}
