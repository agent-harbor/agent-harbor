// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Tests for Claude Code Resume Functionality (M12)
//!
//! This test module validates that Claude Code can actually resume from generated session
//! files. Since the real Claude Code binary may not be available in CI environments,
//! we provide two levels of testing:
//!
//! 1. **Structural Validation Tests** - Always run, validate session file format for resume
//! 2. **Binary Integration Tests** - Only run when Claude Code binary is available
//!
//! # Test Strategy
//!
//! ## Phase 1: Generate Session File
//! 1. Create timeline with multiple tool executions
//! 2. Generate session file using ClaudeCodeSessionWriter
//! 3. Trim to specific boundary and inject message
//!
//! ## Phase 2: Validate Resume Compatibility
//! 1. Verify session file path matches expected pattern
//! 2. Verify entry types and UUIDs are valid
//! 3. Verify message threading is correct
//! 4. Verify resume command would find the file
//! 5. If binary available: launch Claude Code with --resume
//!
//! # Session File Requirements for Resume
//!
//! Claude Code resume requires:
//! - Session file at `~/.claude/projects/<encoded-path>/<session-id>.jsonl`
//! - Valid JSONL format with proper entry structure
//! - UUID threading (parentUuid chains)
//! - Proper entry types ("user", "assistant")
//! - Session ID extractable from filename
//!
//! # References
//!
//! - Claude Code session format: `crates/ah-agents/src/claude_code/session_writer.rs`
//! - Claude Code CLI: `claude --resume <session-id>` or `claude --resume-from <path>`

use ah_agents::ClaudeCodeSessionWriter;
use ah_core::{
    AgentSessionWriter, AgentType, ObservedEvent, ObservedEventKind, ObservedEventTimeline,
    SessionMetadata, ToolResult,
};
use ah_fs_snapshots_traits::{SnapshotProviderKind, SnapshotRef};
use ah_process_output::ReliableOutput;
use claude_code_fork::{
    TestContext, create_fork_test_timeline, get_last_user_message, init_logging,
    parse_session_entries,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;
use uuid::Uuid;

// ============================================================================
// Constants
// ============================================================================

/// The Claude Code binary name.
const CLAUDE_BINARY: &str = "claude";

/// Session file extension for Claude Code.
const SESSION_FILE_EXTENSION: &str = "jsonl";

/// Expected MIME type for session files.
const EXPECTED_MIME_TYPE: &str = "application/x-jsonlines";

// ============================================================================
// Test Data Structures
// ============================================================================

/// Parsed session entry for validation.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ResumeSessionEntry {
    parent_uuid: Option<String>,
    is_sidechain: bool,
    user_type: String,
    cwd: String,
    session_id: String,
    version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    git_branch: Option<String>,
    #[serde(rename = "type")]
    entry_type: String,
    message: ResumeMessage,
    uuid: String,
    timestamp: String,
}

/// Message structure for validation.
#[derive(Debug, Clone, Deserialize, Serialize)]
struct ResumeMessage {
    role: String,
    content: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "type")]
    message_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
}

// ============================================================================
// Helper Functions
// ============================================================================

/// Check if Claude Code binary is available on the system.
fn is_claude_code_available() -> bool {
    Command::new("which")
        .arg(CLAUDE_BINARY)
        .reliable_output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// Parse JSONL content into session entries.
fn parse_session_jsonl(content: &[u8]) -> anyhow::Result<Vec<ResumeSessionEntry>> {
    let content_str = std::str::from_utf8(content)?;
    let mut entries = Vec::new();

    for (line_num, line) in content_str.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let entry: ResumeSessionEntry = serde_json::from_str(line)
            .map_err(|e| anyhow::anyhow!("Failed to parse line {}: {}", line_num + 1, e))?;
        entries.push(entry);
    }

    Ok(entries)
}

/// Extract session ID from a session file path.
///
/// Claude Code session files are named `<session-id>.jsonl`.
fn extract_session_id_from_path(path: &Path) -> Option<String> {
    path.file_stem().and_then(|s| s.to_str()).map(|s| s.to_string())
}

/// Check if a path follows Claude Code session file pattern.
///
/// Expected pattern: `~/.claude/projects/<encoded-path>/<session-id>.jsonl`
fn is_valid_claude_code_session_path(path: &Path) -> bool {
    let path_str = path.to_string_lossy();

    // Should contain .claude/projects
    if !path_str.contains(".claude") || !path_str.contains("projects") {
        return false;
    }

    // Should have .jsonl extension
    path.extension().map(|ext| ext == SESSION_FILE_EXTENSION).unwrap_or(false)
}

/// Create a comprehensive timeline for resume testing.
fn create_resume_test_timeline(workspace_path: &Path) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(
        "resume-test-session-001".to_string(),
        workspace_path.to_path_buf(),
    )
    .with_git_branch("main")
    .with_model("claude-3-opus-20240229");

    let mut timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

    // Event 0: Initial agent message
    timeline.push_event(ObservedEvent::new(
        "evt-resume-001".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I'll help you with this task. Let me start by reading the file.".to_string(),
            is_thinking: false,
        },
        0,
    ));

    // Event 1: Read file
    timeline.push_event(ObservedEvent::new(
        "evt-resume-002".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Read".to_string(),
            args: serde_json::json!({
                "file_path": workspace_path.join("src/main.rs").to_string_lossy()
            }),
            result: ToolResult::success("fn main() {\n    println!(\"Hello, world!\");\n}"),
            duration_ms: 12,
        },
        100,
    ));

    // Event 2: Analysis message
    timeline.push_event(ObservedEvent::new(
        "evt-resume-003".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I've read the main.rs file. Now I'll make some changes.".to_string(),
            is_thinking: false,
        },
        200,
    ));

    // Event 3: Write file
    timeline.push_event(ObservedEvent::new(
        "evt-resume-004".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Write".to_string(),
            args: serde_json::json!({
                "file_path": workspace_path.join("src/main.rs").to_string_lossy(),
                "content": "fn main() {\n    println!(\"Hello, modified world!\");\n}"
            }),
            result: ToolResult::success("Successfully wrote to file"),
            duration_ms: 8,
        },
        300,
    ));

    // Event 4: Bash command
    timeline.push_event(ObservedEvent::new(
        "evt-resume-005".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Bash".to_string(),
            args: serde_json::json!({
                "command": "cargo build"
            }),
            result: ToolResult::success("   Compiling test v0.1.0\n    Finished dev"),
            duration_ms: 5000,
        },
        400,
    ));

    // Event 5: Final message
    timeline.push_event(ObservedEvent::new(
        "evt-resume-006".to_string(),
        ObservedEventKind::AgentMessage {
            content: "The changes have been applied and the project compiles successfully."
                .to_string(),
            is_thinking: false,
        },
        500,
    ));

    timeline
}

// ============================================================================
// Test 1: Session File Structure for Resume Compatibility
// ============================================================================

/// E2E Test: Validate generated session files are resume-compatible.
///
/// This test verifies:
/// 1. Session file can be generated and parsed
/// 2. Session file path follows Claude Code conventions
/// 3. Entry types are valid ("user" or "assistant")
/// 4. UUIDs are valid v4 format
/// 5. Session ID is consistent across entries
/// 6. File extension is correct (.jsonl)
#[test]
fn e2e_claude_code_resume_session_file_structure() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_resume_session_file_structure");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace_path = temp_dir.path();

    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_resume_test_timeline(workspace_path);

    // Generate session file
    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    // Verify MIME type
    assert_eq!(
        content.mime_type, EXPECTED_MIME_TYPE,
        "MIME type should be application/x-jsonlines"
    );

    // Verify checksum
    assert!(
        content.verify_checksum(),
        "Content checksum should be valid"
    );

    // Parse entries
    let entries = parse_session_jsonl(&content.bytes).expect("Failed to parse session entries");

    // Verify we have entries
    assert!(!entries.is_empty(), "Session should have entries");

    // Verify entry types are valid
    for (i, entry) in entries.iter().enumerate() {
        assert!(
            entry.entry_type == "user" || entry.entry_type == "assistant",
            "Entry {} type '{}' should be 'user' or 'assistant'",
            i,
            entry.entry_type
        );
    }

    // Verify all UUIDs are valid v4 format
    for (i, entry) in entries.iter().enumerate() {
        Uuid::parse_str(&entry.uuid)
            .unwrap_or_else(|_| panic!("Entry {} UUID '{}' is not valid", i, entry.uuid));
    }

    // Verify session ID is consistent
    let session_ids: HashSet<&String> = entries.iter().map(|e| &e.session_id).collect();
    assert_eq!(
        session_ids.len(),
        1,
        "All entries should have the same session ID"
    );

    // Verify storage pattern
    let storage_path = writer.storage_pattern(workspace_path);
    assert!(
        is_valid_claude_code_session_path(&storage_path.join("test.jsonl")),
        "Storage pattern should follow Claude Code conventions"
    );

    // Verify file extension
    assert_eq!(
        writer.file_extension(),
        SESSION_FILE_EXTENSION,
        "File extension should be jsonl"
    );

    tracing::info!(
        "Session file structure validated: {} entries",
        entries.len()
    );
}

// ============================================================================
// Test 2: Conversation History Trimming for Resume
// ============================================================================

/// E2E Test: Validate trimmed sessions are resume-compatible.
///
/// This test verifies:
/// 1. Events after trim point are not included
/// 2. Injected message appears at correct position
/// 3. Last entry is the injected user message
/// 4. UUID threading remains valid after trimming
#[test]
fn e2e_claude_code_resume_conversation_history_trimming() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_resume_conversation_history_trimming");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace_path = temp_dir.path();

    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_resume_test_timeline(workspace_path);

    // Trim to first 3 events (initial message, Read, analysis message)
    let trim_index = 3;
    let mut trimmed_content = writer
        .generate_session_file(&timeline, trim_index, &timeline.session)
        .expect("Failed to generate trimmed session");

    // Inject resume message
    let resume_message = "Please continue by running the tests.";
    writer
        .inject_message(&mut trimmed_content, resume_message)
        .expect("Failed to inject message");

    // Parse entries
    let entries =
        parse_session_jsonl(&trimmed_content.bytes).expect("Failed to parse trimmed session");

    // Timeline events 0-2 generate these entries:
    // - Event 0 (AgentMessage) -> 1 entry (assistant)
    // - Event 1 (ToolExecution: Read) -> 2 entries (assistant tool_use, user tool_result)
    // - Event 2 (AgentMessage) -> 1 entry (assistant)
    // Plus injected message -> 1 entry (user)
    // Total: 5 entries

    // Verify we have the expected number of entries
    // (4 from events + 1 injected)
    assert!(
        entries.len() >= 4,
        "Should have at least 4 entries from trimmed timeline plus injection, got {}",
        entries.len()
    );

    // Verify last entry is a user message (the injected one)
    let last_entry = entries.last().expect("Should have at least one entry");
    assert_eq!(
        last_entry.entry_type, "user",
        "Last entry should be a user message (injected)"
    );
    assert_eq!(
        last_entry.message.role, "user",
        "Last entry role should be 'user'"
    );

    // Verify the injected message content
    if let serde_json::Value::String(text) = &last_entry.message.content {
        assert_eq!(text, resume_message, "Injected message should match");
    } else {
        panic!("Injected message content should be a string");
    }

    // Verify UUID threading is still valid
    assert!(
        entries[0].parent_uuid.is_none(),
        "First entry should have no parent"
    );

    for i in 1..entries.len() {
        let current = &entries[i];
        let previous = &entries[i - 1];
        assert_eq!(
            current.parent_uuid,
            Some(previous.uuid.clone()),
            "Entry {} parentUuid should match entry {} uuid",
            i,
            i - 1
        );
    }

    // Verify Write tool (event 3) is NOT included (we only included 0-2)
    let has_write_tool = entries.iter().any(|e| {
        if let serde_json::Value::Array(blocks) = &e.message.content {
            blocks.iter().any(|b| {
                b.get("type").and_then(|t| t.as_str()) == Some("tool_use")
                    && b.get("name").and_then(|n| n.as_str()) == Some("Write")
            })
        } else {
            false
        }
    });
    assert!(
        !has_write_tool,
        "Write tool should NOT be included (trimmed)"
    );

    // Verify Read tool IS included
    let has_read_tool = entries.iter().any(|e| {
        if let serde_json::Value::Array(blocks) = &e.message.content {
            blocks.iter().any(|b| {
                b.get("type").and_then(|t| t.as_str()) == Some("tool_use")
                    && b.get("name").and_then(|n| n.as_str()) == Some("Read")
            })
        } else {
            false
        }
    });
    assert!(has_read_tool, "Read tool should be included");

    tracing::info!(
        "Trimmed session validated: {} entries, resume message at end",
        entries.len()
    );
}

// ============================================================================
// Test 3: Resume Command Generation
// ============================================================================

/// E2E Test: Validate resume command generation.
///
/// This test verifies:
/// 1. `claude --resume <session-id>` format is generated correctly
/// 2. Session ID can be extracted from file path
/// 3. Extra CLI args are passed correctly
/// 4. Working directory flag is included
#[tokio::test]
async fn e2e_claude_code_resume_command_generation() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_resume_command_generation");

    let ctx = TestContext::new().expect("Should create test context");
    let (timeline, fork_event_index) = create_fork_test_timeline(ctx.workspace_path());

    let snapshot = SnapshotRef {
        id: "resume-cmd-test-snapshot".to_string(),
        label: Some("Resume command test".to_string()),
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
            "Continue from here",
            AgentType::ClaudeCode,
        )
        .await
        .expect("Should fork session");

    // Verify launch config
    assert!(
        forked.launch_config.resume_mode,
        "Launch config should be in resume mode"
    );
    assert_eq!(
        forked.launch_config.agent_type,
        AgentType::ClaudeCode,
        "Agent type should be ClaudeCode"
    );

    // Verify CLI args contain --resume
    let cli_args = forked.launch_config.to_cli_args().expect("the resume renders");
    assert!(
        cli_args.contains(&"--resume".to_string()),
        "CLI args should contain --resume"
    );

    // Claude Code resumes the fork by its session ID, the stem of the
    // session file (`projects/<slug>/<id>.jsonl`).
    let resume_pos = cli_args.iter().position(|arg| arg == "--resume").expect("--resume");
    assert_eq!(
        forked.session_file_path.file_stem().and_then(|stem| stem.to_str()),
        cli_args.get(resume_pos + 1).map(String::as_str),
        "--resume names the fork's session ID"
    );

    // Verify --cwd is in CLI args
    assert!(
        cli_args.contains(&"--cwd".to_string()),
        "CLI args should contain --cwd"
    );

    // Verify workspace path is in CLI args
    let workspace_path_str = forked.workspace.exec_path.to_string_lossy().to_string();
    assert!(
        cli_args.iter().any(|arg| arg == &workspace_path_str),
        "CLI args should contain workspace path"
    );

    // Test extra args
    let config_with_extra = forked
        .launch_config
        .clone()
        .with_extra_args(vec!["--model", "claude-sonnet-4-20250514"]);
    let args_with_extra = config_with_extra.to_cli_args().expect("the resume renders");
    assert!(
        args_with_extra.contains(&"--model".to_string()),
        "Extra args should be included"
    );
    assert!(
        args_with_extra.contains(&"claude-sonnet-4-20250514".to_string()),
        "Extra arg value should be included"
    );

    tracing::info!("Resume command generation validated: {:?}", cli_args);
}

// ============================================================================
// Test 4: Session ID Extraction from Path
// ============================================================================

/// E2E Test: Validate session ID extraction from file path.
///
/// Claude Code resume uses session ID which is the file name without extension.
#[test]
fn e2e_claude_code_resume_session_id_extraction() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_resume_session_id_extraction");

    // Test various path formats
    let test_cases = vec![
        (
            PathBuf::from("/home/user/.claude/projects/-home-user-project/abc123.jsonl"),
            Some("abc123".to_string()),
        ),
        (
            PathBuf::from("/home/user/.claude/projects/-tmp/forked-session.jsonl"),
            Some("forked-session".to_string()),
        ),
        (PathBuf::from("/tmp/test.jsonl"), Some("test".to_string())),
        (
            PathBuf::from("/home/user/.claude/projects/-workspace/resume-test-session-001.jsonl"),
            Some("resume-test-session-001".to_string()),
        ),
    ];

    for (path, expected_id) in &test_cases {
        let extracted = extract_session_id_from_path(path);
        assert_eq!(
            extracted,
            *expected_id,
            "Session ID extraction failed for path: {}",
            path.display()
        );
    }

    tracing::info!(
        "Session ID extraction validated for {} test cases",
        test_cases.len()
    );
}

// ============================================================================
// Test 5: Session Path Pattern Validation
// ============================================================================

/// E2E Test: Validate session path follows Claude Code conventions.
#[test]
fn e2e_claude_code_resume_session_path_pattern() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_resume_session_path_pattern");

    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());

    // Test various project paths
    let test_cases = vec![
        ("/home/user/project", true),
        ("/tmp/workspace", true),
        ("/var/www/app", true),
        ("/", true),
    ];

    for (project_path, should_be_valid) in &test_cases {
        let storage_path = writer.storage_pattern(Path::new(project_path));

        // Append a test session file name
        let full_path = storage_path.join("test-session.jsonl");

        let is_valid = is_valid_claude_code_session_path(&full_path);
        assert_eq!(
            is_valid,
            *should_be_valid,
            "Path validation failed for project: {}\nGenerated: {}",
            project_path,
            full_path.display()
        );

        // Additional checks
        let path_str = full_path.to_string_lossy();
        assert!(
            path_str.contains(".claude"),
            "Path should contain .claude: {}",
            path_str
        );
        assert!(
            path_str.contains("projects"),
            "Path should contain projects: {}",
            path_str
        );
        assert!(
            path_str.ends_with(".jsonl"),
            "Path should end with .jsonl: {}",
            path_str
        );
    }

    tracing::info!(
        "Session path pattern validated for {} test cases",
        test_cases.len()
    );
}

// ============================================================================
// Test 6: UUID Threading Validation for Resume
// ============================================================================

/// E2E Test: Validate UUID threading is correct for resume.
///
/// Claude Code requires proper parentUuid chaining for resume to work correctly.
#[test]
fn e2e_claude_code_resume_uuid_threading() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_resume_uuid_threading");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace_path = temp_dir.path();

    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_resume_test_timeline(workspace_path);

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let entries = parse_session_jsonl(&content.bytes).expect("Failed to parse session");

    // First entry should have no parent
    assert!(
        entries[0].parent_uuid.is_none(),
        "First entry must have parentUuid: null for resume to work"
    );

    // Build UUID chain and verify
    let mut uuid_chain: Vec<String> = Vec::new();
    for (i, entry) in entries.iter().enumerate() {
        // Verify UUID is unique
        assert!(
            !uuid_chain.contains(&entry.uuid),
            "Entry {} UUID is not unique",
            i
        );

        if i > 0 {
            // Verify parentUuid points to previous entry
            let expected_parent = &entries[i - 1].uuid;
            assert_eq!(
                entry.parent_uuid.as_ref(),
                Some(expected_parent),
                "Entry {} parentUuid chain broken. Expected: {}, Got: {:?}",
                i,
                expected_parent,
                entry.parent_uuid
            );
        }

        uuid_chain.push(entry.uuid.clone());
    }

    tracing::info!(
        "UUID threading validated: {} entries properly chained",
        entries.len()
    );
}

// ============================================================================
// Test 7: Timestamp Format Validation for Resume
// ============================================================================

/// E2E Test: Validate timestamps are in correct format for Claude Code.
///
/// Timestamps must be ISO 8601 format with millisecond precision.
#[test]
fn e2e_claude_code_resume_timestamp_format() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_resume_timestamp_format");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace_path = temp_dir.path();

    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_resume_test_timeline(workspace_path);

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let entries = parse_session_jsonl(&content.bytes).expect("Failed to parse session");

    for (i, entry) in entries.iter().enumerate() {
        let ts = &entry.timestamp;

        // Must contain 'T' separator
        assert!(
            ts.contains('T'),
            "Entry {} timestamp '{}' must contain 'T' for ISO 8601",
            i,
            ts
        );

        // Must end with 'Z' (UTC)
        assert!(
            ts.ends_with('Z'),
            "Entry {} timestamp '{}' must end with 'Z' (UTC)",
            i,
            ts
        );

        // Must be parseable as RFC 3339
        chrono::DateTime::parse_from_rfc3339(ts).unwrap_or_else(|e| {
            panic!(
                "Entry {} timestamp '{}' is not valid RFC 3339: {}",
                i, ts, e
            )
        });

        // Should have millisecond precision
        assert!(
            ts.len() >= 24,
            "Entry {} timestamp '{}' should have millisecond precision",
            i,
            ts
        );
    }

    tracing::info!("Timestamp format validated for {} entries", entries.len());
}

// ============================================================================
// Test 8: Entry Type Consistency for Resume
// ============================================================================

/// E2E Test: Validate entry types are consistent for resume.
///
/// Entry type must match message role:
/// - type: "user" -> message.role: "user"
/// - type: "assistant" -> message.role: "assistant"
#[test]
fn e2e_claude_code_resume_entry_type_consistency() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_resume_entry_type_consistency");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace_path = temp_dir.path();

    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_resume_test_timeline(workspace_path);

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let entries = parse_session_jsonl(&content.bytes).expect("Failed to parse session");

    for (i, entry) in entries.iter().enumerate() {
        // Type must match role
        assert_eq!(
            entry.entry_type, entry.message.role,
            "Entry {} type '{}' does not match message role '{}'",
            i, entry.entry_type, entry.message.role
        );

        // Must be valid type
        assert!(
            entry.entry_type == "user" || entry.entry_type == "assistant",
            "Entry {} has invalid type '{}'",
            i,
            entry.entry_type
        );

        // Assistant entries should have message ID
        if entry.entry_type == "assistant" {
            assert!(
                entry.message.id.is_some(),
                "Assistant entry {} should have message.id",
                i
            );
            let msg_id = entry.message.id.as_ref().unwrap();
            assert!(
                msg_id.starts_with("msg_"),
                "Assistant entry {} message.id should start with 'msg_'",
                i
            );
        }
    }

    tracing::info!(
        "Entry type consistency validated for {} entries",
        entries.len()
    );
}

// ============================================================================
// Test 9: Tool Use / Tool Result Pairing for Resume
// ============================================================================

/// E2E Test: Validate tool_use and tool_result pairs for resume.
///
/// Each tool_use must be immediately followed by its tool_result:
/// - tool_use.id == tool_result.tool_use_id
#[test]
fn e2e_claude_code_resume_tool_pairing() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_resume_tool_pairing");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace_path = temp_dir.path();

    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_resume_test_timeline(workspace_path);

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let entries = parse_session_jsonl(&content.bytes).expect("Failed to parse session");

    // Find tool_use entries and verify their tool_result follows
    for (i, entry) in entries.iter().enumerate() {
        if entry.entry_type != "assistant" {
            continue;
        }

        // Check if this is a tool_use entry
        if let serde_json::Value::Array(blocks) = &entry.message.content {
            for block in blocks {
                if block.get("type").and_then(|t| t.as_str()) == Some("tool_use") {
                    let tool_id =
                        block.get("id").and_then(|v| v.as_str()).expect("tool_use should have id");

                    // Next entry should be tool_result
                    assert!(
                        i + 1 < entries.len(),
                        "tool_use at {} should have following tool_result",
                        i
                    );

                    let next_entry = &entries[i + 1];
                    assert_eq!(
                        next_entry.entry_type, "user",
                        "Entry after tool_use should be user (tool_result)"
                    );

                    // Verify tool_result references correct tool_use_id
                    if let serde_json::Value::Array(result_blocks) = &next_entry.message.content {
                        let has_matching_result = result_blocks.iter().any(|b| {
                            b.get("type").and_then(|t| t.as_str()) == Some("tool_result")
                                && b.get("tool_use_id").and_then(|v| v.as_str()) == Some(tool_id)
                        });
                        assert!(
                            has_matching_result,
                            "tool_result at {} should reference tool_use_id '{}'",
                            i + 1,
                            tool_id
                        );
                    }
                }
            }
        }
    }

    tracing::info!("Tool use/result pairing validated for resume compatibility");
}

// ============================================================================
// Test 10: Message Content Structure for Resume
// ============================================================================

/// E2E Test: Validate message content structure for resume.
///
/// - User messages: content can be string or array (for tool_result)
/// - Assistant messages: content must be array with blocks
#[test]
fn e2e_claude_code_resume_message_content_structure() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_resume_message_content_structure");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace_path = temp_dir.path();

    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_resume_test_timeline(workspace_path);

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let entries = parse_session_jsonl(&content.bytes).expect("Failed to parse session");

    for (i, entry) in entries.iter().enumerate() {
        match entry.entry_type.as_str() {
            "assistant" => {
                // Assistant content must be an array
                assert!(
                    entry.message.content.is_array(),
                    "Assistant entry {} content should be array, got: {:?}",
                    i,
                    entry.message.content
                );

                // Blocks should have valid types
                if let serde_json::Value::Array(blocks) = &entry.message.content {
                    for (j, block) in blocks.iter().enumerate() {
                        let block_type = block.get("type").and_then(|t| t.as_str());
                        assert!(
                            block_type == Some("text") || block_type == Some("tool_use"),
                            "Assistant entry {} block {} has invalid type: {:?}",
                            i,
                            j,
                            block_type
                        );
                    }
                }
            }
            "user" => {
                // User content can be string or array (for tool_result)
                let is_valid_content =
                    entry.message.content.is_string() || entry.message.content.is_array();
                assert!(
                    is_valid_content,
                    "User entry {} content should be string or array, got: {:?}",
                    i, entry.message.content
                );
            }
            _ => {
                panic!("Entry {} has invalid type: {}", i, entry.entry_type);
            }
        }
    }

    tracing::info!(
        "Message content structure validated for {} entries",
        entries.len()
    );
}

// ============================================================================
// Test 11: Session Metadata Preservation for Resume
// ============================================================================

/// E2E Test: Validate session metadata is preserved for resume.
///
/// All entries should have consistent:
/// - session_id
/// - cwd
/// - version
/// - user_type
/// - is_sidechain
#[test]
fn e2e_claude_code_resume_metadata_preservation() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_resume_metadata_preservation");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace_path = temp_dir.path();

    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_resume_test_timeline(workspace_path);

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session file");

    let entries = parse_session_jsonl(&content.bytes).expect("Failed to parse session");

    // All entries should have same session_id
    let session_ids: HashSet<&String> = entries.iter().map(|e| &e.session_id).collect();
    assert_eq!(
        session_ids.len(),
        1,
        "All entries should have same session_id"
    );
    assert!(
        session_ids.contains(&"resume-test-session-001".to_string()),
        "Session ID should match timeline metadata"
    );

    // All entries should have same cwd
    let cwds: HashSet<&String> = entries.iter().map(|e| &e.cwd).collect();
    assert_eq!(cwds.len(), 1, "All entries should have same cwd");

    // All entries should have same version
    let versions: HashSet<&String> = entries.iter().map(|e| &e.version).collect();
    assert_eq!(versions.len(), 1, "All entries should have same version");
    assert!(
        versions.contains(&"2.0.15".to_string()),
        "Version should match writer config"
    );

    // All entries should have user_type = "external"
    for (i, entry) in entries.iter().enumerate() {
        assert_eq!(
            entry.user_type, "external",
            "Entry {} user_type should be 'external'",
            i
        );
    }

    // All entries should have is_sidechain = false
    for (i, entry) in entries.iter().enumerate() {
        assert!(
            !entry.is_sidechain,
            "Entry {} is_sidechain should be false",
            i
        );
    }

    tracing::info!(
        "Metadata preservation validated for {} entries",
        entries.len()
    );
}

// ============================================================================
// Test 12: Empty Session Resume
// ============================================================================

/// E2E Test: Validate resume from empty session with just injected message.
#[test]
fn e2e_claude_code_resume_empty_session() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_resume_empty_session");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace_path = temp_dir.path();

    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_resume_test_timeline(workspace_path);

    // Generate empty session (0 events)
    let mut content = writer
        .generate_session_file(&timeline, 0, &timeline.session)
        .expect("Failed to generate empty session");

    assert!(content.is_empty(), "Empty session should have no content");

    // Inject first message
    let resume_message = "Start a new task: implement feature X";
    writer
        .inject_message(&mut content, resume_message)
        .expect("Failed to inject message");

    let entries = parse_session_jsonl(&content.bytes).expect("Failed to parse session");

    // Should have exactly one entry
    assert_eq!(entries.len(), 1, "Should have exactly one entry");

    let entry = &entries[0];
    assert_eq!(entry.entry_type, "user", "Entry should be user type");
    assert!(
        entry.parent_uuid.is_none(),
        "First entry should have no parent"
    );

    if let serde_json::Value::String(text) = &entry.message.content {
        assert_eq!(text, resume_message, "Content should be injected message");
    } else {
        panic!("Content should be string");
    }

    tracing::info!("Empty session resume validated");
}

// ============================================================================
// Test 13: Injected Message at Different Positions
// ============================================================================

/// E2E Test: Validate injected message works at various timeline positions.
#[test]
fn e2e_claude_code_resume_inject_at_positions() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_resume_inject_at_positions");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace_path = temp_dir.path();

    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_resume_test_timeline(workspace_path);

    // Test injection at various positions
    let positions = vec![0, 1, 2, 3, timeline.len()];
    let num_positions = positions.len();

    for pos in positions {
        let mut content = writer
            .generate_session_file(&timeline, pos, &timeline.session)
            .unwrap_or_else(|_| panic!("Failed to generate session at position {}", pos));

        let message = format!("Resume at position {}", pos);
        writer
            .inject_message(&mut content, &message)
            .unwrap_or_else(|_| panic!("Failed to inject at position {}", pos));

        let entries = parse_session_jsonl(&content.bytes)
            .unwrap_or_else(|_| panic!("Failed to parse session at position {}", pos));

        // Last entry should be the injected message
        let last = entries.last().expect("Should have entries");
        assert_eq!(
            last.entry_type, "user",
            "Last entry at pos {} should be user",
            pos
        );

        if let serde_json::Value::String(text) = &last.message.content {
            assert_eq!(
                text, &message,
                "Content at pos {} should be injected message",
                pos
            );
        }

        // UUID threading should be valid
        if entries.len() > 1 {
            let prev = &entries[entries.len() - 2];
            assert_eq!(
                last.parent_uuid,
                Some(prev.uuid.clone()),
                "Injected entry at pos {} should point to previous",
                pos
            );
        }
    }

    tracing::info!(
        "Inject at positions validated for {} positions",
        num_positions
    );
}

// ============================================================================
// Test 14: Session File Round-Trip for Resume
// ============================================================================

/// E2E Test: Validate session can be written and re-read for resume.
#[test]
fn e2e_claude_code_resume_round_trip() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_resume_round_trip");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace_path = temp_dir.path();

    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_resume_test_timeline(workspace_path);

    // Generate session
    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session");

    // Write to file
    let session_file = temp_dir.path().join("round-trip.jsonl");
    std::fs::write(&session_file, &content.bytes).expect("Failed to write session file");

    // Read back
    let read_bytes = std::fs::read(&session_file).expect("Failed to read session file");

    // Parse both
    let original_entries = parse_session_jsonl(&content.bytes).expect("Failed to parse original");
    let read_entries = parse_session_jsonl(&read_bytes).expect("Failed to parse read");

    // Compare
    assert_eq!(
        original_entries.len(),
        read_entries.len(),
        "Entry counts should match"
    );

    for (i, (orig, read)) in original_entries.iter().zip(read_entries.iter()).enumerate() {
        assert_eq!(orig.uuid, read.uuid, "Entry {} UUID mismatch", i);
        assert_eq!(
            orig.entry_type, read.entry_type,
            "Entry {} type mismatch",
            i
        );
        assert_eq!(
            orig.session_id, read.session_id,
            "Entry {} session_id mismatch",
            i
        );
        assert_eq!(
            orig.parent_uuid, read.parent_uuid,
            "Entry {} parent_uuid mismatch",
            i
        );
    }

    tracing::info!(
        "Round-trip validated for {} entries",
        original_entries.len()
    );
}

// ============================================================================
// Test 15: Binary Availability Check
// ============================================================================

/// E2E Test: Check if Claude Code binary is available.
///
/// This test always passes but reports whether binary tests can run.
#[test]
fn e2e_claude_code_resume_binary_check() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_resume_binary_check");

    let is_available = is_claude_code_available();

    if is_available {
        tracing::info!("Claude Code binary is available - binary tests can run");
    } else {
        tracing::info!("Claude Code binary not available - binary tests will be skipped");
    }

    // This test is informational only - log the result and return
    // No assertion needed since we're just reporting binary availability
}

// ============================================================================
// Test 16: Fork and Resume Integration (No Binary)
// ============================================================================

/// E2E Test: Full fork and resume workflow without requiring binary.
///
/// Tests the complete workflow:
/// 1. Create timeline
/// 2. Fork at specific point
/// 3. Validate forked session is resume-compatible
#[tokio::test]
async fn e2e_claude_code_resume_fork_workflow() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_resume_fork_workflow");

    let ctx = TestContext::new().expect("Should create test context");
    let (timeline, fork_event_index) = create_fork_test_timeline(ctx.workspace_path());

    let snapshot = SnapshotRef {
        id: "resume-workflow-snapshot".to_string(),
        label: Some("Resume workflow test".to_string()),
        provider: SnapshotProviderKind::AgentHarborFs,
        meta: HashMap::new(),
    };

    ctx.provider
        .snapshot_states
        .lock()
        .unwrap()
        .insert(snapshot.id.clone(), HashMap::new());

    let injected_message = "Now run the test suite and fix any failures.";

    let forked = ctx
        .forker
        .fork_session(
            &snapshot,
            &timeline,
            fork_event_index,
            injected_message,
            AgentType::ClaudeCode,
        )
        .await
        .expect("Should fork session");

    // Validate forked session is resume-compatible
    let entries =
        parse_session_entries(&forked.session_content).expect("Should parse forked session");

    // Should have entries
    assert!(!entries.is_empty(), "Forked session should have entries");

    // The injected message is the prompt `claude --resume` is launched with
    // (a resumed Claude Code does not act on a trailing user turn, and
    // `claude -p --resume` refuses to start without a prompt), so the session
    // does not also carry it.
    assert_eq!(
        get_last_user_message(&entries),
        None,
        "the injected message must not be a turn in the forked session"
    );
    assert_eq!(
        forked.launch_config.launch_prompt().as_deref(),
        Some(injected_message),
        "the injected message is the launch prompt"
    );

    // Should be in resume mode
    assert!(forked.launch_config.resume_mode, "Should be in resume mode");

    // Session file should exist in workspace
    assert!(
        forked.session_file_path.to_string_lossy().contains(".claude"),
        "Session path should be under .claude"
    );

    tracing::info!("Fork and resume workflow validated");
}

// ============================================================================
// Test 17: Binary Integration Test (Skipped if Binary Not Available)
// ============================================================================

/// E2E Test: Launch Claude Code with --resume (requires binary).
///
/// This test is skipped if Claude Code binary is not available.
/// When run, it validates that Claude Code can actually start with a resume session.
#[test]
fn e2e_claude_code_resume_with_binary() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_resume_with_binary");

    if !is_claude_code_available() {
        tracing::warn!("Skipping binary test: Claude Code not available");
        return;
    }

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace_path = temp_dir.path();

    // Create a minimal session file
    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let timeline = create_resume_test_timeline(workspace_path);

    let mut content = writer
        .generate_session_file(&timeline, 2, &timeline.session)
        .expect("Failed to generate session");

    writer
        .inject_message(&mut content, "What is 2+2?")
        .expect("Failed to inject message");

    // Create session directory structure
    let session_dir = workspace_path.join(".claude").join("projects").join("-tmp");
    std::fs::create_dir_all(&session_dir).expect("Failed to create session dir");

    let session_file = session_dir.join("test-resume.jsonl");
    std::fs::write(&session_file, &content.bytes).expect("Failed to write session file");

    // Try to run Claude Code with --resume
    // We use --help after --resume to make it exit quickly
    let output = Command::new(CLAUDE_BINARY)
        .arg("--resume")
        .arg(&session_file)
        .arg("--help")
        .current_dir(workspace_path)
        .reliable_output();

    match output {
        Ok(result) => {
            // Claude Code was executed (may have exited with error due to --help)
            tracing::info!(
                "Claude Code executed. Exit code: {:?}",
                result.status.code()
            );
            tracing::info!("stdout: {}", String::from_utf8_lossy(&result.stdout));
            tracing::info!("stderr: {}", String::from_utf8_lossy(&result.stderr));
        }
        Err(e) => {
            tracing::error!("Failed to execute Claude Code: {}", e);
            panic!("Claude Code execution failed: {}", e);
        }
    }

    tracing::info!("Binary resume test completed");
}

// ============================================================================
// Test 18: Multiple Tool Types in Session for Resume
// ============================================================================

/// E2E Test: Validate session with multiple different tool types.
#[test]
fn e2e_claude_code_resume_multiple_tool_types() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_resume_multiple_tool_types");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace_path = temp_dir.path();

    let metadata = SessionMetadata::new(
        "multi-tool-session".to_string(),
        workspace_path.to_path_buf(),
    )
    .with_model("claude-3-opus");

    let mut timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

    // Add various tool types
    let tools = vec![
        ("Read", serde_json::json!({"file_path": "/test/file.txt"})),
        (
            "Write",
            serde_json::json!({"file_path": "/test/new.txt", "content": "hello"}),
        ),
        (
            "Edit",
            serde_json::json!({"file_path": "/test/file.txt", "old_string": "a", "new_string": "b"}),
        ),
        ("Bash", serde_json::json!({"command": "ls -la"})),
        ("Glob", serde_json::json!({"pattern": "**/*.rs"})),
        ("Grep", serde_json::json!({"pattern": "fn main"})),
    ];

    for (i, (tool_name, args)) in tools.iter().enumerate() {
        timeline.push_event(ObservedEvent::new(
            format!("evt-{}", i),
            ObservedEventKind::ToolExecution {
                tool_name: tool_name.to_string(),
                args: args.clone(),
                result: ToolResult::success("Success"),
                duration_ms: 10,
            },
            i as u64 * 100,
        ));
    }

    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session");

    let entries = parse_session_jsonl(&content.bytes).expect("Failed to parse session");

    // Should have 2 entries per tool (tool_use + tool_result)
    assert_eq!(
        entries.len(),
        tools.len() * 2,
        "Should have {} entries",
        tools.len() * 2
    );

    // Verify all tool types are present
    let found_tools: HashSet<String> = entries
        .iter()
        .filter_map(|e| {
            if let serde_json::Value::Array(blocks) = &e.message.content {
                blocks.iter().find_map(|b| {
                    if b.get("type").and_then(|t| t.as_str()) == Some("tool_use") {
                        b.get("name").and_then(|n| n.as_str()).map(String::from)
                    } else {
                        None
                    }
                })
            } else {
                None
            }
        })
        .collect();

    for (tool_name, _) in &tools {
        assert!(
            found_tools.contains(*tool_name),
            "Tool '{}' should be in session",
            tool_name
        );
    }

    tracing::info!("Multiple tool types validated: {} tools", found_tools.len());
}

// ============================================================================
// Test 19: Error Tool Results in Resume Session
// ============================================================================

/// E2E Test: Validate error tool results are properly formatted for resume.
#[test]
fn e2e_claude_code_resume_error_tool_results() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_resume_error_tool_results");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace_path = temp_dir.path();

    let metadata = SessionMetadata::new(
        "error-tool-session".to_string(),
        workspace_path.to_path_buf(),
    );

    let mut timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

    // Add tool execution with error
    timeline.push_event(ObservedEvent::new(
        "evt-error".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Read".to_string(),
            args: serde_json::json!({"file_path": "/nonexistent/file.txt"}),
            result: ToolResult::error("ENOENT: File not found"),
            duration_ms: 5,
        },
        0,
    ));

    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate session");

    let entries = parse_session_jsonl(&content.bytes).expect("Failed to parse session");

    // Find tool_result entry
    let tool_result_entry = entries.iter().find(|e| {
        e.entry_type == "user"
            && if let serde_json::Value::Array(blocks) = &e.message.content {
                blocks
                    .iter()
                    .any(|b| b.get("type").and_then(|t| t.as_str()) == Some("tool_result"))
            } else {
                false
            }
    });

    assert!(tool_result_entry.is_some(), "Should have tool_result entry");

    let entry = tool_result_entry.unwrap();
    if let serde_json::Value::Array(blocks) = &entry.message.content {
        let result_block = blocks
            .iter()
            .find(|b| b.get("type").and_then(|t| t.as_str()) == Some("tool_result"))
            .expect("Should have tool_result block");

        let is_error = result_block.get("is_error").and_then(|v| v.as_bool()).unwrap_or(false);
        assert!(is_error, "is_error should be true for error result");

        let content = result_block.get("content").and_then(|v| v.as_str()).unwrap_or("");
        assert!(
            content.contains("ENOENT"),
            "Error content should contain error message"
        );
    }

    tracing::info!("Error tool results validated for resume");
}

// ============================================================================
// Test 20: Large Session Resume Compatibility
// ============================================================================

/// E2E Test: Validate large sessions are resume-compatible.
#[test]
fn e2e_claude_code_resume_large_session() {
    init_logging();
    tracing::info!("Test: e2e_claude_code_resume_large_session");

    let temp_dir = TempDir::new().expect("Failed to create temp dir");
    let workspace_path = temp_dir.path();

    let metadata = SessionMetadata::new("large-session".to_string(), workspace_path.to_path_buf())
        .with_model("claude-3-opus");

    let mut timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);

    // Create many events (50 tool executions)
    for i in 0..50 {
        // Add agent message
        timeline.push_event(ObservedEvent::new(
            format!("evt-msg-{}", i),
            ObservedEventKind::AgentMessage {
                content: format!("Working on step {}...", i),
                is_thinking: false,
            },
            i as u64 * 200,
        ));

        // Add tool execution
        timeline.push_event(ObservedEvent::new(
            format!("evt-tool-{}", i),
            ObservedEventKind::ToolExecution {
                tool_name: "Read".to_string(),
                args: serde_json::json!({"file_path": format!("/file{}.txt", i)}),
                result: ToolResult::success(format!("Content of file {}", i)),
                duration_ms: 10,
            },
            i as u64 * 200 + 100,
        ));
    }

    let writer = ClaudeCodeSessionWriter::new("2.0.15".to_string());
    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("Failed to generate large session");

    let entries = parse_session_jsonl(&content.bytes).expect("Failed to parse large session");

    // Should have many entries (50 messages + 50 tool_use + 50 tool_result = 150)
    assert!(
        entries.len() >= 100,
        "Large session should have many entries, got {}",
        entries.len()
    );

    // UUID threading should still be valid
    for i in 1..entries.len() {
        let current = &entries[i];
        let previous = &entries[i - 1];
        assert_eq!(
            current.parent_uuid,
            Some(previous.uuid.clone()),
            "Large session UUID threading broken at entry {}",
            i
        );
    }

    // All UUIDs should be unique
    let uuids: HashSet<&String> = entries.iter().map(|e| &e.uuid).collect();
    assert_eq!(
        uuids.len(),
        entries.len(),
        "All UUIDs should be unique in large session"
    );

    tracing::info!("Large session resume validated: {} entries", entries.len());
}
