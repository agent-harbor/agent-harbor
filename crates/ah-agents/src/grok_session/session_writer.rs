// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Grok Build CLI session writer implementation.
//!
//! Generates `chat_history.jsonl` files from [`ObservedEventTimeline`] data for
//! Agent Time Travel / session forking.

use crate::session_writer_registry::{DanglingCallHandling, WriterLoss};
use ah_core::{
    AgentSessionWriter, AgentType, ObservedEventKind, ObservedEventTimeline, Result as AhResult,
    SessionFileContent, SessionMetadata,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// MIME type for JSONL files.
const JSONL_MIME_TYPE: &str = "application/x-jsonlines";

/// File name for Grok chat history (not just extension).
const CHAT_HISTORY_FILE: &str = "chat_history.jsonl";

/// Default system prompt written as the first JSONL line.
const DEFAULT_SYSTEM_PROMPT: &str = "You are Grok, a helpful AI assistant.";

/// Default Grok model identifier when metadata does not specify one.
#[cfg(test)]
const DEFAULT_MODEL_ID: &str = ah_domain_types::model_defaults::XAI;

// ============================================================================
// Data Structures for Grok chat_history.jsonl Format
// ============================================================================

/// A single line in `chat_history.jsonl` (parsed representation).
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct GrokChatEntry {
    /// Entry discriminator: system, user, reasoning, assistant, tool_result
    #[serde(rename = "type")]
    pub entry_type: String,
    /// System/assistant/tool_result string content
    #[serde(default)]
    pub content: Option<String>,
    /// User content blocks (normalized from the `content` array field)
    #[serde(default)]
    pub content_blocks: Option<Vec<GrokContentBlock>>,
    /// Reasoning block identifier
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Reasoning summary blocks
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<Vec<GrokReasoningSummary>>,
    /// Encrypted reasoning payload (opaque to AH)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encrypted_content: Option<String>,
    /// Reasoning completion status
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Assistant tool invocations
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<GrokToolCall>>,
    /// Model identifier on assistant entries
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    /// Model fingerprint on assistant entries
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_fingerprint: Option<String>,
    /// Tool result correlation key
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Whether a tool result represents an error
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
}

/// Text block within user content.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GrokContentBlock {
    #[serde(rename = "type")]
    pub block_type: String,
    pub text: String,
}

/// Summary block within reasoning entries.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GrokReasoningSummary {
    #[serde(rename = "type")]
    pub block_type: String,
    pub text: String,
}

/// Tool call requested by the assistant.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GrokToolCall {
    pub id: String,
    pub name: String,
    /// JSON-encoded arguments string (Grok stores arguments as a string)
    pub arguments: String,
}

// ============================================================================
// Grok Session Writer
// ============================================================================

/// Grok Build CLI session writer implementation.
#[derive(Debug, Clone, Default)]
pub struct GrokSessionWriter {
    system_prompt: String,
}

impl GrokSessionWriter {
    /// What this writer loses of the history the model receives
    /// ([`crate::session_writer_registry::production_writer_fidelity`]): it keeps thinking as a
    /// reasoning entry and skips the observed side effects that map to no entry.
    pub const HISTORY_LOSSES: &'static [WriterLoss] = &[
        WriterLoss::FileModification,
        WriterLoss::TerminalCommand,
        WriterLoss::SubAgentBoundary,
        WriterLoss::LlmRequest,
        WriterLoss::DanglingToolCall,
    ];

    /// How this writer handles a dangling tool call (`ToolResult::no_result`).
    /// The registry declares no dangling-call behavior for Grok Build
    /// (`NotApplicable`), and no source establishes the form Grok Build
    /// records for an interrupted call (`specs/3rd-Party-Agents/Grok-Build.md`
    /// documents `tool_result` lines for completed tools only), so the writer
    /// drops the call and reports the loss. It never writes a result the tool
    /// did not produce.
    pub const DANGLING_TOOL_CALLS: DanglingCallHandling = DanglingCallHandling::Dropped;

    /// Create a new Grok session writer with the default system prompt.
    pub fn new() -> Self {
        Self {
            system_prompt: DEFAULT_SYSTEM_PROMPT.to_string(),
        }
    }

    /// Create a writer with a custom system prompt.
    pub fn with_system_prompt(system_prompt: impl Into<String>) -> Self {
        Self {
            system_prompt: system_prompt.into(),
        }
    }

    fn serialize_entry_value(entry: &Value) -> std::result::Result<String, serde_json::Error> {
        let mut json = serde_json::to_string(entry)?;
        json.push('\n');
        Ok(json)
    }

    fn system_entry_value(&self) -> Value {
        serde_json::json!({
            "type": "system",
            "content": self.system_prompt,
        })
    }

    fn user_entry_value(content: &str) -> Value {
        serde_json::json!({
            "type": "user",
            "content": [{
                "type": "text",
                "text": content,
            }],
        })
    }

    fn reasoning_entry_value(content: &str) -> Value {
        serde_json::json!({
            "type": "reasoning",
            "id": generate_reasoning_id(),
            "summary": [{
                "type": "summary_text",
                "text": content,
            }],
            "encrypted_content": generate_encrypted_placeholder(),
            "status": "completed",
        })
    }

    fn assistant_text_entry_value(content: &str, model_id: &str) -> Value {
        serde_json::json!({
            "type": "assistant",
            "content": content,
            "model_id": model_id,
            "model_fingerprint": generate_model_fingerprint(),
        })
    }

    fn assistant_tool_entry_value(
        preamble: Option<&str>,
        tool_name: &str,
        args: &Value,
        tool_call_id: &str,
        model_id: &str,
    ) -> Value {
        let arguments = serde_json::to_string(args).unwrap_or_else(|_| "{}".to_string());
        let content = preamble
            .map(|text| {
                if text.ends_with('\n') {
                    text.to_string()
                } else {
                    format!("{text}\n")
                }
            })
            .unwrap_or_default();

        let mut entry = Map::new();
        entry.insert("type".to_string(), Value::String("assistant".to_string()));
        entry.insert("content".to_string(), Value::String(content));
        entry.insert(
            "tool_calls".to_string(),
            serde_json::json!([{
                "id": tool_call_id,
                "name": tool_name,
                "arguments": arguments,
            }]),
        );
        entry.insert("model_id".to_string(), Value::String(model_id.to_string()));
        entry.insert(
            "model_fingerprint".to_string(),
            Value::String(generate_model_fingerprint()),
        );
        Value::Object(entry)
    }

    fn tool_result_entry_value(tool_call_id: &str, content: &str, is_error: bool) -> Value {
        let mut entry = serde_json::json!({
            "type": "tool_result",
            "tool_call_id": tool_call_id,
            "content": content,
        });
        if is_error {
            entry
                .as_object_mut()
                .expect("tool_result object")
                .insert("is_error".to_string(), Value::Bool(true));
        }
        entry
    }

    fn parsed_entry_from_value(value: &Value) -> GrokChatEntry {
        let entry_type =
            value.get("type").and_then(|v| v.as_str()).unwrap_or("unknown").to_string();

        let content = value.get("content").and_then(|v| v.as_str()).map(str::to_string);

        let content_blocks = value.get("content").and_then(|v| v.as_array()).map(|blocks| {
            blocks
                .iter()
                .filter_map(|block| {
                    Some(GrokContentBlock {
                        block_type: block.get("type")?.as_str()?.to_string(),
                        text: block.get("text")?.as_str()?.to_string(),
                    })
                })
                .collect()
        });

        let summary = value.get("summary").and_then(|v| serde_json::from_value(v.clone()).ok());

        let tool_calls =
            value.get("tool_calls").and_then(|v| serde_json::from_value(v.clone()).ok());

        GrokChatEntry {
            entry_type,
            content,
            content_blocks,
            id: value.get("id").and_then(|v| v.as_str()).map(str::to_string),
            summary,
            encrypted_content: value
                .get("encrypted_content")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            status: value.get("status").and_then(|v| v.as_str()).map(str::to_string),
            tool_calls,
            model_id: value.get("model_id").and_then(|v| v.as_str()).map(str::to_string),
            model_fingerprint: value
                .get("model_fingerprint")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            tool_call_id: value.get("tool_call_id").and_then(|v| v.as_str()).map(str::to_string),
            is_error: value.get("is_error").and_then(|v| v.as_bool()),
        }
    }

    fn model_id(session_metadata: &SessionMetadata) -> String {
        session_metadata
            .model
            .clone()
            .unwrap_or_else(|| ah_domain_types::model_defaults::provider_model("xai"))
    }

    fn events_to_values(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        session_metadata: &SessionMetadata,
    ) -> Vec<Value> {
        let model_id = Self::model_id(session_metadata);
        let mut entries = vec![self.system_entry_value()];

        for event in timeline.events.iter().take(up_to_event_index) {
            match &event.kind {
                ObservedEventKind::UserMessage { content } => {
                    entries.push(Self::user_entry_value(content));
                }
                ObservedEventKind::AgentMessage {
                    content,
                    is_thinking,
                } => {
                    if *is_thinking {
                        entries.push(Self::reasoning_entry_value(content));
                    } else {
                        entries.push(Self::assistant_text_entry_value(content, &model_id));
                    }
                }
                // A dangling call is dropped (`Self::DANGLING_TOOL_CALLS`).
                ObservedEventKind::ToolExecution { result, .. } if result.is_no_result() => {}
                ObservedEventKind::ToolExecution {
                    tool_name,
                    args,
                    result,
                    ..
                } => {
                    let tool_call_id = generate_tool_call_id();
                    entries.push(Self::assistant_tool_entry_value(
                        None,
                        tool_name,
                        args,
                        &tool_call_id,
                        &model_id,
                    ));
                    entries.push(Self::tool_result_entry_value(
                        &tool_call_id,
                        &result.content,
                        result.is_error,
                    ));
                }
                ObservedEventKind::FileModification { .. }
                | ObservedEventKind::TerminalCommand { .. }
                | ObservedEventKind::SessionInfo { .. }
                | ObservedEventKind::SubAgentStart { .. }
                | ObservedEventKind::SubAgentEnd { .. }
                | ObservedEventKind::LlmRequest { .. } => {}
            }
        }

        entries = Self::synthesize_dangling_tool_results_values(entries);
        entries
    }

    fn values_to_bytes(entries: &[Value]) -> AhResult<Vec<u8>> {
        let mut bytes = Vec::new();
        for entry in entries {
            let line = Self::serialize_entry_value(entry).map_err(|e| {
                ah_core::Error::generic(format!("Failed to serialize Grok entry: {e}"))
            })?;
            bytes.extend_from_slice(line.as_bytes());
        }
        Ok(bytes)
    }

    /// Parse `chat_history.jsonl` bytes into structured entries.
    pub fn parse_jsonl(content: &[u8]) -> std::result::Result<Vec<GrokChatEntry>, anyhow::Error> {
        let reader = BufReader::new(content);
        let mut entries = Vec::new();

        for (line_num, line_result) in reader.lines().enumerate() {
            let line = line_result?;
            if line.trim().is_empty() {
                continue;
            }

            let value: Value = serde_json::from_str(&line).map_err(|e| {
                anyhow::anyhow!("Failed to parse Grok entry at line {}: {}", line_num + 1, e)
            })?;
            entries.push(Self::parsed_entry_from_value(&value));
        }

        Ok(entries)
    }

    /// Find assistant tool_calls without matching tool_result entries.
    fn find_dangling_tool_call_ids(entries: &[GrokChatEntry]) -> Vec<(String, String, String)> {
        let mut requests: Vec<(String, String, String)> = Vec::new();
        let mut responses: std::collections::HashSet<String> = std::collections::HashSet::new();

        for entry in entries {
            if entry.entry_type == "tool_result" {
                if let Some(id) = &entry.tool_call_id {
                    responses.insert(id.clone());
                }
            }
            if entry.entry_type == "assistant" {
                if let Some(tool_calls) = &entry.tool_calls {
                    for tool_call in tool_calls {
                        requests.push((
                            tool_call.id.clone(),
                            tool_call.name.clone(),
                            tool_call.arguments.clone(),
                        ));
                    }
                }
            }
        }

        requests.into_iter().filter(|(id, _, _)| !responses.contains(id)).collect()
    }

    fn synthesize_dangling_tool_results_values(mut entries: Vec<Value>) -> Vec<Value> {
        let parsed: Vec<GrokChatEntry> =
            entries.iter().map(Self::parsed_entry_from_value).collect();
        let dangling = Self::find_dangling_tool_call_ids(&parsed);
        for (tool_call_id, _tool_name, _args) in dangling {
            entries.push(Self::tool_result_entry_value(
                &tool_call_id,
                "Tool execution was interrupted",
                true,
            ));
        }
        entries
    }

    fn trim_values(entries: &[GrokChatEntry], up_to_event_index: usize) -> Vec<Value> {
        if entries.is_empty() {
            return vec![serde_json::json!({
                "type": "system",
                "content": DEFAULT_SYSTEM_PROMPT,
            })];
        }

        let system = entries
            .first()
            .filter(|entry| entry.entry_type == "system")
            .cloned()
            .unwrap_or_else(|| GrokChatEntry {
                entry_type: "system".to_string(),
                content: Some(DEFAULT_SYSTEM_PROMPT.to_string()),
                content_blocks: None,
                id: None,
                summary: None,
                encrypted_content: None,
                status: None,
                tool_calls: None,
                model_id: None,
                model_fingerprint: None,
                tool_call_id: None,
                is_error: None,
            });

        let non_system: Vec<GrokChatEntry> = entries
            .iter()
            .skip(1)
            .filter(|entry| entry.entry_type != "system")
            .cloned()
            .collect();

        let keep_count = std::cmp::min(up_to_event_index, non_system.len());
        let mut trimmed_parsed = vec![system];
        trimmed_parsed.extend(non_system.into_iter().take(keep_count));

        let mut trimmed_values: Vec<Value> =
            trimmed_parsed.iter().map(Self::parsed_entry_to_value).collect();
        trimmed_values = Self::synthesize_dangling_tool_results_values(trimmed_values);
        trimmed_values
    }

    fn parsed_entry_to_value(entry: &GrokChatEntry) -> Value {
        match entry.entry_type.as_str() {
            "system" => serde_json::json!({
                "type": "system",
                "content": entry.content.clone().unwrap_or_default(),
            }),
            "user" => {
                let blocks = entry.content_blocks.clone().unwrap_or_default();
                if blocks.is_empty() {
                    serde_json::json!({
                        "type": "user",
                        "content": entry.content.clone().unwrap_or_default(),
                    })
                } else {
                    serde_json::json!({
                        "type": "user",
                        "content": blocks.iter().map(|block| {
                            serde_json::json!({
                                "type": block.block_type,
                                "text": block.text,
                            })
                        }).collect::<Vec<_>>(),
                    })
                }
            }
            "reasoning" => serde_json::json!({
                "type": "reasoning",
                "id": entry.id,
                "summary": entry.summary,
                "encrypted_content": entry.encrypted_content,
                "status": entry.status,
            }),
            "assistant" => {
                let mut obj = Map::new();
                obj.insert("type".to_string(), Value::String("assistant".to_string()));
                if let Some(content) = &entry.content {
                    obj.insert("content".to_string(), Value::String(content.clone()));
                }
                if let Some(tool_calls) = &entry.tool_calls {
                    obj.insert(
                        "tool_calls".to_string(),
                        serde_json::to_value(tool_calls).unwrap_or(Value::Null),
                    );
                }
                if let Some(model_id) = &entry.model_id {
                    obj.insert("model_id".to_string(), Value::String(model_id.clone()));
                }
                if let Some(model_fingerprint) = &entry.model_fingerprint {
                    obj.insert(
                        "model_fingerprint".to_string(),
                        Value::String(model_fingerprint.clone()),
                    );
                }
                Value::Object(obj)
            }
            "tool_result" => {
                let mut obj = Map::new();
                obj.insert("type".to_string(), Value::String("tool_result".to_string()));
                if let Some(tool_call_id) = &entry.tool_call_id {
                    obj.insert(
                        "tool_call_id".to_string(),
                        Value::String(tool_call_id.clone()),
                    );
                }
                if let Some(content) = &entry.content {
                    obj.insert("content".to_string(), Value::String(content.clone()));
                }
                if entry.is_error == Some(true) {
                    obj.insert("is_error".to_string(), Value::Bool(true));
                }
                Value::Object(obj)
            }
            other => serde_json::json!({
                "type": other,
            }),
        }
    }
}

impl AgentSessionWriter for GrokSessionWriter {
    fn agent_type(&self) -> AgentType {
        AgentType::Grok
    }

    fn generate_session_file(
        &self,
        timeline: &ObservedEventTimeline,
        up_to_event_index: usize,
        session_metadata: &SessionMetadata,
    ) -> AhResult<SessionFileContent> {
        if up_to_event_index > timeline.len() {
            return Err(ah_core::Error::generic(format!(
                "Event index {up_to_event_index} is out of bounds (timeline has {} events)",
                timeline.len()
            )));
        }

        let entries = self.events_to_values(timeline, up_to_event_index, session_metadata);
        let bytes = Self::values_to_bytes(&entries)?;
        Ok(SessionFileContent::with_auto_checksum(
            bytes,
            JSONL_MIME_TYPE,
        ))
    }

    fn trim_session_file(
        &self,
        original_path: &Path,
        up_to_event_index: usize,
        timeline: &ObservedEventTimeline,
    ) -> AhResult<SessionFileContent> {
        let content = std::fs::read(original_path).map_err(|e| {
            ah_core::Error::generic(format!(
                "Failed to read session file '{}': {e}",
                original_path.display()
            ))
        })?;

        let entries = Self::parse_jsonl(&content).map_err(|e| {
            ah_core::Error::generic(format!(
                "Failed to parse session file '{}': {e}",
                original_path.display()
            ))
        })?;

        validate_grok_session_structure(&entries).map_err(ah_core::Error::generic)?;

        let effective_index = std::cmp::min(up_to_event_index, timeline.len());
        let trimmed = Self::trim_values(&entries, effective_index);
        let bytes = Self::values_to_bytes(&trimmed)?;
        Ok(SessionFileContent::with_auto_checksum(
            bytes,
            JSONL_MIME_TYPE,
        ))
    }

    fn inject_message(
        &self,
        session_content: &mut SessionFileContent,
        message: &str,
    ) -> AhResult<()> {
        let user_entry = Self::user_entry_value(message);
        let line = Self::serialize_entry_value(&user_entry).map_err(|e| {
            ah_core::Error::generic(format!("Failed to serialize injected user message: {e}"))
        })?;
        session_content.bytes.extend_from_slice(line.as_bytes());
        session_content.checksum = SessionFileContent::compute_checksum(&session_content.bytes);
        Ok(())
    }

    fn file_extension(&self) -> &'static str {
        "jsonl"
    }

    fn storage_pattern(&self, project_path: &Path) -> PathBuf {
        let grok_home = grok_home();
        let encoded_cwd = url_encode_absolute_path(project_path);
        grok_home
            .join("sessions")
            .join(encoded_cwd)
            .join("forked")
            .join(CHAT_HISTORY_FILE)
    }
}

// ============================================================================
// Structural Validation
// ============================================================================

/// Validate that Grok session entries conform to the expected schema.
pub fn validate_grok_session_structure(entries: &[GrokChatEntry]) -> Result<(), String> {
    if entries.is_empty() {
        return Err("Grok session must contain at least a system entry".to_string());
    }

    if entries[0].entry_type != "system" {
        return Err("First Grok chat_history entry must be type=system".to_string());
    }

    let mut tool_call_ids: Vec<String> = Vec::new();

    for (index, entry) in entries.iter().enumerate() {
        match entry.entry_type.as_str() {
            "system" => {
                if entry.content.as_ref().is_none_or(|c| c.trim().is_empty()) {
                    return Err(format!(
                        "system entry at line {} must have content",
                        index + 1
                    ));
                }
            }
            "user" => {
                let has_blocks =
                    entry.content_blocks.as_ref().is_some_and(|blocks| !blocks.is_empty());
                let has_string = entry.content.as_ref().is_some_and(|c| !c.trim().is_empty());
                if !has_blocks && !has_string {
                    return Err(format!(
                        "user entry at line {} must have content",
                        index + 1
                    ));
                }
            }
            "reasoning" => {
                if entry.id.as_ref().is_none_or(|id| id.trim().is_empty()) {
                    return Err(format!(
                        "reasoning entry at line {} must have id",
                        index + 1
                    ));
                }
                if entry.summary.as_ref().is_none_or(|s| s.is_empty()) {
                    return Err(format!(
                        "reasoning entry at line {} must have summary",
                        index + 1
                    ));
                }
            }
            "assistant" => {
                if entry.content.is_none() {
                    return Err(format!(
                        "assistant entry at line {} must include content",
                        index + 1
                    ));
                }
                let has_text = entry.content.as_ref().is_some_and(|c| !c.trim().is_empty());
                let has_tools = entry.tool_calls.as_ref().is_some_and(|t| !t.is_empty());
                if !has_text && !has_tools {
                    return Err(format!(
                        "assistant entry at line {} must have content and/or tool_calls",
                        index + 1
                    ));
                }
                if let Some(tool_calls) = &entry.tool_calls {
                    for tool_call in tool_calls {
                        if tool_call.id.trim().is_empty() {
                            return Err(format!(
                                "assistant tool_call at line {} must have id",
                                index + 1
                            ));
                        }
                        if tool_call.name.trim().is_empty() {
                            return Err(format!(
                                "assistant tool_call at line {} must have name",
                                index + 1
                            ));
                        }
                        tool_call_ids.push(tool_call.id.clone());
                    }
                }
            }
            "tool_result" => {
                let tool_call_id = entry.tool_call_id.as_ref().ok_or_else(|| {
                    format!(
                        "tool_result entry at line {} must have tool_call_id",
                        index + 1
                    )
                })?;
                if tool_call_id.trim().is_empty() {
                    return Err(format!(
                        "tool_result entry at line {} must have non-empty tool_call_id",
                        index + 1
                    ));
                }
                if entry.content.as_ref().is_none_or(|c| c.is_empty()) {
                    return Err(format!(
                        "tool_result entry at line {} must have content",
                        index + 1
                    ));
                }
            }
            other => {
                return Err(format!(
                    "unknown Grok entry type '{other}' at line {}",
                    index + 1
                ));
            }
        }
    }

    let dangling = GrokSessionWriter::find_dangling_tool_call_ids(entries);
    if !dangling.is_empty() {
        return Err(format!(
            "Grok session has dangling tool_calls without tool_result: {:?}",
            dangling.iter().map(|(id, _, _)| id).collect::<Vec<_>>()
        ));
    }

    Ok(())
}

// ============================================================================
// Helpers
// ============================================================================

fn generate_tool_call_id() -> String {
    let uuid = Uuid::new_v4();
    let suffix: String = uuid.as_simple().to_string().chars().take(5).collect();
    format!("call-{uuid}-composer_call_{suffix}")
}

fn generate_reasoning_id() -> String {
    format!("rs_{}", Uuid::new_v4())
}

fn generate_encrypted_placeholder() -> String {
    let uuid = Uuid::new_v4();
    uuid.as_simple().to_string().chars().take(8).collect()
}

fn generate_model_fingerprint() -> String {
    let uuid = Uuid::new_v4();
    format!("fp_{}", &uuid.as_simple().to_string()[..10])
}

fn grok_home() -> PathBuf {
    std::env::var("GROK_HOME")
        .map(PathBuf::from)
        .or_else(|_| std::env::var("HOME").map(|home| PathBuf::from(home).join(".grok")))
        .unwrap_or_else(|_| PathBuf::from("/tmp/.grok"))
}

fn url_encode_absolute_path(path: &Path) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")).join(path)
    };

    let path_str = absolute.to_string_lossy();
    path_str
        .chars()
        .map(|ch| match ch {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' | '~' => ch.to_string(),
            '/' => "%2F".to_string(),
            _ => format!("%{:02X}", ch as u8),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_core::{ObservedEvent, ToolResult as AhToolResult};

    const FIXTURE: &str = include_str!("../../tests/fixtures/grok/chat_history.jsonl");

    fn sample_metadata() -> SessionMetadata {
        SessionMetadata::new(
            "019f139d-fb6a-7000-9a7e-c72159670611".to_string(),
            PathBuf::from("/home/user/project"),
        )
        .with_model("grok-composer-2.5-fast")
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_session_writer_generation() {
        let writer = GrokSessionWriter::new();
        let metadata = sample_metadata();
        let mut timeline = ObservedEventTimeline::new(AgentType::Grok, metadata.clone());

        timeline.push_event(ObservedEvent::new(
            "user-1".to_string(),
            ObservedEventKind::UserMessage {
                content: "Document the Grok session file format for M4.".to_string(),
            },
            0,
        ));
        timeline.push_event(ObservedEvent::new(
            "thinking-1".to_string(),
            ObservedEventKind::AgentMessage {
                content: "The user wants M4 session file format documentation.".to_string(),
                is_thinking: true,
            },
            1,
        ));
        timeline.push_event(ObservedEvent::new(
            "assistant-1".to_string(),
            ObservedEventKind::AgentMessage {
                content: "I'll start by exploring the workspace.\n".to_string(),
                is_thinking: false,
            },
            2,
        ));
        timeline.push_event(ObservedEvent::new(
            "tool-1".to_string(),
            ObservedEventKind::ToolExecution {
                tool_name: "Glob".to_string(),
                args: serde_json::json!({"glob_pattern": "**/*Grok*"}),
                result: AhToolResult::success("Result of search in '' (total 5 files)"),
                duration_ms: 10,
            },
            3,
        ));

        let content = writer
            .generate_session_file(&timeline, timeline.len(), &metadata)
            .expect("generate session");

        let entries = GrokSessionWriter::parse_jsonl(&content.bytes).expect("parse jsonl");
        validate_grok_session_structure(&entries).expect("valid structure");
        assert!(entries[0].entry_type == "system");
        assert!(entries.iter().any(|e| e.entry_type == "user"));
        assert!(entries.iter().any(|e| e.entry_type == "reasoning"));
        assert!(entries.iter().any(|e| e.entry_type == "assistant"));
        assert!(entries.iter().any(|e| e.entry_type == "tool_result"));
        let assistant_tool_entry = entries
            .iter()
            .find(|entry| {
                entry.entry_type == "assistant"
                    && entry.tool_calls.as_ref().is_some_and(|calls| !calls.is_empty())
            })
            .expect("assistant tool entry");
        assert!(
            assistant_tool_entry.content.is_some(),
            "assistant tool entries must include content for Grok resume"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_session_writer_trim_to_event() {
        let writer = GrokSessionWriter::new();
        let metadata = sample_metadata();
        let mut timeline = ObservedEventTimeline::new(AgentType::Grok, metadata.clone());

        for idx in 0..3 {
            timeline.push_event(ObservedEvent::new(
                format!("evt-{idx}"),
                ObservedEventKind::UserMessage {
                    content: format!("message {idx}"),
                },
                idx as u64,
            ));
        }

        let full = writer
            .generate_session_file(&timeline, timeline.len(), &metadata)
            .expect("full session");
        let partial =
            writer.generate_session_file(&timeline, 2, &metadata).expect("partial session");

        let full_entries = GrokSessionWriter::parse_jsonl(&full.bytes).expect("parse full");
        let partial_entries =
            GrokSessionWriter::parse_jsonl(&partial.bytes).expect("parse partial");

        assert!(full_entries.len() > partial_entries.len());
        validate_grok_session_structure(&partial_entries).expect("trimmed valid");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_session_writer_inject_message() {
        let writer = GrokSessionWriter::new();
        let metadata = sample_metadata();
        let timeline = ObservedEventTimeline::new(AgentType::Grok, metadata.clone());

        let mut content = writer.generate_session_file(&timeline, 0, &metadata).expect("generate");

        writer
            .inject_message(&mut content, "Continue from this checkpoint.")
            .expect("inject");

        let entries = GrokSessionWriter::parse_jsonl(&content.bytes).expect("parse");
        let last = entries.last().expect("last entry");
        assert_eq!(last.entry_type, "user");
        let text = last
            .content_blocks
            .as_ref()
            .and_then(|blocks| blocks.first())
            .map(|block| block.text.as_str())
            .unwrap_or("");
        assert_eq!(text, "Continue from this checkpoint.");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_fixture_structural_validation() {
        let entries = GrokSessionWriter::parse_jsonl(FIXTURE.as_bytes()).expect("parse fixture");
        validate_grok_session_structure(&entries).expect("fixture valid");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_find_dangling_tool_call_ids() {
        let entries = vec![
            GrokSessionWriter::parsed_entry_from_value(
                &GrokSessionWriter::assistant_tool_entry_value(
                    Some("Working"),
                    "Read",
                    &serde_json::json!({"path": "foo.txt"}),
                    "call-abc-composer_call_test1",
                    DEFAULT_MODEL_ID,
                ),
            ),
            GrokSessionWriter::parsed_entry_from_value(
                &GrokSessionWriter::tool_result_entry_value(
                    "call-other-composer_call_test2",
                    "ok",
                    false,
                ),
            ),
        ];

        let dangling = GrokSessionWriter::find_dangling_tool_call_ids(&entries);
        assert_eq!(dangling.len(), 1);
        assert_eq!(dangling[0].0, "call-abc-composer_call_test1");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_grok_storage_pattern_encoding() {
        let writer = GrokSessionWriter::new();
        let pattern = writer.storage_pattern(Path::new("/home/user/project"));
        // Windows PathBuf uses `\` as the separator, so the raw substring
        // `"sessions/"` doesn't appear literally. Normalize to `/` before
        // asserting on the URL-encoded storage layout — the layout is
        // conceptually POSIX, we just want to check it's structurally right.
        let normalized = pattern.to_string_lossy().replace('\\', "/");
        assert!(
            normalized.contains("sessions/"),
            "expected sessions/ in {normalized}"
        );
        assert!(
            normalized.contains("%2Fhome%2Fuser%2Fproject"),
            "expected encoded cwd in {normalized}"
        );
        assert!(pattern.ends_with("chat_history.jsonl"));
    }

    #[test]
    #[serial_test::serial(env)]
    fn test_grok_storage_pattern_respects_grok_home_as_base() {
        let dir = tempfile::tempdir().expect("tempdir");
        let grok_home = dir.path().join("synthetic-grok-home");
        let previous_grok_home = std::env::var_os("GROK_HOME");
        unsafe {
            std::env::set_var("GROK_HOME", &grok_home);
        }

        let writer = GrokSessionWriter::new();
        let pattern = writer.storage_pattern(Path::new("/workspace/project"));

        match previous_grok_home {
            Some(value) => unsafe {
                std::env::set_var("GROK_HOME", value);
            },
            None => unsafe {
                std::env::remove_var("GROK_HOME");
            },
        }

        assert!(
            pattern.starts_with(grok_home.join("sessions")),
            "GROK_HOME must be the Grok home itself, got {}",
            pattern.display()
        );
        assert!(
            !pattern.to_string_lossy().contains(".grok/.grok"),
            "must not append .grok when GROK_HOME is already set: {}",
            pattern.display()
        );
    }
}
