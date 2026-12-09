// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session Seeding for Native TUI Mode Testing
//!
//! This module provides functionality to convert scenario timeline events into
//! agent-specific session file formats. This enables testing of session continuation
//! functionality where historical events are pre-written to a session file before
//! launching the agent with `--continue`/`--resume` flags.
//!
//! # Overview
//!
//! When a scenario contains a `sessionStart` boundary marker:
//! - Events **before** the boundary are "historical" - they represent a previous session
//! - Events **after** the boundary are "live" - they will be played back via the LLM proxy
//!
//! For native TUI agents, historical events must be written to the agent's session file
//! format before launching the agent. The agent then loads this session file with its
//! resume/continue functionality, reconstructing the conversation context.
//!
//! # Supported Agents
//!
//! - **Claude Code**: Uses JSONL format at `~/.claude/projects/<encoded-path>/<session-id>.jsonl`
//! - **OpenCode**: Session seeding not yet implemented
//! - **Codex**: Session seeding not yet implemented
//! - **Goose**: Session seeding not yet implemented
//!
//! # Example
//!
//! ```rust,ignore
//! use acp_client_runs_scenario::session_seeding::SessionSeeder;
//! use ah_scenario_format::Scenario;
//!
//! let scenario = Scenario::from_file("scenario_with_history.yaml")?;
//! let seeder = SessionSeeder::new(&working_dir);
//!
//! if let Some(session_id) = seeder.seed_claude_code_session(&scenario)? {
//!     // Launch agent with: claude --continue <session_id>
//! }
//! ```

use ah_agents::claude_code::ClaudeSessionEntry;
use ah_scenario_format::{
    ContentBlock, ResponseElement, TimelineEvent, extract_prompt_from_input_content,
};
use anyhow::{Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use tracing::{debug, info};
use uuid::Uuid;

/// Session seeding configuration and execution.
///
/// Handles conversion of scenario timeline events into agent-specific session
/// file formats for session continuation testing.
pub struct SessionSeeder {
    working_dir: PathBuf,
    /// Optional override for Claude Code version string
    claude_code_version: String,
}

impl SessionSeeder {
    /// Create a new session seeder for the given working directory.
    pub fn new(working_dir: &Path) -> Self {
        Self {
            working_dir: working_dir.to_path_buf(),
            claude_code_version: "1.0.35".to_string(),
        }
    }

    /// Seed a Claude Code session file from scenario historical events.
    ///
    /// This method:
    /// 1. Partitions the scenario timeline by the `sessionStart` boundary
    /// 2. Converts historical events to Claude Code session entries
    /// 3. Writes the session file to the appropriate location
    ///
    /// # Arguments
    ///
    /// * `scenario` - The scenario containing timeline events
    ///
    /// # Returns
    ///
    /// `Some(session_id)` if historical events were seeded, `None` if no historical events exist.
    pub fn seed_claude_code_session(
        &self,
        scenario: &ah_scenario_format::Scenario,
    ) -> Result<Option<String>> {
        let timeline = scenario.partition_by_session_start();

        if timeline.historical.is_empty() {
            debug!("No historical events to seed");
            return Ok(None);
        }

        info!(
            "Seeding Claude Code session with {} historical events",
            timeline.historical.len()
        );

        // Generate a session ID
        let session_id = Uuid::new_v4().to_string();

        // Convert historical events to session entries
        let entries = self.convert_events_to_claude_entries(&timeline.historical, &session_id)?;

        if entries.is_empty() {
            debug!("No entries generated from historical events");
            return Ok(None);
        }

        // Write the session file
        let session_file_path = self.claude_code_session_path(&session_id)?;
        self.write_jsonl_session_file(&session_file_path, &entries)?;

        info!(
            "Seeded Claude Code session: {} ({} entries)",
            session_file_path.display(),
            entries.len()
        );

        Ok(Some(session_id))
    }

    /// Get the path where Claude Code stores session files.
    ///
    /// Claude Code uses: `~/.claude/projects/<encoded-path>/<session-id>.jsonl`
    /// where path encoding replaces `/` with `-`.
    fn claude_code_session_path(&self, session_id: &str) -> Result<PathBuf> {
        let home = std::env::var("HOME").context("HOME environment variable not set")?;

        // Encode the working directory path
        // Claude Code replaces '/' with '-', keeping the leading dash
        // On Windows, also replace '\' and ':' with '-' so the encoded path
        // is not treated as having a drive prefix by PathBuf::join
        let encoded_path = self.working_dir.to_string_lossy().replace(['\\', '/', ':'], "-");

        let session_dir = PathBuf::from(&home).join(".claude").join("projects").join(&encoded_path);

        // Create the directory if it doesn't exist
        fs::create_dir_all(&session_dir).with_context(|| {
            format!(
                "Failed to create Claude Code session directory: {}",
                session_dir.display()
            )
        })?;

        Ok(session_dir.join(format!("{}.jsonl", session_id)))
    }

    /// Convert scenario timeline events to Claude Code session entries.
    fn convert_events_to_claude_entries(
        &self,
        events: &[&TimelineEvent],
        session_id: &str,
    ) -> Result<Vec<ClaudeSessionEntry>> {
        let mut entries = Vec::new();
        let cwd = self.working_dir.to_string_lossy().to_string();
        let version = self.claude_code_version.clone();

        for event in events {
            match event {
                TimelineEvent::UserInputs { user_inputs } => {
                    for input in user_inputs {
                        if let Some(text) = extract_prompt_from_input_content(&input.input) {
                            let parent_uuid =
                                entries.last().map(|e: &ClaudeSessionEntry| e.uuid.clone());
                            let entry = ClaudeSessionEntry::user_message(
                                text,
                                session_id.to_string(),
                                cwd.clone(),
                                version.clone(),
                                None, // git_branch
                                parent_uuid,
                            );
                            entries.push(entry);
                        }
                    }
                }

                TimelineEvent::LlmResponse { llm_response, .. } => {
                    for element in llm_response {
                        match element {
                            ResponseElement::Assistant { assistant } => {
                                // Collect text content from assistant steps
                                let mut text_content = String::new();
                                for step in assistant {
                                    let step_text = extract_text_from_content_block(&step.content);
                                    if !step_text.is_empty() {
                                        if !text_content.is_empty() {
                                            text_content.push('\n');
                                        }
                                        text_content.push_str(&step_text);
                                    }
                                }

                                if !text_content.is_empty() {
                                    let parent_uuid =
                                        entries.last().map(|e: &ClaudeSessionEntry| e.uuid.clone());
                                    let entry = ClaudeSessionEntry::assistant_message(
                                        text_content,
                                        session_id.to_string(),
                                        cwd.clone(),
                                        version.clone(),
                                        None, // git_branch
                                        parent_uuid,
                                        None, // model
                                    );
                                    entries.push(entry);
                                }
                            }

                            ResponseElement::AgentToolUse { agent_tool_use } => {
                                // Create tool_use entry
                                let tool_id = generate_tool_id();
                                let args = convert_yaml_args_to_json(&agent_tool_use.args);

                                let parent_uuid =
                                    entries.last().map(|e: &ClaudeSessionEntry| e.uuid.clone());
                                let tool_use_entry = ClaudeSessionEntry::tool_use(
                                    agent_tool_use.tool_name.clone(),
                                    tool_id.clone(),
                                    args,
                                    session_id.to_string(),
                                    cwd.clone(),
                                    version.clone(),
                                    None, // git_branch
                                    parent_uuid,
                                    None, // model
                                );
                                let tool_use_uuid = tool_use_entry.uuid.clone();
                                entries.push(tool_use_entry);

                                // Create tool_result entry
                                let result_content = agent_tool_use
                                    .result
                                    .as_ref()
                                    .map(yaml_value_to_string)
                                    .unwrap_or_default();

                                let is_error = agent_tool_use
                                    .status
                                    .as_ref()
                                    .map(|s| s == "error")
                                    .unwrap_or(false);

                                let tool_result_entry = ClaudeSessionEntry::tool_result(
                                    tool_id,
                                    result_content,
                                    is_error,
                                    session_id.to_string(),
                                    cwd.clone(),
                                    version.clone(),
                                    None, // git_branch
                                    Some(tool_use_uuid),
                                );
                                entries.push(tool_result_entry);
                            }

                            ResponseElement::ToolResult { tool_result } => {
                                // Tool results are typically part of the flow from agent_tool_use
                                // Skip standalone tool results for now (they require matching tool_use_id)
                                debug!("Skipping standalone tool_result in session seeding");
                                let _ = tool_result;
                            }

                            ResponseElement::Think { .. } => {
                                // Thinking blocks are typically not stored in session files
                                debug!("Skipping think block in session seeding");
                            }

                            ResponseElement::AgentEdits { .. } => {
                                // Agent edits don't directly map to session entries
                                debug!("Skipping agent_edits in session seeding");
                            }

                            ResponseElement::Error { error } => {
                                // Log errors but don't create entries for them
                                debug!("Skipping error in session seeding: {:?}", error);
                            }

                            ResponseElement::AgentPlan { .. } => {
                                // Plans don't directly map to session entries
                                debug!("Skipping agent_plan in session seeding");
                            }

                            ResponseElement::Usage { .. } => {
                                // A directive to the mocked PROVIDER about what
                                // the turn cost. A seeded session file records
                                // what the agent said, not what the provider
                                // billed for it.
                                debug!("Skipping usage directive in session seeding");
                            }

                            ResponseElement::Hold { .. } => {
                                // When the mocked PROVIDER delivers the
                                // response; a seeded session records none.
                                debug!("Skipping hold directive in session seeding");
                            }
                        }
                    }
                }

                TimelineEvent::AgentToolUse { agent_tool_use, .. } => {
                    // Standalone agent tool use (outside of llmResponse)
                    let tool_id = generate_tool_id();
                    let args = convert_yaml_args_to_json(&agent_tool_use.args);

                    let parent_uuid = entries.last().map(|e: &ClaudeSessionEntry| e.uuid.clone());
                    let tool_use_entry = ClaudeSessionEntry::tool_use(
                        agent_tool_use.tool_name.clone(),
                        tool_id.clone(),
                        args,
                        session_id.to_string(),
                        cwd.clone(),
                        version.clone(),
                        None, // git_branch
                        parent_uuid,
                        None, // model
                    );
                    let tool_use_uuid = tool_use_entry.uuid.clone();
                    entries.push(tool_use_entry);

                    // Create tool_result entry
                    let result_content = agent_tool_use
                        .result
                        .as_ref()
                        .map(yaml_value_to_string)
                        .unwrap_or_default();

                    let is_error =
                        agent_tool_use.status.as_ref().map(|s| s == "error").unwrap_or(false);

                    let tool_result_entry = ClaudeSessionEntry::tool_result(
                        tool_id,
                        result_content,
                        is_error,
                        session_id.to_string(),
                        cwd.clone(),
                        version.clone(),
                        None, // git_branch
                        Some(tool_use_uuid),
                    );
                    entries.push(tool_result_entry);
                }

                // Other event types don't directly map to session entries
                TimelineEvent::Initialize { .. }
                | TimelineEvent::SessionStart { .. }
                | TimelineEvent::AgentEdits { .. }
                | TimelineEvent::AgentPlan { .. }
                | TimelineEvent::SetMode { .. }
                | TimelineEvent::SetModel { .. }
                | TimelineEvent::UserCancelSession { .. }
                | TimelineEvent::AgentFileReads { .. }
                | TimelineEvent::AgentPermissionRequest { .. }
                | TimelineEvent::Assert { .. }
                | TimelineEvent::Status { .. }
                | TimelineEvent::Log { .. }
                | TimelineEvent::AdvanceMs { .. }
                | TimelineEvent::Screenshot { .. }
                | TimelineEvent::Merge { .. }
                | TimelineEvent::Complete { .. } => {
                    debug!("Skipping event type in session seeding: {:?}", event);
                }

                // Catch-all for new variants
                _ => {
                    debug!("Skipping unhandled event type in session seeding");
                }
            }
        }

        Ok(entries)
    }

    /// Write session entries to a JSONL file.
    fn write_jsonl_session_file(&self, path: &Path, entries: &[ClaudeSessionEntry]) -> Result<()> {
        let mut content = String::new();

        for entry in entries {
            let line = serde_json::to_string(entry)
                .context("Failed to serialize session entry to JSON")?;
            content.push_str(&line);
            content.push('\n');
        }

        fs::write(path, &content)
            .with_context(|| format!("Failed to write session file: {}", path.display()))?;

        debug!("Wrote {} bytes to {}", content.len(), path.display());
        Ok(())
    }
}

/// Extract text content from a ContentBlock.
fn extract_text_from_content_block(block: &ContentBlock) -> String {
    match block {
        ContentBlock::Text(text) => text.clone(),
        ContentBlock::Rich(rich) => {
            use ah_scenario_format::RichContentBlock;
            match rich {
                RichContentBlock::Text { text, .. } => text.clone(),
                _ => String::new(),
            }
        }
    }
}

/// Generate a Claude Code-style tool use ID.
fn generate_tool_id() -> String {
    let uuid_hex = Uuid::new_v4().to_string().replace('-', "");
    format!("toolu_{}", &uuid_hex[..24])
}

/// Convert YAML args hashmap to JSON Value.
fn convert_yaml_args_to_json(
    args: &std::collections::HashMap<String, serde_yaml::Value>,
) -> serde_json::Value {
    let json_map: serde_json::Map<String, serde_json::Value> =
        args.iter().map(|(k, v)| (k.clone(), yaml_to_json(v))).collect();
    serde_json::Value::Object(json_map)
}

/// Convert a YAML Value to a JSON Value.
fn yaml_to_json(value: &serde_yaml::Value) -> serde_json::Value {
    match value {
        serde_yaml::Value::Null => serde_json::Value::Null,
        serde_yaml::Value::Bool(b) => serde_json::Value::Bool(*b),
        serde_yaml::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                serde_json::Value::Number(i.into())
            } else if let Some(f) = n.as_f64() {
                serde_json::Number::from_f64(f)
                    .map(serde_json::Value::Number)
                    .unwrap_or(serde_json::Value::Null)
            } else {
                serde_json::Value::Null
            }
        }
        serde_yaml::Value::String(s) => serde_json::Value::String(s.clone()),
        serde_yaml::Value::Sequence(seq) => {
            serde_json::Value::Array(seq.iter().map(yaml_to_json).collect())
        }
        serde_yaml::Value::Mapping(map) => {
            let json_map: serde_json::Map<String, serde_json::Value> = map
                .iter()
                .filter_map(|(k, v)| k.as_str().map(|s| (s.to_string(), yaml_to_json(v))))
                .collect();
            serde_json::Value::Object(json_map)
        }
        serde_yaml::Value::Tagged(tagged) => yaml_to_json(&tagged.value),
    }
}

/// Convert a YAML value to a string for tool result content.
fn yaml_value_to_string(value: &serde_yaml::Value) -> String {
    match value {
        serde_yaml::Value::String(s) => s.clone(),
        serde_yaml::Value::Null => String::new(),
        _ => serde_yaml::to_string(value).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_generate_tool_id() {
        let id = generate_tool_id();
        assert!(id.starts_with("toolu_"));
        assert_eq!(id.len(), 6 + 24); // "toolu_" + 24 hex chars
    }

    #[test]
    fn test_yaml_to_json_primitives() {
        assert_eq!(
            yaml_to_json(&serde_yaml::Value::Null),
            serde_json::Value::Null
        );
        assert_eq!(
            yaml_to_json(&serde_yaml::Value::Bool(true)),
            serde_json::Value::Bool(true)
        );
        assert_eq!(
            yaml_to_json(&serde_yaml::Value::String("test".into())),
            serde_json::Value::String("test".into())
        );
    }

    #[test]
    fn test_session_seeder_path() -> Result<()> {
        let temp_dir = TempDir::new()?;
        let seeder = SessionSeeder::new(temp_dir.path());

        let path = seeder.claude_code_session_path("test-session-123")?;

        // Verify path structure
        // Use forward-slash normalization for cross-platform comparison
        let path_str = path.to_string_lossy().replace('\\', "/");
        assert!(
            path_str.contains(".claude/projects/"),
            "Expected path to contain '.claude/projects/', got: {}",
            path_str
        );
        assert!(path_str.ends_with("test-session-123.jsonl"));

        Ok(())
    }
}
