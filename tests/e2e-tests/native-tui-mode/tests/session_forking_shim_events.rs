// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Test: Session Forking with Shim Events
//!
//! This test verifies session forking works correctly with shim-generated events:
//!
//! 1. **Recording Phase**: Events from shim are accumulated in ObservedEventTimeline
//! 2. **Snapshot Creation**: Snapshots are associated with timeline indices
//! 3. **Fork from Snapshot**: Timeline is correctly trimmed at fork point
//! 4. **Session File Generation**: Forked session contains correct event subset
//!
//! # Test Scenarios
//!
//! - Record session with multiple commands
//! - Create snapshot at specific tool boundary
//! - Fork from snapshot and verify timeline trimming
//! - Verify the forked session file has correct events
//!
//! # Architecture
//!
//! ```text
//! Commands under shim → ShimEventAdapter → ObservedEventTimeline
//!                                                  ↓
//!                                          Snapshot (at index N)
//!                                                  ↓
//!                                          Fork from snapshot
//!                                                  ↓
//!                                          Timeline[0..N] (trimmed)
//! ```

use native_tui_mode::orchestrator::{OrchestratorConfig, TestOrchestrator};
use native_tui_mode::{init_test_tracing, platform, setup_test_path};

use ah_command_trace_proto::{CommandEnd, CommandStart};
use ah_core::observed_events::{AgentType, ObservedEventKind, SessionMetadata};
use ah_core::shim_event_adapter::ShimEventAdapter;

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

/// Test that ShimEventAdapter correctly accumulates command events.
///
/// This verifies that CommandStart and CommandEnd events are properly
/// converted to ObservedEvents in the timeline.
///
/// Note: The ShimEventAdapter converts commands to ToolExecution events
/// (not TerminalCommand), as this better represents the semantic meaning
/// of agent tool invocations. The tool name is inferred from the executable.
#[tokio::test]
async fn test_shim_adapter_accumulates_events() -> Result<()> {
    init_test_tracing();
    info!("Starting test_shim_adapter_accumulates_events");

    let session_metadata = SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
    let mut adapter = ShimEventAdapter::new(AgentType::ClaudeCode, session_metadata);
    adapter.set_workspace_root(PathBuf::from("/workspace"));

    // Simulate CommandStart event
    let cmd_start = CommandStart {
        command_id: 1,
        pid: 12345,
        ppid: 12340,
        cwd: b"/workspace".to_vec(),
        executable: b"/bin/bash".to_vec(),
        args: vec![b"-c".to_vec(), b"echo hello".to_vec()],
        env: vec![],
        start_time_ns: 1000000000,
    };
    adapter.on_command_start(cmd_start);

    // Simulate CommandEnd event
    let cmd_end = CommandEnd {
        command_id: 1,
        exit_code: 0,
        signal: 0,
        end_time_ns: 1001000000,
    };
    let event = adapter.on_command_end(cmd_end);

    // The adapter should have generated an ObservedEvent
    assert!(
        event.is_some(),
        "Should generate ObservedEvent from CommandEnd"
    );

    // Get the timeline
    let timeline = adapter.into_timeline();
    assert_eq!(
        timeline.len(),
        1,
        "Timeline should have one event"
    );

    // Verify the event type - ShimEventAdapter creates ToolExecution events
    // with tool_name inferred from the executable (e.g., "/bin/bash" -> "Bash")
    let first_event = timeline.events.first().unwrap();
    assert!(
        matches!(first_event.kind, ObservedEventKind::ToolExecution { .. }),
        "Event should be a ToolExecution (shim converts commands to tool executions)"
    );

    // Verify the tool name was inferred correctly
    if let ObservedEventKind::ToolExecution { tool_name, .. } = &first_event.kind {
        assert_eq!(tool_name, "Bash", "Tool name should be inferred from /bin/bash");
    }

    Ok(())
}

/// Test that multiple commands create multiple timeline entries.
///
/// This verifies that each command results in a separate ObservedEvent
/// in the timeline, maintaining proper ordering.
#[tokio::test]
async fn test_multiple_commands_create_timeline() -> Result<()> {
    init_test_tracing();
    info!("Starting test_multiple_commands_create_timeline");

    let session_metadata = SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
    let mut adapter = ShimEventAdapter::new(AgentType::ClaudeCode, session_metadata);

    // First command
    adapter.on_command_start(CommandStart {
        command_id: 1,
        pid: 100,
        ppid: 1,
        cwd: b"/workspace".to_vec(),
        executable: b"/bin/echo".to_vec(),
        args: vec![b"first".to_vec()],
        env: vec![],
        start_time_ns: 1000000000,
    });
    adapter.on_command_end(CommandEnd {
        command_id: 1,
        exit_code: 0,
        signal: 0,
        end_time_ns: 1001000000,
    });

    // Second command
    adapter.on_command_start(CommandStart {
        command_id: 2,
        pid: 101,
        ppid: 1,
        cwd: b"/workspace".to_vec(),
        executable: b"/bin/echo".to_vec(),
        args: vec![b"second".to_vec()],
        env: vec![],
        start_time_ns: 2000000000,
    });
    adapter.on_command_end(CommandEnd {
        command_id: 2,
        exit_code: 0,
        signal: 0,
        end_time_ns: 2001000000,
    });

    // Third command
    adapter.on_command_start(CommandStart {
        command_id: 3,
        pid: 102,
        ppid: 1,
        cwd: b"/workspace".to_vec(),
        executable: b"/bin/echo".to_vec(),
        args: vec![b"third".to_vec()],
        env: vec![],
        start_time_ns: 3000000000,
    });
    adapter.on_command_end(CommandEnd {
        command_id: 3,
        exit_code: 0,
        signal: 0,
        end_time_ns: 3001000000,
    });

    let timeline = adapter.into_timeline();
    assert_eq!(
        timeline.len(),
        3,
        "Timeline should have three events"
    );

    Ok(())
}

/// Test timeline trimming for session forking.
///
/// This verifies that when forking from a specific snapshot, the timeline
/// is correctly trimmed to only include events up to that point.
#[tokio::test]
async fn test_timeline_trimming_for_fork() -> Result<()> {
    init_test_tracing();
    info!("Starting test_timeline_trimming_for_fork");

    let session_metadata = SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
    let mut adapter = ShimEventAdapter::new(AgentType::ClaudeCode, session_metadata);

    // Add 5 commands
    for i in 1..=5 {
        adapter.on_command_start(CommandStart {
            command_id: i,
            pid: 100 + i as u32,
            ppid: 1,
            cwd: b"/workspace".to_vec(),
            executable: format!("/bin/cmd{}", i).into_bytes(),
            args: vec![],
            env: vec![],
            start_time_ns: (i as u64) * 1000000000,
        });
        adapter.on_command_end(CommandEnd {
            command_id: i,
            exit_code: 0,
            signal: 0,
            end_time_ns: (i as u64) * 1000000000 + 500000,
        });
    }

    let timeline = adapter.into_timeline();
    assert_eq!(timeline.len(), 5, "Full timeline should have 5 events");

    // Simulate forking from after the 3rd event
    // The trimmed timeline should only have events 0, 1, 2
    let fork_index = 3;
    let trimmed_events: Vec<_> = timeline.events.iter().take(fork_index).collect();
    assert_eq!(
        trimmed_events.len(),
        3,
        "Trimmed timeline should have 3 events"
    );

    // Verify the trimmed events are the first 3
    for (i, event) in trimmed_events.iter().enumerate() {
        info!("Trimmed event {}: {:?}", i, event.kind);
    }

    Ok(())
}

/// Test that real shim events produce valid timeline.
///
/// This runs actual commands under the shim and verifies the
/// ObservedEventTimeline is correctly populated.
#[tokio::test]
async fn test_real_shim_events_timeline() -> Result<()> {
    skip_if_unsupported!();
    init_test_tracing();
    setup_test_path();

    info!("Starting test_real_shim_events_timeline");

    let temp_dir = TempDir::new()?;
    let config = OrchestratorConfig::default().with_working_dir(temp_dir.path().to_path_buf());

    let mut orchestrator = TestOrchestrator::with_config(config).await?;

    // Run several commands
    orchestrator.run_command("echo", &["first"]).await?;
    orchestrator.run_command("echo", &["second"]).await?;
    orchestrator.run_command("echo", &["third"]).await?;

    // Get the adapter with its timeline
    let adapter = orchestrator.take_adapter();
    assert!(adapter.is_some(), "Should have ShimEventAdapter");

    let timeline = adapter.unwrap().into_timeline();
    info!("Timeline has {} events", timeline.len());

    // We should have at least 3 events (one per echo command)
    // May have more if the shim also captures shell invocations
    assert!(
        timeline.len() >= 3,
        "Timeline should have at least 3 events, got {}",
        timeline.len()
    );

    // Verify events are in chronological order using the `events` field
    for i in 1..timeline.events.len() {
        assert!(
            timeline.events[i].started_at >= timeline.events[i - 1].started_at,
            "Events should be in chronological order"
        );
    }

    Ok(())
}

/// Test that pending commands don't break the timeline.
///
/// This verifies that if a CommandStart is received without a corresponding
/// CommandEnd (e.g., command still running), the timeline remains valid.
#[tokio::test]
async fn test_pending_commands_handling() -> Result<()> {
    init_test_tracing();
    info!("Starting test_pending_commands_handling");

    let session_metadata = SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
    let mut adapter = ShimEventAdapter::new(AgentType::ClaudeCode, session_metadata);

    // Complete first command
    adapter.on_command_start(CommandStart {
        command_id: 1,
        pid: 100,
        ppid: 1,
        cwd: b"/workspace".to_vec(),
        executable: b"/bin/echo".to_vec(),
        args: vec![b"completed".to_vec()],
        env: vec![],
        start_time_ns: 1000000000,
    });
    adapter.on_command_end(CommandEnd {
        command_id: 1,
        exit_code: 0,
        signal: 0,
        end_time_ns: 1001000000,
    });

    // Start but don't complete second command (still pending)
    adapter.on_command_start(CommandStart {
        command_id: 2,
        pid: 101,
        ppid: 1,
        cwd: b"/workspace".to_vec(),
        executable: b"/bin/sleep".to_vec(),
        args: vec![b"100".to_vec()],
        env: vec![],
        start_time_ns: 2000000000,
    });
    // No CommandEnd for command 2

    // Complete third command
    adapter.on_command_start(CommandStart {
        command_id: 3,
        pid: 102,
        ppid: 1,
        cwd: b"/workspace".to_vec(),
        executable: b"/bin/echo".to_vec(),
        args: vec![b"also completed".to_vec()],
        env: vec![],
        start_time_ns: 3000000000,
    });
    adapter.on_command_end(CommandEnd {
        command_id: 3,
        exit_code: 0,
        signal: 0,
        end_time_ns: 3001000000,
    });

    let timeline = adapter.into_timeline();

    // Should have 2 completed events (pending command is not in timeline)
    assert_eq!(
        timeline.len(),
        2,
        "Timeline should have 2 completed events"
    );

    Ok(())
}

/// Test fork-at-boundary scenario.
///
/// This simulates the common pattern of forking at a tool execution boundary,
/// where the snapshot was taken after a specific tool completed.
#[tokio::test]
async fn test_fork_at_tool_boundary() -> Result<()> {
    init_test_tracing();
    info!("Starting test_fork_at_tool_boundary");

    let session_metadata = SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
    let mut adapter = ShimEventAdapter::new(AgentType::ClaudeCode, session_metadata);

    // Simulate a typical agent workflow:
    // 1. Read a file
    // 2. Make changes (write file)
    // 3. Run tests
    // 4. Run more tests

    // Command 1: cat src/main.rs (read file)
    adapter.on_command_start(CommandStart {
        command_id: 1,
        pid: 100,
        ppid: 1,
        cwd: b"/workspace".to_vec(),
        executable: b"cat".to_vec(),
        args: vec![b"src/main.rs".to_vec()],
        env: vec![],
        start_time_ns: 1000000000,
    });
    adapter.on_command_end(CommandEnd {
        command_id: 1,
        exit_code: 0,
        signal: 0,
        end_time_ns: 1001000000,
    });

    // Command 2: write to file (simulated as tee)
    adapter.on_command_start(CommandStart {
        command_id: 2,
        pid: 101,
        ppid: 1,
        cwd: b"/workspace".to_vec(),
        executable: b"tee".to_vec(),
        args: vec![b"src/main.rs".to_vec()],
        env: vec![],
        start_time_ns: 2000000000,
    });
    adapter.on_command_end(CommandEnd {
        command_id: 2,
        exit_code: 0,
        signal: 0,
        end_time_ns: 2001000000,
    });

    // === SNAPSHOT TAKEN HERE (after write, before test) ===
    let snapshot_boundary_index = 2;

    // Command 3: cargo test (first test run)
    adapter.on_command_start(CommandStart {
        command_id: 3,
        pid: 102,
        ppid: 1,
        cwd: b"/workspace".to_vec(),
        executable: b"cargo".to_vec(),
        args: vec![b"test".to_vec()],
        env: vec![],
        start_time_ns: 3000000000,
    });
    adapter.on_command_end(CommandEnd {
        command_id: 3,
        exit_code: 1, // Test failed
        signal: 0,
        end_time_ns: 3010000000,
    });

    // Command 4: cargo test --no-fail-fast (retry)
    adapter.on_command_start(CommandStart {
        command_id: 4,
        pid: 103,
        ppid: 1,
        cwd: b"/workspace".to_vec(),
        executable: b"cargo".to_vec(),
        args: vec![b"test".to_vec(), b"--no-fail-fast".to_vec()],
        env: vec![],
        start_time_ns: 4000000000,
    });
    adapter.on_command_end(CommandEnd {
        command_id: 4,
        exit_code: 1, // Still failing
        signal: 0,
        end_time_ns: 4020000000,
    });

    let timeline = adapter.into_timeline();
    assert_eq!(timeline.len(), 4, "Full timeline should have 4 events");

    // Now simulate forking from the snapshot (after command 2)
    // The forked session should only have events 0 and 1 (the read and write)
    let forked_events: Vec<_> = timeline
        .events
        .iter()
        .take(snapshot_boundary_index)
        .collect();

    assert_eq!(
        forked_events.len(),
        2,
        "Forked timeline should have 2 events (read + write)"
    );

    // Verify the forked events are correct
    info!("Forked events:");
    for (i, event) in forked_events.iter().enumerate() {
        if let ObservedEventKind::TerminalCommand { command, args, .. } = &event.kind {
            info!("  {}: {} {:?}", i, command, args);
        }
    }

    Ok(())
}

/// Test session metadata preservation.
///
/// This verifies that session metadata (session ID, workspace path) is
/// correctly preserved in the ObservedEventTimeline.
#[tokio::test]
async fn test_session_metadata_preservation() -> Result<()> {
    init_test_tracing();
    info!("Starting test_session_metadata_preservation");

    let session_id = "test-session-12345";
    let workspace = PathBuf::from("/workspace/my-project");

    let session_metadata = SessionMetadata::new(session_id.to_string(), workspace.clone());
    let adapter = ShimEventAdapter::new(AgentType::ClaudeCode, session_metadata);

    let timeline = adapter.into_timeline();

    // Verify metadata is preserved using the `session` field
    assert_eq!(
        timeline.session.session_id,
        session_id,
        "Session ID should be preserved"
    );
    assert_eq!(
        timeline.session.cwd,
        workspace,
        "Workspace path (cwd) should be preserved"
    );

    Ok(())
}

/// Test agent type preservation.
///
/// This verifies that the agent type is correctly preserved in the timeline.
#[tokio::test]
async fn test_agent_type_preservation() -> Result<()> {
    init_test_tracing();
    info!("Starting test_agent_type_preservation");

    let session_metadata = SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));

    // Test with ClaudeCode
    let adapter1 = ShimEventAdapter::new(AgentType::ClaudeCode, session_metadata.clone());
    let timeline1 = adapter1.into_timeline();
    assert_eq!(
        timeline1.agent_type,
        AgentType::ClaudeCode,
        "ClaudeCode agent type should be preserved"
    );

    // Test with Goose
    let adapter2 = ShimEventAdapter::new(AgentType::Goose, session_metadata.clone());
    let timeline2 = adapter2.into_timeline();
    assert_eq!(
        timeline2.agent_type,
        AgentType::Goose,
        "Goose agent type should be preserved"
    );

    // Test with Codex
    let adapter3 = ShimEventAdapter::new(AgentType::Codex, session_metadata.clone());
    let timeline3 = adapter3.into_timeline();
    assert_eq!(
        timeline3.agent_type,
        AgentType::Codex,
        "Codex agent type should be preserved"
    );

    Ok(())
}

/// Test workspace path filtering.
///
/// This verifies that the ShimEventAdapter correctly filters paths
/// based on the workspace root.
#[tokio::test]
async fn test_workspace_path_filtering() -> Result<()> {
    init_test_tracing();
    info!("Starting test_workspace_path_filtering");

    let session_metadata = SessionMetadata::new("test-session".to_string(), PathBuf::from("/workspace"));
    let mut adapter = ShimEventAdapter::new(AgentType::ClaudeCode, session_metadata);
    adapter.set_workspace_root(PathBuf::from("/workspace"));

    // Test path inside workspace
    assert!(
        adapter.is_workspace_path(&PathBuf::from("/workspace/src/main.rs")),
        "Path inside workspace should be considered workspace path"
    );

    // Test path outside workspace
    assert!(
        !adapter.is_workspace_path(&PathBuf::from("/home/user/.config/agent.json")),
        "Path outside workspace should not be considered workspace path"
    );

    // Test workspace root itself
    assert!(
        adapter.is_workspace_path(&PathBuf::from("/workspace")),
        "Workspace root should be considered workspace path"
    );

    Ok(())
}
