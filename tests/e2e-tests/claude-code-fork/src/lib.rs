// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E test infrastructure for Claude Code session fork and resume functionality.
//!
//! This module provides test utilities for validating the fork and resume workflow
//! as described in Milestone M12. The tests verify that:
//!
//! 1. A Claude Code session can be forked from a specific snapshot point
//! 2. The forked session contains correct conversation history up to the fork point
//! 3. Events after the fork point are NOT included in the forked session
//! 4. Injected messages appear correctly in the forked session
//! 5. Filesystem state is restored to the snapshot point
//!
//! # Test Architecture
//!
//! Since Claude Code is a third-party tool that may not be available in all test
//! environments, these tests use:
//!
//! - Mock snapshot provider that simulates filesystem snapshots
//! - Real ClaudeCodeSessionWriter for session file generation
//! - Validation of generated session files without requiring Claude Code binary
//!
//! # Test Scenarios
//!
//! ## Phase 1: Initial Session (create fork point)
//! 1. Create a simulated timeline with tool executions
//! 2. LLM tells agent to create test.txt with content "version 1"
//! 3. LLM tells agent to append " - modified" to test.txt
//! 4. Create snapshot at this point (fork point)
//! 5. LLM tells agent to create another.txt (AFTER fork point)
//!
//! ## Phase 2: Fork and Resume
//! 1. Fork from the snapshot created at step 4
//! 2. Inject message: "Print the contents of test.txt"
//! 3. Verify generated session file
//!
//! ## Phase 3: Verification
//! 1. Session contains events up to fork point (steps 2-4)
//! 2. Session does NOT contain "create another.txt" event (happened after fork)
//! 3. Session contains the injected message
//! 4. Filesystem state reflects the fork point

use ah_agents::ClaudeCodeSessionWriter;
use ah_core::{
    AgentType, ObservedEvent, ObservedEventKind, ObservedEventTimeline, SessionFileContent,
    SessionForker, SessionMetadata, ToolResult,
};
use ah_fs_snapshots_traits::{
    FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, SnapshotInfo,
    SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

/// Initialize logging for tests.
pub fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

/// Mock snapshot provider for testing fork/resume workflow.
///
/// This provider simulates filesystem snapshots without requiring actual filesystem
/// snapshotting capabilities. It:
/// - Records all branch operations for verification
/// - Returns configurable workspace paths
/// - Tracks cleanup operations
///
/// # Thread Safety
///
/// This provider uses internal mutexes for thread-safe operation during tests.
#[derive(Debug)]
pub struct MockSnapshotProvider {
    /// Recorded branch_from_snapshot calls: (snapshot_id, mode)
    pub branch_calls: Mutex<Vec<(String, WorkingCopyMode)>>,
    /// Recorded snapshot_now calls: (workspace_token, label)
    pub snapshot_calls: Mutex<Vec<(String, Option<String>)>>,
    /// Recorded cleanup calls: (token)
    pub cleanup_calls: Mutex<Vec<String>>,
    /// The workspace path to return from prepare/branch operations
    pub workspace_path: PathBuf,
    /// Counter for generating unique snapshot IDs
    pub snapshot_counter: Mutex<u64>,
    /// Simulated filesystem state: maps workspace_token -> files (path -> content)
    pub filesystem_states: Mutex<HashMap<String, HashMap<PathBuf, String>>>,
    /// Current snapshot -> filesystem state mapping
    pub snapshot_states: Mutex<HashMap<String, HashMap<PathBuf, String>>>,
}

impl MockSnapshotProvider {
    /// Create a new mock provider with the specified workspace path.
    ///
    /// # Arguments
    ///
    /// * `workspace_path` - The path to return from workspace operations
    pub fn new(workspace_path: PathBuf) -> Self {
        Self {
            branch_calls: Mutex::new(Vec::new()),
            snapshot_calls: Mutex::new(Vec::new()),
            cleanup_calls: Mutex::new(Vec::new()),
            workspace_path,
            snapshot_counter: Mutex::new(0),
            filesystem_states: Mutex::new(HashMap::new()),
            snapshot_states: Mutex::new(HashMap::new()),
        }
    }

    /// Get the recorded branch_from_snapshot calls.
    pub fn get_branch_calls(&self) -> Vec<(String, WorkingCopyMode)> {
        self.branch_calls.lock().unwrap().clone()
    }

    /// Get the recorded snapshot_now calls.
    pub fn get_snapshot_calls(&self) -> Vec<(String, Option<String>)> {
        self.snapshot_calls.lock().unwrap().clone()
    }

    /// Get the recorded cleanup calls.
    pub fn get_cleanup_calls(&self) -> Vec<String> {
        self.cleanup_calls.lock().unwrap().clone()
    }

    /// Simulate a file write operation in the workspace.
    ///
    /// This is used to build up the simulated filesystem state that will
    /// be captured by snapshots.
    ///
    /// # Arguments
    ///
    /// * `workspace_token` - The workspace cleanup token
    /// * `path` - Relative path within the workspace
    /// * `content` - File content
    pub fn simulate_file_write(&self, workspace_token: &str, path: &Path, content: &str) {
        let mut states = self.filesystem_states.lock().unwrap();
        states
            .entry(workspace_token.to_string())
            .or_default()
            .insert(path.to_path_buf(), content.to_string());
    }

    /// Get the simulated file content for a workspace.
    pub fn get_file_content(&self, workspace_token: &str, path: &Path) -> Option<String> {
        let states = self.filesystem_states.lock().unwrap();
        states.get(workspace_token).and_then(|files| files.get(path)).cloned()
    }

    /// Get all files in a workspace.
    pub fn get_workspace_files(&self, workspace_token: &str) -> HashMap<PathBuf, String> {
        let states = self.filesystem_states.lock().unwrap();
        states.get(workspace_token).cloned().unwrap_or_default()
    }

    /// Get the filesystem state captured by a snapshot.
    pub fn get_snapshot_state(&self, snapshot_id: &str) -> HashMap<PathBuf, String> {
        let states = self.snapshot_states.lock().unwrap();
        states.get(snapshot_id).cloned().unwrap_or_default()
    }
}

impl FsSnapshotProvider for MockSnapshotProvider {
    fn kind(&self) -> SnapshotProviderKind {
        SnapshotProviderKind::AgentHarborFs
    }

    fn detect_capabilities(&self, _repo: &Path) -> ProviderCapabilities {
        ProviderCapabilities {
            kind: SnapshotProviderKind::AgentHarborFs,
            score: 100,
            supports_cow_overlay: true,
            notes: vec!["Mock provider for testing".to_string()],
            metadata: HashMap::new(),
        }
    }

    fn prepare_writable_workspace(
        &self,
        _repo: &Path,
        mode: WorkingCopyMode,
    ) -> ah_fs_snapshots_traits::Result<PreparedWorkspace> {
        let mut counter = self.snapshot_counter.lock().unwrap();
        *counter += 1;
        let cleanup_token = format!("mock-workspace-{}", *counter);

        // Initialize empty filesystem state for this workspace
        self.filesystem_states
            .lock()
            .unwrap()
            .insert(cleanup_token.clone(), HashMap::new());

        Ok(PreparedWorkspace {
            exec_path: self.workspace_path.clone(),
            working_copy: mode,
            provider: SnapshotProviderKind::AgentHarborFs,
            cleanup_token,
        })
    }

    fn snapshot_now(
        &self,
        ws: &PreparedWorkspace,
        label: Option<&str>,
    ) -> ah_fs_snapshots_traits::Result<SnapshotRef> {
        // Record the call
        self.snapshot_calls
            .lock()
            .unwrap()
            .push((ws.cleanup_token.clone(), label.map(String::from)));

        // Generate unique snapshot ID
        let mut counter = self.snapshot_counter.lock().unwrap();
        *counter += 1;
        let snapshot_id = format!("mock-snapshot-{}", *counter);

        // Capture current filesystem state into the snapshot
        let current_state = self
            .filesystem_states
            .lock()
            .unwrap()
            .get(&ws.cleanup_token)
            .cloned()
            .unwrap_or_default();

        self.snapshot_states.lock().unwrap().insert(snapshot_id.clone(), current_state);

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
        snap: &SnapshotRef,
        mode: WorkingCopyMode,
    ) -> ah_fs_snapshots_traits::Result<PreparedWorkspace> {
        // Record the call
        self.branch_calls.lock().unwrap().push((snap.id.clone(), mode));

        // Generate unique workspace token
        let mut counter = self.snapshot_counter.lock().unwrap();
        *counter += 1;
        let cleanup_token = format!("mock-branch-{}", *counter);

        // Copy the snapshot's filesystem state to the new workspace
        let snapshot_state =
            self.snapshot_states.lock().unwrap().get(&snap.id).cloned().unwrap_or_default();

        self.filesystem_states
            .lock()
            .unwrap()
            .insert(cleanup_token.clone(), snapshot_state);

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
        // Return snapshots that have been created
        let states = self.snapshot_states.lock().unwrap();
        let snapshots = states
            .keys()
            .map(|id| SnapshotInfo {
                snapshot: SnapshotRef {
                    id: id.clone(),
                    label: None,
                    provider: SnapshotProviderKind::AgentHarborFs,
                    meta: HashMap::new(),
                },
                created_at: 0,
                session_id: None,
            })
            .collect();
        Ok(snapshots)
    }

    fn cleanup(&self, token: &str) -> ah_fs_snapshots_traits::Result<()> {
        self.cleanup_calls.lock().unwrap().push(token.to_string());
        // Remove the filesystem state for this workspace
        self.filesystem_states.lock().unwrap().remove(token);
        Ok(())
    }
}

/// Create a test timeline simulating the fork scenario.
///
/// The timeline contains:
/// 1. Agent message: "I'll create test.txt"
/// 2. Tool execution: Write test.txt with "version 1"
/// 3. Agent message: "Now I'll modify it"
/// 4. Tool execution: Edit test.txt to append " - modified" (FORK POINT)
/// 5. Agent message: "Now I'll create another file"
/// 6. Tool execution: Write another.txt with "another content" (AFTER FORK)
///
/// # Arguments
///
/// * `workspace_path` - The workspace path for the session metadata
///
/// # Returns
///
/// A tuple of (timeline, fork_event_index) where fork_event_index is the
/// index AFTER which to fork (i.e., events 0..fork_event_index are included).
pub fn create_fork_test_timeline(workspace_path: &Path) -> (ObservedEventTimeline, usize) {
    let metadata = SessionMetadata::new(
        "test-fork-session-001".to_string(),
        workspace_path.to_path_buf(),
    )
    .with_git_branch("main")
    .with_model("claude-3-opus-20240229");

    let mut timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

    // Event 0: Agent announces creating test.txt
    timeline.push_event(ObservedEvent::new(
        "event-001".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I'll create test.txt with the initial content.".to_string(),
            is_thinking: false,
        },
        0,
    ));

    // Event 1: Tool execution - Write test.txt
    timeline.push_event(ObservedEvent::new(
        "event-002".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Write".to_string(),
            args: serde_json::json!({
                "file_path": workspace_path.join("test.txt").to_string_lossy(),
                "content": "version 1"
            }),
            result: ToolResult::success(format!(
                "Successfully wrote to {}",
                workspace_path.join("test.txt").display()
            )),
            duration_ms: 10,
        },
        100,
    ));

    // Event 2: Agent announces modifying test.txt
    timeline.push_event(ObservedEvent::new(
        "event-003".to_string(),
        ObservedEventKind::AgentMessage {
            content: "Now I'll append ' - modified' to test.txt.".to_string(),
            is_thinking: false,
        },
        200,
    ));

    // Event 3: Tool execution - Edit test.txt (FORK POINT - include up to here)
    timeline.push_event(ObservedEvent::new(
        "event-004".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Edit".to_string(),
            args: serde_json::json!({
                "file_path": workspace_path.join("test.txt").to_string_lossy(),
                "old_string": "version 1",
                "new_string": "version 1 - modified"
            }),
            result: ToolResult::success(format!(
                "Successfully edited {}",
                workspace_path.join("test.txt").display()
            )),
            duration_ms: 15,
        },
        300,
    ));

    // Event 4: Agent announces creating another.txt (AFTER FORK POINT)
    timeline.push_event(ObservedEvent::new(
        "event-005".to_string(),
        ObservedEventKind::AgentMessage {
            content: "Now I'll create another.txt with additional content.".to_string(),
            is_thinking: false,
        },
        400,
    ));

    // Event 5: Tool execution - Write another.txt (AFTER FORK POINT)
    timeline.push_event(ObservedEvent::new(
        "event-006".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Write".to_string(),
            args: serde_json::json!({
                "file_path": workspace_path.join("another.txt").to_string_lossy(),
                "content": "another content"
            }),
            result: ToolResult::success(format!(
                "Successfully wrote to {}",
                workspace_path.join("another.txt").display()
            )),
            duration_ms: 10,
        },
        500,
    ));

    // Fork after event 3 (the Edit operation), so include events 0-3 (4 events)
    let fork_event_index = 4;

    (timeline, fork_event_index)
}

/// Create a test context with temporary directory and mock provider.
///
/// This sets up the complete test environment for fork/resume tests.
pub struct TestContext {
    /// Temporary directory for the test workspace
    pub temp_dir: TempDir,
    /// Mock snapshot provider
    pub provider: Arc<MockSnapshotProvider>,
    /// Session forker configured with the mock provider
    pub forker: SessionForker,
}

impl TestContext {
    /// Create a new test context.
    pub fn new() -> anyhow::Result<Self> {
        let temp_dir = TempDir::new()?;
        let provider = Arc::new(MockSnapshotProvider::new(temp_dir.path().to_path_buf()));
        let mut forker = SessionForker::new(provider.clone() as Arc<dyn FsSnapshotProvider>);

        // Register the Claude Code session writer
        forker.register_writer(
            AgentType::ClaudeCode,
            Arc::new(ClaudeCodeSessionWriter::new("2.0.15".to_string())),
        );

        Ok(Self {
            temp_dir,
            provider,
            forker,
        })
    }

    /// Get the workspace path.
    pub fn workspace_path(&self) -> &Path {
        self.temp_dir.path()
    }
}

impl Default for TestContext {
    fn default() -> Self {
        Self::new().expect("Failed to create TestContext")
    }
}

/// Parsed Claude Code session entry for verification.
///
/// This is a simplified version of ClaudeSessionEntry used for parsing
/// and verifying generated session files.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedSessionEntry {
    /// Entry type: "user" or "assistant"
    #[serde(rename = "type")]
    pub entry_type: String,
    /// UUID of the parent entry
    pub parent_uuid: Option<String>,
    /// Entry UUID
    pub uuid: String,
    /// Message content
    pub message: ParsedMessage,
    /// Session ID
    pub session_id: String,
}

/// Parsed message content.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct ParsedMessage {
    /// Message role: "user" or "assistant"
    pub role: String,
    /// Content (string or array)
    pub content: serde_json::Value,
}

/// Parse a JSONL session file into entries.
///
/// # Arguments
///
/// * `content` - The session file content
///
/// # Returns
///
/// A vector of parsed session entries.
pub fn parse_session_entries(
    content: &SessionFileContent,
) -> anyhow::Result<Vec<ParsedSessionEntry>> {
    let content_str = content.as_str()?;
    let mut entries = Vec::new();

    for line in content_str.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let entry: ParsedSessionEntry = serde_json::from_str(line)?;
        entries.push(entry);
    }

    Ok(entries)
}

/// Check if a session entry mentions a specific text (for content verification).
pub fn entry_contains_text(entry: &ParsedSessionEntry, text: &str) -> bool {
    match &entry.message.content {
        serde_json::Value::String(s) => s.contains(text),
        serde_json::Value::Array(arr) => arr.iter().any(|block| {
            if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                t.contains(text)
            } else if let Some(name) = block.get("name").and_then(|v| v.as_str()) {
                name.contains(text)
            } else {
                false
            }
        }),
        _ => false,
    }
}

/// Check if a session entry is a tool use with the specified name.
pub fn is_tool_use(entry: &ParsedSessionEntry, tool_name: &str) -> bool {
    if entry.entry_type != "assistant" {
        return false;
    }

    if let serde_json::Value::Array(arr) = &entry.message.content {
        arr.iter().any(|block| {
            block.get("type").and_then(|v| v.as_str()) == Some("tool_use")
                && block.get("name").and_then(|v| v.as_str()) == Some(tool_name)
        })
    } else {
        false
    }
}

/// Check if a session entry is a tool result.
pub fn is_tool_result(entry: &ParsedSessionEntry) -> bool {
    if entry.entry_type != "user" {
        return false;
    }

    if let serde_json::Value::Array(arr) = &entry.message.content {
        arr.iter()
            .any(|block| block.get("type").and_then(|v| v.as_str()) == Some("tool_result"))
    } else {
        false
    }
}

/// Check if any entry in the session mentions a specific tool by name.
pub fn session_has_tool(entries: &[ParsedSessionEntry], tool_name: &str) -> bool {
    entries.iter().any(|e| is_tool_use(e, tool_name))
}

/// Count the number of tool use entries in a session.
pub fn count_tool_uses(entries: &[ParsedSessionEntry]) -> usize {
    entries
        .iter()
        .filter(|e| {
            if e.entry_type != "assistant" {
                return false;
            }
            if let serde_json::Value::Array(arr) = &e.message.content {
                arr.iter()
                    .any(|block| block.get("type").and_then(|v| v.as_str()) == Some("tool_use"))
            } else {
                false
            }
        })
        .count()
}

/// Get the last user message content from a session.
pub fn get_last_user_message(entries: &[ParsedSessionEntry]) -> Option<String> {
    entries
        .iter()
        .rev()
        .find(|e| {
            e.entry_type == "user"
                && e.message.role == "user"
                && matches!(&e.message.content, serde_json::Value::String(_))
        })
        .and_then(|e| match &e.message.content {
            serde_json::Value::String(s) => Some(s.clone()),
            _ => None,
        })
}

/// Get all user messages (excluding tool results) from a session.
pub fn get_user_messages(entries: &[ParsedSessionEntry]) -> Vec<String> {
    entries
        .iter()
        .filter(|e| {
            e.entry_type == "user"
                && e.message.role == "user"
                && matches!(&e.message.content, serde_json::Value::String(_))
        })
        .filter_map(|e| match &e.message.content {
            serde_json::Value::String(s) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

/// Get tool use entries with their names.
pub fn get_tool_uses(entries: &[ParsedSessionEntry]) -> Vec<String> {
    entries
        .iter()
        .filter_map(|e| {
            if e.entry_type != "assistant" {
                return None;
            }
            if let serde_json::Value::Array(arr) = &e.message.content {
                for block in arr {
                    if block.get("type").and_then(|v| v.as_str()) == Some("tool_use") {
                        if let Some(name) = block.get("name").and_then(|v| v.as_str()) {
                            return Some(name.to_string());
                        }
                    }
                }
            }
            None
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test that MockSnapshotProvider is created correctly.
    #[test]
    fn test_mock_provider_creation() {
        let provider = MockSnapshotProvider::new(PathBuf::from("/test/workspace"));
        assert_eq!(provider.kind(), SnapshotProviderKind::AgentHarborFs);
        assert!(provider.get_branch_calls().is_empty());
        assert!(provider.get_snapshot_calls().is_empty());
        assert!(provider.get_cleanup_calls().is_empty());
    }

    /// Test that MockSnapshotProvider records branch operations.
    #[test]
    fn test_mock_provider_branch_recording() {
        let provider = MockSnapshotProvider::new(PathBuf::from("/test/workspace"));

        let snap = SnapshotRef {
            id: "test-snap-123".to_string(),
            label: Some("Test snapshot".to_string()),
            provider: SnapshotProviderKind::AgentHarborFs,
            meta: HashMap::new(),
        };

        let result = provider.branch_from_snapshot(&snap, WorkingCopyMode::CowOverlay);
        assert!(result.is_ok());

        let calls = provider.get_branch_calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "test-snap-123");
        assert_eq!(calls[0].1, WorkingCopyMode::CowOverlay);
    }

    /// Test filesystem state simulation.
    #[test]
    fn test_mock_provider_filesystem_state() {
        let provider = MockSnapshotProvider::new(PathBuf::from("/test/workspace"));

        // Prepare a workspace
        let ws = provider
            .prepare_writable_workspace(Path::new("/repo"), WorkingCopyMode::CowOverlay)
            .expect("Should create workspace");

        // Simulate file writes
        provider.simulate_file_write(&ws.cleanup_token, Path::new("test.txt"), "version 1");
        provider.simulate_file_write(&ws.cleanup_token, Path::new("other.txt"), "other content");

        // Verify files are stored
        assert_eq!(
            provider.get_file_content(&ws.cleanup_token, Path::new("test.txt")),
            Some("version 1".to_string())
        );
        assert_eq!(
            provider.get_file_content(&ws.cleanup_token, Path::new("other.txt")),
            Some("other content".to_string())
        );

        // Take a snapshot
        let snap = provider
            .snapshot_now(&ws, Some("test snapshot"))
            .expect("Should create snapshot");

        // Modify the workspace
        provider.simulate_file_write(&ws.cleanup_token, Path::new("test.txt"), "version 2");
        provider.simulate_file_write(&ws.cleanup_token, Path::new("another.txt"), "new file");

        // Branch from the snapshot
        let branched = provider
            .branch_from_snapshot(&snap, WorkingCopyMode::CowOverlay)
            .expect("Should branch");

        // The branched workspace should have the snapshot's state, not the modified state
        let branched_files = provider.get_workspace_files(&branched.cleanup_token);
        assert_eq!(
            branched_files.get(Path::new("test.txt")),
            Some(&"version 1".to_string()),
            "Branched workspace should have snapshot state"
        );
        assert!(
            !branched_files.contains_key(Path::new("another.txt")),
            "Branched workspace should NOT have files created after snapshot"
        );
    }

    /// Test creating the fork test timeline.
    #[test]
    fn test_create_fork_test_timeline() {
        let workspace = PathBuf::from("/test/workspace");
        let (timeline, fork_index) = create_fork_test_timeline(&workspace);

        assert_eq!(timeline.len(), 6, "Timeline should have 6 events");
        assert_eq!(fork_index, 4, "Fork index should be 4");

        // Verify event types
        assert!(matches!(
            &timeline.events[0].kind,
            ObservedEventKind::AgentMessage { .. }
        ));
        assert!(matches!(
            &timeline.events[1].kind,
            ObservedEventKind::ToolExecution { tool_name, .. } if tool_name == "Write"
        ));
        assert!(matches!(
            &timeline.events[3].kind,
            ObservedEventKind::ToolExecution { tool_name, .. } if tool_name == "Edit"
        ));
        assert!(matches!(
            &timeline.events[5].kind,
            ObservedEventKind::ToolExecution { tool_name, .. } if tool_name == "Write"
        ));
    }

    /// Test TestContext creation.
    #[test]
    fn test_context_creation() {
        let ctx = TestContext::new().expect("Should create test context");
        assert!(ctx.workspace_path().exists());
        assert!(ctx.forker.has_writer(&AgentType::ClaudeCode));
    }
}
