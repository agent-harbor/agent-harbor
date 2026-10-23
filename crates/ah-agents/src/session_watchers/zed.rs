// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Zed Session Watcher
//!
//! [`ZedSessionWatcher`] reads one Zed thread: a row of `threads/threads.db`,
//! an entry of the legacy LMDB store `threads/threads-db.1.mdb/data.mdb`, or
//! a text thread `conversations/*.zed.json` (see [`crate::zed_session`]),
//! rendered as records by [`crate::zed_session::render`], and converts them:
//!
//! | record | converts to |
//! |-|-|
//! | `thread` | `SessionHeader` (the thread id, its first folder; title, model, profile, folders, store, version, parent, git as metadata) |
//! | `user_message` | `UserMessage` |
//! | `agent_text` | `AgentMessage` |
//! | `thinking` | `AgentMessage` (thinking); with no text, nothing (`unreadable-reasoning`) |
//! | `redacted_thinking` | nothing: encrypted reasoning (`unreadable-reasoning`) |
//! | `tool_call` | `ToolUse` (`name`, `tool_use_id`, `input`), then `ToolResult` when it has a result |
//! | `tool_result` | `ToolResult` |
//! | `resume` | nothing: Zed's "Continue where you left off" turn (`turn-boundary`) |
//! | `compaction` | nothing: a summary of messages the thread still holds (`compaction-summary`) |
//! | `system_message` | nothing: a legacy system prompt (`instructions`) |
//! | `slash_command_output` | nothing: a slash command's output in a text thread (`injected-context`) |
//! | `unknown_message`, `unknown_part` | `Unknown`, with no reason: a variant this reader does not know |
//!
//! Records not converted by design are handed on as `Unknown` events with
//! their raw record, under the reason [`ZedSessionWatcher::no_event_reason`]
//! names. Zed rewrites a thread's row whole, so the watcher is the shared
//! [`RenderedRecordWatcher`] (see [`super::rendered`]); a write to
//! `threads.db` may only reach its `-wal`, so both files' stamps are
//! watched.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use ah_core::observed_events::AgentType;
use serde_json::{Map, Value, json};

use super::rendered::{Conversion, RenderedRecord, RenderedRecordWatcher, RenderedSource};
use super::{IgnoredRecordReason, SessionEntryType, SqliteStoreSession};
use crate::zed_session::{self, ZedError};

/// The format name in the description of a record not converted by design.
const FORMAT: &str = "zed";

fn text_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str).filter(|text| !text.trim().is_empty())
}

fn message(record: &Value, is_thinking: bool) -> Option<SessionEntryType> {
    text_of(record, "text").map(|text| SessionEntryType::AgentMessage {
        content: text.to_string(),
        is_thinking,
    })
}

fn tool_result(id: &str, result: &Value) -> SessionEntryType {
    SessionEntryType::ToolResult {
        tool_id: id.to_string(),
        content: result.get("text").and_then(Value::as_str).unwrap_or_default().to_string(),
        is_error: result.get("is_error").and_then(Value::as_bool).unwrap_or(false),
    }
}

/// Convert one rendered record (see the module docs).
fn convert_record(record: &Value) -> Conversion {
    match record.get("type").and_then(Value::as_str) {
        Some("thread") => {
            let mut metadata = Map::new();
            for key in [
                "title",
                "folder_paths",
                "store",
                "version",
                "provider",
                "model",
                "profile",
                "parent_session_id",
                "created_at",
                "updated_at",
                "git",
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
        Some("user_message") => Conversion::one_or_empty(
            FORMAT,
            text_of(record, "text").map(|text| SessionEntryType::UserMessage {
                content: text.to_string(),
            }),
        ),
        Some("agent_text") => Conversion::one_or_empty(FORMAT, message(record, false)),
        Some("thinking") => match message(record, true) {
            Some(entry) => Conversion::events(vec![entry]),
            None => Conversion::ignored(FORMAT, IgnoredRecordReason::UnreadableReasoning),
        },
        Some("redacted_thinking") => {
            Conversion::ignored(FORMAT, IgnoredRecordReason::UnreadableReasoning)
        }
        Some("tool_call") => {
            let id = text_of(record, "tool_use_id").unwrap_or_default();
            let mut entries = vec![SessionEntryType::ToolUse {
                tool_name: text_of(record, "name").unwrap_or("unknown").to_string(),
                tool_id: (!id.is_empty()).then(|| id.to_string()),
                args: record.get("input").cloned().unwrap_or_else(|| json!({})),
            }];
            if let Some(result) = record.get("result").filter(|result| result.is_object()) {
                entries.push(tool_result(id, result));
            }
            Conversion::events(entries)
        }
        Some("tool_result") => Conversion::events(vec![tool_result(
            text_of(record, "tool_use_id").unwrap_or_default(),
            record,
        )]),
        Some("resume") => Conversion::ignored(FORMAT, IgnoredRecordReason::TurnBoundary),
        Some("compaction") => Conversion::ignored(FORMAT, IgnoredRecordReason::CompactionSummary),
        Some("system_message") => Conversion::ignored(FORMAT, IgnoredRecordReason::Instructions),
        Some("slash_command_output") => {
            Conversion::ignored(FORMAT, IgnoredRecordReason::InjectedContext)
        }
        Some("unknown_message") => Conversion::unknown(format!(
            "zed message of an unknown shape ({})",
            record.get("shape").and_then(Value::as_str).unwrap_or("<none>")
        )),
        Some("unknown_part") => Conversion::unknown(format!(
            "zed {} content of unknown variant {:?}",
            record.get("role").and_then(Value::as_str).unwrap_or("message"),
            record.get("part").and_then(Value::as_str).unwrap_or("<none>")
        )),
        Some(kind) => Conversion::unknown(format!("unknown zed record type {kind:?}")),
        None => Conversion::unknown("zed record without a type"),
    }
}

/// Zed threads as a [`RenderedSource`]: the thread `thread_id` of a
/// multi-thread store (else its most recently updated one with messages),
/// or a text thread.
#[derive(Debug, Clone, Default)]
pub struct ZedSource {
    thread_id: Option<String>,
}

impl RenderedSource for ZedSource {
    const WATCHER: &'static str = "ZedSessionWatcher";
    const EVENT_PREFIX: &'static str = "zed";
    type Error = ZedError;

    fn agent_type(&self) -> AgentType {
        AgentType::Zed
    }

    fn read(&self, path: &Path) -> Result<Vec<RenderedRecord>, ZedError> {
        Ok(zed_session::read_session(path, self.thread_id.as_deref())?.records)
    }

    fn convert(record: &Value) -> Conversion {
        convert_record(record)
    }

    /// The file's stamp and, for `threads.db`, its `-wal`'s, which a write
    /// reaches before a checkpoint does the database.
    fn stamp(path: &Path) -> Option<Vec<(u64, SystemTime)>> {
        let stamp = |path: &Path| {
            let metadata = std::fs::metadata(path).ok()?;
            Some((metadata.len(), metadata.modified().ok()?))
        };
        let mut wal = path.as_os_str().to_os_string();
        wal.push("-wal");
        Some([Some(stamp(path)?), stamp(Path::new(&wal))].into_iter().flatten().collect())
    }
}

/// Zed session watcher (see the module docs).
pub type ZedSessionWatcher = RenderedRecordWatcher<ZedSource>;

impl RenderedRecordWatcher<ZedSource> {
    /// A watcher for a text thread, or for the most recently updated thread
    /// with messages of a multi-thread store.
    pub fn new(session_path: PathBuf) -> Self {
        Self::with_source(session_path, ZedSource::default())
    }

    /// A watcher for the thread `thread_id` of the multi-thread store at
    /// `session_path`.
    pub fn new_pinned(session_path: PathBuf, thread_id: String) -> Self {
        Self::with_source(
            session_path,
            ZedSource {
                thread_id: Some(thread_id),
            },
        )
    }

    /// Why the converter does not convert `record`, when that is a
    /// documented decision (see the module docs); `None` when it converts
    /// the record or does not know it. Depends only on the record.
    pub fn no_event_reason(record: &Value) -> Option<IgnoredRecordReason> {
        convert_record(record).reason
    }

    /// The records of one Zed session, rendered: the thread `thread_id` of
    /// the multi-thread store at `path` (else its most recently updated one
    /// with messages), or the text thread at `path`.
    ///
    /// # Errors
    ///
    /// [`ZedError`] when it cannot be read.
    pub fn read_records(
        path: &Path,
        thread_id: Option<&str>,
    ) -> Result<Vec<RenderedRecord>, ZedError> {
        Ok(zed_session::read_session(path, thread_id)?.records)
    }

    /// The threads of a multi-thread store, for a reader that covers whole
    /// stores.
    ///
    /// # Errors
    ///
    /// [`ZedError`] when the store cannot be read.
    pub fn list_sqlite_sessions(path: &Path) -> Result<Vec<SqliteStoreSession>, ZedError> {
        Ok(zed_session::list_threads(path)?
            .into_iter()
            .map(|thread| SqliteStoreSession {
                id: thread.id,
                cwd: thread.cwd,
                message_count: thread.message_count,
                // The thread's last update (RFC 3339 in `updated_at`), the
                // one time a listing has; its records carry its times too.
                recorded_times_ms: super::recorded_time_span_ms([thread
                    .updated_at
                    .as_deref()
                    .and_then(|stamp| chrono::DateTime::parse_from_rfc3339(stamp).ok())
                    .map(|stamp| stamp.timestamp_millis())]),
            })
            .collect())
    }
}

#[cfg(test)]
#[path = "zed_tests.rs"]
mod tests;
