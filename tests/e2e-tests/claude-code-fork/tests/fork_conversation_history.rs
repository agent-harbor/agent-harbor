// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E tests for Claude Code session fork conversation history.
//!
//! This test module verifies that when forking a Claude Code session:
//! 1. The conversation history up to the fork point is correctly preserved
//! 2. Events after the fork point are NOT included
//! 3. The injected continuation message is appended correctly
//! 4. UUID threading is maintained properly
//!
//! # Test Scenario
//!
//! **Phase 1: Create timeline with events**
//! - Event 0: Agent announces creating test.txt
//! - Event 1: Tool execution - Write test.txt with "version 1"
//! - Event 2: Agent announces modifying test.txt
//! - Event 3: Tool execution - Edit test.txt (FORK POINT)
//! - Event 4: Agent announces creating another.txt (AFTER FORK)
//! - Event 5: Tool execution - Write another.txt (AFTER FORK)
//!
//! **Phase 2: Fork at event 4**
//! - Include events 0-3 (4 events)
//! - Inject continuation message
//!
//! **Phase 3: Verify**
//! - Session contains Write and Edit tool uses
//! - Session does NOT contain the second Write (for another.txt)
//! - Session contains the injected message as the last entry

use ah_core::AgentType;
use ah_fs_snapshots_traits::{SnapshotProviderKind, SnapshotRef, WorkingCopyMode};
use claude_code_fork::{
    TestContext, create_fork_test_timeline, get_last_user_message, get_tool_uses, init_logging,
    parse_session_entries, session_has_tool,
};
use std::collections::HashMap;

/// Test that forked session contains correct conversation history up to fork point.
///
/// This is the primary test for M12: e2e_claude_code_fork_conversation_history
///
/// # Verification Requirements
///
/// 1. Session contains Write tool use for test.txt
/// 2. Session contains Edit tool use for test.txt
/// 3. Session does NOT contain Write tool use for another.txt
/// 4. The injected continuation message is the launch prompt, not a turn in
///    the session (a resumed Claude Code does not act on a trailing user turn,
///    and `claude -p --resume` refuses to start without a prompt)
/// 5. The session ends at the fork point
#[tokio::test]
async fn e2e_claude_code_fork_conversation_history() {
    init_logging();

    // Phase 1: Setup test context and create timeline
    let ctx = TestContext::new().expect("Should create test context");
    let (timeline, fork_event_index) = create_fork_test_timeline(ctx.workspace_path());

    // Verify timeline is created correctly
    assert_eq!(timeline.len(), 6, "Timeline should have 6 events");
    assert_eq!(fork_event_index, 4, "Fork index should be 4");

    // Phase 2: Create a snapshot and fork from it
    // In a real scenario, the snapshot would be created by the snapshot provider
    // For this test, we simulate by creating a snapshot reference
    let snapshot = SnapshotRef {
        id: "test-fork-snapshot-001".to_string(),
        label: Some("Fork point after Edit".to_string()),
        provider: SnapshotProviderKind::AgentHarborFs,
        meta: HashMap::new(),
    };

    // Inject snapshot state into the mock provider
    // The mock provider needs to have the snapshot registered for branching
    ctx.provider.snapshot_states.lock().unwrap().insert(
        snapshot.id.clone(),
        HashMap::new(), // Empty filesystem state for this test
    );

    // Fork the session with a continuation message
    let injected_message = "Print the contents of test.txt";
    let forked = ctx
        .forker
        .fork_session(
            &snapshot,
            &timeline,
            fork_event_index, // Include events 0-3 (first 4 events)
            injected_message,
            AgentType::ClaudeCode,
        )
        .await
        .expect("Should fork session");

    // Phase 3: Verify the forked session content

    // Parse the generated session file
    let entries =
        parse_session_entries(&forked.session_content).expect("Should parse session entries");

    // The session should contain:
    // - Entry for agent message "I'll create test.txt"
    // - Entry for Write tool use (test.txt)
    // - Entry for tool result (Write)
    // - Entry for agent message "Now I'll modify it"
    // - Entry for Edit tool use
    // - Entry for tool result (Edit)
    // The injected user message is the launch prompt, not an entry.

    // Verify the forked session contains expected tools
    assert!(
        session_has_tool(&entries, "Write"),
        "Forked session should contain Write tool"
    );
    assert!(
        session_has_tool(&entries, "Edit"),
        "Forked session should contain Edit tool"
    );

    // Get the tool uses and verify the order
    let tool_uses = get_tool_uses(&entries);
    assert!(
        tool_uses.len() >= 2,
        "Should have at least 2 tool uses, got {}",
        tool_uses.len()
    );

    // Verify Write comes before Edit
    let write_idx = tool_uses.iter().position(|t| t == "Write");
    let edit_idx = tool_uses.iter().position(|t| t == "Edit");
    assert!(write_idx.is_some(), "Should have Write tool use");
    assert!(edit_idx.is_some(), "Should have Edit tool use");
    assert!(
        write_idx.unwrap() < edit_idx.unwrap(),
        "Write should come before Edit"
    );

    // Verify that the second Write (for another.txt) is NOT present
    // Count Write tool uses - should be exactly 1
    let write_count = tool_uses.iter().filter(|t| *t == "Write").count();
    assert_eq!(
        write_count, 1,
        "Should have exactly 1 Write tool use (not the one for another.txt)"
    );

    // The injected message is the prompt the resumed agent is launched with,
    // so the session does not also carry it.
    assert_eq!(
        get_last_user_message(&entries),
        None,
        "the timeline before the fork point has no user turn, and the injected \
         message is not one"
    );
    let content = forked.session_content.as_str().expect("UTF-8 session");
    assert!(
        !content.contains(injected_message),
        "the session file must not carry the pending turn: {content}"
    );
    assert_eq!(
        forked.launch_config.launch_prompt().as_deref(),
        Some(injected_message),
        "the injected message is the launch prompt"
    );

    // The session ends at the fork point: the Edit tool result.
    let last_entry = entries.last().expect("Should have at least one entry");
    assert_eq!(
        last_entry.entry_type, "user",
        "Last entry should be the Edit tool result"
    );
    assert!(
        matches!(&last_entry.message.content, serde_json::Value::Array(_)),
        "Last entry should be a tool result, not a text turn"
    );

    // Verify launch configuration
    assert!(
        forked.launch_config.resume_mode,
        "Launch config should be in resume mode"
    );
    assert_eq!(
        forked.launch_config.agent_type,
        AgentType::ClaudeCode,
        "Launch config should be for ClaudeCode"
    );

    // Verify the CLI args include --resume
    let cli_args = forked.launch_config.to_cli_args().expect("the resume renders");
    assert!(
        cli_args.contains(&"--resume".to_string()),
        "CLI args should contain --resume"
    );

    // Verify fork event index is recorded
    assert_eq!(
        forked.fork_event_index, fork_event_index,
        "Fork event index should match"
    );
}

/// Test that forked session properly chains UUID parentage.
///
/// Each entry in a Claude Code session should have its `parentUuid` pointing
/// to the previous entry's `uuid`, forming a proper linked list.
#[tokio::test]
async fn e2e_claude_code_fork_uuid_threading() {
    init_logging();

    let ctx = TestContext::new().expect("Should create test context");
    let (timeline, fork_event_index) = create_fork_test_timeline(ctx.workspace_path());

    let snapshot = SnapshotRef {
        id: "test-uuid-threading-snapshot".to_string(),
        label: Some("UUID threading test".to_string()),
        provider: SnapshotProviderKind::AgentHarborFs,
        meta: HashMap::new(),
    };

    ctx.provider
        .snapshot_states
        .lock()
        .unwrap()
        .insert(snapshot.id.clone(), HashMap::new());

    let forked = ctx
        .forker
        .fork_session(
            &snapshot,
            &timeline,
            fork_event_index,
            "Continue with a different approach",
            AgentType::ClaudeCode,
        )
        .await
        .expect("Should fork session");

    let entries =
        parse_session_entries(&forked.session_content).expect("Should parse session entries");

    // Verify UUID threading
    // First entry should have no parent
    if let Some(first_entry) = entries.first() {
        assert!(
            first_entry.parent_uuid.is_none(),
            "First entry should have no parent UUID"
        );
    }

    // Each subsequent entry should reference the previous entry's UUID
    for i in 1..entries.len() {
        let current = &entries[i];
        let previous = &entries[i - 1];

        assert_eq!(
            current.parent_uuid,
            Some(previous.uuid.clone()),
            "Entry {} should have parentUuid pointing to entry {}",
            i,
            i - 1
        );
    }

    // Verify all UUIDs are unique
    let uuids: Vec<&String> = entries.iter().map(|e| &e.uuid).collect();
    let unique_uuids: std::collections::HashSet<&String> = uuids.iter().cloned().collect();
    assert_eq!(
        uuids.len(),
        unique_uuids.len(),
        "All UUIDs should be unique"
    );
}

/// Test that forking at different event indices produces correct results.
///
/// This test verifies that the fork point can be set at any valid event
/// index, and the resulting session contains the correct history.
#[tokio::test]
async fn e2e_claude_code_fork_at_different_indices() {
    init_logging();

    let ctx = TestContext::new().expect("Should create test context");
    let (timeline, _) = create_fork_test_timeline(ctx.workspace_path());

    let snapshot = SnapshotRef {
        id: "test-indices-snapshot".to_string(),
        label: Some("Index test".to_string()),
        provider: SnapshotProviderKind::AgentHarborFs,
        meta: HashMap::new(),
    };

    ctx.provider
        .snapshot_states
        .lock()
        .unwrap()
        .insert(snapshot.id.clone(), HashMap::new());

    // Test forking at index 0 (empty session; the injected message is the
    // launch prompt)
    let forked_0 = ctx
        .forker
        .fork_session(
            &snapshot,
            &timeline,
            0,
            "Start fresh",
            AgentType::ClaudeCode,
        )
        .await
        .expect("Should fork at index 0");

    let entries_0 = parse_session_entries(&forked_0.session_content).expect("Should parse entries");
    // Nothing precedes the fork point, and the injected message is the launch
    // prompt rather than an entry.
    assert!(
        entries_0.is_empty(),
        "Fork at 0 should have no entries: {entries_0:?}"
    );
    assert_eq!(
        forked_0.launch_config.launch_prompt().as_deref(),
        Some("Start fresh")
    );
    // `claude --resume` of an empty transcript exits with "No conversation
    // found", so a fork with no history is launched fresh with the prompt.
    assert!(!forked_0.launch_config.resume_mode);
    assert!(
        !forked_0
            .launch_config
            .to_cli_args()
            .expect("the resume renders")
            .iter()
            .any(|arg| arg == "--resume"),
        "{:?}",
        forked_0.launch_config.to_cli_args().expect("the resume renders")
    );

    // Test forking at index 2 (first two events: agent message + Write)
    let forked_2 = ctx
        .forker
        .fork_session(
            &snapshot,
            &timeline,
            2,
            "Continue after Write",
            AgentType::ClaudeCode,
        )
        .await
        .expect("Should fork at index 2");

    let entries_2 = parse_session_entries(&forked_2.session_content).expect("Should parse entries");

    // Should contain Write but NOT Edit
    let tool_uses_2 = get_tool_uses(&entries_2);
    assert!(
        tool_uses_2.contains(&"Write".to_string()),
        "Should have Write"
    );
    assert!(
        !tool_uses_2.contains(&"Edit".to_string()),
        "Should NOT have Edit at fork index 2"
    );

    // Test forking at index 6 (all events)
    let forked_6 = ctx
        .forker
        .fork_session(
            &snapshot,
            &timeline,
            6,
            "Continue after all events",
            AgentType::ClaudeCode,
        )
        .await
        .expect("Should fork at index 6");

    let entries_6 = parse_session_entries(&forked_6.session_content).expect("Should parse entries");

    // Should contain both Writes and Edit
    let tool_uses_6 = get_tool_uses(&entries_6);
    let write_count = tool_uses_6.iter().filter(|t| *t == "Write").count();
    assert_eq!(write_count, 2, "Fork at 6 should have 2 Write tool uses");
    assert!(
        tool_uses_6.contains(&"Edit".to_string()),
        "Fork at 6 should have Edit"
    );
}

/// Test that the session file path follows Claude Code conventions.
#[tokio::test]
async fn e2e_claude_code_fork_session_path() {
    init_logging();

    let ctx = TestContext::new().expect("Should create test context");
    let (timeline, fork_event_index) = create_fork_test_timeline(ctx.workspace_path());

    let snapshot = SnapshotRef {
        id: "test-path-snapshot".to_string(),
        label: Some("Path test".to_string()),
        provider: SnapshotProviderKind::AgentHarborFs,
        meta: HashMap::new(),
    };

    ctx.provider
        .snapshot_states
        .lock()
        .unwrap()
        .insert(snapshot.id.clone(), HashMap::new());

    let forked = ctx
        .forker
        .fork_session(
            &snapshot,
            &timeline,
            fork_event_index,
            "Test message",
            AgentType::ClaudeCode,
        )
        .await
        .expect("Should fork session");

    // Verify session file path follows Claude Code convention
    let session_path = &forked.session_file_path;
    let path_str = session_path.to_string_lossy();

    assert!(
        path_str.contains(".claude"),
        "Session path should be under .claude directory: {}",
        path_str
    );
    assert!(
        path_str.contains("projects"),
        "Session path should be under projects directory: {}",
        path_str
    );
    assert!(
        path_str.ends_with(".jsonl"),
        "Session file should have .jsonl extension: {}",
        path_str
    );
}

/// Test that branch_from_snapshot is called correctly.
#[tokio::test]
async fn e2e_claude_code_fork_branch_from_snapshot() {
    init_logging();

    let ctx = TestContext::new().expect("Should create test context");
    let (timeline, fork_event_index) = create_fork_test_timeline(ctx.workspace_path());

    let snapshot = SnapshotRef {
        id: "test-branch-snapshot".to_string(),
        label: Some("Branch test".to_string()),
        provider: SnapshotProviderKind::AgentHarborFs,
        meta: HashMap::new(),
    };

    ctx.provider
        .snapshot_states
        .lock()
        .unwrap()
        .insert(snapshot.id.clone(), HashMap::new());

    // Clear any previous branch calls
    ctx.provider.branch_calls.lock().unwrap().clear();

    let _forked = ctx
        .forker
        .fork_session(
            &snapshot,
            &timeline,
            fork_event_index,
            "Branch test message",
            AgentType::ClaudeCode,
        )
        .await
        .expect("Should fork session");

    // Verify branch_from_snapshot was called
    let branch_calls = ctx.provider.get_branch_calls();
    assert_eq!(
        branch_calls.len(),
        1,
        "Should call branch_from_snapshot exactly once"
    );

    let (snapshot_id, mode) = &branch_calls[0];
    assert_eq!(
        snapshot_id, "test-branch-snapshot",
        "Should branch from the correct snapshot"
    );
    assert_eq!(
        *mode,
        WorkingCopyMode::CowOverlay,
        "Should use CowOverlay mode for forking"
    );
}

/// Test error handling when agent type has no registered writer.
#[tokio::test]
async fn e2e_claude_code_fork_error_no_writer() {
    init_logging();

    let ctx = TestContext::new().expect("Should create test context");
    let (timeline, fork_event_index) = create_fork_test_timeline(ctx.workspace_path());

    let snapshot = SnapshotRef {
        id: "test-no-writer-snapshot".to_string(),
        label: Some("No writer test".to_string()),
        provider: SnapshotProviderKind::AgentHarborFs,
        meta: HashMap::new(),
    };

    ctx.provider
        .snapshot_states
        .lock()
        .unwrap()
        .insert(snapshot.id.clone(), HashMap::new());

    // Try to fork with an unsupported agent type
    let result = ctx
        .forker
        .fork_session(
            &snapshot,
            &timeline,
            fork_event_index,
            "This should fail",
            AgentType::Codex, // Codex writer is not registered in TestContext
        )
        .await;

    assert!(
        result.is_err(),
        "Should fail when no writer is registered for agent type"
    );
}

/// Test error handling for out-of-bounds event index.
#[tokio::test]
async fn e2e_claude_code_fork_error_index_out_of_bounds() {
    init_logging();

    let ctx = TestContext::new().expect("Should create test context");
    let (timeline, _) = create_fork_test_timeline(ctx.workspace_path());

    let snapshot = SnapshotRef {
        id: "test-oob-snapshot".to_string(),
        label: Some("OOB test".to_string()),
        provider: SnapshotProviderKind::AgentHarborFs,
        meta: HashMap::new(),
    };

    ctx.provider
        .snapshot_states
        .lock()
        .unwrap()
        .insert(snapshot.id.clone(), HashMap::new());

    // Try to fork with an out-of-bounds index
    let result = ctx
        .forker
        .fork_session(
            &snapshot,
            &timeline,
            100, // Way beyond timeline length
            "This should fail",
            AgentType::ClaudeCode,
        )
        .await;

    assert!(
        result.is_err(),
        "Should fail when event index is out of bounds"
    );
}

/// Test that thinking messages are NOT included in forked sessions.
///
/// Claude Code session files typically exclude thinking/reasoning blocks
/// as they are internal to the model.
#[tokio::test]
async fn e2e_claude_code_fork_thinking_messages_excluded() {
    init_logging();

    use ah_core::{ObservedEvent, ObservedEventKind, SessionMetadata, ToolResult};

    let ctx = TestContext::new().expect("Should create test context");

    // Create a timeline with both thinking and regular messages
    let metadata = SessionMetadata::new(
        "test-thinking-session".to_string(),
        ctx.workspace_path().to_path_buf(),
    )
    .with_model("claude-3-opus");

    let mut timeline = ah_core::ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

    // Add a thinking message (should be excluded)
    timeline.push_event(ObservedEvent::new(
        "event-thinking".to_string(),
        ObservedEventKind::AgentMessage {
            content: "Let me think about this step by step...".to_string(),
            is_thinking: true,
        },
        0,
    ));

    // Add a regular message (should be included)
    timeline.push_event(ObservedEvent::new(
        "event-regular".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I'll help you with that.".to_string(),
            is_thinking: false,
        },
        100,
    ));

    // Add a tool execution
    timeline.push_event(ObservedEvent::new(
        "event-tool".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Read".to_string(),
            args: serde_json::json!({"file_path": "/test/file.txt"}),
            result: ToolResult::success("file contents"),
            duration_ms: 10,
        },
        200,
    ));

    let snapshot = SnapshotRef {
        id: "test-thinking-snapshot".to_string(),
        label: Some("Thinking test".to_string()),
        provider: SnapshotProviderKind::AgentHarborFs,
        meta: HashMap::new(),
    };

    ctx.provider
        .snapshot_states
        .lock()
        .unwrap()
        .insert(snapshot.id.clone(), HashMap::new());

    let forked = ctx
        .forker
        .fork_session(
            &snapshot,
            &timeline,
            3, // All events
            "Continue",
            AgentType::ClaudeCode,
        )
        .await
        .expect("Should fork session");

    let entries = parse_session_entries(&forked.session_content).expect("Should parse entries");

    // Verify thinking message is NOT in the session
    let contains_thinking = entries.iter().any(|e| {
        if let serde_json::Value::Array(blocks) = &e.message.content {
            blocks.iter().any(|b| {
                if let Some(text) = b.get("text").and_then(|v| v.as_str()) {
                    text.contains("think about this step by step")
                } else {
                    false
                }
            })
        } else {
            false
        }
    });

    assert!(
        !contains_thinking,
        "Session should NOT contain thinking message"
    );

    // Verify the regular message IS in the session
    let contains_regular = entries.iter().any(|e| {
        if let serde_json::Value::Array(blocks) = &e.message.content {
            blocks.iter().any(|b| {
                if let Some(text) = b.get("text").and_then(|v| v.as_str()) {
                    text.contains("I'll help you with that")
                } else {
                    false
                }
            })
        } else {
            false
        }
    });

    assert!(contains_regular, "Session should contain regular message");
}

/// Test session metadata preservation in forked session.
#[tokio::test]
async fn e2e_claude_code_fork_metadata_preservation() {
    init_logging();

    let ctx = TestContext::new().expect("Should create test context");
    let (timeline, fork_event_index) = create_fork_test_timeline(ctx.workspace_path());

    let snapshot = SnapshotRef {
        id: "test-metadata-snapshot".to_string(),
        label: Some("Metadata test".to_string()),
        provider: SnapshotProviderKind::AgentHarborFs,
        meta: HashMap::new(),
    };

    ctx.provider
        .snapshot_states
        .lock()
        .unwrap()
        .insert(snapshot.id.clone(), HashMap::new());

    let forked = ctx
        .forker
        .fork_session(
            &snapshot,
            &timeline,
            fork_event_index,
            "Metadata test message",
            AgentType::ClaudeCode,
        )
        .await
        .expect("Should fork session");

    let entries = parse_session_entries(&forked.session_content).expect("Should parse entries");

    // Verify session ID is preserved
    let session_ids: std::collections::HashSet<&String> =
        entries.iter().map(|e| &e.session_id).collect();
    assert_eq!(
        session_ids.len(),
        1,
        "All entries should have the same session ID"
    );

    // A fork is a new Claude Code session: every entry carries the fork's
    // fresh ID, which `claude --resume <id>` resumes and the session file is
    // named after, never the recorded session's (in a Claude home shared with
    // the parent, that names the parent's own transcript).
    let fork_id = forked
        .launch_config
        .resume_identifier
        .clone()
        .expect("Claude Code resumes the fork by ID");
    assert_ne!(fork_id, "test-fork-session-001");
    assert_eq!(
        forked.session_file_path.file_stem().and_then(|stem| stem.to_str()),
        Some(fork_id.as_str())
    );
    for entry in &entries {
        assert_eq!(entry.session_id, fork_id, "Session ID should be the fork's");
    }
}
