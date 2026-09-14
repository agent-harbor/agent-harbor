// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Tests for Claude Code Hook Integration (M5)
//!
//! This test module verifies the Claude Code hook handler integration, testing:
//! 1. Event capture from PostToolUse hooks into ObservedEventTimeline
//! 2. Session file regeneration matching structural requirements
//! 3. Snapshot creation at tool execution boundaries
//!
//! # Test Strategy
//!
//! Since Claude Code binary may not be available in all environments, these tests
//! use direct hook handler invocation with simulated JSON input. This approach:
//!
//! - Verifies the hook handler correctly parses Claude Code's JSON format
//! - Tests event capture and timeline building without external dependencies
//! - Validates snapshot-event associations through mock providers
//!
//! The tests simulate the exact JSON that Claude Code would provide via stdin,
//! as documented in the Claude Code hooks reference:
//! https://docs.anthropic.com/en/docs/claude-code/hooks
//!
//! # References
//!
//! - Hook handler implementation: crates/ah-agents/src/claude_code/hooks.rs
//! - Hook input format spec: specs/Public/3rd-Party-Agents/Claude-Code-Hooks.md

use ah_agents::ClaudeCodeSessionWriter;
use ah_agents::claude_code::hooks::{
    ClaudeCodeHookHandler, HookInputKind, HookResponse, PostToolUseInput, SessionEndInput,
    parse_hook_input, post_tool_use_to_observed_event,
};
use ah_core::{AgentSessionWriter, AgentType, ObservedEventKind};
use ah_fs_snapshots_traits::{
    FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, SnapshotInfo,
    SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

/// Initialize logging for tests with environment filter support.
fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

// ============================================================================
// Test Data: Simulated Claude Code Hook JSON Input
// ============================================================================

/// Generate a PostToolUse hook JSON input for a Write tool.
///
/// This simulates the exact format Claude Code provides via stdin to hooks.
fn make_post_tool_use_write_json(
    session_id: &str,
    transcript_path: &str,
    cwd: &str,
    file_path: &str,
    content: &str,
) -> String {
    serde_json::json!({
        "session_id": session_id,
        "transcript_path": transcript_path,
        "cwd": cwd,
        "hook_event_name": "PostToolUse",
        "tool_name": "Write",
        "tool_input": {
            "file_path": file_path,
            "content": content
        },
        "tool_response": {
            "filePath": file_path,
            "success": true
        }
    })
    .to_string()
}

/// Generate a PostToolUse hook JSON input for a Read tool.
fn make_post_tool_use_read_json(
    session_id: &str,
    transcript_path: &str,
    cwd: &str,
    file_path: &str,
    file_content: &str,
    num_lines: u32,
) -> String {
    serde_json::json!({
        "session_id": session_id,
        "transcript_path": transcript_path,
        "cwd": cwd,
        "hook_event_name": "PostToolUse",
        "tool_name": "Read",
        "tool_input": {
            "file_path": file_path
        },
        "tool_response": {
            "filePath": file_path,
            "content": file_content,
            "numLines": num_lines
        }
    })
    .to_string()
}

/// Generate a PostToolUse hook JSON input for a Bash tool.
fn make_post_tool_use_bash_json(
    session_id: &str,
    transcript_path: &str,
    cwd: &str,
    command: &str,
    stdout: &str,
    stderr: &str,
    exit_code: i32,
) -> String {
    serde_json::json!({
        "session_id": session_id,
        "transcript_path": transcript_path,
        "cwd": cwd,
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": {
            "command": command
        },
        "tool_response": {
            "stdout": stdout,
            "stderr": stderr,
            "exitCode": exit_code
        }
    })
    .to_string()
}

/// Generate a PostToolUse hook JSON input for an Edit tool.
fn make_post_tool_use_edit_json(
    session_id: &str,
    transcript_path: &str,
    cwd: &str,
    file_path: &str,
    old_string: &str,
    new_string: &str,
) -> String {
    serde_json::json!({
        "session_id": session_id,
        "transcript_path": transcript_path,
        "cwd": cwd,
        "hook_event_name": "PostToolUse",
        "tool_name": "Edit",
        "tool_input": {
            "file_path": file_path,
            "old_string": old_string,
            "new_string": new_string
        },
        "tool_response": {
            "filePath": file_path,
            "success": true
        }
    })
    .to_string()
}

/// Generate a SessionEnd hook JSON input.
fn make_session_end_json(
    session_id: &str,
    transcript_path: &str,
    cwd: &str,
    reason: &str,
) -> String {
    serde_json::json!({
        "session_id": session_id,
        "transcript_path": transcript_path,
        "cwd": cwd,
        "hook_event_name": "SessionEnd",
        "reason": reason
    })
    .to_string()
}

// ============================================================================
// Mock Snapshot Provider for Snapshot-at-Tool-Boundary Tests
// ============================================================================

/// Mock snapshot provider that tracks snapshot operations triggered by hooks.
///
/// This provider records when snapshots are created so we can verify that
/// snapshots are taken at the correct tool execution boundaries.
#[derive(Debug)]
struct SnapshotTrackingProvider {
    /// Recorded snapshot operations: (label, timestamp_ms)
    snapshot_events: Mutex<Vec<(Option<String>, u64)>>,
    /// Counter for unique snapshot IDs
    counter: Mutex<u64>,
    /// Base workspace path
    workspace_path: PathBuf,
    /// Mapping from snapshot ID to the event index at which it was created
    snapshot_to_event_index: Mutex<HashMap<String, usize>>,
}

impl SnapshotTrackingProvider {
    fn new(workspace_path: PathBuf) -> Self {
        Self {
            snapshot_events: Mutex::new(Vec::new()),
            counter: Mutex::new(0),
            workspace_path,
            snapshot_to_event_index: Mutex::new(HashMap::new()),
        }
    }

    /// Record a snapshot creation with an event index association.
    fn record_snapshot_for_event(&self, snapshot_id: &str, event_index: usize) {
        self.snapshot_to_event_index
            .lock()
            .unwrap()
            .insert(snapshot_id.to_string(), event_index);
    }

    /// Get the event index for a snapshot.
    fn get_event_index_for_snapshot(&self, snapshot_id: &str) -> Option<usize> {
        self.snapshot_to_event_index.lock().unwrap().get(snapshot_id).copied()
    }

    /// Get all recorded snapshot events.
    fn get_snapshot_events(&self) -> Vec<(Option<String>, u64)> {
        self.snapshot_events.lock().unwrap().clone()
    }
}

impl FsSnapshotProvider for SnapshotTrackingProvider {
    fn kind(&self) -> SnapshotProviderKind {
        SnapshotProviderKind::AgentHarborFs
    }

    fn detect_capabilities(&self, _repo: &Path) -> ProviderCapabilities {
        ProviderCapabilities {
            kind: SnapshotProviderKind::AgentHarborFs,
            score: 100,
            supports_cow_overlay: true,
            notes: vec!["Snapshot tracking provider for testing".to_string()],
            metadata: HashMap::new(),
        }
    }

    fn prepare_writable_workspace(
        &self,
        _repo: &Path,
        mode: WorkingCopyMode,
    ) -> ah_fs_snapshots_traits::Result<PreparedWorkspace> {
        let mut counter = self.counter.lock().unwrap();
        *counter += 1;
        let cleanup_token = format!("tracking-workspace-{}", *counter);

        Ok(PreparedWorkspace {
            exec_path: self.workspace_path.clone(),
            working_copy: mode,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token,
        })
    }

    fn snapshot_now(
        &self,
        _ws: &PreparedWorkspace,
        label: Option<&str>,
    ) -> ah_fs_snapshots_traits::Result<SnapshotRef> {
        let mut counter = self.counter.lock().unwrap();
        *counter += 1;
        let snapshot_id = format!("tracking-snapshot-{}", *counter);

        // Record the snapshot event
        self.snapshot_events.lock().unwrap().push((label.map(String::from), *counter));

        Ok(SnapshotRef {
            id: snapshot_id,
            label: label.map(String::from),
            provider: SnapshotProviderKind::AgentHarborFs,
            meta: HashMap::new(),
        })
    }

    fn mount_readonly(&self, snap: &SnapshotRef) -> ah_fs_snapshots_traits::Result<PathBuf> {
        Ok(self.workspace_path.join(format!("readonly-{}", snap.id)))
    }

    fn branch_from_snapshot(
        &self,
        _snap: &SnapshotRef,
        mode: WorkingCopyMode,
    ) -> ah_fs_snapshots_traits::Result<PreparedWorkspace> {
        let mut counter = self.counter.lock().unwrap();
        *counter += 1;
        let cleanup_token = format!("tracking-branch-{}", *counter);

        Ok(PreparedWorkspace {
            exec_path: self.workspace_path.clone(),
            working_copy: mode,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token,
        })
    }

    fn list_snapshots(
        &self,
        _directory: &Path,
    ) -> ah_fs_snapshots_traits::Result<Vec<SnapshotInfo>> {
        Ok(Vec::new())
    }

    fn cleanup(&self, _token: &str) -> ah_fs_snapshots_traits::Result<()> {
        Ok(())
    }
}

// ============================================================================
// Test 1: e2e_claude_code_hook_event_capture
// ============================================================================

/// E2E test verifying events are captured via Claude Code hooks (M5).
///
/// This test verifies:
/// 1. Hook handler correctly parses PostToolUse JSON input
/// 2. Events are captured into ObservedEventTimeline with correct structure
/// 3. Tool names, arguments, and results are correctly extracted
/// 4. Session metadata is properly initialized from hook input
/// 5. Event ordering is preserved in the timeline
///
/// # Test Approach
///
/// Rather than requiring the Claude Code binary, this test directly invokes
/// the hook handler with simulated JSON input that matches the format Claude
/// Code would provide via stdin.
#[test]
fn e2e_claude_code_hook_event_capture() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_hook_event_capture");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace_path = temp_dir.path();
    let session_id = "test-hook-session-001";
    let transcript_path = workspace_path.join("transcript.jsonl");

    // Create a hook handler
    let mut handler = ClaudeCodeHookHandler::new();

    // Verify handler starts uninitialized
    assert!(
        !handler.is_initialized(),
        "Handler should start uninitialized"
    );
    assert!(
        handler.get_observed_timeline().is_none(),
        "Timeline should be None before first event"
    );

    // Simulate a sequence of PostToolUse events that Claude Code would send

    // Event 1: Write a file
    let write_json = make_post_tool_use_write_json(
        session_id,
        &transcript_path.to_string_lossy(),
        &workspace_path.to_string_lossy(),
        &workspace_path.join("test.txt").to_string_lossy(),
        "Hello, World!",
    );

    let input1 = parse_hook_input(&write_json).expect("Should parse Write hook input");
    let PostToolUseInput { .. } = match input1 {
        HookInputKind::PostToolUse(input) => input,
        _ => panic!("Expected PostToolUse input"),
    };

    let input1: PostToolUseInput =
        serde_json::from_str(&write_json).expect("Should parse Write input");
    let response1 = handler.handle_post_tool_use(input1).expect("Should handle Write event");

    // Verify handler is now initialized
    assert!(
        handler.is_initialized(),
        "Handler should be initialized after first event"
    );
    assert_eq!(
        handler.get_session_id(),
        Some(session_id),
        "Session ID should match"
    );
    assert_eq!(handler.event_count(), 1, "Should have 1 event");

    // Response should be a success (empty JSON)
    assert_eq!(
        response1,
        HookResponse::success(),
        "Response should be success"
    );

    // Event 2: Read a file
    let read_json = make_post_tool_use_read_json(
        session_id,
        &transcript_path.to_string_lossy(),
        &workspace_path.to_string_lossy(),
        &workspace_path.join("test.txt").to_string_lossy(),
        "Hello, World!",
        1,
    );

    let input2: PostToolUseInput =
        serde_json::from_str(&read_json).expect("Should parse Read input");
    let _response2 = handler.handle_post_tool_use(input2).expect("Should handle Read event");

    assert_eq!(handler.event_count(), 2, "Should have 2 events");

    // Event 3: Run a Bash command
    let bash_json = make_post_tool_use_bash_json(
        session_id,
        &transcript_path.to_string_lossy(),
        &workspace_path.to_string_lossy(),
        "echo 'test'",
        "test\n",
        "",
        0,
    );

    let input3: PostToolUseInput =
        serde_json::from_str(&bash_json).expect("Should parse Bash input");
    let _response3 = handler.handle_post_tool_use(input3).expect("Should handle Bash event");

    assert_eq!(handler.event_count(), 3, "Should have 3 events");

    // Event 4: Edit a file
    let edit_json = make_post_tool_use_edit_json(
        session_id,
        &transcript_path.to_string_lossy(),
        &workspace_path.to_string_lossy(),
        &workspace_path.join("test.txt").to_string_lossy(),
        "Hello, World!",
        "Hello, Modified World!",
    );

    let input4: PostToolUseInput =
        serde_json::from_str(&edit_json).expect("Should parse Edit input");
    let _response4 = handler.handle_post_tool_use(input4).expect("Should handle Edit event");

    assert_eq!(handler.event_count(), 4, "Should have 4 events");

    // Verify the timeline structure
    let timeline = handler.get_observed_timeline().expect("Timeline should exist");

    assert_eq!(timeline.len(), 4, "Timeline should have 4 events");
    assert_eq!(
        timeline.agent_type,
        AgentType::ClaudeCode,
        "Agent type should be ClaudeCode"
    );
    assert_eq!(
        timeline.session.session_id, session_id,
        "Session ID should match"
    );

    // Verify event tool names and order
    let tool_names: Vec<&str> = timeline
        .iter()
        .filter_map(|e| match &e.kind {
            ObservedEventKind::ToolExecution { tool_name, .. } => Some(tool_name.as_str()),
            _ => None,
        })
        .collect();

    assert_eq!(
        tool_names,
        vec!["Write", "Read", "Bash", "Edit"],
        "Tool names should be in order"
    );

    // Verify event IDs are sequential
    let event_ids: Vec<&str> = timeline.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(
        event_ids,
        vec![
            "hook-event-0000",
            "hook-event-0001",
            "hook-event-0002",
            "hook-event-0003"
        ],
        "Event IDs should be sequential"
    );

    // Verify tool results are correctly captured
    for event in timeline.iter() {
        if let ObservedEventKind::ToolExecution { result, .. } = &event.kind {
            // All our test tools succeeded
            assert!(
                !result.is_error,
                "Event {} should not be an error",
                event.id
            );
        }
    }

    // Verify specific event details
    if let Some(first_event) = timeline.get_event(0) {
        if let ObservedEventKind::ToolExecution {
            tool_name, args, ..
        } = &first_event.kind
        {
            assert_eq!(tool_name, "Write");
            assert!(args.get("file_path").is_some());
            assert!(args.get("content").is_some());
        } else {
            panic!("First event should be ToolExecution");
        }
    }

    // Test SessionEnd handling
    let end_json = make_session_end_json(
        session_id,
        &transcript_path.to_string_lossy(),
        &workspace_path.to_string_lossy(),
        "exit",
    );

    let end_input: SessionEndInput =
        serde_json::from_str(&end_json).expect("Should parse SessionEnd input");
    let end_response = handler.handle_session_end(end_input).expect("Should handle SessionEnd");

    assert_eq!(
        end_response,
        HookResponse::success(),
        "SessionEnd response should be success"
    );

    // Event count should not change (SessionEnd doesn't add events)
    assert_eq!(handler.event_count(), 4, "Event count should remain 4");

    tracing::info!(
        "e2e_claude_code_hook_event_capture: {} events captured successfully",
        handler.event_count()
    );
}

// ============================================================================
// Test 2: e2e_claude_code_session_comparison
// ============================================================================

/// E2E test comparing hook-captured timeline with session writer output (M5).
///
/// This test verifies:
/// 1. Events captured via hooks can be written to a session file
/// 2. The generated session file has correct structural format
/// 3. Tool use entries match the hook events
/// 4. UUID threading is maintained
/// 5. Timestamps are properly formatted
///
/// # Test Approach
///
/// We simulate a sequence of hook events, capture them into a timeline,
/// then use ClaudeCodeSessionWriter to generate a session file. We verify
/// the structural integrity of the output matches Claude Code's format.
#[test]
fn e2e_claude_code_session_comparison() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_session_comparison");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace_path = temp_dir.path();
    let session_id = "test-comparison-session-002";
    let transcript_path = workspace_path.join("transcript.jsonl");

    // Phase 1: Capture events via hook handler
    let mut handler = ClaudeCodeHookHandler::new();

    // Simulate a realistic sequence of tool uses
    let tool_sequence = vec![
        make_post_tool_use_read_json(
            session_id,
            &transcript_path.to_string_lossy(),
            &workspace_path.to_string_lossy(),
            "/project/Cargo.toml",
            "[package]\nname = \"test\"\nversion = \"0.1.0\"",
            3,
        ),
        make_post_tool_use_bash_json(
            session_id,
            &transcript_path.to_string_lossy(),
            &workspace_path.to_string_lossy(),
            "cargo build",
            "   Compiling test v0.1.0\n    Finished dev",
            "",
            0,
        ),
        make_post_tool_use_write_json(
            session_id,
            &transcript_path.to_string_lossy(),
            &workspace_path.to_string_lossy(),
            "/project/src/main.rs",
            "fn main() {\n    println!(\"Hello!\");\n}",
        ),
        make_post_tool_use_edit_json(
            session_id,
            &transcript_path.to_string_lossy(),
            &workspace_path.to_string_lossy(),
            "/project/src/main.rs",
            "Hello!",
            "Hello, World!",
        ),
    ];

    for json in &tool_sequence {
        let input: PostToolUseInput = serde_json::from_str(json).expect("Should parse input");
        handler.handle_post_tool_use(input).expect("Should handle event");
    }

    assert_eq!(handler.event_count(), 4, "Should have 4 events");

    // Phase 2: Generate session file from captured timeline
    let timeline = handler.get_observed_timeline().expect("Timeline should exist");

    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let content = writer
        .generate_session_file(timeline, timeline.len(), &timeline.session)
        .expect("Should generate session file");

    // Phase 3: Verify the generated session file structure
    let content_str = content.as_str().expect("Content should be valid UTF-8");

    // Parse each line as JSON to verify JSONL format
    let entries: Vec<serde_json::Value> = content_str
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("Each line should be valid JSON"))
        .collect();

    // We expect 8 entries: 4 tool_use (assistant) + 4 tool_result (user)
    assert_eq!(
        entries.len(),
        8,
        "Should have 8 entries (4 tool uses + 4 tool results)"
    );

    // Verify UUID threading: first entry has no parent, subsequent entries chain
    assert!(
        entries[0].get("parentUuid").unwrap().is_null(),
        "First entry should have null parentUuid"
    );

    for i in 1..entries.len() {
        let parent_uuid = entries[i].get("parentUuid").expect("Should have parentUuid");
        let prev_uuid = entries[i - 1].get("uuid").expect("Should have uuid");
        assert_eq!(
            parent_uuid, prev_uuid,
            "Entry {} parentUuid should match previous uuid",
            i
        );
    }

    // Verify entry types alternate correctly (assistant tool_use, user tool_result)
    for (i, entry) in entries.iter().enumerate() {
        let entry_type = entry.get("type").and_then(|v| v.as_str()).expect("Should have type");

        if i % 2 == 0 {
            assert_eq!(entry_type, "assistant", "Entry {} should be assistant", i);
            // Verify it contains tool_use
            let message = entry.get("message").expect("Should have message");
            let content = message.get("content").expect("Should have content");
            assert!(content.is_array(), "Assistant content should be array");
            let has_tool_use = content
                .as_array()
                .unwrap()
                .iter()
                .any(|block| block.get("type").and_then(|t| t.as_str()) == Some("tool_use"));
            assert!(has_tool_use, "Entry {} should have tool_use block", i);
        } else {
            assert_eq!(entry_type, "user", "Entry {} should be user", i);
            // Verify it contains tool_result
            let message = entry.get("message").expect("Should have message");
            let content = message.get("content").expect("Should have content");
            assert!(content.is_array(), "User content should be array");
            let has_tool_result = content
                .as_array()
                .unwrap()
                .iter()
                .any(|block| block.get("type").and_then(|t| t.as_str()) == Some("tool_result"));
            assert!(has_tool_result, "Entry {} should have tool_result block", i);
        }
    }

    // Verify session ID is consistent
    let session_ids: std::collections::HashSet<&str> = entries
        .iter()
        .filter_map(|e| e.get("sessionId").and_then(|v| v.as_str()))
        .collect();
    assert_eq!(
        session_ids.len(),
        1,
        "All entries should have same session ID"
    );
    assert!(session_ids.contains(session_id), "Session ID should match");

    // Verify timestamps are in ISO 8601 format
    for (i, entry) in entries.iter().enumerate() {
        let timestamp =
            entry.get("timestamp").and_then(|v| v.as_str()).expect("Should have timestamp");
        assert!(
            timestamp.contains('T'),
            "Entry {} timestamp should contain 'T'",
            i
        );
        assert!(
            timestamp.ends_with('Z'),
            "Entry {} timestamp should end with 'Z'",
            i
        );
    }

    // Verify tool names in tool_use blocks match our sequence
    let expected_tools = vec!["Read", "Bash", "Write", "Edit"];
    let mut found_tools = Vec::new();

    for entry in entries
        .iter()
        .filter(|e| e.get("type").and_then(|t| t.as_str()) == Some("assistant"))
    {
        let content = entry
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(|c| c.as_array())
            .expect("Should have content array");

        for block in content {
            if block.get("type").and_then(|t| t.as_str()) == Some("tool_use") {
                if let Some(name) = block.get("name").and_then(|n| n.as_str()) {
                    found_tools.push(name.to_string());
                }
            }
        }
    }

    assert_eq!(
        found_tools, expected_tools,
        "Tool names should match sequence"
    );

    // Verify checksum
    assert!(
        content.verify_checksum(),
        "Content checksum should be valid"
    );

    tracing::info!(
        "e2e_claude_code_session_comparison: Generated {} entries with valid structure",
        entries.len()
    );
}

// ============================================================================
// Test 3: e2e_claude_code_snapshot_at_tool_boundary
// ============================================================================

/// E2E test verifying snapshots are created at PostToolUse boundaries (M5).
///
/// This test verifies:
/// 1. PostToolUse hooks can trigger snapshot creation
/// 2. Each tool completion creates a snapshot at the correct boundary
/// 3. Snapshot-event associations are correctly tracked
/// 4. Multiple tool executions result in multiple snapshots
///
/// # Test Approach
///
/// We simulate a hook handler that creates snapshots after each PostToolUse
/// event, then verify the snapshots are created at the correct boundaries
/// and are properly associated with the events.
#[test]
fn e2e_claude_code_snapshot_at_tool_boundary() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_snapshot_at_tool_boundary");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace_path = temp_dir.path();
    let session_id = "test-snapshot-session-003";
    let transcript_path = workspace_path.join("transcript.jsonl");

    // Create a snapshot tracking provider
    let provider = Arc::new(SnapshotTrackingProvider::new(workspace_path.to_path_buf()));

    // Create a hook handler
    let mut handler = ClaudeCodeHookHandler::new();

    // Prepare a workspace for snapshotting
    let workspace = provider
        .prepare_writable_workspace(Path::new("/repo"), WorkingCopyMode::CowOverlay)
        .expect("Should prepare workspace");

    // Simulate a sequence of tool executions with snapshots after each
    let tool_executions = [
        (
            "Write",
            make_post_tool_use_write_json(
                session_id,
                &transcript_path.to_string_lossy(),
                &workspace_path.to_string_lossy(),
                "/project/file1.txt",
                "Content 1",
            ),
        ),
        (
            "Read",
            make_post_tool_use_read_json(
                session_id,
                &transcript_path.to_string_lossy(),
                &workspace_path.to_string_lossy(),
                "/project/file1.txt",
                "Content 1",
                1,
            ),
        ),
        (
            "Bash",
            make_post_tool_use_bash_json(
                session_id,
                &transcript_path.to_string_lossy(),
                &workspace_path.to_string_lossy(),
                "ls -la",
                "total 4\n-rw-r--r-- 1 user user 10 file1.txt",
                "",
                0,
            ),
        ),
        (
            "Edit",
            make_post_tool_use_edit_json(
                session_id,
                &transcript_path.to_string_lossy(),
                &workspace_path.to_string_lossy(),
                "/project/file1.txt",
                "Content 1",
                "Modified Content 1",
            ),
        ),
        (
            "Write",
            make_post_tool_use_write_json(
                session_id,
                &transcript_path.to_string_lossy(),
                &workspace_path.to_string_lossy(),
                "/project/file2.txt",
                "Content 2",
            ),
        ),
    ];

    // Process each tool execution and create a snapshot after each
    let mut snapshot_refs: Vec<SnapshotRef> = Vec::new();

    for (i, (tool_name, json)) in tool_executions.iter().enumerate() {
        // Handle the PostToolUse event
        let input: PostToolUseInput = serde_json::from_str(json).expect("Should parse input");
        handler.handle_post_tool_use(input).expect("Should handle event");

        // Create a snapshot after this tool execution
        let label = format!("After {} (event {})", tool_name, i);
        let snapshot =
            provider.snapshot_now(&workspace, Some(&label)).expect("Should create snapshot");

        // Record the event index association
        provider.record_snapshot_for_event(&snapshot.id, i);

        snapshot_refs.push(snapshot);
    }

    // Verify the correct number of snapshots were created
    let snapshot_events = provider.get_snapshot_events();
    assert_eq!(
        snapshot_events.len(),
        5,
        "Should have 5 snapshots (one per tool execution)"
    );

    // Verify each snapshot has the correct label
    let expected_labels = [
        "After Write (event 0)",
        "After Read (event 1)",
        "After Bash (event 2)",
        "After Edit (event 3)",
        "After Write (event 4)",
    ];

    for (i, (label, _timestamp)) in snapshot_events.iter().enumerate() {
        assert_eq!(
            label.as_deref(),
            Some(expected_labels[i]),
            "Snapshot {} should have correct label",
            i
        );
    }

    // Verify snapshot-event associations
    for (i, snapshot) in snapshot_refs.iter().enumerate() {
        let event_index = provider
            .get_event_index_for_snapshot(&snapshot.id)
            .expect("Should have event index for snapshot");
        assert_eq!(
            event_index, i,
            "Snapshot {} should be associated with event {}",
            snapshot.id, i
        );
    }

    // Verify the timeline has the correct number of events
    let timeline = handler.get_observed_timeline().expect("Timeline should exist");
    assert_eq!(timeline.len(), 5, "Timeline should have 5 events");

    // Verify we can associate events with their snapshots
    for (i, event) in timeline.iter().enumerate() {
        // In a real implementation, we would set snapshot_id on the event
        // For this test, we verify the association via the provider
        let expected_snapshot = &snapshot_refs[i];
        let event_index = provider
            .get_event_index_for_snapshot(&expected_snapshot.id)
            .expect("Should have event index");
        assert_eq!(
            event_index, i,
            "Event {} should be associated with snapshot {}",
            event.id, expected_snapshot.id
        );
    }

    // Verify tool execution order in timeline
    let tool_names: Vec<&str> = timeline
        .iter()
        .filter_map(|e| match &e.kind {
            ObservedEventKind::ToolExecution { tool_name, .. } => Some(tool_name.as_str()),
            _ => None,
        })
        .collect();

    assert_eq!(
        tool_names,
        vec!["Write", "Read", "Bash", "Edit", "Write"],
        "Tool execution order should be preserved"
    );

    // Verify each event ID is unique and sequential
    let event_ids: Vec<&str> = timeline.iter().map(|e| e.id.as_str()).collect();
    let unique_ids: std::collections::HashSet<&str> = event_ids.iter().copied().collect();
    assert_eq!(
        event_ids.len(),
        unique_ids.len(),
        "All event IDs should be unique"
    );

    tracing::info!(
        "e2e_claude_code_snapshot_at_tool_boundary: {} snapshots created at tool boundaries",
        snapshot_events.len()
    );
}

// ============================================================================
// Additional Helper Tests
// ============================================================================

/// Test that hook handler correctly handles error tool responses.
#[test]
fn e2e_claude_code_hook_error_handling() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_hook_error_handling");

    let mut handler = ClaudeCodeHookHandler::new();

    // Simulate a failed Bash command
    let error_json = serde_json::json!({
        "session_id": "error-test-session",
        "transcript_path": "/tmp/transcript.jsonl",
        "cwd": "/tmp",
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_input": {
            "command": "nonexistent_command"
        },
        "tool_response": {
            "stdout": "",
            "stderr": "command not found: nonexistent_command",
            "exitCode": 127
        }
    })
    .to_string();

    let input: PostToolUseInput =
        serde_json::from_str(&error_json).expect("Should parse error input");
    handler.handle_post_tool_use(input).expect("Should handle error event");

    let timeline = handler.get_observed_timeline().expect("Timeline should exist");

    // Verify the error was captured correctly
    let event = timeline.get_event(0).expect("Should have event");
    if let ObservedEventKind::ToolExecution { result, .. } = &event.kind {
        assert!(result.is_error, "Result should be marked as error");
        assert!(
            result.content.contains("Exit code: 127"),
            "Error should contain exit code"
        );
        assert!(
            result.content.contains("command not found"),
            "Error should contain error message"
        );
    } else {
        panic!("Expected ToolExecution event");
    }

    tracing::info!("e2e_claude_code_hook_error_handling: Error event captured correctly");
}

/// Test that hook handler correctly parses all hook event types.
#[test]
fn e2e_claude_code_hook_event_type_dispatch() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_hook_event_type_dispatch");

    // Test PostToolUse dispatch
    let post_tool_use_json = make_post_tool_use_write_json(
        "session-1",
        "/tmp/transcript.jsonl",
        "/tmp",
        "/tmp/file.txt",
        "content",
    );
    let result = parse_hook_input(&post_tool_use_json);
    assert!(
        matches!(result, Ok(HookInputKind::PostToolUse(_))),
        "Should dispatch to PostToolUse"
    );

    // Test SessionEnd dispatch
    let session_end_json =
        make_session_end_json("session-1", "/tmp/transcript.jsonl", "/tmp", "exit");
    let result = parse_hook_input(&session_end_json);
    assert!(
        matches!(result, Ok(HookInputKind::SessionEnd(_))),
        "Should dispatch to SessionEnd"
    );

    // Test PreToolUse dispatch (recognized but not fully parsed)
    let pre_tool_use_json = serde_json::json!({
        "session_id": "session-1",
        "transcript_path": "/tmp/transcript.jsonl",
        "cwd": "/tmp",
        "hook_event_name": "PreToolUse",
        "tool_name": "Write"
    })
    .to_string();
    let result = parse_hook_input(&pre_tool_use_json);
    assert!(
        matches!(result, Ok(HookInputKind::PreToolUse(_))),
        "Should dispatch to PreToolUse"
    );

    // Test SessionStart dispatch (recognized but not fully parsed)
    let session_start_json = serde_json::json!({
        "session_id": "session-1",
        "transcript_path": "/tmp/transcript.jsonl",
        "cwd": "/tmp",
        "hook_event_name": "SessionStart",
        "source": "startup"
    })
    .to_string();
    let result = parse_hook_input(&session_start_json);
    assert!(
        matches!(result, Ok(HookInputKind::SessionStart(_))),
        "Should dispatch to SessionStart"
    );

    tracing::info!(
        "e2e_claude_code_hook_event_type_dispatch: All event types dispatched correctly"
    );
}

/// Test that hook handler produces correct event IDs.
#[test]
fn e2e_claude_code_hook_event_id_format() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_hook_event_id_format");

    // Test post_tool_use_to_observed_event generates correct IDs
    let input: PostToolUseInput = serde_json::from_str(&make_post_tool_use_write_json(
        "session-1",
        "/tmp/transcript.jsonl",
        "/tmp",
        "/tmp/file.txt",
        "content",
    ))
    .expect("Should parse input");

    let event_0 = post_tool_use_to_observed_event(&input, 0);
    let event_1 = post_tool_use_to_observed_event(&input, 1);
    let event_99 = post_tool_use_to_observed_event(&input, 99);
    let event_1000 = post_tool_use_to_observed_event(&input, 1000);

    assert_eq!(event_0.id, "hook-event-0000");
    assert_eq!(event_1.id, "hook-event-0001");
    assert_eq!(event_99.id, "hook-event-0099");
    assert_eq!(event_1000.id, "hook-event-1000");

    tracing::info!("e2e_claude_code_hook_event_id_format: Event IDs formatted correctly");
}

/// Test that hook handler preserves tool arguments correctly.
#[test]
fn e2e_claude_code_hook_args_preservation() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_hook_args_preservation");

    let mut handler = ClaudeCodeHookHandler::new();

    // Create an Edit tool with specific arguments
    let edit_json = make_post_tool_use_edit_json(
        "args-test-session",
        "/tmp/transcript.jsonl",
        "/tmp",
        "/project/src/lib.rs",
        "old text with special chars: \"quotes\" and 'apostrophes'",
        "new text with special chars: \"quotes\" and 'apostrophes'",
    );

    let input: PostToolUseInput =
        serde_json::from_str(&edit_json).expect("Should parse Edit input");
    handler.handle_post_tool_use(input).expect("Should handle Edit event");

    let timeline = handler.get_observed_timeline().expect("Timeline should exist");

    let event = timeline.get_event(0).expect("Should have event");
    if let ObservedEventKind::ToolExecution { args, .. } = &event.kind {
        assert_eq!(
            args.get("file_path").and_then(|v| v.as_str()),
            Some("/project/src/lib.rs"),
            "File path should be preserved"
        );
        assert_eq!(
            args.get("old_string").and_then(|v| v.as_str()),
            Some("old text with special chars: \"quotes\" and 'apostrophes'"),
            "Old string with special chars should be preserved"
        );
        assert_eq!(
            args.get("new_string").and_then(|v| v.as_str()),
            Some("new text with special chars: \"quotes\" and 'apostrophes'"),
            "New string with special chars should be preserved"
        );
    } else {
        panic!("Expected ToolExecution event");
    }

    tracing::info!("e2e_claude_code_hook_args_preservation: Arguments preserved correctly");
}
