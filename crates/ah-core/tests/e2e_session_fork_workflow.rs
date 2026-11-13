// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end tests for the complete session forking workflow.
//!
//! This test module validates the [`SessionForker`] orchestrator that enables users to
//! branch from any snapshot point and continue in a new direction. The forking workflow
//! involves:
//!
//! 1. **Restoring filesystem state** - Create a writable workspace from a snapshot
//! 2. **Generating trimmed session file** - Produce a session file up to the fork point
//! 3. **Injecting user's new message** - Append the user's continuation prompt
//! 4. **Preparing launch configuration** - Generate the configuration to resume the agent
//!
//! # Test Architecture
//!
//! Since we can't run the full orchestration with real agents, these tests use:
//! - Mock snapshot provider that simulates filesystem snapshots
//! - Mock session writers for validation (with real session format structure)
//! - Structural validation of generated session files and launch configurations
//!
//! # Test Coverage
//!
//! The tests cover:
//! - Fork at different event boundaries (first, middle, last, empty)
//! - Multiple agent types (ClaudeCode, Codex, Goose, OpenCode, MockAgent)
//! - Message injection with special characters and edge cases
//! - Error handling (invalid boundary, missing writer, out of bounds)
//! - Snapshot association with events
//! - Workspace path and launch configuration
//! - CLI argument generation for different agents
//! - Session file checksum verification
//!
//! # References
//!
//! - SessionForker implementation: `crates/ah-core/src/session_forker.rs`
//! - Session writer trait: `crates/ah-core/src/session_writer.rs`
//! - Claude Code fork tests: `tests/e2e-tests/claude-code-fork/`

use ah_core::{
    AgentLaunchConfig, AgentType, ForkError, ObservedEvent, ObservedEventKind,
    ObservedEventTimeline, SessionFileContent, SessionForker, SessionMetadata, ToolResult,
};
use ah_fs_snapshots_traits::{
    FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, SnapshotInfo,
    SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

// ============================================================================
// Mock Infrastructure
// ============================================================================

/// Mock snapshot provider for testing the forking workflow.
///
/// This provider simulates filesystem snapshots without requiring actual filesystem
/// snapshotting capabilities. It:
/// - Records all branch operations for verification
/// - Returns configurable workspace paths
/// - Tracks cleanup operations
/// - Manages simulated filesystem state per workspace
#[derive(Debug)]
struct MockSnapshotProvider {
    /// Recorded branch_from_snapshot calls: (snapshot_id, mode)
    branch_calls: Mutex<Vec<(String, WorkingCopyMode)>>,
    /// Recorded snapshot_now calls: (workspace_token, label)
    snapshot_calls: Mutex<Vec<(String, Option<String>)>>,
    /// Recorded cleanup calls: (token)
    cleanup_calls: Mutex<Vec<String>>,
    /// The workspace path to return from prepare/branch operations
    workspace_path: PathBuf,
    /// Counter for generating unique snapshot/workspace IDs
    counter: Mutex<u64>,
    /// Simulated filesystem state: maps workspace_token -> files (path -> content)
    filesystem_states: Mutex<HashMap<String, HashMap<PathBuf, String>>>,
    /// Current snapshot -> filesystem state mapping
    snapshot_states: Mutex<HashMap<String, HashMap<PathBuf, String>>>,
    /// Whether to simulate errors in branch_from_snapshot
    should_error_on_branch: Mutex<bool>,
}

impl MockSnapshotProvider {
    /// Create a new mock provider with the specified workspace path.
    fn new(workspace_path: PathBuf) -> Self {
        Self {
            branch_calls: Mutex::new(Vec::new()),
            snapshot_calls: Mutex::new(Vec::new()),
            cleanup_calls: Mutex::new(Vec::new()),
            workspace_path,
            counter: Mutex::new(0),
            filesystem_states: Mutex::new(HashMap::new()),
            snapshot_states: Mutex::new(HashMap::new()),
            should_error_on_branch: Mutex::new(false),
        }
    }

    /// Get the recorded branch_from_snapshot calls.
    fn get_branch_calls(&self) -> Vec<(String, WorkingCopyMode)> {
        self.branch_calls.lock().unwrap().clone()
    }

    /// Get the recorded cleanup calls.
    fn get_cleanup_calls(&self) -> Vec<String> {
        self.cleanup_calls.lock().unwrap().clone()
    }

    /// Simulate a file write operation in the workspace.
    fn simulate_file_write(&self, workspace_token: &str, path: &Path, content: &str) {
        let mut states = self.filesystem_states.lock().unwrap();
        states
            .entry(workspace_token.to_string())
            .or_default()
            .insert(path.to_path_buf(), content.to_string());
    }

    /// Get the simulated files in a workspace.
    fn get_workspace_files(&self, workspace_token: &str) -> HashMap<PathBuf, String> {
        let states = self.filesystem_states.lock().unwrap();
        states.get(workspace_token).cloned().unwrap_or_default()
    }

    /// Get the filesystem state captured by a snapshot.
    fn get_snapshot_state(&self, snapshot_id: &str) -> HashMap<PathBuf, String> {
        let states = self.snapshot_states.lock().unwrap();
        states.get(snapshot_id).cloned().unwrap_or_default()
    }

    /// Set whether to simulate an error on branch_from_snapshot.
    fn set_error_on_branch(&self, should_error: bool) {
        *self.should_error_on_branch.lock().unwrap() = should_error;
    }

    /// Register a snapshot state for testing.
    fn register_snapshot_state(&self, snapshot_id: &str, state: HashMap<PathBuf, String>) {
        self.snapshot_states.lock().unwrap().insert(snapshot_id.to_string(), state);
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
            notes: vec!["Mock provider for E2E testing".to_string()],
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
        self.snapshot_calls
            .lock()
            .unwrap()
            .push((ws.cleanup_token.clone(), label.map(String::from)));

        let mut counter = self.counter.lock().unwrap();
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
        // Check if we should simulate an error
        if *self.should_error_on_branch.lock().unwrap() {
            return Err(ah_fs_snapshots_traits::Error::provider(
                "Simulated branch error for testing",
            ));
        }

        // Record the call
        self.branch_calls.lock().unwrap().push((snap.id.clone(), mode));

        // Generate unique workspace token
        let mut counter = self.counter.lock().unwrap();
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
        self.filesystem_states.lock().unwrap().remove(token);
        Ok(())
    }
}

/// The session ID the mock writer reports for an OpenCode session.
const MOCK_OPENCODE_SESSION_ID: &str = "ses_e2efork";

/// The session ID the mock writer reports for a Goose session.
const MOCK_GOOSE_SESSION_ID: &str = "20260101_7";

/// The thread UUID the mock Codex writer reports storing its rollout under.
const MOCK_CODEX_THREAD_ID: &str = "0199f0a0-5555-7222-8333-444455556666";

/// Mock session writer for testing the forking workflow.
///
/// This writer records calls and produces simple session content for verification.
struct MockSessionWriter {
    agent_type: AgentType,
    /// Recorded generate_session_file calls: up_to_event_index
    generate_calls: Mutex<Vec<usize>>,
    /// Recorded inject_message calls: message
    inject_calls: Mutex<Vec<String>>,
    /// Whether to simulate errors
    should_error: bool,
}

impl MockSessionWriter {
    fn new(agent_type: AgentType) -> Self {
        Self {
            agent_type,
            generate_calls: Mutex::new(Vec::new()),
            inject_calls: Mutex::new(Vec::new()),
            should_error: false,
        }
    }

    #[allow(dead_code)]
    fn with_error(mut self) -> Self {
        self.should_error = true;
        self
    }

    fn get_generate_calls(&self) -> Vec<usize> {
        self.generate_calls.lock().unwrap().clone()
    }

    fn get_inject_calls(&self) -> Vec<String> {
        self.inject_calls.lock().unwrap().clone()
    }
}

impl ah_core::AgentSessionWriter for MockSessionWriter {
    fn agent_type(&self) -> AgentType {
        self.agent_type.clone()
    }

    fn generate_session_file(
        &self,
        _timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        _session_metadata: &SessionMetadata,
    ) -> ah_core::Result<SessionFileContent> {
        self.generate_calls.lock().unwrap().push(up_to_event_index);

        if self.should_error {
            Err(ah_core::Error::generic("Mock generate error"))
        } else {
            let content = format!(
                r#"{{"type":"mock_session","events_included":{},"agent":"{:?}"}}"#,
                up_to_event_index, self.agent_type
            );
            let content = SessionFileContent::with_auto_checksum(
                content.into_bytes(),
                "application/x-jsonlines",
            );
            // Like the real opencode, goose and codex writers, report the ID
            // the session is stored under: those agents resume by it.
            Ok(match self.agent_type {
                AgentType::OpenCode => content.with_native_session_id(MOCK_OPENCODE_SESSION_ID),
                AgentType::Goose => content.with_native_session_id(MOCK_GOOSE_SESSION_ID),
                AgentType::Codex => content.with_native_session_id(MOCK_CODEX_THREAD_ID),
                _ => content,
            })
        }
    }

    fn trim_session_file(
        &self,
        _original_path: &Path,
        up_to_event_index: usize,
        _timeline: &ObservedEventTimeline,
    ) -> ah_core::Result<SessionFileContent> {
        let content = format!(r#"{{"type":"trimmed","index":{}}}"#, up_to_event_index);
        Ok(SessionFileContent::with_auto_checksum(
            content.into_bytes(),
            "application/x-jsonlines",
        ))
    }

    fn inject_message(
        &self,
        session_content: &mut SessionFileContent,
        message: &str,
    ) -> ah_core::Result<()> {
        self.inject_calls.lock().unwrap().push(message.to_string());

        if self.should_error {
            Err(ah_core::Error::generic("Mock inject error"))
        } else {
            // Append a mock message entry
            let entry = format!(r#"{{"type":"user","message":"{}"}}"#, message);
            session_content.bytes.push(b'\n');
            session_content.bytes.extend_from_slice(entry.as_bytes());
            session_content.checksum = SessionFileContent::compute_checksum(&session_content.bytes);
            Ok(())
        }
    }

    fn file_extension(&self) -> &'static str {
        "jsonl"
    }

    fn storage_pattern(&self, _project_path: &Path) -> PathBuf {
        PathBuf::from(".mock-agent/sessions")
    }
}

// ============================================================================
// Test Helpers
// ============================================================================

/// Create a test workspace directory using tempfile.
fn create_test_workspace() -> (tempfile::TempDir, PathBuf) {
    let temp_dir = tempfile::TempDir::new().expect("Should create temp directory");
    let path = temp_dir.path().to_path_buf();
    (temp_dir, path)
}

/// Create a test snapshot reference with a given ID.
fn create_test_snapshot(id: &str) -> SnapshotRef {
    SnapshotRef {
        id: id.to_string(),
        label: Some(format!("Test snapshot {}", id)),
        provider: SnapshotProviderKind::AgentHarborFs,
        meta: HashMap::new(),
    }
}

/// Create a test timeline with sample events for forking tests.
///
/// The timeline contains:
/// 0. Agent message: "I'll create test.txt"
/// 1. Tool execution: Write test.txt with "version 1"
/// 2. Agent message: "Now I'll modify it"
/// 3. Tool execution: Edit test.txt (TYPICAL FORK POINT)
/// 4. Agent message: "Now I'll create another file"
/// 5. Tool execution: Write another.txt (AFTER FORK)
fn create_test_timeline(workspace_path: &Path) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(
        "test-fork-session-001".to_string(),
        workspace_path.to_path_buf(),
    )
    .with_git_branch("main")
    .with_model("claude-3-opus-20240229");

    let mut timeline = ObservedEventTimeline::new(AgentType::MockAgent, metadata);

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
            result: ToolResult::success("Successfully wrote to test.txt"),
            duration_ms: 10,
        },
        100,
    ));

    // Event 2: Agent announces modifying test.txt
    timeline.push_event(ObservedEvent::new(
        "event-003".to_string(),
        ObservedEventKind::AgentMessage {
            content: "Now I'll modify test.txt.".to_string(),
            is_thinking: false,
        },
        200,
    ));

    // Event 3: Tool execution - Edit test.txt (TYPICAL FORK POINT)
    timeline.push_event(ObservedEvent::new(
        "event-004".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Edit".to_string(),
            args: serde_json::json!({
                "file_path": workspace_path.join("test.txt").to_string_lossy(),
                "old_string": "version 1",
                "new_string": "version 1 - modified"
            }),
            result: ToolResult::success("Successfully edited test.txt"),
            duration_ms: 15,
        },
        300,
    ));

    // Event 4: Agent announces creating another.txt
    timeline.push_event(ObservedEvent::new(
        "event-005".to_string(),
        ObservedEventKind::AgentMessage {
            content: "Now I'll create another.txt.".to_string(),
            is_thinking: false,
        },
        400,
    ));

    // Event 5: Tool execution - Write another.txt
    timeline.push_event(ObservedEvent::new(
        "event-006".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Write".to_string(),
            args: serde_json::json!({
                "file_path": workspace_path.join("another.txt").to_string_lossy(),
                "content": "another content"
            }),
            result: ToolResult::success("Successfully wrote to another.txt"),
            duration_ms: 10,
        },
        500,
    ));

    timeline
}

/// Create a SessionForker with a mock provider and registered writer.
fn create_test_forker(
    workspace_path: PathBuf,
    agent_type: AgentType,
) -> (
    SessionForker,
    Arc<MockSnapshotProvider>,
    Arc<MockSessionWriter>,
) {
    let provider = Arc::new(MockSnapshotProvider::new(workspace_path));
    let writer = Arc::new(MockSessionWriter::new(agent_type.clone()));

    let mut forker = SessionForker::new(provider.clone() as Arc<dyn FsSnapshotProvider>);
    forker.register_writer(
        agent_type,
        writer.clone() as Arc<dyn ah_core::AgentSessionWriter>,
    );

    (forker, provider, writer)
}

// ============================================================================
// E2E Tests for Session Fork Workflow
// ============================================================================

/// Test 1: Full workflow - fork at middle boundary.
///
/// Verifies the complete forking workflow:
/// 1. Create timeline with multiple events
/// 2. Fork at event 4 (after Edit, before second Write)
/// 3. Verify trimmed session contains events 0-3 only
/// 4. Verify the injected message is the launch prompt, not a turn in the file
/// 5. Verify launch config is correct
#[tokio::test]
async fn e2e_session_fork_workflow_middle_boundary() {
    let (_temp_dir, workspace_path) = create_test_workspace();
    let (forker, provider, writer) =
        create_test_forker(workspace_path.clone(), AgentType::MockAgent);

    let timeline = create_test_timeline(&workspace_path);
    let snapshot = create_test_snapshot("fork-middle-snap");

    // Register the snapshot state
    provider.register_snapshot_state(&snapshot.id, HashMap::new());

    // Fork at event 4 (include events 0-3)
    let injected_message = "Please continue with a different approach.";
    let forked = forker
        .fork_session(
            &snapshot,
            &timeline,
            4,
            injected_message,
            AgentType::MockAgent,
        )
        .await
        .expect("Fork should succeed");

    // Verify fork event index
    assert_eq!(forked.fork_event_index, 4, "Fork index should be 4");

    // Verify generate was called with correct index
    let generate_calls = writer.get_generate_calls();
    assert_eq!(generate_calls.len(), 1, "Should call generate once");
    assert_eq!(generate_calls[0], 4, "Should generate with 4 events");

    // The resumed agent is launched with the injected message as its prompt,
    // so the message is not also a turn in the session file.
    let inject_calls = writer.get_inject_calls();
    assert!(
        inject_calls.is_empty(),
        "the pending turn is not injected: {inject_calls:?}"
    );
    let content_str = forked.session_content.as_str().expect("Content should be valid UTF-8");
    assert!(
        !content_str.contains(injected_message),
        "the session file must not carry the pending turn"
    );
    assert_eq!(
        forked.launch_config.launch_prompt().as_deref(),
        Some(injected_message),
        "the injected message is the launch prompt"
    );

    // Verify launch config
    assert!(forked.launch_config.resume_mode, "Should be in resume mode");
    assert_eq!(
        forked.launch_config.agent_type,
        AgentType::MockAgent,
        "Agent type should match"
    );
    assert_eq!(
        forked.launch_config.workspace_path, workspace_path,
        "Workspace path should match"
    );

    // Verify branch_from_snapshot was called
    let branch_calls = provider.get_branch_calls();
    assert_eq!(branch_calls.len(), 1, "Should call branch once");
    assert_eq!(
        branch_calls[0].0, snapshot.id,
        "Should branch from correct snapshot"
    );
    assert_eq!(
        branch_calls[0].1,
        WorkingCopyMode::CowOverlay,
        "Should use CowOverlay mode"
    );
}

/// Test 2: Fork at first event boundary (index 0).
///
/// Verifies forking at the very beginning produces an empty session, resumed
/// with the injected message as its launch prompt.
#[tokio::test]
async fn e2e_session_fork_workflow_first_boundary() {
    let (_temp_dir, workspace_path) = create_test_workspace();
    let (forker, provider, writer) =
        create_test_forker(workspace_path.clone(), AgentType::MockAgent);

    let timeline = create_test_timeline(&workspace_path);
    let snapshot = create_test_snapshot("fork-first-snap");
    provider.register_snapshot_state(&snapshot.id, HashMap::new());

    // Fork at event 0 (no events included, fresh start)
    let forked = forker
        .fork_session(
            &snapshot,
            &timeline,
            0,
            "Start fresh.",
            AgentType::MockAgent,
        )
        .await
        .expect("Fork at 0 should succeed");

    assert_eq!(forked.fork_event_index, 0, "Fork index should be 0");

    let generate_calls = writer.get_generate_calls();
    assert_eq!(generate_calls[0], 0, "Should generate with 0 events");

    // The injected message is the launch prompt, not a turn in the file.
    let content_str = forked.session_content.as_str().unwrap();
    assert!(
        !content_str.contains("Start fresh."),
        "the session file must not carry the pending turn"
    );
    assert_eq!(
        forked.launch_config.launch_prompt().as_deref(),
        Some("Start fresh.")
    );
    // An empty session cannot be resumed (`claude --resume` of an empty
    // transcript finds no conversation), so the agent is launched fresh with
    // the turn as its prompt.
    assert!(
        !forked.launch_config.resume_mode,
        "a fork with no history is launched fresh"
    );
}

/// Test 3: Fork at last event boundary (all events included).
///
/// Verifies forking at the end includes all events in the session.
#[tokio::test]
async fn e2e_session_fork_workflow_last_boundary() {
    let (_temp_dir, workspace_path) = create_test_workspace();
    let (forker, provider, writer) =
        create_test_forker(workspace_path.clone(), AgentType::MockAgent);

    let timeline = create_test_timeline(&workspace_path);
    let snapshot = create_test_snapshot("fork-last-snap");
    provider.register_snapshot_state(&snapshot.id, HashMap::new());

    // Fork at event 6 (all 6 events included)
    let forked = forker
        .fork_session(
            &snapshot,
            &timeline,
            6,
            "Continue after everything.",
            AgentType::MockAgent,
        )
        .await
        .expect("Fork at end should succeed");

    assert_eq!(forked.fork_event_index, 6, "Fork index should be 6");

    let generate_calls = writer.get_generate_calls();
    assert_eq!(generate_calls[0], 6, "Should generate with all 6 events");
}

/// Test 4: Fork with ClaudeCode agent type.
///
/// Verifies session path and CLI args are correct for Claude Code.
#[tokio::test]
async fn e2e_session_fork_workflow_claude_code_agent() {
    let (_temp_dir, workspace_path) = create_test_workspace();
    let provider = Arc::new(MockSnapshotProvider::new(workspace_path.clone()));
    let writer = Arc::new(MockSessionWriter::new(AgentType::ClaudeCode));

    let mut forker = SessionForker::new(provider.clone() as Arc<dyn FsSnapshotProvider>);
    forker.register_writer(
        AgentType::ClaudeCode,
        writer as Arc<dyn ah_core::AgentSessionWriter>,
    );

    let timeline = create_test_timeline(&workspace_path);
    let snapshot = create_test_snapshot("claude-fork-snap");
    provider.register_snapshot_state(&snapshot.id, HashMap::new());

    let forked = forker
        .fork_session(
            &snapshot,
            &timeline,
            2,
            "Claude continuation",
            AgentType::ClaudeCode,
        )
        .await
        .expect("Claude fork should succeed");

    // Verify Claude Code specific paths
    let session_path_str = forked.session_file_path.to_string_lossy();
    assert!(
        session_path_str.contains(".claude"),
        "Claude session path should be under .claude: {}",
        session_path_str
    );
    assert!(
        session_path_str.ends_with(".jsonl"),
        "Claude session should have .jsonl extension"
    );

    // Verify CLI args for Claude Code
    let cli_args = forked.launch_config.to_cli_args().unwrap();
    assert!(
        cli_args.contains(&"--resume".to_string()),
        "Should have --resume flag"
    );
    assert!(
        cli_args.contains(&"--cwd".to_string()),
        "Should have --cwd flag"
    );
}

/// Test 5: Fork with Codex agent type.
///
/// Verifies session path and CLI args are correct for Codex.
#[tokio::test]
async fn e2e_session_fork_workflow_codex_agent() {
    let (_temp_dir, workspace_path) = create_test_workspace();
    let provider = Arc::new(MockSnapshotProvider::new(workspace_path.clone()));
    let writer = Arc::new(MockSessionWriter::new(AgentType::Codex));

    let mut forker = SessionForker::new(provider.clone() as Arc<dyn FsSnapshotProvider>);
    forker.register_writer(
        AgentType::Codex,
        writer as Arc<dyn ah_core::AgentSessionWriter>,
    );

    let timeline = create_test_timeline(&workspace_path);
    let snapshot = create_test_snapshot("codex-fork-snap");
    provider.register_snapshot_state(&snapshot.id, HashMap::new());

    let forked = forker
        .fork_session(
            &snapshot,
            &timeline,
            2,
            "Codex continuation",
            AgentType::Codex,
        )
        .await
        .expect("Codex fork should succeed");

    // The rollout is where `codex resume <uuid>` finds it: under the fork's
    // CODEX_HOME, named after the thread ID the writer stored.
    let codex_home = forked.workspace.exec_path.join(".codex");
    assert_eq!(
        forked.session_file_path,
        codex_home.join(ah_core::agent_paths::codex_rollout_relative_path(
            MOCK_CODEX_THREAD_ID,
            timeline.session.started_at,
        ))
    );

    // Codex resumes with the `resume <uuid>` subcommand, not a path flag.
    let cli_args = forked.launch_config.to_cli_args().unwrap();
    assert_eq!(cli_args[..2], ["resume", MOCK_CODEX_THREAD_ID]);
    assert!(
        !cli_args.iter().any(|arg| arg == "--session"),
        "codex has no --session: {cli_args:?}"
    );
}

/// Test 6: Fork with Goose agent type.
///
/// Verifies session path and CLI args are correct for Goose.
#[tokio::test]
async fn e2e_session_fork_workflow_goose_agent() {
    let (_temp_dir, workspace_path) = create_test_workspace();
    let provider = Arc::new(MockSnapshotProvider::new(workspace_path.clone()));
    let writer = Arc::new(MockSessionWriter::new(AgentType::Goose));

    let mut forker = SessionForker::new(provider.clone() as Arc<dyn FsSnapshotProvider>);
    forker.register_writer(
        AgentType::Goose,
        writer as Arc<dyn ah_core::AgentSessionWriter>,
    );

    let timeline = create_test_timeline(&workspace_path);
    let snapshot = create_test_snapshot("goose-fork-snap");
    provider.register_snapshot_state(&snapshot.id, HashMap::new());

    let forked = forker
        .fork_session(
            &snapshot,
            &timeline,
            2,
            "Goose continuation",
            AgentType::Goose,
        )
        .await
        .expect("Goose fork should succeed");

    // Verify Goose specific paths
    let session_path_str = forked.session_file_path.to_string_lossy();
    assert!(
        session_path_str.contains("goose"),
        "Goose session path should contain 'goose': {}",
        session_path_str
    );

    // Verify CLI args for Goose: `--resume --session-id <id>` with the ID
    // the writer stored, never `--session` or the store's path.
    let cli_args = forked.launch_config.to_cli_args().unwrap();
    assert_eq!(
        cli_args.get(..3),
        Some(
            &[
                "--resume".to_string(),
                "--session-id".to_string(),
                MOCK_GOOSE_SESSION_ID.to_string()
            ][..]
        ),
        "Goose resumes by session ID: {cli_args:?}"
    );
    assert!(
        !cli_args.contains(&"--session".to_string()),
        "Goose has no --session flag: {cli_args:?}"
    );
}

/// Test 7: Fork with OpenCode agent type.
///
/// Verifies session path and CLI args are correct for OpenCode.
#[tokio::test]
async fn e2e_session_fork_workflow_opencode_agent() {
    let (_temp_dir, workspace_path) = create_test_workspace();
    let provider = Arc::new(MockSnapshotProvider::new(workspace_path.clone()));
    let writer = Arc::new(MockSessionWriter::new(AgentType::OpenCode));

    let mut forker = SessionForker::new(provider.clone() as Arc<dyn FsSnapshotProvider>);
    forker.register_writer(
        AgentType::OpenCode,
        writer as Arc<dyn ah_core::AgentSessionWriter>,
    );

    let timeline = create_test_timeline(&workspace_path);
    let snapshot = create_test_snapshot("opencode-fork-snap");
    provider.register_snapshot_state(&snapshot.id, HashMap::new());

    let forked = forker
        .fork_session(
            &snapshot,
            &timeline,
            2,
            "OpenCode continuation",
            AgentType::OpenCode,
        )
        .await
        .expect("OpenCode fork should succeed");

    // Verify OpenCode specific paths. Current OpenCode releases persist all
    // sessions in the SQLite database at this exact XDG-relative location.
    let expected_suffix = Path::new(".local").join("share").join("opencode").join("opencode.db");
    assert!(
        forked.session_file_path.ends_with(&expected_suffix),
        "OpenCode session should use the native opencode.db path: {}",
        forked.session_file_path.display()
    );
    assert_eq!(
        forked.session_file_path.extension().and_then(|extension| extension.to_str()),
        Some("db"),
        "OpenCode session should use the SQLite .db extension"
    );

    // Verify CLI args for OpenCode
    // opencode continues a session by ID (`--session <id>`), never by
    // `--resume` or a path.
    let cli_args = forked.launch_config.to_cli_args().unwrap();
    let session_pos = cli_args
        .iter()
        .position(|arg| arg == "--session")
        .unwrap_or_else(|| panic!("OpenCode should have --session flag: {cli_args:?}"));
    assert_eq!(
        cli_args.get(session_pos + 1).map(String::as_str),
        Some(MOCK_OPENCODE_SESSION_ID)
    );
    assert!(
        !cli_args.contains(&"--resume".to_string()),
        "OpenCode has no --resume flag: {cli_args:?}"
    );
}

/// Test 8: Error handling - missing session writer.
///
/// Verifies proper error when agent type has no registered writer.
#[tokio::test]
async fn e2e_session_fork_workflow_error_missing_writer() {
    let (_temp_dir, workspace_path) = create_test_workspace();
    let provider = Arc::new(MockSnapshotProvider::new(workspace_path.clone()));

    // Create forker WITHOUT registering any writers
    let forker = SessionForker::new(provider.clone() as Arc<dyn FsSnapshotProvider>);

    let timeline = create_test_timeline(&workspace_path);
    let snapshot = create_test_snapshot("no-writer-snap");
    provider.register_snapshot_state(&snapshot.id, HashMap::new());

    let result = forker
        .fork_session(
            &snapshot,
            &timeline,
            2,
            "This should fail",
            AgentType::ClaudeCode,
        )
        .await;

    assert!(result.is_err(), "Should fail without registered writer");

    match result.unwrap_err() {
        ForkError::UnsupportedAgent(agent_type) => {
            assert_eq!(agent_type, AgentType::ClaudeCode);
        }
        other => panic!("Expected UnsupportedAgent error, got: {:?}", other),
    }
}

/// Test 9: Error handling - event index out of bounds.
///
/// Verifies proper error when fork index exceeds timeline length.
#[tokio::test]
async fn e2e_session_fork_workflow_error_index_out_of_bounds() {
    let (_temp_dir, workspace_path) = create_test_workspace();
    let (forker, provider, _writer) =
        create_test_forker(workspace_path.clone(), AgentType::MockAgent);

    let timeline = create_test_timeline(&workspace_path);
    let snapshot = create_test_snapshot("oob-snap");
    provider.register_snapshot_state(&snapshot.id, HashMap::new());

    // Timeline has 6 events, try to fork at 100
    let result = forker
        .fork_session(
            &snapshot,
            &timeline,
            100,
            "This should fail",
            AgentType::MockAgent,
        )
        .await;

    assert!(result.is_err(), "Should fail with out of bounds index");

    match result.unwrap_err() {
        ForkError::EventIndexOutOfBounds { requested, max } => {
            assert_eq!(requested, 100, "Should report requested index");
            assert_eq!(max, 6, "Should report max index (timeline length)");
        }
        other => panic!("Expected EventIndexOutOfBounds error, got: {:?}", other),
    }
}

/// Test 10: Error handling - snapshot provider error.
///
/// Verifies proper error propagation when snapshot provider fails.
#[tokio::test]
async fn e2e_session_fork_workflow_error_snapshot_provider() {
    let (_temp_dir, workspace_path) = create_test_workspace();
    let (forker, provider, _writer) =
        create_test_forker(workspace_path.clone(), AgentType::MockAgent);

    let timeline = create_test_timeline(&workspace_path);
    let snapshot = create_test_snapshot("error-snap");
    provider.register_snapshot_state(&snapshot.id, HashMap::new());

    // Enable error simulation
    provider.set_error_on_branch(true);

    let result = forker
        .fork_session(
            &snapshot,
            &timeline,
            2,
            "This should fail",
            AgentType::MockAgent,
        )
        .await;

    assert!(result.is_err(), "Should fail when provider errors");

    match result.unwrap_err() {
        ForkError::Snapshot(_) => {
            // Expected
        }
        other => panic!("Expected Snapshot error, got: {:?}", other),
    }
}

/// Test 11: Message injection with special characters.
///
/// Verifies message injection handles special characters correctly. The
/// message is an earlier queued turn, which is injected into the session file
/// (the last queued turn is the launch prompt), and both survive verbatim.
#[tokio::test]
async fn e2e_session_fork_workflow_special_characters_in_message() {
    let (_temp_dir, workspace_path) = create_test_workspace();
    let (forker, provider, _writer) =
        create_test_forker(workspace_path.clone(), AgentType::MockAgent);

    let timeline = create_test_timeline(&workspace_path);
    let snapshot = create_test_snapshot("special-chars-snap");
    provider.register_snapshot_state(&snapshot.id, HashMap::new());

    // Message with various special characters
    let special_message = "Please fix the \"bug\" in file.rs:\n\t- Line 42: 'foo' != \"bar\"\n\t- Use `cargo test` to verify";

    let forked = forker
        .fork_session_with_messages(
            &snapshot,
            &timeline,
            2,
            &[special_message.to_string(), special_message.to_string()],
            AgentType::MockAgent,
        )
        .await
        .expect("Fork with special chars should succeed");

    // Verify the message was injected (may be escaped in JSON)
    let content_str = forked.session_content.as_str().unwrap();
    assert!(
        content_str.contains("bug") && content_str.contains("cargo test"),
        "Content should contain the message (possibly escaped)"
    );
    assert_eq!(
        forked.launch_config.launch_prompt().as_deref(),
        Some(special_message),
        "the launch prompt carries the message verbatim"
    );
}

/// Test 12: Message injection with empty string.
///
/// Verifies an empty message is neither injected nor used as a launch prompt.
#[tokio::test]
async fn e2e_session_fork_workflow_empty_message() {
    let (_temp_dir, workspace_path) = create_test_workspace();
    let (forker, provider, writer) =
        create_test_forker(workspace_path.clone(), AgentType::MockAgent);

    let timeline = create_test_timeline(&workspace_path);
    let snapshot = create_test_snapshot("empty-msg-snap");
    provider.register_snapshot_state(&snapshot.id, HashMap::new());

    let forked = forker
        .fork_session(&snapshot, &timeline, 2, "", AgentType::MockAgent)
        .await
        .expect("Fork with empty message should succeed");

    // The message is the pending turn, so nothing is injected, and an empty
    // turn launches the resumed agent without a prompt.
    let inject_calls = writer.get_inject_calls();
    assert!(inject_calls.is_empty(), "{inject_calls:?}");
    assert_eq!(forked.launch_config.launch_prompt(), None);

    // Session content should still be valid
    assert!(forked.session_content.verify_checksum());
}

/// Test 13: Workspace path configuration in forked session.
///
/// Verifies workspace paths are correctly configured in ForkedSession.
#[tokio::test]
async fn e2e_session_fork_workflow_workspace_path_configuration() {
    let (_temp_dir, workspace_path) = create_test_workspace();
    let (forker, provider, _writer) =
        create_test_forker(workspace_path.clone(), AgentType::MockAgent);

    let timeline = create_test_timeline(&workspace_path);
    let snapshot = create_test_snapshot("workspace-path-snap");
    provider.register_snapshot_state(&snapshot.id, HashMap::new());

    let forked = forker
        .fork_session(&snapshot, &timeline, 2, "Test", AgentType::MockAgent)
        .await
        .expect("Fork should succeed");

    // Verify workspace.exec_path matches expected path
    assert_eq!(
        forked.workspace.exec_path, workspace_path,
        "Workspace exec_path should match"
    );

    // Verify launch_config.workspace_path matches workspace.exec_path
    assert_eq!(
        forked.launch_config.workspace_path, forked.workspace.exec_path,
        "Launch config workspace should match workspace exec_path"
    );

    // Verify session file is under the workspace
    assert!(
        forked.session_file_path.starts_with(&forked.workspace.exec_path),
        "Session file should be under workspace: {} not under {}",
        forked.session_file_path.display(),
        forked.workspace.exec_path.display()
    );
}

/// Test 14: Cleanup token accessibility.
///
/// Verifies cleanup token is accessible and can be used for cleanup.
#[tokio::test]
async fn e2e_session_fork_workflow_cleanup_token() {
    let (_temp_dir, workspace_path) = create_test_workspace();
    let (forker, provider, _writer) =
        create_test_forker(workspace_path.clone(), AgentType::MockAgent);

    let timeline = create_test_timeline(&workspace_path);
    let snapshot = create_test_snapshot("cleanup-snap");
    provider.register_snapshot_state(&snapshot.id, HashMap::new());

    let forked = forker
        .fork_session(&snapshot, &timeline, 2, "Test", AgentType::MockAgent)
        .await
        .expect("Fork should succeed");

    // Get cleanup token
    let cleanup_token = forked.cleanup_token();
    assert!(
        !cleanup_token.is_empty(),
        "Cleanup token should not be empty"
    );
    assert_eq!(
        cleanup_token, forked.workspace.cleanup_token,
        "Cleanup token should match workspace token"
    );

    // Perform cleanup
    provider.cleanup(cleanup_token).expect("Cleanup should succeed");

    // Verify cleanup was recorded
    let cleanup_calls = provider.get_cleanup_calls();
    assert!(
        cleanup_calls.contains(&cleanup_token.to_string()),
        "Cleanup should be recorded"
    );
}

/// Test 15: Session file checksum verification.
///
/// Verifies generated session content has valid checksum.
#[tokio::test]
async fn e2e_session_fork_workflow_checksum_verification() {
    let (_temp_dir, workspace_path) = create_test_workspace();
    let (forker, provider, _writer) =
        create_test_forker(workspace_path.clone(), AgentType::MockAgent);

    let timeline = create_test_timeline(&workspace_path);
    let snapshot = create_test_snapshot("checksum-snap");
    provider.register_snapshot_state(&snapshot.id, HashMap::new());

    let forked = forker
        .fork_session(
            &snapshot,
            &timeline,
            4,
            "Verify checksum",
            AgentType::MockAgent,
        )
        .await
        .expect("Fork should succeed");

    // Verify checksum is valid
    assert!(
        forked.session_content.verify_checksum(),
        "Session content checksum should be valid"
    );

    // Verify checksum changes if content is modified
    let original_checksum = forked.session_content.checksum.clone();
    let mut modified_content = forked.session_content.clone();
    modified_content.bytes.push(b'X');

    assert!(
        !modified_content.verify_checksum(),
        "Modified content should fail checksum"
    );

    // Verify original is still valid
    assert_eq!(
        forked.session_content.checksum, original_checksum,
        "Original checksum should not have changed"
    );
}

/// Test 16: Launch config CLI args with extra arguments.
///
/// Verifies extra CLI arguments are correctly included.
#[tokio::test]
async fn e2e_session_fork_workflow_extra_cli_args() {
    let (_temp_dir, workspace_path) = create_test_workspace();
    let (forker, provider, _writer) =
        create_test_forker(workspace_path.clone(), AgentType::MockAgent);

    let timeline = create_test_timeline(&workspace_path);
    let snapshot = create_test_snapshot("extra-args-snap");
    provider.register_snapshot_state(&snapshot.id, HashMap::new());

    let forked = forker
        .fork_session(&snapshot, &timeline, 2, "Test", AgentType::MockAgent)
        .await
        .expect("Fork should succeed");

    // Add extra arguments
    let launch_config_with_extras =
        forked
            .launch_config
            .clone()
            .with_extra_args(vec!["--model", "claude-sonnet", "--verbose"]);

    let cli_args = launch_config_with_extras.to_cli_args().unwrap();

    assert!(
        cli_args.contains(&"--model".to_string()),
        "Should have --model"
    );
    assert!(
        cli_args.contains(&"claude-sonnet".to_string()),
        "Should have claude-sonnet"
    );
    assert!(
        cli_args.contains(&"--verbose".to_string()),
        "Should have --verbose"
    );
}

/// Test 17: Writer registration and lookup.
///
/// Verifies session writer registration and retrieval works correctly.
#[tokio::test]
async fn e2e_session_fork_workflow_writer_registration() {
    let (_temp_dir, workspace_path) = create_test_workspace();
    let provider = Arc::new(MockSnapshotProvider::new(workspace_path));
    let mut forker = SessionForker::new(provider as Arc<dyn FsSnapshotProvider>);

    // Initially no writers
    assert!(!forker.has_writer(&AgentType::ClaudeCode));
    assert!(!forker.has_writer(&AgentType::Codex));
    assert!(!forker.has_writer(&AgentType::MockAgent));

    // Register writers
    let claude_writer = Arc::new(MockSessionWriter::new(AgentType::ClaudeCode));
    let codex_writer = Arc::new(MockSessionWriter::new(AgentType::Codex));

    forker.register_writer(
        AgentType::ClaudeCode,
        claude_writer as Arc<dyn ah_core::AgentSessionWriter>,
    );
    forker.register_writer(
        AgentType::Codex,
        codex_writer as Arc<dyn ah_core::AgentSessionWriter>,
    );

    // Verify registration
    assert!(forker.has_writer(&AgentType::ClaudeCode));
    assert!(forker.has_writer(&AgentType::Codex));
    assert!(!forker.has_writer(&AgentType::MockAgent));

    // Verify retrieval
    let retrieved_claude = forker.get_writer(&AgentType::ClaudeCode);
    assert!(retrieved_claude.is_some());
    assert_eq!(
        retrieved_claude.unwrap().agent_type(),
        AgentType::ClaudeCode
    );

    // Verify registered_agent_types
    let types: Vec<_> = forker.registered_agent_types().collect();
    assert_eq!(types.len(), 2);
    assert!(types.contains(&&AgentType::ClaudeCode));
    assert!(types.contains(&&AgentType::Codex));
}

/// Test 18: Snapshot filesystem state restoration.
///
/// Verifies that branching from a snapshot correctly restores filesystem state.
#[tokio::test]
async fn e2e_session_fork_workflow_filesystem_state_restoration() {
    let (_temp_dir, workspace_path) = create_test_workspace();
    let provider = Arc::new(MockSnapshotProvider::new(workspace_path.clone()));
    let writer = Arc::new(MockSessionWriter::new(AgentType::MockAgent));

    let mut forker = SessionForker::new(provider.clone() as Arc<dyn FsSnapshotProvider>);
    forker.register_writer(
        AgentType::MockAgent,
        writer as Arc<dyn ah_core::AgentSessionWriter>,
    );

    // Create initial workspace and add files
    let initial_ws = provider
        .prepare_writable_workspace(Path::new("/repo"), WorkingCopyMode::CowOverlay)
        .expect("Should prepare workspace");

    provider.simulate_file_write(
        &initial_ws.cleanup_token,
        Path::new("test.txt"),
        "version 1",
    );
    provider.simulate_file_write(
        &initial_ws.cleanup_token,
        Path::new("test.txt"),
        "version 1 - modified",
    );

    // Take snapshot at this point
    let snapshot = provider
        .snapshot_now(&initial_ws, Some("Fork point"))
        .expect("Should create snapshot");

    // Verify snapshot captured the state
    let snapshot_state = provider.get_snapshot_state(&snapshot.id);
    assert_eq!(
        snapshot_state.get(Path::new("test.txt")),
        Some(&"version 1 - modified".to_string()),
        "Snapshot should have modified content"
    );

    // Add more files after snapshot (these should NOT be in branched workspace)
    provider.simulate_file_write(
        &initial_ws.cleanup_token,
        Path::new("another.txt"),
        "post-snapshot content",
    );

    // Fork from snapshot
    let timeline = create_test_timeline(&workspace_path);
    let forked = forker
        .fork_session(
            &snapshot,
            &timeline,
            2,
            "Test filesystem state",
            AgentType::MockAgent,
        )
        .await
        .expect("Fork should succeed");

    // Verify the branched workspace has snapshot state
    let branched_files = provider.get_workspace_files(&forked.workspace.cleanup_token);

    assert_eq!(
        branched_files.get(Path::new("test.txt")),
        Some(&"version 1 - modified".to_string()),
        "Branched workspace should have snapshot state"
    );

    assert!(
        !branched_files.contains_key(Path::new("another.txt")),
        "Branched workspace should NOT have post-snapshot files"
    );
}

/// Test 19: Fork error display messages are informative.
///
/// Verifies ForkError variants produce helpful error messages.
#[test]
fn e2e_session_fork_workflow_error_messages() {
    // UnsupportedAgent error
    let err = ForkError::UnsupportedAgent(AgentType::ClaudeCode);
    let msg = err.to_string();
    assert!(msg.contains("Unsupported"), "Should indicate unsupported");
    assert!(msg.contains("ClaudeCode"), "Should include agent type");

    // EventIndexOutOfBounds error
    let err = ForkError::EventIndexOutOfBounds {
        requested: 100,
        max: 6,
    };
    let msg = err.to_string();
    assert!(msg.contains("100"), "Should include requested index");
    assert!(msg.contains("6"), "Should include max index");
    assert!(
        msg.contains("out of bounds"),
        "Should indicate out of bounds"
    );

    // EmptyTimeline error
    let err = ForkError::EmptyTimeline;
    let msg = err.to_string();
    assert!(msg.contains("empty"), "Should indicate empty timeline");

    // SessionPathComputation error
    let err = ForkError::SessionPathComputation("path error details".to_string());
    let msg = err.to_string();
    assert!(msg.contains("path error details"), "Should include details");
}

/// Test 20: AgentLaunchConfig creation and builder pattern.
///
/// Verifies AgentLaunchConfig can be created and modified correctly.
#[test]
fn e2e_session_fork_workflow_launch_config_builder() {
    // Create basic config
    let config = AgentLaunchConfig::new_for_fork(
        AgentType::ClaudeCode,
        PathBuf::from("/workspace"),
        PathBuf::from("/workspace/.claude/session.jsonl"),
    );

    assert_eq!(config.agent_type, AgentType::ClaudeCode);
    assert!(config.resume_mode);
    assert!(config.extra_args.is_empty());
    assert_eq!(config.workspace_path, PathBuf::from("/workspace"));
    assert_eq!(
        config.session_file_path,
        Some(PathBuf::from("/workspace/.claude/session.jsonl"))
    );

    // Add extra args using builder pattern
    let config_with_args = config.with_extra_args(vec!["--model", "claude-opus", "--verbose"]);

    assert_eq!(config_with_args.extra_args.len(), 3);
    assert!(config_with_args.extra_args.contains(&"--model".to_string()));
    assert!(config_with_args.extra_args.contains(&"claude-opus".to_string()));
    assert!(config_with_args.extra_args.contains(&"--verbose".to_string()));

    // Verify original config wasn't modified (builder consumed it)
    // This is tested implicitly by the fact that config_with_args has the args
}

/// Test 21: CLI args generation for all agent types.
///
/// Verifies correct CLI argument generation for each supported agent type.
#[test]
fn e2e_session_fork_workflow_cli_args_all_agents() {
    let test_cases = vec![
        (AgentType::ClaudeCode, "--resume", false),
        // Codex resumes with the `resume <uuid>` subcommand.
        (AgentType::Codex, "resume", false),
        (AgentType::Goose, "--resume", false),
        (AgentType::OpenCode, "--session", false),
        (AgentType::MockAgent, "--resume", false),
    ];

    for (agent_type, expected_flag, _) in test_cases {
        let mut config = AgentLaunchConfig::new_for_fork(
            agent_type.clone(),
            PathBuf::from("/workspace"),
            PathBuf::from("/workspace/session.jsonl"),
        );
        if agent_type == AgentType::OpenCode {
            // opencode resumes by session ID only.
            config = config.with_resume_identifier("ses_e2eargs");
        }
        if agent_type == AgentType::Codex {
            config = config.with_resume_identifier(MOCK_CODEX_THREAD_ID);
        }
        if agent_type == AgentType::ClaudeCode {
            // Claude Code resumes by its session UUID.
            config = config.with_resume_identifier("0199a1b2-3c4d-7e5f-8a9b-0c1d2e3f4a5b");
        }
        if agent_type == AgentType::Goose {
            config = config.with_resume_identifier("20260101_1");
        }

        let args = config.to_cli_args().unwrap();
        if agent_type == AgentType::Codex {
            assert_eq!(args[..2], ["resume", MOCK_CODEX_THREAD_ID]);
        }

        assert!(
            args.contains(&expected_flag.to_string()),
            "{:?} should have {} flag, got {:?}",
            agent_type,
            expected_flag,
            args
        );

        assert!(
            args.contains(&"--cwd".to_string()),
            "{:?} should have --cwd flag",
            agent_type
        );
    }

    // An agent the recovery capability registry does not know has no resume
    // spelling at all: it fails closed instead of getting a generic
    // `--resume`.
    let unknown = AgentLaunchConfig::new_for_fork(
        AgentType::Unknown("custom-agent".to_string()),
        PathBuf::from("/workspace"),
        PathBuf::from("/workspace/session.jsonl"),
    );
    assert!(
        matches!(
            unknown.to_cli_args(),
            Err(ah_core::ResumeArgsError::NoRecipe { .. })
        ),
        "an unknown agent must not be resumed with a generic --resume"
    );
}

/// Test 22: Session forker Debug implementation.
///
/// Verifies Debug formatting doesn't expose sensitive details but provides useful info.
#[test]
fn e2e_session_fork_workflow_debug_formatting() {
    let (_temp_dir, workspace_path) = create_test_workspace();
    let provider = Arc::new(MockSnapshotProvider::new(workspace_path));
    let mut forker = SessionForker::new(provider as Arc<dyn FsSnapshotProvider>);

    let writer = Arc::new(MockSessionWriter::new(AgentType::MockAgent));
    forker.register_writer(
        AgentType::MockAgent,
        writer as Arc<dyn ah_core::AgentSessionWriter>,
    );

    let debug_str = format!("{:?}", forker);

    // Should contain useful information
    assert!(
        debug_str.contains("SessionForker"),
        "Should mention SessionForker"
    );
    assert!(
        debug_str.contains("AgentHarborFs") || debug_str.contains("snapshot_provider"),
        "Should mention provider kind"
    );
    assert!(
        debug_str.contains("MockAgent") || debug_str.contains("registered_writers"),
        "Should mention registered writers"
    );
}

/// Test 23: Concurrent fork operations don't interfere.
///
/// Verifies multiple forks can be performed without state interference.
#[tokio::test]
async fn e2e_session_fork_workflow_concurrent_forks() {
    let (_temp_dir, workspace_path) = create_test_workspace();
    let (forker, provider, writer) =
        create_test_forker(workspace_path.clone(), AgentType::MockAgent);

    let timeline = create_test_timeline(&workspace_path);

    // Create multiple snapshots
    let snapshot1 = create_test_snapshot("concurrent-snap-1");
    let snapshot2 = create_test_snapshot("concurrent-snap-2");
    let snapshot3 = create_test_snapshot("concurrent-snap-3");

    provider.register_snapshot_state(&snapshot1.id, HashMap::new());
    provider.register_snapshot_state(&snapshot2.id, HashMap::new());
    provider.register_snapshot_state(&snapshot3.id, HashMap::new());

    // Perform multiple forks concurrently
    let (forked1, forked2, forked3) = tokio::join!(
        forker.fork_session(&snapshot1, &timeline, 2, "Fork 1", AgentType::MockAgent),
        forker.fork_session(&snapshot2, &timeline, 4, "Fork 2", AgentType::MockAgent),
        forker.fork_session(&snapshot3, &timeline, 6, "Fork 3", AgentType::MockAgent),
    );

    // All should succeed
    let forked1 = forked1.expect("Fork 1 should succeed");
    let forked2 = forked2.expect("Fork 2 should succeed");
    let forked3 = forked3.expect("Fork 3 should succeed");

    // Each should have different fork indices
    assert_eq!(forked1.fork_event_index, 2);
    assert_eq!(forked2.fork_event_index, 4);
    assert_eq!(forked3.fork_event_index, 6);

    // Each should have unique cleanup tokens
    assert_ne!(forked1.cleanup_token(), forked2.cleanup_token());
    assert_ne!(forked2.cleanup_token(), forked3.cleanup_token());

    // Verify all generate calls were made
    let generate_calls = writer.get_generate_calls();
    assert_eq!(generate_calls.len(), 3, "Should have 3 generate calls");
    assert!(generate_calls.contains(&2));
    assert!(generate_calls.contains(&4));
    assert!(generate_calls.contains(&6));

    // Verify all branch calls were made
    let branch_calls = provider.get_branch_calls();
    assert_eq!(branch_calls.len(), 3, "Should have 3 branch calls");
}

/// Test 24: Unicode message injection.
///
/// Verifies message injection handles Unicode correctly.
#[tokio::test]
async fn e2e_session_fork_workflow_unicode_message() {
    let (_temp_dir, workspace_path) = create_test_workspace();
    let (forker, provider, writer) =
        create_test_forker(workspace_path.clone(), AgentType::MockAgent);

    let timeline = create_test_timeline(&workspace_path);
    let snapshot = create_test_snapshot("unicode-snap");
    provider.register_snapshot_state(&snapshot.id, HashMap::new());

    // Message with Unicode characters
    let unicode_message =
        "Please fix the bug in \u{1F4C1} main.rs: \u{2714} Check \u{00E9}ncoding \u{4E2D}\u{6587}";

    // The message is an earlier queued turn (injected into the file) and the
    // last one (the launch prompt).
    let forked = forker
        .fork_session_with_messages(
            &snapshot,
            &timeline,
            2,
            &[unicode_message.to_string(), unicode_message.to_string()],
            AgentType::MockAgent,
        )
        .await
        .expect("Fork with Unicode should succeed");

    // Verify inject was called with the message
    let inject_calls = writer.get_inject_calls();
    assert_eq!(inject_calls, [unicode_message], "Should preserve Unicode");
    assert_eq!(
        forked.launch_config.launch_prompt().as_deref(),
        Some(unicode_message),
        "Should preserve Unicode in the launch prompt"
    );

    // Content should be valid UTF-8
    let content_str = forked.session_content.as_str();
    assert!(content_str.is_ok(), "Content should be valid UTF-8");
}

/// Test 25: Session content MIME type verification.
///
/// Verifies generated session content has correct MIME type.
#[tokio::test]
async fn e2e_session_fork_workflow_mime_type() {
    let (_temp_dir, workspace_path) = create_test_workspace();
    let (forker, provider, _writer) =
        create_test_forker(workspace_path.clone(), AgentType::MockAgent);

    let timeline = create_test_timeline(&workspace_path);
    let snapshot = create_test_snapshot("mime-snap");
    provider.register_snapshot_state(&snapshot.id, HashMap::new());

    let forked = forker
        .fork_session(&snapshot, &timeline, 2, "MIME test", AgentType::MockAgent)
        .await
        .expect("Fork should succeed");

    // Mock writer uses application/x-jsonlines
    assert_eq!(
        forked.session_content.mime_type, "application/x-jsonlines",
        "MIME type should match"
    );
}
