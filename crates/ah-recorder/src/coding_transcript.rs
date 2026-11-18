// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A coding session's conversation transcript, reassembled from its `.ahr`
//! recording — Sensitive Data Sources SDS12 ("Coding sessions in the unified
//! history"; `specs/Sensitive-Data-Sources.md`).
//!
//! SDS8 defined the unified history conversation model
//! ([`ah_domain_types::conversation`]): a coding session is a
//! [`SESSION_HISTORY_SOURCE`] conversation, as [`ah_domain_types::conversation`]
//! and `ah_local_db::history::transcript_of` already map a *stored* session.
//! SDS12 adds the other direction — turning a recorded session's own
//! `events.ahr` into that same model — so a supervised task's recording can be
//! written to the page-encrypted unified history store
//! (`ah_local_db::history::Fts5HistoryStore`, SDS3) and found by history search
//! alongside chats.
//!
//! This module is the **pure, store-agnostic** half of SDS12: it reads a
//! recording (through the SDS4 [`crate::recording_seal::open_recording`]
//! dispatch, so a sealed `AHRE` recording and a legacy `AHRC` one are read the
//! same way) and renders its `AgentEvent` records into a
//! [`ConversationTranscript`] whose `source` is [`SESSION_HISTORY_SOURCE`]. The
//! thin wiring that upserts the transcript into the history store and imports a
//! directory of recordings lives in the daemon crate (`ah-rest-server`), which
//! owns the store.
//!
//! The event → message rendering follows the same reading of the
//! [`SessionEvent`] variants the server's session index uses
//! (`ah-rest-server` `session_index::render_event`): user input is the user's
//! turn, a thought or a plan is the agent's turn, a tool call and its result
//! are bot turns, and logs and errors are bot turns. Only variants that carry
//! transcript text become messages; lifecycle and bookkeeping events are
//! skipped.

use std::io::Read;
use std::path::{Path, PathBuf};

use ah_domain_types::conversation::{
    Conversation, ConversationTranscript, ConversationUnit, HistoryAuthorRole, HistoryMessage,
    InboundMessage, SESSION_HISTORY_SOURCE,
};
use ah_rest_api_contract::SessionEvent;
use serde_json::Value;

use crate::reader::AhrReader;
use crate::recording_seal::{RecordingSealResult, open_recording};
/// Re-exported so a consumer of this module (the daemon's store-indexing
/// wiring) can name the history database's X25519 keypair without depending on
/// `ah-vault-crypto` directly.
pub use ah_vault_crypto::wrap::RecipientKeypair;

/// The file name a session's recording is stored under in its per-session
/// directory, mirroring `ah-rest-server` `ahr_events::events_ahr_path`.
pub const EVENTS_AHR_FILE: &str = "events.ahr";

/// The longest title taken from the first user message, in characters
/// (matches the server session index's `TITLE_CHARS`).
const TITLE_CHARS: usize = 120;

/// The key of the import's session-information extension object in a recorded
/// frame's payload (`ah-cli` `session_import::IMPORT_EXTENSION_FIELD`, the same
/// marker `ah-rest-server` `session_index` reads).
const IMPORT_EXTENSION_FIELD: &str = "ah_import";

/// What the caller knows about a coding session apart from its recording. Every
/// field is optional: a field left `None` is derived from the recording (its
/// agent and workspace from an embedded session-information frame, its title
/// from the first user message, its timestamps from the first and last event),
/// so an import of an existing recording needs only the session id.
#[derive(Debug, Clone, Default)]
pub struct CodingSessionMeta {
    /// The session id. It becomes the conversation's stable id, so re-indexing
    /// or re-importing the same session replaces its entry rather than adding a
    /// second (`Fts5HistoryStore::upsert_transcript` is keyed by this id).
    pub session_id: String,
    /// The session title (the task prompt's first line). Derived from the first
    /// user message when `None`.
    pub title: Option<String>,
    /// The coding agent (`claude-code`, `codex`, …). This is the conversation's
    /// `platform`. Derived from a session-information frame, else `"agent"`.
    pub agent: Option<String>,
    /// The session's workspace (its working directory / repository). Kept as a
    /// participant so it is searchable. Derived from a session-information
    /// frame's `cwd` when `None`.
    pub workspace: Option<String>,
    /// The session's start time (RFC 3339). Derived from the first event's
    /// timestamp when `None`.
    pub created_at: Option<String>,
    /// The session's last-activity time (RFC 3339). Derived from the last
    /// event's timestamp when `None`.
    pub updated_at: Option<String>,
}

impl CodingSessionMeta {
    /// A metadata record for `session_id` with everything else derived from the
    /// recording.
    pub fn for_session(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            ..Self::default()
        }
    }
}

/// The participant that stands for the user in a coding conversation, matching
/// `ah_local_db::history::self_participant` for a coding session.
const SELF_PARTICIPANT: &str = "self";
/// The agent/platform used when a recording names none.
const DEFAULT_AGENT: &str = "agent";

/// Decode the bytes `session_event_json` serializes a UTF-8 string field as.
fn utf8(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The author role and body text of one event, or `None` for an event that
/// carries no transcript text (status changes, turn bookkeeping, lifecycle).
///
/// This mirrors `ah-rest-server` `session_index::render_event`, mapping to the
/// conversation model's [`HistoryAuthorRole`] instead of the session index's
/// own turn kind. The two are deliberately the same reading of the recording.
fn render_message(event: &SessionEvent) -> Option<(HistoryAuthorRole, String)> {
    Some(match event {
        SessionEvent::UserInput(input) => (HistoryAuthorRole::SelfUser, utf8(&input.content)),
        SessionEvent::Thought(thought) => (HistoryAuthorRole::Llm, utf8(&thought.thought)),
        SessionEvent::ToolUse(call) => {
            let name = utf8(&call.tool_name);
            let args = render_tool_args(&call.tool_args);
            (HistoryAuthorRole::Bot, format!("{name}\n{args}"))
        }
        SessionEvent::ToolResult(result) => (
            HistoryAuthorRole::Bot,
            format!("{}: {}", utf8(&result.tool_name), utf8(&result.tool_output)),
        ),
        SessionEvent::Log(log) => (HistoryAuthorRole::Bot, utf8(&log.message)),
        SessionEvent::Error(error) => (HistoryAuthorRole::Bot, utf8(&error.message)),
        SessionEvent::FileEdit(edit) => {
            let mut text = format!("edited {}", utf8(&edit.file_path));
            if let Some(description) = &edit.description {
                text.push_str(": ");
                text.push_str(&utf8(description));
            }
            (HistoryAuthorRole::Bot, text)
        }
        _ => return None,
    })
}

/// Render a tool call's JSON arguments to a compact searchable string, matching
/// the server session index's `render_tool_input`: an object becomes
/// `key: value` lines, a string stays itself, anything else is JSON.
fn render_tool_args(args: &[u8]) -> String {
    match serde_json::from_slice::<Value>(args) {
        Ok(Value::Object(map)) => map
            .into_iter()
            .map(|(key, value)| match value {
                Value::String(text) => format!("{key}: {text}"),
                other => format!("{key}: {other}"),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Ok(Value::String(text)) => text,
        Ok(other) => other.to_string(),
        Err(_) => utf8(args),
    }
}

/// Unix seconds (as [`InboundMessage::timestamp`] wants them) from the
/// nanosecond timestamp an AHR record carries.
fn secs_from_ns(ts_ns: u64) -> i64 {
    i64::try_from(ts_ns / 1_000_000_000).unwrap_or(i64::MAX)
}

/// RFC 3339 of the nanosecond timestamp, or `None` when it is zero (unset).
fn rfc3339_from_ns(ts_ns: u64) -> Option<String> {
    if ts_ns == 0 {
        return None;
    }
    chrono::DateTime::<chrono::Utc>::from_timestamp(
        secs_from_ns(ts_ns),
        u32::try_from(ts_ns % 1_000_000_000).unwrap_or(0),
    )
    .map(|time| time.to_rfc3339())
}

/// The agent and workspace an embedded session-information import frame names,
/// if `payload` is one. Mirrors the `ah_import.record == "session_info"` branch
/// of `ah-rest-server` `session_index`.
fn session_info_facts(payload: &[u8]) -> Option<(Option<String>, Option<String>)> {
    let raw: Value = serde_json::from_slice(payload).ok()?;
    let extension = raw.get(IMPORT_EXTENSION_FIELD)?.as_object()?;
    if extension.get("record").and_then(Value::as_str) != Some("session_info") {
        return None;
    }
    let agent = extension.get("agent").and_then(Value::as_str).map(str::to_string);
    let workspace = extension.get("cwd").and_then(Value::as_str).map(str::to_string);
    Some((agent, workspace))
}

/// Render every `AgentEvent` record `reader` yields into the coding
/// session's [`ConversationTranscript`].
///
/// `meta` supplies what the recording cannot (or overrides what it can): see
/// [`CodingSessionMeta`]. A recording whose last block is cut short keeps what
/// was read, like the server's own indexer.
pub fn extract_coding_transcript_from_reader<R: Read>(
    reader: &mut AhrReader<R>,
    meta: &CodingSessionMeta,
) -> std::io::Result<ConversationTranscript> {
    let mut messages: Vec<HistoryMessage> = Vec::new();
    let mut first_user_title: Option<String> = None;
    let mut agent_from_recording: Option<String> = None;
    let mut workspace_from_recording: Option<String> = None;
    let mut first_ts_ns: Option<u64> = None;
    let mut last_ts_ns: Option<u64> = None;

    // A recording ending early (a crash, or another process still writing) is
    // not fatal: index what was read, as the server's `read_recording` does.
    let _ = reader.visit_agent_event_records(|ts_ns, event_idx, _tag, payload| {
        if ts_ns != 0 {
            first_ts_ns.get_or_insert(ts_ns);
            last_ts_ns = Some(ts_ns);
        }
        if let Some((agent, workspace)) = session_info_facts(payload) {
            if agent_from_recording.is_none() {
                agent_from_recording = agent;
            }
            if workspace_from_recording.is_none() {
                workspace_from_recording = workspace;
            }
            return Ok(());
        }
        let Ok(event) = serde_json::from_slice::<SessionEvent>(payload) else {
            return Ok(());
        };
        let Some((role, body)) = render_message(&event) else {
            return Ok(());
        };
        if body.trim().is_empty() {
            return Ok(());
        }
        if role == HistoryAuthorRole::SelfUser && first_user_title.is_none() {
            first_user_title = body
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(|line| line.chars().take(TITLE_CHARS).collect());
        }
        messages.push(history_message(event_idx, ts_ns, role, body));
        Ok(())
    });

    let agent = meta
        .agent
        .clone()
        .or(agent_from_recording)
        .unwrap_or_else(|| DEFAULT_AGENT.to_string());
    let workspace = meta.workspace.clone().or(workspace_from_recording);
    let title = meta
        .title
        .clone()
        .or(first_user_title)
        .unwrap_or_else(|| format!("coding session {}", meta.session_id));
    let first_activity = meta.created_at.clone().or_else(|| first_ts_ns.and_then(rfc3339_from_ns));
    let last_activity = meta
        .updated_at
        .clone()
        .or_else(|| last_ts_ns.and_then(rfc3339_from_ns))
        .or_else(|| first_activity.clone());

    // The participants a coding session carries, matching
    // `ah_local_db::history::transcript_of`: the user (`self`) and the agent,
    // plus the workspace so it is searchable.
    let mut participants = vec![SELF_PARTICIPANT.to_string(), agent.clone()];
    if let Some(workspace) = &workspace {
        if !workspace.is_empty() && !participants.contains(workspace) {
            participants.push(workspace.clone());
        }
    }

    let message_count = u32::try_from(messages.len()).unwrap_or(u32::MAX);
    Ok(ConversationTranscript {
        conversation: Conversation {
            id: meta.session_id.clone(),
            source: SESSION_HISTORY_SOURCE.to_string(),
            // A coding session has no account partition, exactly as
            // `ah_local_db::history::classify_index_row` classifies one.
            partition: None,
            platform: agent,
            platform_conversation_id: Some(meta.session_id.clone()),
            unit: ConversationUnit::BoundedThread,
            title,
            participants,
            first_activity,
            last_activity,
            message_count,
            url: None,
        },
        messages,
    })
}

/// One [`HistoryMessage`] for a rendered event.
fn history_message(
    event_idx: u32,
    ts_ns: u64,
    role: HistoryAuthorRole,
    body: String,
) -> HistoryMessage {
    let platform_user_id = match role {
        HistoryAuthorRole::SelfUser => SELF_PARTICIPANT.to_string(),
        _ => "agent".to_string(),
    };
    HistoryMessage {
        message: InboundMessage {
            channel_type: SESSION_HISTORY_SOURCE.to_string(),
            platform_message_id: event_idx.to_string(),
            platform_chat_id: String::new(),
            platform_user_id,
            author_display: None,
            body,
            timestamp: secs_from_ns(ts_ns),
            thread_ref: None,
        },
        role,
        platform_time: rfc3339_from_ns(ts_ns),
        edited_at: None,
        reply_to: None,
        reactions: Vec::new(),
        attachments: Vec::new(),
        model: None,
    }
}

/// Read the recording at `path` (sealed `AHRE` or legacy `AHRC`, dispatched by
/// [`open_recording`]) and render it into the coding session's transcript.
///
/// `recipient` is the history database's X25519 keypair, needed only to open a
/// sealed `AHRE` recording (SDS4); a legacy `AHRC` recording needs none.
pub fn extract_coding_transcript(
    path: &Path,
    recipient: Option<&RecipientKeypair>,
    meta: &CodingSessionMeta,
) -> RecordingSealResult<ConversationTranscript> {
    let mut reader = open_recording(path, recipient)?;
    Ok(extract_coding_transcript_from_reader(&mut reader, meta)?)
}

/// Every `<session_id>/events.ahr` recording under `recordings_dir`, as
/// `(session_id, path)` pairs sorted by session id, for a one-time import.
///
/// This is the on-disk layout the server writes
/// (`ah-rest-server` `ahr_events::events_ahr_path`). A directory with no
/// `events.ahr`, or whose name is not usable as a session id, is skipped.
pub fn collect_session_recordings(
    recordings_dir: &Path,
) -> std::io::Result<Vec<(String, PathBuf)>> {
    let mut found = Vec::new();
    if !recordings_dir.exists() {
        return Ok(found);
    }
    for entry in std::fs::read_dir(recordings_dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let Some(session_id) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if session_id.is_empty() || session_id == "." || session_id == ".." {
            continue;
        }
        let events = entry.path().join(EVENTS_AHR_FILE);
        if events.is_file() {
            found.push((session_id, events));
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::{EVENT_TAG_AGENT_MESSAGE, EVENT_TAG_USER_MESSAGE};
    use crate::format::{RecAgentEvent, Record};
    use crate::writer::{AhrWriter, WriterConfig};
    use ah_rest_api_contract::{SessionThoughtEvent, SessionUserInputEvent};

    fn user_event(ts: u64, text: &str) -> Record {
        let event = SessionEvent::UserInput(SessionUserInputEvent {
            content: text.as_bytes().to_vec(),
            input_type: b"text".to_vec(),
            user_id: None,
            user_name: None,
            timestamp: ts,
        });
        Record::AgentEvent(RecAgentEvent::new(
            ts,
            0,
            EVENT_TAG_USER_MESSAGE,
            serde_json::to_vec(&event).unwrap(),
        ))
    }

    fn thought_event(ts: u64, idx: u32, text: &str) -> Record {
        let event = SessionEvent::Thought(SessionThoughtEvent {
            thought: text.as_bytes().to_vec(),
            reasoning: None,
            timestamp: ts,
        });
        Record::AgentEvent(RecAgentEvent::new(
            ts,
            idx,
            EVENT_TAG_AGENT_MESSAGE,
            serde_json::to_vec(&event).unwrap(),
        ))
    }

    /// A tiny real recording of two agent events renders to a two-message
    /// coding transcript, titled from the first user message.
    #[test]
    fn renders_a_coding_transcript_from_a_recording() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.ahr");
        {
            let mut writer = AhrWriter::create(&path, WriterConfig::default()).unwrap();
            writer.append_record(user_event(1_000_000_000, "refactor the parser")).unwrap();
            writer
                .append_record(thought_event(2_000_000_000, 1, "I will edit lib.rs now"))
                .unwrap();
            writer.finalize().unwrap();
        }
        let meta = CodingSessionMeta::for_session("sess-xyz");
        let transcript = extract_coding_transcript(&path, None, &meta).unwrap();
        assert_eq!(transcript.conversation.source, SESSION_HISTORY_SOURCE);
        assert_eq!(transcript.conversation.id, "sess-xyz");
        assert_eq!(transcript.conversation.partition, None);
        assert_eq!(transcript.conversation.title, "refactor the parser");
        assert_eq!(transcript.messages.len(), 2);
        assert_eq!(transcript.messages[0].role, HistoryAuthorRole::SelfUser);
        assert_eq!(transcript.messages[1].role, HistoryAuthorRole::Llm);
        assert_eq!(
            transcript.messages[1].message.body,
            "I will edit lib.rs now"
        );
    }
}
