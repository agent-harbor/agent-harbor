// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! E2E Structural Validation Tests for GrokSessionWriter (M10)
//!
//! Verifies that [`GrokSessionWriter`] produces valid `chat_history.jsonl` files
//! conforming to the Grok Build CLI session format, including round-trip parsing
//! through [`GrokSessionWatcher`].

use ah_agents::grok_session::{GrokSessionWriter, validate_grok_session_structure};
use ah_agents::session_watchers::{GrokSessionWatcher, SessionEntryType};
use ah_core::{
    AgentSessionWriter, AgentType, ObservedEvent, ObservedEventKind, ObservedEventTimeline,
    SessionMetadata, ToolResult,
};
use serde_json::Value;
use std::path::Path;
use tempfile::TempDir;

const FIXTURE: &str =
    include_str!("../../../../crates/ah-agents/tests/fixtures/grok/chat_history.jsonl");

fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

fn parse_grok_session(bytes: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("valid jsonl line"))
        .collect()
}

fn create_comprehensive_grok_timeline(workspace_path: &Path) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(
        "grok-e2e-test-session-001".to_string(),
        workspace_path.to_path_buf(),
    )
    .with_model("grok-composer-2.5-fast")
    .with_provider("xai");

    let mut timeline = ObservedEventTimeline::new(AgentType::Grok, metadata);

    timeline.push_event(ObservedEvent::new(
        "evt-001".to_string(),
        ObservedEventKind::UserMessage {
            content: "Document the Grok session file format for M4.".to_string(),
        },
        0,
    ));

    timeline.push_event(ObservedEvent::new(
        "evt-002".to_string(),
        ObservedEventKind::AgentMessage {
            content: "The user wants M4 session file format documentation.".to_string(),
            is_thinking: true,
        },
        1,
    ));

    timeline.push_event(ObservedEvent::new(
        "evt-003".to_string(),
        ObservedEventKind::AgentMessage {
            content: "I'll start by exploring the workspace.\n".to_string(),
            is_thinking: false,
        },
        2,
    ));

    timeline.push_event(ObservedEvent::new(
        "evt-004".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Glob".to_string(),
            args: serde_json::json!({"glob_pattern": "**/*Grok*"}),
            result: ToolResult::success(
                "Result of search in '' (total 5 files):\n- ./specs/Public/3rd-Party-Agents/Grok-Build.md\n",
            ),
            duration_ms: 42,
        },
        3,
    ));

    timeline.push_event(ObservedEvent::new(
        "evt-005".to_string(),
        ObservedEventKind::ToolExecution {
            tool_name: "Read".to_string(),
            args: serde_json::json!({"path": "/nonexistent/file.txt"}),
            result: ToolResult::error("No such file or directory"),
            duration_ms: 12,
        },
        4,
    ));

    timeline
}

#[test]
fn e2e_grok_session_writer_round_trip() {
    init_logging();
    tracing::info!("Test: e2e_grok_session_writer_round_trip");

    let temp_dir = TempDir::new().expect("temp dir");
    let writer = GrokSessionWriter::new();
    let timeline = create_comprehensive_grok_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate session");

    let entries = parse_grok_session(&content.bytes);
    assert!(entries.len() >= 5, "expected system + conversation entries");

    let watcher = GrokSessionWatcher::new(temp_dir.path().join("chat_history.jsonl"));
    let mut offset = 0u64;
    let mut parsed_events = 0usize;

    for line in String::from_utf8_lossy(&content.bytes).lines() {
        if line.trim().is_empty() {
            continue;
        }
        let events = watcher.parse_entry(offset, line).expect("watcher should parse writer output");
        parsed_events += events.len();
        offset += line.len() as u64 + 1;
    }

    assert!(
        parsed_events >= 4,
        "watcher should emit user, thinking, assistant, and tool events"
    );

    validate_writer_output_with_watcher(&content.bytes, &watcher);
}

fn validate_writer_output_with_watcher(bytes: &[u8], watcher: &GrokSessionWatcher) {
    let mut saw_user = false;
    let mut saw_thinking = false;
    let mut saw_tool_use = false;
    let mut saw_tool_result = false;

    let mut offset = 0u64;
    for line in String::from_utf8_lossy(bytes).lines() {
        if line.trim().is_empty() {
            continue;
        }
        for event in watcher.parse_entry(offset, line).expect("parse") {
            match event.entry_type {
                SessionEntryType::UserMessage { .. } => saw_user = true,
                SessionEntryType::AgentMessage {
                    is_thinking: true, ..
                } => saw_thinking = true,
                SessionEntryType::ToolUse { .. } => saw_tool_use = true,
                SessionEntryType::ToolResult { .. } => saw_tool_result = true,
                _ => {}
            }
        }
        offset += line.len() as u64 + 1;
    }

    assert!(saw_user, "round-trip should include user message");
    assert!(saw_thinking, "round-trip should include reasoning/thinking");
    assert!(saw_tool_use, "round-trip should include tool use");
    assert!(saw_tool_result, "round-trip should include tool result");
}

#[test]
fn e2e_grok_real_agent_structural_match() {
    init_logging();
    tracing::info!("Test: e2e_grok_real_agent_structural_match");

    let fixture_entries: Vec<Value> = FIXTURE
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("fixture line"))
        .collect();

    let fixture_types: Vec<&str> = fixture_entries
        .iter()
        .map(|entry| entry.get("type").and_then(|v| v.as_str()).unwrap_or(""))
        .collect();

    assert_eq!(fixture_types[0], "system");
    assert!(fixture_types.contains(&"user"));
    assert!(fixture_types.contains(&"reasoning"));
    assert!(fixture_types.contains(&"assistant"));
    assert!(fixture_types.contains(&"tool_result"));

    let temp_dir = TempDir::new().expect("temp dir");
    let writer = GrokSessionWriter::new();
    let timeline = create_comprehensive_grok_timeline(temp_dir.path());

    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate session");

    let generated = parse_grok_session(&content.bytes);
    let generated_types: Vec<&str> = generated
        .iter()
        .map(|entry| entry.get("type").and_then(|v| v.as_str()).unwrap_or(""))
        .collect();

    for required in ["system", "user", "reasoning", "assistant", "tool_result"] {
        assert!(
            generated_types.contains(&required),
            "writer output must include entry type '{required}' like real agent files"
        );
    }

    assert_eq!(
        generated[0].get("type").and_then(|v| v.as_str()),
        Some("system")
    );

    let user_entry = generated
        .iter()
        .find(|entry| entry.get("type").and_then(|v| v.as_str()) == Some("user"))
        .expect("user entry");
    assert!(
        user_entry.get("content").is_some(),
        "user content field required"
    );

    let assistant_entry = generated
        .iter()
        .find(|entry| {
            entry.get("type").and_then(|v| v.as_str()) == Some("assistant")
                && entry.get("tool_calls").is_some()
        })
        .expect("assistant with tool_calls");
    let tool_calls = assistant_entry
        .get("tool_calls")
        .and_then(|v| v.as_array())
        .expect("tool_calls array");
    assert!(!tool_calls.is_empty());
    assert!(tool_calls[0].get("id").is_some());
    assert!(tool_calls[0].get("name").is_some());
    assert!(tool_calls[0].get("arguments").is_some());

    let tool_result = generated
        .iter()
        .find(|entry| entry.get("type").and_then(|v| v.as_str()) == Some("tool_result"))
        .expect("tool_result entry");
    assert!(tool_result.get("tool_call_id").is_some());
    assert!(tool_result.get("content").is_some());

    let parsed_fixture =
        ah_agents::grok_session::GrokSessionWriter::parse_jsonl(FIXTURE.as_bytes())
            .expect("parse fixture");
    validate_grok_session_structure(&parsed_fixture).expect("fixture structurally valid");

    let parsed_generated = ah_agents::grok_session::GrokSessionWriter::parse_jsonl(&content.bytes)
        .expect("parse generated");
    validate_grok_session_structure(&parsed_generated).expect("generated structurally valid");
}

#[test]
fn e2e_grok_inject_user_message() {
    init_logging();

    let temp_dir = TempDir::new().expect("temp dir");
    let writer = GrokSessionWriter::new();
    let timeline = create_comprehensive_grok_timeline(temp_dir.path());

    let mut content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("generate");

    let original_len = parse_grok_session(&content.bytes).len();
    writer
        .inject_message(&mut content, "Please continue from this checkpoint.")
        .expect("inject");

    let updated = parse_grok_session(&content.bytes);
    assert_eq!(updated.len(), original_len + 1);
    let last = updated.last().expect("last entry");
    assert_eq!(last.get("type").and_then(|v| v.as_str()), Some("user"));
}

#[test]
fn e2e_grok_trim_to_offset() {
    init_logging();

    let temp_dir = TempDir::new().expect("temp dir");
    let writer = GrokSessionWriter::new();
    let timeline = create_comprehensive_grok_timeline(temp_dir.path());

    let full = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .expect("full session");

    let session_file = temp_dir.path().join("chat_history.jsonl");
    std::fs::write(&session_file, &full.bytes).expect("write session");

    let trimmed = writer.trim_session_file(&session_file, 2, &timeline).expect("trim session");

    let full_entries = parse_grok_session(&full.bytes);
    let trimmed_entries = parse_grok_session(&trimmed.bytes);
    assert!(trimmed_entries.len() < full_entries.len());

    let parsed =
        ah_agents::grok_session::GrokSessionWriter::parse_jsonl(&trimmed.bytes).expect("parse");
    validate_grok_session_structure(&parsed).expect("trimmed output valid");
}

#[test]
fn e2e_grok_storage_path_pattern() {
    let writer = GrokSessionWriter::new();
    let pattern = writer.storage_pattern(Path::new("/home/user/project"));
    // Windows PathBuf uses `\` as the separator, so `.grok/sessions/`
    // doesn't appear literally in `pattern.to_string_lossy()`. Normalize
    // separators before asserting on the URL-encoded storage layout —
    // the layout is conceptually POSIX, we just want it structurally right.
    let pattern_str = pattern.to_string_lossy().replace('\\', "/");
    assert!(
        pattern_str.contains(".grok/sessions/"),
        "expected .grok/sessions/ in {pattern_str}"
    );
    assert!(
        pattern_str.contains("chat_history.jsonl"),
        "expected chat_history.jsonl in {pattern_str}"
    );
    assert!(
        pattern_str.contains("%2Fhome%2Fuser%2Fproject"),
        "expected encoded cwd in {pattern_str}"
    );
}
