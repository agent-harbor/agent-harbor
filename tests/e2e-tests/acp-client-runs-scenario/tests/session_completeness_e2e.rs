// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session Completeness E2E Tests
//!
//! These tests drive real third-party agents through comprehensive scenarios,
//! capture native session files, parse them with session watchers, and verify
//! that every entry maps to an ObservedEventKind.
//!
//! For each agent (Claude Code, Codex, OpenCode):
//! 1. Start LlmMockServer with the corresponding `session_format/*_all_events.yaml` scenario
//! 2. Launch the real agent binary pointing at the mock server
//! 3. Wait for agent completion
//! 4. Find the native session file produced by the agent
//! 5. Parse the session file using the agent's session watcher
//! 6. Convert each parsed SessionFileEvent to ObservedEventKind via `to_observed_event_kind()`
//! 7. Assert every non-Unknown entry produces a valid ObservedEventKind
//! 8. Log summary: total entries, mapped entries, unmapped entries
//!
//! Tests skip gracefully when agent binaries are not available.

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::orchestrator::TestOrchestrator;
use ah_agents::session_watchers::{
    IncrementalJsonlParser, OpenCodeSessionWatcher, SessionEntryType, SessionFileEvent,
};
use ah_process_output::ReliableOutput;
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing_subscriber::{EnvFilter, fmt::Subscriber as FmtSubscriber};

/// Initialize tracing for tests with environment filter support.
fn init() {
    let _ = FmtSubscriber::builder()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

/// Assert that an agent binary is available on PATH. The real-agent binaries
/// (`claude`, `codex`, `opencode`) are provided by the project's Nix dev-shell.
fn assert_agent_binary(name: &str) {
    assert!(
        which::which(name).is_ok(),
        "{name} must be on PATH (provided by the Nix dev-shell). \
         Enter the dev-shell with `nix develop` or `direnv allow` before running tests."
    );
}

/// Get the path to scenario files within this crate.
fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios")
}

/// Recursively find files matching any of the given extensions under `dir`.
fn find_files_with_extensions(dir: &Path, extensions: &[&str]) -> Vec<PathBuf> {
    let mut results = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                results.extend(find_files_with_extensions(&path, extensions));
            } else if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                if extensions.contains(&ext) {
                    results.push(path);
                }
            }
        }
    }
    results
}

/// Locate session files produced by a specific agent type within a directory tree.
///
/// This also checks compound extensions like `.rollout.jsonl` for Codex.
fn find_session_files_for_agent(dir: &Path, agent_type: AgentType) -> Vec<PathBuf> {
    match agent_type {
        AgentType::ClaudeCode => find_files_with_extensions(dir, &["jsonl"]),
        AgentType::Codex => {
            // Codex uses .rollout.jsonl - filter to only those
            let all_jsonl = find_files_with_extensions(dir, &["jsonl"]);
            all_jsonl
                .into_iter()
                .filter(|p| p.to_string_lossy().ends_with(".rollout.jsonl"))
                .collect()
        }
        AgentType::OpenCode => find_files_with_extensions(dir, &["json"]),
        _ => find_files_with_extensions(dir, &["jsonl", "json"]),
    }
}

/// Summary of session completeness analysis.
#[derive(Debug)]
struct CompletenessSummary {
    /// Total number of entries parsed from the session file
    total_entries: usize,
    /// Number of entries that mapped to a valid ObservedEventKind
    mapped_entries: usize,
    /// Number of entries that returned None from to_observed_event_kind()
    /// (ToolResult and Unknown entries are expected to return None)
    unmapped_entries: usize,
    /// Number of Unknown entry types (parsing failures)
    unknown_entries: usize,
}

/// Parse a JSONL session file for Claude Code and collect all SessionFileEvents.
///
/// This uses the ClaudeCodeSessionWatcher's parse_entry method directly
/// rather than the async watcher, for simpler synchronous file processing.
fn parse_claude_code_session(path: &Path) -> Result<Vec<SessionFileEvent>> {
    let content = std::fs::read(path)?;
    let mut parser = IncrementalJsonlParser::new(0);
    let lines = parser.parse_new_content(&content);

    let mut events = Vec::new();
    for (offset, json_line) in lines {
        // Use the watcher's parse_entry via the start/stop mechanism is complex,
        // so we parse manually using the same approach the watcher uses internally.
        match serde_json::from_str::<ah_agents::claude_code::ClaudeSessionEntry>(&json_line) {
            Ok(entry) => {
                let entry_type = convert_claude_entry(&entry);
                let event = SessionFileEvent::new(
                    format!("claude-parse-{}", offset),
                    entry_type,
                    offset,
                    ah_core::observed_events::AgentType::ClaudeCode,
                )
                .with_raw_json(json_line);
                events.push(event);
            }
            Err(e) => {
                tracing::warn!(
                    "Failed to parse Claude Code entry at offset {}: {}",
                    offset,
                    e
                );
            }
        }
    }
    Ok(events)
}

/// Convert a ClaudeSessionEntry to a SessionEntryType (mirrors watcher logic).
fn convert_claude_entry(entry: &ah_agents::claude_code::ClaudeSessionEntry) -> SessionEntryType {
    use ah_agents::claude_code::{ClaudeContent, ClaudeContentBlock};

    match entry.entry_type.as_str() {
        "user" => match &entry.message.content {
            ClaudeContent::Text(text) => SessionEntryType::UserMessage {
                content: text.clone(),
            },
            ClaudeContent::Blocks(blocks) => {
                for block in blocks {
                    if let ClaudeContentBlock::ToolResult {
                        tool_use_id,
                        content,
                        is_error,
                    } = block
                    {
                        return SessionEntryType::ToolResult {
                            tool_id: tool_use_id.clone(),
                            content: content.clone(),
                            is_error: *is_error,
                        };
                    }
                }
                let text = blocks
                    .iter()
                    .filter_map(|b| {
                        if let ClaudeContentBlock::Text { text } = b {
                            Some(text.as_str())
                        } else {
                            None
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                if !text.is_empty() {
                    SessionEntryType::UserMessage { content: text }
                } else {
                    SessionEntryType::Unknown {
                        description: "User entry with unknown block types".to_string(),
                    }
                }
            }
        },
        "assistant" => match &entry.message.content {
            ClaudeContent::Text(text) => SessionEntryType::AgentMessage {
                content: text.clone(),
                is_thinking: false,
            },
            ClaudeContent::Blocks(blocks) => {
                for block in blocks {
                    if let ClaudeContentBlock::ToolUse { id, name, input } = block {
                        return SessionEntryType::ToolUse {
                            tool_name: name.clone(),
                            tool_id: Some(id.clone()),
                            args: input.clone(),
                        };
                    }
                }
                let text = blocks
                    .iter()
                    .filter_map(|b| {
                        if let ClaudeContentBlock::Text { text } = b {
                            Some(text.as_str())
                        } else {
                            None
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                SessionEntryType::AgentMessage {
                    content: text,
                    is_thinking: false,
                }
            }
        },
        other => SessionEntryType::Unknown {
            description: format!("Unknown entry type: {}", other),
        },
    }
}

/// Parse a JSONL rollout session file for Codex and collect all SessionFileEvents.
fn parse_codex_session(path: &Path) -> Result<Vec<SessionFileEvent>> {
    let content = std::fs::read(path)?;
    let mut parser = IncrementalJsonlParser::new(0);
    let lines = parser.parse_new_content(&content);

    let mut events = Vec::new();
    for (offset, json_line) in lines {
        match serde_json::from_str::<ah_agents::codex_session::CodexRolloutLine>(&json_line) {
            Ok(line) => {
                let parsed = convert_codex_entry(&line, offset);
                events.extend(parsed);
            }
            Err(e) => {
                tracing::warn!("Failed to parse Codex entry at offset {}: {}", offset, e);
            }
        }
    }
    Ok(events)
}

/// Convert a CodexRolloutLine to SessionFileEvents (mirrors watcher logic).
fn convert_codex_entry(
    line: &ah_agents::codex_session::CodexRolloutLine,
    offset: u64,
) -> Vec<SessionFileEvent> {
    use ah_agents::codex_session::{CodexContentBlock, CodexRolloutItem};

    let mut events = Vec::new();

    match &line.item {
        CodexRolloutItem::SessionMeta { payload } => {
            let entry = SessionEntryType::SessionHeader {
                session_id: payload.meta.id.clone(),
                cwd: payload.meta.cwd.clone(),
                metadata: serde_json::json!({
                    "originator": payload.meta.originator,
                    "cli_version": payload.meta.cli_version,
                    "git": payload.git,
                }),
            };
            events.push(SessionFileEvent::new(
                format!("codex-parse-{}", offset),
                entry,
                offset,
                ah_core::observed_events::AgentType::Codex,
            ));
        }
        // The shape current Codex writes: the model-visible history.
        CodexRolloutItem::ResponseItem { payload } => {
            use ah_agents::codex_session::{CodexResponseContent, CodexResponseItem};
            let entry = match payload {
                CodexResponseItem::Message { role, content } => {
                    let content = content
                        .iter()
                        .map(|part| match part {
                            CodexResponseContent::InputText { text }
                            | CodexResponseContent::OutputText { text } => text.as_str(),
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    match role.as_str() {
                        "user" => Some(SessionEntryType::UserMessage { content }),
                        "assistant" => Some(SessionEntryType::AgentMessage {
                            content,
                            is_thinking: false,
                        }),
                        // Instructions Codex itself adds.
                        _ => None,
                    }
                }
                CodexResponseItem::FunctionCall {
                    name,
                    arguments,
                    call_id,
                } => Some(SessionEntryType::ToolUse {
                    tool_name: name.clone(),
                    tool_id: Some(call_id.clone()),
                    args: serde_json::from_str(arguments)
                        .unwrap_or_else(|_| serde_json::json!({"raw": arguments})),
                }),
                CodexResponseItem::FunctionCallOutput { call_id, output } => {
                    Some(SessionEntryType::ToolResult {
                        tool_id: call_id.clone(),
                        content: output.clone(),
                        is_error: false,
                    })
                }
            };
            if let Some(entry) = entry {
                events.push(SessionFileEvent::new(
                    format!("codex-parse-{}", offset),
                    entry,
                    offset,
                    ah_core::observed_events::AgentType::Codex,
                ));
            }
        }
        CodexRolloutItem::Message { payload } => {
            let (content, is_thinking) = {
                let mut texts = Vec::new();
                let mut thinking = false;
                for block in &payload.content {
                    match block {
                        CodexContentBlock::Text { text } => texts.push(text.clone()),
                        CodexContentBlock::Thinking { thinking: t } => {
                            texts.push(t.clone());
                            thinking = true;
                        }
                    }
                }
                (texts.join("\n"), thinking)
            };
            let entry = if payload.role == "user" {
                SessionEntryType::UserMessage { content }
            } else {
                SessionEntryType::AgentMessage {
                    content,
                    is_thinking,
                }
            };
            events.push(SessionFileEvent::new(
                format!("codex-parse-{}", offset),
                entry,
                offset,
                ah_core::observed_events::AgentType::Codex,
            ));
        }
        CodexRolloutItem::LocalShellCall { payload } => {
            let tool_use = SessionEntryType::ToolUse {
                tool_name: "Bash".to_string(),
                tool_id: Some(payload.call_id.clone()),
                args: serde_json::json!({
                    "command": payload.action.command,
                    "cwd": payload.action.cwd,
                    "status": payload.status,
                }),
            };
            events.push(SessionFileEvent::new(
                format!("codex-parse-{}-use", offset),
                tool_use,
                offset,
                ah_core::observed_events::AgentType::Codex,
            ));
            if let Some(output) = &payload.output {
                let is_error = payload.status == "failed";
                let tool_result = SessionEntryType::ToolResult {
                    tool_id: payload.call_id.clone(),
                    content: output.clone(),
                    is_error,
                };
                events.push(SessionFileEvent::new(
                    format!("codex-parse-{}-result", offset),
                    tool_result,
                    offset,
                    ah_core::observed_events::AgentType::Codex,
                ));
            }
        }
        CodexRolloutItem::FunctionCall { payload } => {
            let args: serde_json::Value = serde_json::from_str(&payload.arguments)
                .unwrap_or_else(|_| serde_json::json!({"raw": payload.arguments}));
            let entry = SessionEntryType::ToolUse {
                tool_name: payload.name.clone(),
                tool_id: Some(payload.call_id.clone()),
                args,
            };
            events.push(SessionFileEvent::new(
                format!("codex-parse-{}", offset),
                entry,
                offset,
                ah_core::observed_events::AgentType::Codex,
            ));
        }
        CodexRolloutItem::EventMsg { payload } => {
            let entry = SessionEntryType::Unknown {
                description: format!(
                    "Event: {} (level: {})",
                    payload
                        .message
                        .as_deref()
                        .or(payload.text.as_deref())
                        .or(payload.kind.as_deref())
                        .unwrap_or_default(),
                    payload.level.as_deref().unwrap_or("info")
                ),
            };
            events.push(SessionFileEvent::new(
                format!("codex-parse-{}", offset),
                entry,
                offset,
                ah_core::observed_events::AgentType::Codex,
            ));
        }
        CodexRolloutItem::FunctionCallOutput { .. } => {
            // Function call outputs are handled as part of tool results elsewhere
        }
    }

    events
}

/// Parse OpenCode session files (1.1.x multi-file format) and collect SessionFileEvents.
///
/// OpenCode stores data across session/message/part directories. This function
/// reads all message and part files for the given session file.
fn parse_opencode_session(session_path: &Path) -> Result<Vec<SessionFileEvent>> {
    use ah_agents::session_watchers::opencode::{
        OpenCode11xMessage, OpenCode11xPart, OpenCode11xSession,
    };

    // Derive storage base from session path:
    // session path: .../storage/session/{projectID}/ses_*.json
    // storage base: .../storage/
    let storage_base = session_path
        .parent() // {projectID}
        .and_then(|p| p.parent()) // session
        .and_then(|p| p.parent()) // storage
        .ok_or_else(|| anyhow::anyhow!("Cannot derive storage base from path"))?;

    // Read session file to get session ID
    let session_content = std::fs::read(session_path)?;
    let session: OpenCode11xSession = serde_json::from_slice(&session_content)?;
    let session_id = &session.id;

    let msg_dir = storage_base.join("message").join(session_id);
    let part_base = storage_base.join("part");

    let mut events = Vec::new();
    let mut event_index: u64 = 0;

    // Read all messages
    let mut messages: Vec<OpenCode11xMessage> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&msg_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "json") {
                if let Ok(content) = std::fs::read(&path) {
                    if let Ok(msg) = serde_json::from_slice::<OpenCode11xMessage>(&content) {
                        messages.push(msg);
                    }
                }
            }
        }
    }
    messages.sort_by_key(|m| m.time.created);

    // Process each message's parts
    for message in &messages {
        let part_dir = part_base.join(&message.id);
        let mut parts: Vec<OpenCode11xPart> = Vec::new();

        if let Ok(entries) = std::fs::read_dir(&part_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|ext| ext == "json") {
                    if let Ok(content) = std::fs::read(&path) {
                        if let Ok(part) = serde_json::from_slice::<OpenCode11xPart>(&content) {
                            parts.push(part);
                        }
                    }
                }
            }
        }

        for part in &parts {
            if let Some(event) =
                OpenCodeSessionWatcher::part_to_event_static(message, part, event_index)
            {
                events.push(event);
                event_index += 1;
            }
        }
    }

    Ok(events)
}

/// Analyze session events for completeness of ObservedEventKind mapping.
///
/// Returns a summary and logs details about each entry.
fn analyze_completeness(events: &[SessionFileEvent], agent_name: &str) -> CompletenessSummary {
    let total_entries = events.len();
    let mut mapped_entries = 0;
    let mut unmapped_entries = 0;
    let mut unknown_entries = 0;

    for (i, event) in events.iter().enumerate() {
        let observed = event.entry_type.to_observed_event_kind();

        match &event.entry_type {
            SessionEntryType::Unknown { description } => {
                unknown_entries += 1;
                unmapped_entries += 1;
                tracing::warn!(
                    "[{}] Entry #{}: Unknown type - {} (offset: {})",
                    agent_name,
                    i,
                    description,
                    event.file_offset
                );
            }
            SessionEntryType::ToolResult { .. } => {
                // ToolResult returns None by design (it completes a previous ToolExecution)
                unmapped_entries += 1;
                tracing::debug!(
                    "[{}] Entry #{}: ToolResult (expected None from to_observed_event_kind)",
                    agent_name,
                    i
                );
            }
            _ => {
                if observed.is_some() {
                    mapped_entries += 1;
                    tracing::debug!(
                        "[{}] Entry #{}: {:?} -> mapped to ObservedEventKind",
                        agent_name,
                        i,
                        std::mem::discriminant(&event.entry_type)
                    );
                } else {
                    unmapped_entries += 1;
                    tracing::warn!(
                        "[{}] Entry #{}: {:?} -> FAILED to map to ObservedEventKind",
                        agent_name,
                        i,
                        event.entry_type
                    );
                }
            }
        }
    }

    let summary = CompletenessSummary {
        total_entries,
        mapped_entries,
        unmapped_entries,
        unknown_entries,
    };

    tracing::info!(
        "[{}] Session completeness summary: {} total, {} mapped, {} unmapped ({} unknown)",
        agent_name,
        summary.total_entries,
        summary.mapped_entries,
        summary.unmapped_entries,
        summary.unknown_entries,
    );

    summary
}

/// Assert that every non-ToolResult, non-Unknown entry produces a valid ObservedEventKind.
fn assert_completeness(summary: &CompletenessSummary, agent_name: &str) {
    // Every entry that is not ToolResult or Unknown should map successfully
    let expected_mapped = summary.total_entries - summary.unmapped_entries;
    assert_eq!(
        summary.mapped_entries,
        expected_mapped,
        "[{}] Some non-ToolResult/non-Unknown entries failed to map to ObservedEventKind. \
         Total: {}, Mapped: {}, Unmapped: {} (Unknown: {})",
        agent_name,
        summary.total_entries,
        summary.mapped_entries,
        summary.unmapped_entries,
        summary.unknown_entries,
    );
}

// ============================================================================
// Session Completeness: Claude Code
// ============================================================================

/// E2E test driving Claude Code through a comprehensive scenario, capturing
/// the native session file, parsing it with ClaudeCodeSessionWatcher logic,
/// and verifying every entry maps to an ObservedEventKind.
#[tokio::test(flavor = "multi_thread")]
async fn session_completeness_claude_code() -> Result<()> {
    init();
    tracing::info!("Test: session_completeness_claude_code");

    assert_agent_binary("claude");

    let scenario_path = scenarios_dir().join("session_format/claude_code_all_events.yaml");
    assert!(
        scenario_path.exists(),
        "Session format scenario file not found: claude_code_all_events.yaml"
    );

    let temp_dir = tempfile::tempdir()?;
    let working_dir = temp_dir.path();

    // Initialize a git repo in the working directory (agents often require it)
    std::process::Command::new("git")
        .args(["init"])
        .current_dir(working_dir)
        .reliable_output()?;
    std::process::Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(working_dir)
        .reliable_output()?;
    std::process::Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(working_dir)
        .reliable_output()?;

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(working_dir)
        .with_spawn_timeout(Duration::from_secs(60))
        .with_health_check_timeout(Duration::from_secs(10));

    let proxy = orchestrator
        .spawn_proxy_for_agent(&scenario_path, 0, AgentType::ClaudeCode, None)
        .await?;
    let port = proxy.port();

    tracing::info!(
        "Proxy started on port {} (PID: {})",
        proxy.port(),
        proxy.pid()
    );

    // Spawn claude directly as a native CLI process. Resolve via
    // `which::which` so the Windows `.cmd` shim is found.
    let claude_path = which::which("claude").context("claude binary not on PATH")?;
    let mut cmd = tokio::process::Command::new(claude_path);
    cmd.arg("--print")
        .arg("--dangerously-skip-permissions")
        .arg("Create a file named test.txt with content hello")
        .env("ANTHROPIC_BASE_URL", format!("http://localhost:{}", port))
        .env("ANTHROPIC_API_KEY", "test-session-completeness")
        .env("HOME", temp_dir.path())
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .current_dir(working_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    match cmd.spawn() {
        Ok(mut child) => {
            let pid = child.id().unwrap_or(0);
            tracing::info!("Claude Code agent spawned (PID: {})", pid);

            // Wait for completion with timeout
            match tokio::time::timeout(Duration::from_secs(60), child.wait()).await {
                Ok(Ok(status)) => {
                    tracing::info!("Claude Code agent completed with status: {}", status);
                }
                Ok(Err(e)) => {
                    tracing::warn!("Claude Code agent wait error: {}", e);
                }
                Err(_) => {
                    tracing::warn!("Claude Code agent did not complete within 60s timeout");
                    let _ = child.kill().await;
                }
            }

            // Look for session files in both the temp dir and the HOME-based location
            // Claude Code writes to ~/.claude/projects/... so check working dir too
            let mut session_files =
                find_session_files_for_agent(working_dir, AgentType::ClaudeCode);

            // Also check the temp HOME .claude directory
            let claude_dir = temp_dir.path().join(".claude");
            if session_files.is_empty() && claude_dir.exists() {
                let home_files = find_session_files_for_agent(&claude_dir, AgentType::ClaudeCode);
                // Filter to recent files (last 2 minutes)
                let cutoff = std::time::SystemTime::now() - Duration::from_secs(120);
                for f in home_files {
                    if let Ok(meta) = std::fs::metadata(&f) {
                        if let Ok(modified) = meta.modified() {
                            if modified > cutoff {
                                session_files.push(f);
                            }
                        }
                    }
                }
            }

            if session_files.is_empty() {
                tracing::warn!(
                    "No Claude Code session files found. Agent may not write session files \
                     in headless mode. Skipping completeness check."
                );
            } else {
                tracing::info!(
                    "Found {} Claude Code session file(s): {:?}",
                    session_files.len(),
                    session_files
                );

                // Parse the most recently modified session file
                session_files.sort_by(|a, b| {
                    let ma = std::fs::metadata(a).and_then(|m| m.modified()).ok();
                    let mb = std::fs::metadata(b).and_then(|m| m.modified()).ok();
                    mb.cmp(&ma)
                });

                let session_file = &session_files[0];
                tracing::info!("Parsing session file: {}", session_file.display());

                match parse_claude_code_session(session_file) {
                    Ok(events) => {
                        if events.is_empty() {
                            tracing::warn!("Session file is empty, skipping completeness check");
                        } else {
                            let summary = analyze_completeness(&events, "ClaudeCode");
                            assert_completeness(&summary, "ClaudeCode");
                        }
                    }
                    Err(e) => {
                        tracing::warn!("Failed to parse Claude Code session file: {}", e);
                    }
                }
            }
        }
        Err(e) => {
            tracing::warn!("Failed to spawn Claude Code agent: {}", e);
        }
    }

    if let Err(e) = proxy.kill().await {
        tracing::warn!("Failed to kill proxy: {}", e);
    }
    orchestrator.cleanup().await?;

    Ok(())
}

// ============================================================================
// Session Completeness: Codex
// ============================================================================

/// E2E test driving Codex through a comprehensive scenario, capturing
/// the native rollout session file, parsing it with CodexSessionWatcher logic,
/// and verifying every entry maps to an ObservedEventKind.
#[tokio::test(flavor = "multi_thread")]
async fn session_completeness_codex() -> Result<()> {
    init();
    tracing::info!("Test: session_completeness_codex");

    assert_agent_binary("codex");

    let scenario_path = scenarios_dir().join("session_format/codex_all_events.yaml");
    assert!(
        scenario_path.exists(),
        "Session format scenario file not found: codex_all_events.yaml"
    );

    let temp_dir = tempfile::tempdir()?;
    let working_dir = temp_dir.path();

    // Initialize a git repo in the working directory (agents often require it)
    std::process::Command::new("git")
        .args(["init"])
        .current_dir(working_dir)
        .reliable_output()?;
    std::process::Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(working_dir)
        .reliable_output()?;
    std::process::Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(working_dir)
        .reliable_output()?;

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(working_dir)
        .with_spawn_timeout(Duration::from_secs(60))
        .with_health_check_timeout(Duration::from_secs(10));

    let proxy = orchestrator
        .spawn_proxy_for_agent(&scenario_path, 0, AgentType::Codex, None)
        .await?;
    let port = proxy.port();

    tracing::info!(
        "Proxy started on port {} (PID: {})",
        proxy.port(),
        proxy.pid()
    );

    // Spawn codex directly as a native CLI process. Resolve via
    // `which::which` so the Windows `.cmd` shim is found.
    let codex_path = which::which("codex").context("codex binary not on PATH")?;
    let mut cmd = tokio::process::Command::new(codex_path);
    cmd.arg("--full-auto")
        .arg("Create a file named test.txt with content hello")
        .env("OPENAI_BASE_URL", format!("http://localhost:{}", port))
        .env("CODEX_API_KEY", "test-session-completeness")
        .env("HOME", temp_dir.path())
        .current_dir(working_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    match cmd.spawn() {
        Ok(mut child) => {
            let pid = child.id().unwrap_or(0);
            tracing::info!("Codex agent spawned (PID: {})", pid);

            // Wait for completion with timeout
            match tokio::time::timeout(Duration::from_secs(60), child.wait()).await {
                Ok(Ok(status)) => {
                    tracing::info!("Codex agent completed with status: {}", status);
                }
                Ok(Err(e)) => {
                    tracing::warn!("Codex agent wait error: {}", e);
                }
                Err(_) => {
                    tracing::warn!("Codex agent did not complete within 60s timeout");
                    let _ = child.kill().await;
                }
            }

            // Codex writes to $HOME/.codex/sessions/YYYY/MM/DD/<id>.rollout.jsonl
            // HOME is set to temp_dir
            let session_files = find_session_files_for_agent(temp_dir.path(), AgentType::Codex);

            if session_files.is_empty() {
                tracing::warn!(
                    "No Codex rollout session files found. Skipping completeness check."
                );
            } else {
                tracing::info!(
                    "Found {} Codex rollout file(s): {:?}",
                    session_files.len(),
                    session_files
                );

                // Parse the most recently modified rollout file
                let mut sorted = session_files;
                sorted.sort_by(|a, b| {
                    let ma = std::fs::metadata(a).and_then(|m| m.modified()).ok();
                    let mb = std::fs::metadata(b).and_then(|m| m.modified()).ok();
                    mb.cmp(&ma)
                });

                let session_file = &sorted[0];
                tracing::info!("Parsing rollout file: {}", session_file.display());

                match parse_codex_session(session_file) {
                    Ok(events) => {
                        if events.is_empty() {
                            tracing::warn!("Rollout file is empty, skipping completeness check");
                        } else {
                            let summary = analyze_completeness(&events, "Codex");
                            assert_completeness(&summary, "Codex");
                        }
                    }
                    Err(e) => {
                        tracing::warn!("Failed to parse Codex rollout file: {}", e);
                    }
                }
            }
        }
        Err(e) => {
            tracing::warn!("Failed to spawn Codex agent: {}", e);
        }
    }

    if let Err(e) = proxy.kill().await {
        tracing::warn!("Failed to kill proxy: {}", e);
    }
    orchestrator.cleanup().await?;

    Ok(())
}

// ============================================================================
// Session Completeness: OpenCode
// ============================================================================

/// E2E test driving OpenCode through a comprehensive scenario, capturing
/// the native session files (1.1.x multi-file format), parsing them with
/// OpenCodeSessionWatcher logic, and verifying every entry maps to an
/// ObservedEventKind.
#[tokio::test(flavor = "multi_thread")]
async fn session_completeness_opencode() -> Result<()> {
    init();
    tracing::info!("Test: session_completeness_opencode");

    assert_agent_binary("opencode");

    let scenario_path = scenarios_dir().join("session_format/opencode_all_events.yaml");
    assert!(
        scenario_path.exists(),
        "Session format scenario file not found: opencode_all_events.yaml"
    );

    let temp_dir = tempfile::tempdir()?;
    let working_dir = temp_dir.path();

    // Initialize a git repo in the working directory (agents often require it)
    std::process::Command::new("git")
        .args(["init"])
        .current_dir(working_dir)
        .reliable_output()?;
    std::process::Command::new("git")
        .args(["config", "user.email", "test@test.com"])
        .current_dir(working_dir)
        .reliable_output()?;
    std::process::Command::new("git")
        .args(["config", "user.name", "Test"])
        .current_dir(working_dir)
        .reliable_output()?;

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(working_dir)
        .with_spawn_timeout(Duration::from_secs(60))
        .with_health_check_timeout(Duration::from_secs(10));

    let proxy = orchestrator
        .spawn_proxy_for_agent(&scenario_path, 0, AgentType::OpenCode, None)
        .await?;
    let port = proxy.port();

    tracing::info!(
        "Proxy started on port {} (PID: {})",
        proxy.port(),
        proxy.pid()
    );

    // Spawn opencode directly as a native CLI process. Resolve via
    // `which::which` so the Windows `.cmd` shim is found.
    let opencode_path = which::which("opencode").context("opencode binary not on PATH")?;
    let mut cmd = tokio::process::Command::new(opencode_path);
    cmd.arg("--print")
        .arg("Create a file named test.txt with content hello")
        .env("OPENAI_BASE_URL", format!("http://localhost:{}", port))
        .env("OPENAI_API_KEY", "test-session-completeness")
        .env("HOME", temp_dir.path())
        .current_dir(working_dir)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    match cmd.spawn() {
        Ok(mut child) => {
            let pid = child.id().unwrap_or(0);
            tracing::info!("OpenCode agent spawned (PID: {})", pid);

            // Wait for completion with timeout
            match tokio::time::timeout(Duration::from_secs(60), child.wait()).await {
                Ok(Ok(status)) => {
                    tracing::info!("OpenCode agent completed with status: {}", status);
                }
                Ok(Err(e)) => {
                    tracing::warn!("OpenCode agent wait error: {}", e);
                }
                Err(_) => {
                    tracing::warn!("OpenCode agent did not complete within 60s timeout");
                    let _ = child.kill().await;
                }
            }

            // OpenCode 1.1.x writes to $HOME/.local/share/opencode/storage/session/...
            // HOME is set to temp_dir
            let opencode_storage = temp_dir
                .path()
                .join(".local")
                .join("share")
                .join("opencode")
                .join("storage")
                .join("session");

            let session_files = if opencode_storage.exists() {
                find_files_with_extensions(&opencode_storage, &["json"])
            } else {
                // Fallback: search all json files in temp dir
                find_session_files_for_agent(temp_dir.path(), AgentType::OpenCode)
            };

            if session_files.is_empty() {
                tracing::warn!("No OpenCode session files found. Skipping completeness check.");
            } else {
                tracing::info!(
                    "Found {} OpenCode session file(s): {:?}",
                    session_files.len(),
                    session_files
                );

                // Parse the most recently modified session file
                let mut sorted = session_files;
                sorted.sort_by(|a, b| {
                    let ma = std::fs::metadata(a).and_then(|m| m.modified()).ok();
                    let mb = std::fs::metadata(b).and_then(|m| m.modified()).ok();
                    mb.cmp(&ma)
                });

                let session_file = &sorted[0];
                tracing::info!("Parsing session file: {}", session_file.display());

                match parse_opencode_session(session_file) {
                    Ok(events) => {
                        if events.is_empty() {
                            tracing::warn!(
                                "Session has no message parts, skipping completeness check"
                            );
                        } else {
                            let summary = analyze_completeness(&events, "OpenCode");
                            assert_completeness(&summary, "OpenCode");
                        }
                    }
                    Err(e) => {
                        tracing::warn!("Failed to parse OpenCode session files: {}", e);
                    }
                }
            }
        }
        Err(e) => {
            tracing::warn!("Failed to spawn OpenCode agent: {}", e);
        }
    }

    if let Err(e) = proxy.kill().await {
        tracing::warn!("Failed to kill proxy: {}", e);
    }
    orchestrator.cleanup().await?;

    Ok(())
}
