// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A Cursor conversation's state, and its rendering as session records.
//!
//! Both the CLI and the IDE's agent keep a conversation as a content-addressed
//! blob store (a blob's id is the SHA-256 of its bytes) whose root is one
//! `agent.v1.ConversationStateStructure` protobuf message, the latest
//! checkpoint. The fields read here, with their numbers from the
//! descriptors embedded in `cursor-agent` 2026.10.14 (and unchanged since
//! 2025.10.22):
//!
//! | field | name | what |
//! |-|-|-|
//! | 1 | `root_prompt_messages_json` | blob ids of the model messages since the last compaction (JSON, [`super::message`]) |
//! | 2 | `turns_old` | deprecated turn list (read only for timestamps) |
//! | 8 | `turns` | blob ids of `ConversationTurnStructure` (read only for timestamps) |
//! | 9 | `previous_workspace_uris` | the workspace(s), `file://` URIs |
//! | 11 | `summary_archive` | one compaction archive (blob id), older releases |
//! | 13 | `summary_archives` | blob ids of `ConversationSummaryArchive`, one per compaction |
//! | 16 | `subagent_states` | sub-agent id → `SubagentPersistedState` |
//! | 19 | `active_branch_name` | the git branch |
//! | 22 | `agent_type` | the agent kind |
//! | 26 | `conversation_started_timestamp_ms` | when the conversation started |
//! | 30 | `subagent_runs_by_parent_tool_call_id` | parent tool call id → `SubagentRunState` |
//! | 31 | `subagent_state_refs` | sub-agent id → blob id of a `SubagentPersistedState` |
//!
//! `ConversationSummaryArchive` is `1 summarized_messages` (blob ids of the
//! messages a compaction replaced by its summary), `2 summary`, `4
//! summary_message`. `SubagentPersistedState` is `1 conversation_state` (an
//! embedded `ConversationStateStructure`), `2 created_timestamp_ms`, `3
//! last_used_timestamp_ms`, `5 model_id`. `SubagentRunState` is `1
//! parent_tool_call_id`, `2 subagent_id`.
//!
//! # Which copy of the conversation is read
//!
//! The store holds the conversation twice: as the model messages (field 1,
//! and the archived ones of field 13), and as the UI's turn structure (field
//! 8: user messages, assistant text, thinking and some seventy kinds of tool
//! call as typed protobuf). The reader renders the model messages, which is
//! what Cursor itself does to export a conversation (`agent-transcript`'s
//! `k`, used by `generateTranscript` and the transcript writer): every
//! archive's summarized messages in order, then the current messages. They
//! hold the same turns, in the AI SDK's documented JSON shape, with every
//! tool call paired to its result by `toolCallId` (on m4, every tool call
//! of the turn structure is among them, compacted conversations included).
//! The turn structure is read only for the user messages' start times
//! (`UserMessage.started_at_ms`, field 25, written by releases since 2026),
//! which the model messages do not record: a user message whose prompt is
//! a turn's `UserMessage.text` (field 1) takes that turn's time.
//!
//! The rendered records, one JSON object each (`type` discriminates):
//!
//! - `session`: the conversation's identity and provenance.
//! - `message`: one model message (`message`), with `origin` `prompt` (the
//!   current messages), `summary-archive` (compacted ones) or `unreferenced`
//!   (a message blob no checkpoint reaches any more: a retried or reverted
//!   turn), its `blob_id`, the `subagent_id` of a sub-agent's message, and a
//!   `timestamp` when the turn structure gave one.
//! - `subagent`: a sub-agent conversation's identity; its messages follow.
//! - `missing_blob` and `undecodable_blob`: a blob the state references but
//!   the store does not hold, or holds as something that is not a message.
//!   Cursor itself skips such a blob; the record makes the loss visible.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use serde_json::{Map, Value, json};

use super::message;
use super::wire;

/// How deep sub-agents nest before the reader stops following them (a
/// cycle in a corrupt store would otherwise recurse forever).
const MAX_SUBAGENT_DEPTH: usize = 4;

/// One rendered record: a JSON object, serialized as one line, under a key
/// stable within its conversation (the Cursor watcher emits each key once).
/// The record type every read-whole source renders
/// ([`crate::session_watchers::rendered`]).
pub type CursorRecord = crate::session_watchers::rendered::RenderedRecord;

/// Why a conversation could not be read.
#[derive(Debug, thiserror::Error)]
pub enum CursorStoreError {
    /// The path is no Cursor store.
    #[error("{0} is not a Cursor conversation store")]
    NotAStore(String),
    /// The SQLite store could not be opened.
    #[error("cannot open Cursor store {path}: {source}")]
    Open {
        /// The store.
        path: String,
        /// Why.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// A query failed.
    #[error("cannot read Cursor store {path}: {source}")]
    Query {
        /// The store.
        path: String,
        /// Why.
        #[source]
        source: rusqlite::Error,
    },
    /// The store's metadata is not what `cursor-agent` writes.
    #[error("Cursor store {path} has unreadable metadata: {detail}")]
    Metadata {
        /// The store.
        path: String,
        /// What is wrong, without content.
        detail: &'static str,
    },
    /// The checkpoint the metadata names is not in the store.
    #[error("Cursor store {path} does not hold its latest checkpoint")]
    MissingRoot {
        /// The store.
        path: String,
    },
    /// The checkpoint is not a `ConversationStateStructure`.
    #[error("Cursor store {path} holds an undecodable checkpoint: {source}")]
    Undecodable {
        /// The store.
        path: String,
        /// Why.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The IDE store holds no conversation with this id.
    #[error("Cursor IDE store {path} holds no conversation {id}")]
    NoSuchConversation {
        /// The store.
        path: String,
        /// The conversation asked for.
        id: String,
    },
}

impl CursorStoreError {
    /// A fixed class name, for reports that must not carry messages.
    pub fn class(&self) -> &'static str {
        match self {
            Self::NotAStore(_) => "not-a-store",
            Self::Open { .. } => "open",
            Self::Query { .. } => "query",
            Self::Metadata { .. } => "metadata",
            Self::MissingRoot { .. } => "missing-root",
            Self::Undecodable { .. } => "undecodable",
            Self::NoSuchConversation { .. } => "no-such-conversation",
        }
    }
}

/// Where a conversation's blobs are read from: the CLI's `blobs` table, or
/// the IDE's `agentKv:blob:<id>` rows.
pub(crate) trait BlobSource {
    /// The blob with this id, if the store holds it.
    fn blob(&self, id: &[u8]) -> Result<Option<Vec<u8>>, CursorStoreError>;
}

/// The fields of a `ConversationStateStructure` the reader uses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ConversationState {
    pub(crate) root_prompt_messages: Vec<Vec<u8>>,
    pub(crate) turns_old: Vec<Vec<u8>>,
    pub(crate) turns: Vec<Vec<u8>>,
    pub(crate) workspace_uris: Vec<String>,
    /// Field 11 (if any) first, then field 13, in order.
    pub(crate) summary_archives: Vec<Vec<u8>>,
    /// Inline sub-agent states (field 16): id and `SubagentPersistedState`.
    pub(crate) subagent_states: Vec<(String, Vec<u8>)>,
    /// Sub-agent states stored as blobs (field 31): id and blob id.
    pub(crate) subagent_state_refs: Vec<(String, Vec<u8>)>,
    /// Sub-agent id → the tool call that started it (field 30).
    pub(crate) subagent_parent_calls: HashMap<String, String>,
    pub(crate) active_branch_name: Option<String>,
    pub(crate) agent_type: Option<String>,
    pub(crate) started_at_ms: Option<u64>,
}

impl ConversationState {
    /// Decode a `ConversationStateStructure`.
    pub(crate) fn decode(bytes: &[u8]) -> Result<Self, wire::WireError> {
        let fields = wire::fields(bytes)?;
        let owned = |number| {
            wire::bytes_of(&fields, number)
                .into_iter()
                .map(<[u8]>::to_vec)
                .collect::<Vec<_>>()
        };
        let mut summary_archives = owned(11);
        summary_archives.extend(owned(13));
        let mut subagent_parent_calls = HashMap::new();
        for (parent_call, run) in wire::map_entries(&fields, 30) {
            let Ok(run) = wire::fields(run) else {
                continue;
            };
            let parent = wire::last_string(&run, 1).unwrap_or(parent_call);
            if let Some(subagent) = wire::last_string(&run, 2).filter(|id| !id.is_empty()) {
                subagent_parent_calls.insert(subagent, parent);
            }
        }
        Ok(Self {
            root_prompt_messages: owned(1),
            turns_old: owned(2),
            turns: owned(8),
            workspace_uris: wire::strings_of(&fields, 9),
            summary_archives,
            subagent_states: wire::map_entries(&fields, 16)
                .into_iter()
                .map(|(id, state)| (id, state.to_vec()))
                .collect(),
            subagent_state_refs: wire::map_entries(&fields, 31)
                .into_iter()
                .map(|(id, blob)| (id, blob.to_vec()))
                .collect(),
            subagent_parent_calls,
            active_branch_name: wire::last_string(&fields, 19).filter(|name| !name.is_empty()),
            agent_type: wire::last_string(&fields, 22).filter(|kind| !kind.is_empty()),
            started_at_ms: wire::last_varint(&fields, 26).filter(|ms| *ms > 0),
        })
    }

    /// Whether the state holds no message at all.
    pub(crate) fn is_empty(&self) -> bool {
        self.root_prompt_messages.is_empty()
            && self.summary_archives.is_empty()
            && self.subagent_states.is_empty()
            && self.subagent_state_refs.is_empty()
    }
}

/// What the `session` record says, gathered by the store reader.
#[derive(Debug, Clone, Default)]
pub(crate) struct SessionFacts {
    /// `cli` or `ide`.
    pub(crate) store: &'static str,
    pub(crate) session_id: String,
    pub(crate) title: Option<String>,
    pub(crate) created_at_ms: Option<i64>,
    pub(crate) model: Option<String>,
    pub(crate) mode: Option<String>,
    pub(crate) cwd: Option<String>,
    /// How `cwd` was established, for the research doc's rule.
    pub(crate) cwd_source: Option<&'static str>,
}

/// Open a Cursor SQLite store with the untrusted-database hardening of
/// `ah-foreign-sqlite`, without ever creating or writing a file beside it
/// (`ah_foreign_sqlite::ForeignOpenMode::NoSideFiles`): a store with a `-wal`
/// (one a running agent writes, or one left by an agent that stopped) is read
/// honouring the WAL through its existing `-shm`, and a closed store, or one
/// whose `-shm` is missing, as an immutable snapshot of the main file.
pub(crate) fn open_store(
    path: &std::path::Path,
    options: ah_foreign_sqlite::ForeignOpenOptions,
) -> Result<rusqlite::Connection, CursorStoreError> {
    let connection = ah_foreign_sqlite::open_foreign_sqlite(path, options.without_side_files())
        .map_err(|source| CursorStoreError::Open {
            path: path.display().to_string(),
            source: Box::new(source),
        })?;
    // No value longer than a record is loaded: the stores' values are
    // fetched through capped readers, and any other value that long fails
    // the query (SEC-681).
    crate::session_watchers::store_value_bounds::limit_value_length(&connection);
    Ok(connection)
}

/// An RFC 3339 timestamp for `ms` milliseconds since the epoch.
pub(crate) fn rfc3339_millis(ms: i64) -> Option<String> {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

/// Builds the record list, keying each record uniquely.
#[derive(Debug, Default)]
pub(crate) struct Renderer {
    records: Vec<CursorRecord>,
    occurrences: HashMap<String, usize>,
    /// Every message blob a rendered record came from.
    referenced: HashSet<Vec<u8>>,
}

impl Renderer {
    /// Add `record` under `key` (made unique by its occurrence count, since a
    /// content-addressed store holds one blob for two identical messages).
    pub(crate) fn push(&mut self, key: String, record: &Value) {
        let count = self.occurrences.entry(key.clone()).or_default();
        let key = format!("{key}#{count}");
        *count += 1;
        self.records.push(CursorRecord {
            key,
            json: record.to_string(),
        });
    }

    /// The records, in order.
    pub(crate) fn finish(self) -> Vec<CursorRecord> {
        self.records
    }

    /// Whether a message blob has been rendered.
    pub(crate) fn has_rendered(&self, blob_id: &[u8]) -> bool {
        self.referenced.contains(blob_id)
    }
}

/// The `session` record.
pub(crate) fn render_session(
    renderer: &mut Renderer,
    facts: &SessionFacts,
    state: &ConversationState,
) {
    let mut record = Map::new();
    record.insert("type".into(), json!("session"));
    record.insert("store".into(), json!(facts.store));
    record.insert("session_id".into(), json!(facts.session_id));
    let created = facts
        .created_at_ms
        .or_else(|| state.started_at_ms.and_then(|ms| i64::try_from(ms).ok()));
    if let Some(timestamp) = created.and_then(rfc3339_millis) {
        record.insert("timestamp".into(), json!(timestamp));
    }
    let optional = [
        ("title", facts.title.clone()),
        ("model", facts.model.clone()),
        ("mode", facts.mode.clone()),
        ("cwd", facts.cwd.clone()),
        ("cwd_source", facts.cwd_source.map(str::to_string)),
        ("gitBranch", state.active_branch_name.clone()),
        ("agent_type", state.agent_type.clone()),
    ];
    for (key, value) in optional {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            record.insert(key.into(), json!(value));
        }
    }
    if !state.workspace_uris.is_empty() {
        record.insert("workspace_uris".into(), json!(state.workspace_uris));
    }
    renderer.push("session".to_string(), &Value::Object(record));
}

/// The start time of each turn's user message, by prompt text, in turn order
/// (the turn structure, fields 8 and 2; see the module docs). Turns whose
/// blobs are missing or carry no time are skipped: this only adds times.
pub(crate) fn user_message_times(
    source: &dyn BlobSource,
    state: &ConversationState,
) -> Result<Vec<(String, u64)>, CursorStoreError> {
    // `ConversationTurnStructure.agent_conversation_turn` (field 1) is an
    // `AgentConversationTurnStructure`, which `turns_old` holds directly.
    let mut agent_turns: Vec<Vec<u8>> = Vec::new();
    if state.turns.is_empty() {
        for id in &state.turns_old {
            if let Some(turn) = source.blob(id)? {
                agent_turns.push(turn);
            }
        }
    } else {
        for id in &state.turns {
            let Some(turn) = source.blob(id)? else {
                continue;
            };
            let Ok(fields) = wire::fields(&turn) else {
                continue;
            };
            if let Some(agent) = wire::last_bytes(&fields, 1) {
                agent_turns.push(agent.to_vec());
            }
        }
    }
    let mut times = Vec::new();
    for turn in agent_turns {
        let Ok(fields) = wire::fields(&turn) else {
            continue;
        };
        // `user_message` (field 1) is the blob id of a `UserMessage`.
        let Some(user_id) = wire::last_bytes(&fields, 1) else {
            continue;
        };
        let Some(user) = source.blob(user_id)? else {
            continue;
        };
        let Ok(user) = wire::fields(&user) else {
            continue;
        };
        let (Some(text), Some(started)) =
            (wire::last_string(&user, 1), wire::last_varint(&user, 25))
        else {
            continue;
        };
        if started > 0 && !text.trim().is_empty() {
            times.push((text.trim().to_string(), started));
        }
    }
    Ok(times)
}

/// Render every message of `state` (archives, then current messages), then
/// its sub-agents, each followed by its own messages.
pub(crate) fn render_messages(
    renderer: &mut Renderer,
    source: &dyn BlobSource,
    state: &ConversationState,
    subagent_id: Option<&str>,
    depth: usize,
) -> Result<(), CursorStoreError> {
    let mut times: VecDeque<(String, u64)> = user_message_times(source, state)?.into();
    for archive_id in &state.summary_archives {
        let Some(archive) = source.blob(archive_id)? else {
            push_problem(
                renderer,
                "missing_blob",
                "summary-archive",
                archive_id,
                subagent_id,
                None,
            );
            continue;
        };
        let Ok(fields) = wire::fields(&archive) else {
            push_problem(
                renderer,
                "undecodable_blob",
                "summary-archive",
                archive_id,
                subagent_id,
                Some(archive.len()),
            );
            continue;
        };
        for message_id in wire::bytes_of(&fields, 1) {
            render_message(
                renderer,
                source,
                message_id,
                "summary-archive",
                subagent_id,
                &mut times,
            )?;
        }
    }
    for message_id in &state.root_prompt_messages {
        render_message(
            renderer,
            source,
            message_id,
            "prompt",
            subagent_id,
            &mut times,
        )?;
    }
    if depth >= MAX_SUBAGENT_DEPTH {
        return Ok(());
    }
    // Inline states, then the ones stored as blobs (`subagent_state_refs`
    // wins for an id in both, as Cursor's resolver lets it), each sub-agent
    // once, in id order for a stable rendering.
    let mut subagents: BTreeMap<String, SubagentSource> = BTreeMap::new();
    for (id, inline) in &state.subagent_states {
        subagents.entry(id.clone()).or_default().inline = Some(inline.clone());
    }
    for (id, blob_id) in &state.subagent_state_refs {
        subagents.entry(id.clone()).or_default().blob_id = Some(blob_id.clone());
    }
    for (id, SubagentSource { inline, blob_id }) in subagents {
        let referenced = match &blob_id {
            Some(blob_id) => match source.blob(blob_id)? {
                Some(bytes) => Some(bytes),
                None if inline.is_some() => inline,
                None => {
                    push_problem(
                        renderer,
                        "missing_blob",
                        "subagent-state",
                        blob_id,
                        Some(&id),
                        None,
                    );
                    continue;
                }
            },
            None => inline,
        };
        let Some(persisted) = referenced else {
            continue;
        };
        render_subagent(renderer, source, state, &id, &persisted, depth)?;
    }
    Ok(())
}

/// Where a sub-agent's `SubagentPersistedState` is: inline (field 16), in a
/// blob (field 31), or both.
#[derive(Debug, Default)]
struct SubagentSource {
    inline: Option<Vec<u8>>,
    blob_id: Option<Vec<u8>>,
}

/// Render one sub-agent: its `subagent` record and its messages.
fn render_subagent(
    renderer: &mut Renderer,
    source: &dyn BlobSource,
    parent: &ConversationState,
    id: &str,
    persisted: &[u8],
    depth: usize,
) -> Result<(), CursorStoreError> {
    let decoded = wire::fields(persisted).ok().and_then(|fields| {
        let state = wire::last_bytes(&fields, 1).map(ConversationState::decode)?.ok()?;
        Some((state, fields))
    });
    let Some((state, fields)) = decoded else {
        let mut record = Map::new();
        record.insert("type".into(), json!("undecodable_blob"));
        record.insert("origin".into(), json!("subagent-state"));
        record.insert("subagent_id".into(), json!(id));
        record.insert("bytes".into(), json!(persisted.len()));
        renderer.push(format!("undecodable:subagent:{id}"), &Value::Object(record));
        return Ok(());
    };
    let mut record = Map::new();
    record.insert("type".into(), json!("subagent"));
    record.insert("subagent_id".into(), json!(id));
    if let Some(parent_call) = parent.subagent_parent_calls.get(id) {
        record.insert("parent_tool_call_id".into(), json!(parent_call));
    }
    let created = wire::last_varint(&fields, 2)
        .and_then(|ms| i64::try_from(ms).ok())
        .and_then(rfc3339_millis);
    if let Some(created) = created {
        record.insert("timestamp".into(), json!(created));
    }
    if let Some(model) = wire::last_string(&fields, 5).filter(|model| !model.is_empty()) {
        record.insert("model".into(), json!(model));
    }
    renderer.push(format!("subagent:{id}"), &Value::Object(record));
    // A sub-agent's events carry the tool call that started it, where the
    // parent says which one did; else its own id.
    let event_owner = parent.subagent_parent_calls.get(id).map_or(id, String::as_str);
    render_messages(renderer, source, &state, Some(event_owner), depth + 1)
}

/// Render the message blob `id`.
fn render_message(
    renderer: &mut Renderer,
    source: &dyn BlobSource,
    id: &[u8],
    origin: &str,
    subagent_id: Option<&str>,
    times: &mut VecDeque<(String, u64)>,
) -> Result<(), CursorStoreError> {
    let Some(bytes) = source.blob(id)? else {
        push_problem(renderer, "missing_blob", origin, id, subagent_id, None);
        return Ok(());
    };
    // A blob too costly to parse (SEC-681) is reported as undecodable.
    let Some(message) =
        crate::session_watchers::parse_json_checked::<Value>(&bytes).filter(Value::is_object)
    else {
        push_problem(
            renderer,
            "undecodable_blob",
            origin,
            id,
            subagent_id,
            Some(bytes.len()),
        );
        return Ok(());
    };
    let mut timestamp = None;
    if message.get("role").and_then(Value::as_str) == Some("user") {
        let prompt = message::user_text(&message).text;
        let prompt = prompt.trim();
        if let Some(position) = times.iter().position(|(text, _)| text == prompt) {
            // Turns are in order: a match consumes it and every earlier turn.
            let ms = times[position].1;
            times.drain(..=position);
            timestamp = i64::try_from(ms).ok().and_then(rfc3339_millis);
        }
    }
    renderer.referenced.insert(id.to_vec());
    renderer.push(
        format!("message:{}", hex::encode(id)),
        &message_record(origin, id, subagent_id, timestamp, message),
    );
    Ok(())
}

/// A `message` record.
pub(crate) fn message_record(
    origin: &str,
    id: &[u8],
    subagent_id: Option<&str>,
    timestamp: Option<String>,
    message: Value,
) -> Value {
    let mut record = Map::new();
    record.insert("type".into(), json!("message"));
    record.insert("origin".into(), json!(origin));
    record.insert("blob_id".into(), json!(hex::encode(id)));
    if let Some(subagent_id) = subagent_id {
        record.insert("subagent_id".into(), json!(subagent_id));
    }
    if let Some(timestamp) = timestamp {
        record.insert("timestamp".into(), json!(timestamp));
    }
    record.insert("message".into(), message);
    Value::Object(record)
}

/// A `missing_blob` or `undecodable_blob` record.
fn push_problem(
    renderer: &mut Renderer,
    kind: &str,
    origin: &str,
    id: &[u8],
    subagent_id: Option<&str>,
    bytes: Option<usize>,
) {
    let mut record = Map::new();
    record.insert("type".into(), json!(kind));
    record.insert("origin".into(), json!(origin));
    record.insert("blob_id".into(), json!(hex::encode(id)));
    if let Some(subagent_id) = subagent_id {
        record.insert("subagent_id".into(), json!(subagent_id));
    }
    if let Some(bytes) = bytes {
        record.insert("bytes".into(), json!(bytes));
    }
    renderer.push(
        format!("{kind}:{}", hex::encode(id)),
        &Value::Object(record),
    );
}

/// Whether `bytes` is a model message: a JSON object with a string `role`.
/// One too costly to parse (SEC-681) is not.
pub(crate) fn as_model_message(bytes: &[u8]) -> Option<Value> {
    if bytes.first() != Some(&b'{') {
        return None;
    }
    let value = crate::session_watchers::parse_json_checked::<Value>(bytes)?;
    value.get("role").and_then(Value::as_str)?;
    Some(value)
}

#[cfg(test)]
pub(crate) mod fixture {
    //! Synthetic Cursor conversation state, encoded the way `cursor-agent`
    //! writes it (field numbers from the module docs).

    use super::super::wire::encode::{bytes_field, map_entry, varint_field};
    use sha2::{Digest as _, Sha256};

    /// A content-addressed blob: its id is the SHA-256 of its bytes.
    #[derive(Debug, Clone)]
    pub(crate) struct Blob {
        pub(crate) id: Vec<u8>,
        pub(crate) bytes: Vec<u8>,
    }

    pub(crate) fn blob(bytes: Vec<u8>) -> Blob {
        Blob {
            id: Sha256::digest(&bytes).to_vec(),
            bytes,
        }
    }

    pub(crate) fn json_blob(value: &serde_json::Value) -> Blob {
        blob(value.to_string().into_bytes())
    }

    /// A `UserMessage` with `text` and `started_at_ms`.
    pub(crate) fn user_message(text: &str, started_at_ms: u64) -> Blob {
        let mut bytes = Vec::new();
        bytes_field(&mut bytes, 1, text.as_bytes());
        bytes_field(&mut bytes, 2, b"msg-1");
        varint_field(&mut bytes, 25, started_at_ms);
        blob(bytes)
    }

    /// A `ConversationTurnStructure` holding an agent turn whose user
    /// message is `user`.
    pub(crate) fn agent_turn(user: &Blob) -> Blob {
        let mut agent = Vec::new();
        bytes_field(&mut agent, 1, &user.id);
        let mut turn = Vec::new();
        bytes_field(&mut turn, 1, &agent);
        blob(turn)
    }

    /// A `ConversationSummaryArchive` of `messages`.
    pub(crate) fn summary_archive(messages: &[&Blob]) -> Blob {
        let mut bytes = Vec::new();
        for message in messages {
            bytes_field(&mut bytes, 1, &message.id);
        }
        bytes_field(&mut bytes, 2, b"summary");
        blob(bytes)
    }

    /// A `ConversationStateStructure`.
    #[derive(Debug, Default)]
    pub(crate) struct State<'a> {
        pub(crate) prompt: Vec<&'a Blob>,
        pub(crate) turns: Vec<&'a Blob>,
        pub(crate) archives: Vec<&'a Blob>,
        pub(crate) workspace_uris: Vec<&'a str>,
        pub(crate) branch: Option<&'a str>,
        pub(crate) started_at_ms: Option<u64>,
        /// Sub-agent id, its parent tool call, and its inline state.
        pub(crate) subagents: Vec<(&'a str, &'a str, Vec<u8>)>,
    }

    impl State<'_> {
        pub(crate) fn encode(&self) -> Vec<u8> {
            let mut bytes = Vec::new();
            for message in &self.prompt {
                bytes_field(&mut bytes, 1, &message.id);
            }
            for turn in &self.turns {
                bytes_field(&mut bytes, 8, &turn.id);
            }
            for uri in &self.workspace_uris {
                bytes_field(&mut bytes, 9, uri.as_bytes());
            }
            for archive in &self.archives {
                bytes_field(&mut bytes, 13, &archive.id);
            }
            for (id, parent_call, state) in &self.subagents {
                let mut persisted = Vec::new();
                bytes_field(&mut persisted, 1, state);
                varint_field(&mut persisted, 2, 1_767_225_600_000);
                bytes_field(&mut persisted, 5, b"sub-model");
                map_entry(&mut bytes, 16, id, &persisted);
                let mut run = Vec::new();
                bytes_field(&mut run, 1, parent_call.as_bytes());
                bytes_field(&mut run, 2, id.as_bytes());
                map_entry(&mut bytes, 30, parent_call, &run);
            }
            if let Some(branch) = self.branch {
                bytes_field(&mut bytes, 19, branch.as_bytes());
            }
            if let Some(started) = self.started_at_ms {
                varint_field(&mut bytes, 26, started);
            }
            bytes
        }
    }
}

/// Whether `bytes` decodes as a `ConversationStateStructure`, for the
/// hostile-stream tests, which reach the decoder from another module.
#[cfg(test)]
pub(crate) fn decode_state_for_tests(bytes: &[u8]) -> bool {
    ConversationState::decode(bytes).is_ok()
}

#[cfg(test)]
mod parse_cost_tests {
    use super::*;

    /// A message blob too costly to parse is no model message (SEC-681),
    /// and a small one still is: a blob is checked before it is parsed, as
    /// a JSONL line is. These 30 MB would parse into 15 million values,
    /// about 480 MB.
    #[test]
    #[serial_test::parallel(env)]
    fn a_costly_message_blob_is_not_parsed() {
        let dense = format!(
            "{{\"role\":\"user\",\"content\":[{}0]}}",
            "0,".repeat(15_000_000)
        );
        assert!(
            as_model_message(dense.as_bytes()).is_none(),
            "the costly blob was parsed"
        );
        assert!(as_model_message(br#"{"role":"user","content":"hi"}"#).is_some());
    }
}
