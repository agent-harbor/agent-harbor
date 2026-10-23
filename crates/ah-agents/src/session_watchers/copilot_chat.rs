// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VS Code Copilot Chat Session File Watcher
//!
//! [`CopilotChatSessionWatcher`] reads one VS Code chat session
//! (`workspaceStorage/<id>/chatSessions/<session>.json` or `.jsonl`, or the
//! global `emptyWindowChatSessions/`; see [`crate::copilot_chat_session`]),
//! rendered as records by [`crate::copilot_chat_session::render`], and
//! converts them:
//!
//! | record | converts to |
//! |-|-|
//! | `session` | `SessionHeader` (the session id, the workspace folder; title, model, store as metadata) |
//! | `request` | `UserMessage`: the prompt, then one `[attachment: <kind> <name> <file>]` line per attachment |
//! | `markdown` | `AgentMessage` |
//! | `thinking` | `AgentMessage` (thinking) |
//! | `tool_call` | `ToolUse` (`tool_id`, `tool_call_id`, `args`), then `ToolResult` when it has a result |
//! | `references` | nothing: the files given to the model as context (`injected-context`) |
//! | `error` | nothing: the error the view showed (`error-notice`) |
//! | `response_part` | nothing, for the kinds [`crate::copilot_chat_session::render::ignored_part_reason`] names; else `Unknown` |
//! | `rejected_log_entries` | `Unknown`, with no reason: log lines that did not apply, whose content is lost |
//!
//! Records not converted by design are handed on as `Unknown` events with
//! their raw record, under the reason [`CopilotChatSessionWatcher::no_event_reason`]
//! names; a response part of a kind the reader does not know is `Unknown`
//! with no reason. A record takes its own time (`timestamp`), else that of
//! the latest record that had one.
//!
//! VS Code rewrites a flat session file whole and appends to a log, so the
//! watcher is the shared [`RenderedRecordWatcher`]: a live one renders the
//! file again whenever its size or modification time changes and emits
//! what it has not emitted yet (by
//! [`crate::copilot_chat_session::CopilotChatRecord::key`]), a grown
//! markdown run whole and a late tool result once (see
//! [`super::rendered`]). A complete read sees every record once, in its
//! final form.

use std::path::{Path, PathBuf};

use ah_core::observed_events::AgentType;
use serde_json::{Map, Value, json};

use super::rendered::{Conversion, RenderedRecordWatcher, RenderedSource};
use super::{IgnoredRecordReason, SessionEntryType};
use crate::copilot_chat_session::{self, CopilotChatError, CopilotChatRecord, render};

/// The format name in the description of a record not converted by design.
const FORMAT: &str = "copilot chat";

fn text_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str).filter(|text| !text.trim().is_empty())
}

/// The user message of a `request` record: the prompt, then a marker per
/// attachment (its content is not in the session; only what it was).
fn user_message(record: &Value) -> Option<String> {
    let mut content = record.get("text").and_then(Value::as_str).unwrap_or_default().to_string();
    for attachment in record.get("attachments").and_then(Value::as_array).into_iter().flatten() {
        let words: Vec<&str> = ["kind", "name", "uri"]
            .into_iter()
            .filter_map(|key| text_of(attachment, key))
            .collect();
        if words.is_empty() {
            continue;
        }
        if !content.is_empty() {
            content.push('\n');
        }
        content.push_str(&format!("[attachment: {}]", words.join(" ")));
    }
    (!content.trim().is_empty()).then_some(content)
}

/// Convert one rendered record (see the module docs).
fn convert_record(record: &Value) -> Conversion {
    match record.get("type").and_then(Value::as_str) {
        Some("session") => {
            let mut metadata = Map::new();
            for key in [
                "title",
                "model",
                "workspace_uri",
                "responder",
                "initial_location",
                "store",
                "store_format",
                "format_version",
            ] {
                if let Some(value) = record.get(key).filter(|value| !value.is_null()) {
                    metadata.insert(key.to_string(), value.clone());
                }
            }
            Conversion::events(vec![SessionEntryType::SessionHeader {
                session_id: text_of(record, "session_id").unwrap_or_default().to_string(),
                cwd: text_of(record, "cwd").unwrap_or_default().to_string(),
                metadata: Value::Object(metadata),
            }])
        }
        Some("request") => Conversion::one_or_empty(
            FORMAT,
            user_message(record).map(|content| SessionEntryType::UserMessage { content }),
        ),
        Some("markdown") => Conversion::one_or_empty(
            FORMAT,
            text_of(record, "text").map(|text| SessionEntryType::AgentMessage {
                content: text.to_string(),
                is_thinking: false,
            }),
        ),
        Some("thinking") => Conversion::one_or_empty(
            FORMAT,
            text_of(record, "text").map(|text| SessionEntryType::AgentMessage {
                content: text.to_string(),
                is_thinking: true,
            }),
        ),
        Some("tool_call") => {
            let tool_id = text_of(record, "tool_call_id")
                .or_else(|| text_of(record, "model_call_id"))
                .map(str::to_string);
            let mut entries = vec![SessionEntryType::ToolUse {
                tool_name: text_of(record, "tool_id").unwrap_or("unknown").to_string(),
                tool_id: tool_id.clone(),
                args: record.get("args").cloned().unwrap_or_else(|| json!({})),
            }];
            if let Some(result) = record.get("result").and_then(Value::as_str) {
                entries.push(SessionEntryType::ToolResult {
                    tool_id: tool_id.unwrap_or_default(),
                    content: result.to_string(),
                    is_error: record.get("is_error").and_then(Value::as_bool).unwrap_or(false),
                });
            }
            Conversion::events(entries)
        }
        Some("references") => Conversion::ignored(FORMAT, IgnoredRecordReason::InjectedContext),
        Some("error") => Conversion::ignored(FORMAT, IgnoredRecordReason::ErrorNotice),
        Some("response_part") => {
            let kind = record.get("kind").and_then(Value::as_str).unwrap_or("<none>");
            match render::ignored_part_reason(kind) {
                Some(reason) => Conversion::ignored(FORMAT, reason),
                None => Conversion::unknown(format!("copilot chat response part of kind {kind:?}")),
            }
        }
        Some("rejected_log_entries") => Conversion::unknown(format!(
            "{} copilot chat session log entries did not apply; their content is lost",
            record.get("count").and_then(Value::as_u64).unwrap_or_default()
        )),
        Some(kind) => Conversion::unknown(format!("unknown copilot chat record type {kind:?}")),
        None => Conversion::unknown("copilot chat record without a type"),
    }
}

/// VS Code Copilot Chat sessions as a [`RenderedSource`].
#[derive(Debug, Clone, Copy, Default)]
pub struct CopilotChatSource;

impl RenderedSource for CopilotChatSource {
    const WATCHER: &'static str = "CopilotChatSessionWatcher";
    const EVENT_PREFIX: &'static str = "copilot-chat";
    type Error = CopilotChatError;

    fn agent_type(&self) -> AgentType {
        AgentType::CopilotChat
    }

    fn read(&self, path: &Path) -> Result<Vec<CopilotChatRecord>, CopilotChatError> {
        Ok(copilot_chat_session::read_session(path)?.records)
    }

    fn convert(record: &Value) -> Conversion {
        convert_record(record)
    }
}

/// VS Code Copilot Chat session watcher (see the module docs).
pub type CopilotChatSessionWatcher = RenderedRecordWatcher<CopilotChatSource>;

impl RenderedRecordWatcher<CopilotChatSource> {
    /// A watcher for one session file.
    pub fn new(session_path: PathBuf) -> Self {
        Self::with_source(session_path, CopilotChatSource)
    }

    /// Why the converter does not convert `record`, when that is a
    /// documented decision (see the module docs); `None` when it converts
    /// the record or does not know it. Depends only on the record.
    pub fn no_event_reason(record: &Value) -> Option<IgnoredRecordReason> {
        convert_record(record).reason
    }

    /// The records of the session file at `path`, rendered.
    ///
    /// # Errors
    ///
    /// [`CopilotChatError`] when the file cannot be read or is no session.
    pub fn read_records(path: &Path) -> Result<Vec<CopilotChatRecord>, CopilotChatError> {
        CopilotChatSource.read(path)
    }
}

#[cfg(test)]
#[path = "copilot_chat_tests.rs"]
mod tests;
