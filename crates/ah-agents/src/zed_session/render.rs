// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Zed threads rendered as records, one JSON object each, which the Zed
//! converter ([`crate::session_watchers::ZedSessionWatcher`]) turns into
//! events and `ah session-file audit` accounts for.
//!
//! # Agent threads
//!
//! A thread's JSON is read by its shape, as Zed's own loader does by its
//! `version` (`DbThread::from_json` in `crates/agent/src/db.rs` and
//! `SerializedThread::from_json` in `crates/agent/src/legacy_thread.rs`,
//! <https://github.com/zed-industries/zed/blob/9e84b066b55bc3609a30dd965075c12255b38b45/crates/agent/src/db.rs>):
//!
//! - `DbThread` (`version` "0.3.0", the agent panel since 2025): `messages`
//!   is a list of externally tagged `Message`s (`crates/agent/src/thread.rs`):
//!   `{"User": {"id", "content": [UserMessageContent]}}`,
//!   `{"Agent": {"content": [AgentMessageContent], "tool_results": {<id>:
//!   LanguageModelToolResult}, "reasoning_details"}}`, `"Resume"` and
//!   `{"Compaction": {"Summary": text} | {"ProviderNative": …}}`. User
//!   content is `{"Text": s}`, `{"Mention": {"uri": MentionUri, "content"}}`
//!   or `{"Image": {"source"}}`; agent content is `{"Text": s}`,
//!   `{"Thinking": {"text", "signature"}}`, `{"RedactedThinking": s}` or
//!   `{"ToolUse": {"id", "name", "raw_input", "input", …}}`, whose `input`
//!   is `{"type": "json"|"text", "value"}` (a bare JSON value before that,
//!   `LanguageModelToolUseInput` in `crates/language_model_core`).
//! - The legacy `SerializedThread` of the first agent panel (`version`
//!   "0.2.0", "0.1.0", or none): `messages` is a list of `{"id", "role":
//!   "user"|"assistant"|"system", "segments": [{"type": "text"|"thinking",
//!   "text"} | {"type": "RedactedThinking", "data"}], "tool_uses": [{"id",
//!   "name", "input"}], "tool_results": [{"tool_use_id", "is_error",
//!   "content", "output"}], "context"}`; the unversioned one has `text` in
//!   place of `segments`. As `SerializedThreadV0_1_0::upgrade` does, the
//!   tool results that 0.1.0 kept on the next user message are given to the
//!   assistant message before it, and, as `upgrade_from_agent_1` does, a
//!   user message without text segments takes its `context`.
//!
//! A message of neither shape, or a content part of a variant this reader
//! does not know, is rendered as `unknown_message` or `unknown_part` with
//! its tag, which converts to `Unknown`: it is counted, never dropped.
//!
//! Records, in thread order:
//!
//! | record | from |
//! |-|-|
//! | `thread` | the row: id, title, times, folder paths, parent; the JSON's model, profile, version, initial project snapshot (git) |
//! | `user_message` | a user message: its text, `[mention: <kind> <target>]` per mention, `[image]` per image |
//! | `agent_text` / `thinking` / `redacted_thinking` | an agent message's text, thinking and redacted thinking |
//! | `tool_call` | a tool use, with its result from the message's `tool_results` |
//! | `tool_result` | a result whose tool use is not in its message |
//! | `resume` | Zed's "Continue where you left off" turn |
//! | `compaction` | a compaction summary inserted after the messages it summarizes |
//! | `system_message` | a legacy system message |
//!
//! A mention's content (the file, symbol or selection text Zed inlined) is
//! not part of the user message: it is a copy of workspace content the
//! harness gave the model, like an attachment of Copilot Chat. Zed records
//! no time per message: the `thread` record carries the thread's creation
//! time (`created_at`, else `updated_at`), every record after it the same,
//! and the last record the thread's last update, so that the session spans
//! the right interval.
//!
//! # Text threads
//!
//! A text thread (`conversations/<title> - <n>.zed.json`, `SavedTextThread`
//! in `crates/assistant_text_thread/src/text_thread.rs`, removed from Zed
//! in 2026,
//! <https://github.com/zed-industries/zed/blob/11efe82a1fa35f4c6b66a88e8c0c9fc5f5cb67a6/crates/assistant_text_thread/src/text_thread.rs>)
//! is one text buffer, `text`, divided into messages at their `start`
//! offsets (UTF-8 bytes): a message runs to the next one's start. A
//! message's role and status are its `metadata` (0.4.0), or the
//! `message_metadata` entry of its id (0.1.0 to 0.3.0).
//! `thought_process_output_sections` mark the model's thinking and
//! `slash_command_output_sections` the output of a slash command (a file,
//! a fetched page, …) inserted into a message: the first are `thinking`
//! records, the second `slash_command_output` records (injected context),
//! the rest of a message its role's record. A text thread records no time
//! (its message ids are Lamport clocks) and no project: its records carry
//! the file's modification time, and it has no working directory.

use serde_json::{Map, Value, json};

use crate::session_watchers::rendered::RenderedRecord;

/// What the store says about a thread beside its JSON.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ThreadRow {
    /// The thread's id (`threads.id`, or the LMDB key).
    pub id: String,
    /// `threads.summary`: the title.
    pub title: Option<String>,
    /// `threads.updated_at` (RFC 3339).
    pub updated_at: Option<String>,
    /// `threads.created_at` (RFC 3339; added in 2026).
    pub created_at: Option<String>,
    /// `threads.parent_id`: the parent thread of a sub-agent thread.
    pub parent_id: Option<String>,
    /// `threads.folder_paths`, in the order the user gave them
    /// (`folder_paths_order`).
    pub folder_paths: Vec<String>,
    /// Which store holds it: `threads.db` or `lmdb`.
    pub store: &'static str,
}

fn text_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str).filter(|text| !text.trim().is_empty())
}

/// The record of a single-key object `{"Tag": body}` (an externally tagged
/// enum), or a bare string `"Tag"` (a unit variant).
fn tagged(value: &Value) -> Option<(&str, &Value)> {
    match value {
        Value::String(tag) => Some((tag.as_str(), &Value::Null)),
        Value::Object(map) if map.len() == 1 => map.iter().next().map(|(k, v)| (k.as_str(), v)),
        _ => None,
    }
}

/// The number of messages of a thread's JSON.
pub fn message_count(thread: &Value) -> u64 {
    thread
        .get("messages")
        .and_then(Value::as_array)
        .map_or(0, |messages| messages.len() as u64)
}

/// Accumulates records under keys `<thread>:<n>`.
struct Records {
    thread: String,
    records: Vec<(String, Value)>,
}

impl Records {
    fn push(&mut self, key: String, record: Value) {
        self.records.push((format!("{}:{key}", self.thread), record));
    }

    /// Stamp the records with `first` (all) and `last` (the last one), and
    /// serialize them.
    fn finish(self, first: Option<&str>, last: Option<&str>) -> Vec<RenderedRecord> {
        let count = self.records.len();
        self.records
            .into_iter()
            .enumerate()
            .map(|(index, (key, mut record))| {
                let stamp = if index + 1 == count && count > 1 {
                    last.or(first)
                } else {
                    first
                };
                if let (Some(stamp), Some(object)) = (stamp, record.as_object_mut()) {
                    object.entry("timestamp").or_insert_with(|| json!(stamp));
                }
                RenderedRecord {
                    key,
                    json: record.to_string(),
                }
            })
            .collect()
    }
}

/// The text of a tool result's content: Zed accepts a string, `{"Text": s}`,
/// `{"type": "text", "text": s}` or `{"text": s}`, or an image
/// (`LanguageModelToolResultContent`'s `Deserialize`), one or a list.
fn tool_result_text(content: Option<&Value>, output: Option<&Value>) -> String {
    fn part(value: &Value) -> Option<String> {
        match value {
            Value::String(text) => Some(text.clone()),
            Value::Object(map) => {
                let field = |name: &str| {
                    map.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, v)| v)
                };
                if let Some(text) = field("text").and_then(Value::as_str) {
                    return Some(text.to_string());
                }
                if field("image").is_some() || field("source").is_some() {
                    return Some("[image]".to_string());
                }
                None
            }
            _ => None,
        }
    }
    let parts: Vec<String> = match content {
        Some(Value::Array(items)) => items.iter().filter_map(part).collect(),
        Some(other) => part(other).into_iter().collect(),
        None => Vec::new(),
    };
    let text = parts.join("\n");
    if !text.trim().is_empty() {
        return text;
    }
    match output {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => text,
        Some(other) => other.to_string(),
    }
}

/// A tool use's arguments: `input` as `LanguageModelToolUseInput` reads it
/// (`{"type": "json"|"text", "value"}`, else the bare value), else the
/// `raw_input` string parsed as JSON, else that string.
fn tool_input(tool_use: &Value) -> Value {
    if let Some(input) = tool_use.get("input") {
        if let Some(object) = input.as_object() {
            if object.len() == 2 {
                if let (Some(kind), Some(value)) = (
                    object.get("type").and_then(Value::as_str),
                    object.get("value"),
                ) {
                    if kind == "json" || kind == "text" {
                        return value.clone();
                    }
                }
            }
        }
        if !input.is_null() {
            return input.clone();
        }
    }
    match tool_use.get("raw_input").and_then(Value::as_str) {
        Some(raw) => {
            crate::session_watchers::parse_embedded_json(raw).unwrap_or_else(|| json!(raw))
        }
        None => json!({}),
    }
}

fn tool_call_record(id: &str, name: &str, input: Value, result: Option<&Value>) -> Value {
    let mut record = json!({
        "type": "tool_call",
        "tool_use_id": id,
        "name": name,
        "input": input,
    });
    if let Some(result) = result {
        record["result"] = json!({
            "text": tool_result_text(result.get("content"), result.get("output")),
            "is_error": result.get("is_error").and_then(Value::as_bool).unwrap_or(false),
        });
    }
    record
}

fn tool_result_record(result: &Value, fallback_id: &str) -> Value {
    json!({
        "type": "tool_result",
        "tool_use_id": text_of(result, "tool_use_id").unwrap_or(fallback_id),
        "tool_name": result.get("tool_name").cloned().unwrap_or(Value::Null),
        "text": tool_result_text(result.get("content"), result.get("output")),
        "is_error": result.get("is_error").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// A mention as `[mention: <kind> <target>]`: the `MentionUri` variant and
/// its path, name or URL.
fn mention_marker(uri: &Value) -> String {
    let Some((kind, body)) = tagged(uri) else {
        return "[mention]".to_string();
    };
    let target = [
        "abs_path",
        "name",
        "url",
        "file_path",
        "skill_file_path",
        "base_ref",
    ]
    .into_iter()
    .find_map(|key| text_of(body, key));
    match target {
        Some(target) => format!("[mention: {} {target}]", kind.to_ascii_lowercase()),
        None => format!("[mention: {}]", kind.to_ascii_lowercase()),
    }
}

/// Render one `DbThread` user message's content.
fn render_user(records: &mut Records, index: usize, body: &Value) {
    let mut lines: Vec<String> = Vec::new();
    let mut unknown: Vec<String> = Vec::new();
    for part in body.get("content").and_then(Value::as_array).into_iter().flatten() {
        match tagged(part) {
            Some(("Text", Value::String(text))) => lines.push(text.clone()),
            Some(("Mention", mention)) => {
                lines.push(mention_marker(mention.get("uri").unwrap_or(&Value::Null)));
            }
            Some(("Image", _)) => lines.push("[image]".to_string()),
            Some((tag, _)) => unknown.push(tag.to_string()),
            None => unknown.push("<untagged>".to_string()),
        }
    }
    records.push(
        format!("{index}"),
        json!({
            "type": "user_message",
            "message_id": body.get("id").cloned().unwrap_or(Value::Null),
            "text": lines.join("\n"),
        }),
    );
    for (part, tag) in unknown.into_iter().enumerate() {
        records.push(
            format!("{index}:unknown:{part}"),
            json!({"type": "unknown_part", "role": "user", "part": tag}),
        );
    }
}

/// Render one `DbThread` agent message: its content in order, each tool use
/// with its result, then the results no tool use of it names.
fn render_agent(records: &mut Records, index: usize, body: &Value) {
    let results = body.get("tool_results").and_then(Value::as_object);
    let mut paired: Vec<&str> = Vec::new();
    for (part_index, part) in
        body.get("content").and_then(Value::as_array).into_iter().flatten().enumerate()
    {
        let key = format!("{index}:{part_index}");
        let record = match tagged(part) {
            Some(("Text", text)) => json!({"type": "agent_text", "text": text}),
            Some(("Thinking", thinking)) => json!({
                "type": "thinking",
                "text": thinking.get("text").cloned().unwrap_or(Value::Null),
            }),
            Some(("RedactedThinking", _)) => json!({"type": "redacted_thinking"}),
            Some(("ToolUse", tool_use)) => {
                let id = text_of(tool_use, "id").unwrap_or_default();
                let result = results.and_then(|results| results.get(id));
                if result.is_some() {
                    paired.push(id);
                }
                tool_call_record(
                    id,
                    text_of(tool_use, "name").unwrap_or("unknown"),
                    tool_input(tool_use),
                    result,
                )
            }
            Some((tag, _)) => json!({"type": "unknown_part", "role": "agent", "part": tag}),
            None => json!({"type": "unknown_part", "role": "agent", "part": "<untagged>"}),
        };
        records.push(key, record);
    }
    for (id, result) in results.into_iter().flatten() {
        if !paired.contains(&id.as_str()) {
            records.push(
                format!("{index}:result:{id}"),
                tool_result_record(result, id),
            );
        }
    }
}

/// The text of a legacy message: its `segments` (or the unversioned
/// `text`), text and thinking alike, as `upgrade_from_agent_1` reads a
/// user message.
fn legacy_text(message: &Value) -> String {
    if let Some(text) = message.get("text").and_then(Value::as_str) {
        return text.to_string();
    }
    message
        .get("segments")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|segment| segment.get("text").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The legacy messages with 0.1.0's tool results moved to the assistant
/// message before them (`SerializedThreadV0_1_0::upgrade`).
fn legacy_messages(messages: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::with_capacity(messages.len());
    for message in messages {
        let role = message.get("role").and_then(Value::as_str);
        let results =
            message.get("tool_results").and_then(Value::as_array).filter(|r| !r.is_empty());
        if let (Some("user"), Some(results)) = (role, results) {
            if let Some(last) = out.last_mut().filter(|last| last["role"] == "assistant") {
                let mut moved =
                    last.get("tool_results").and_then(Value::as_array).cloned().unwrap_or_default();
                moved.extend(results.iter().cloned());
                last["tool_results"] = Value::Array(moved);
                // The message carried the results to the API; Zed's
                // upgrade drops it. One with text of its own keeps it.
                let has_text = !legacy_text(message).trim().is_empty()
                    || text_of(message, "context").is_some();
                if has_text {
                    let mut rest = message.clone();
                    rest["tool_results"] = json!([]);
                    out.push(rest);
                }
                continue;
            }
        }
        out.push(message.clone());
    }
    out
}

/// Render one legacy message.
fn render_legacy(records: &mut Records, index: usize, message: &Value) {
    match message.get("role").and_then(Value::as_str) {
        Some("user") => {
            let mut text = legacy_text(message);
            if text.trim().is_empty() {
                text = message.get("context").and_then(Value::as_str).unwrap_or_default().to_string();
            }
            let results =
                message.get("tool_results").and_then(Value::as_array).filter(|r| !r.is_empty());
            // A 0.1.0 user message that only carried tool results with no
            // assistant message before it to give them to: the results.
            if !text.trim().is_empty() || results.is_none() {
                records.push(
                    format!("{index}"),
                    json!({"type": "user_message", "message_id": message.get("id"), "text": text}),
                );
            }
            for (n, result) in results.into_iter().flatten().enumerate() {
                records.push(format!("{index}:result:{n}"), tool_result_record(result, ""));
            }
        }
        Some("assistant") => {
            let mut part_index = 0usize;
            let mut push = |records: &mut Records, record: Value| {
                records.push(format!("{index}:{part_index}"), record);
                part_index += 1;
            };
            if let Some(text) = message.get("text").and_then(Value::as_str) {
                push(records, json!({"type": "agent_text", "text": text}));
            }
            for segment in message.get("segments").and_then(Value::as_array).into_iter().flatten() {
                let record = match segment.get("type").and_then(Value::as_str) {
                    Some("text") => json!({"type": "agent_text", "text": segment.get("text")}),
                    Some("thinking") => json!({"type": "thinking", "text": segment.get("text")}),
                    Some("RedactedThinking") => json!({"type": "redacted_thinking"}),
                    other => json!({
                        "type": "unknown_part",
                        "role": "assistant",
                        "part": other.unwrap_or("<untyped>"),
                    }),
                };
                push(records, record);
            }
            let results: Vec<&Value> =
                message.get("tool_results").and_then(Value::as_array).into_iter().flatten().collect();
            let mut paired = vec![false; results.len()];
            for tool_use in message.get("tool_uses").and_then(Value::as_array).into_iter().flatten() {
                let id = text_of(tool_use, "id").unwrap_or_default();
                let found = results
                    .iter()
                    .position(|result| result.get("tool_use_id").and_then(Value::as_str) == Some(id));
                if let Some(found) = found {
                    paired[found] = true;
                }
                push(
                    records,
                    tool_call_record(
                        id,
                        text_of(tool_use, "name").unwrap_or("unknown"),
                        tool_use.get("input").cloned().unwrap_or_else(|| json!({})),
                        found.map(|found| results[found]),
                    ),
                );
            }
            for (result, paired) in results.iter().zip(paired) {
                if !paired {
                    push(records, tool_result_record(result, ""));
                }
            }
        }
        Some("system") => records.push(
            format!("{index}"),
            json!({"type": "system_message", "text": legacy_text(message)}),
        ),
        other => records.push(
            format!("{index}"),
            json!({"type": "unknown_message", "shape": other.map_or("<no role>".to_string(), |role| format!("role {role}"))}),
        ),
    }
}

/// The header record of an agent thread.
fn thread_header(row: &ThreadRow, thread: &Value) -> Value {
    let snapshot = thread
        .pointer("/initial_project_snapshot/worktree_snapshots")
        .and_then(Value::as_array)
        .and_then(|worktrees| worktrees.first());
    let cwd = thread_cwd(row, thread);
    let mut header = Map::new();
    header.insert("type".into(), json!("thread"));
    header.insert("session_id".into(), json!(row.id));
    header.insert("cwd".into(), json!(cwd));
    header.insert(
        "title".into(),
        json!(
            row.title
                .as_deref()
                .or_else(|| text_of(thread, "title"))
                .or_else(|| text_of(thread, "summary"))
        ),
    );
    header.insert("folder_paths".into(), json!(row.folder_paths));
    header.insert("store".into(), json!(row.store));
    header.insert(
        "version".into(),
        json!(thread.get("version").and_then(Value::as_str).unwrap_or("unversioned")),
    );
    header.insert(
        "provider".into(),
        thread.pointer("/model/provider").cloned().unwrap_or(Value::Null),
    );
    header.insert(
        "model".into(),
        thread.pointer("/model/model").cloned().unwrap_or(Value::Null),
    );
    header.insert(
        "profile".into(),
        thread.get("profile").cloned().unwrap_or(Value::Null),
    );
    header.insert(
        "parent_session_id".into(),
        json!(row.parent_id.clone().or_else(|| {
            text_of(
                thread.get("subagent_context").unwrap_or(&Value::Null),
                "parent_thread_id",
            )
            .map(str::to_string)
        })),
    );
    header.insert("updated_at".into(), json!(updated_at(row, thread)));
    header.insert("created_at".into(), json!(row.created_at));
    if let Some(git) = snapshot
        .and_then(|worktree| worktree.get("git_state"))
        .filter(|git| git.is_object())
    {
        header.insert(
            "git".into(),
            json!({
                "branch": git.get("current_branch"),
                "repository_url": git.get("remote_url"),
                "commit_hash": git.get("head_sha"),
            }),
        );
    }
    Value::Object(header)
}

/// A thread's working directory: the first folder the user gave it
/// (`threads.folder_paths`), else, for a thread saved before Zed recorded
/// folders, the first worktree of its initial project snapshot.
pub fn thread_cwd(row: &ThreadRow, thread: &Value) -> Option<String> {
    row.folder_paths.first().cloned().or_else(|| {
        thread
            .pointer("/initial_project_snapshot/worktree_snapshots/0/worktree_path")
            .and_then(Value::as_str)
            .filter(|path| !path.trim().is_empty())
            .map(str::to_string)
    })
}

fn updated_at(row: &ThreadRow, thread: &Value) -> Option<String> {
    row.updated_at
        .clone()
        .or_else(|| thread.get("updated_at").and_then(Value::as_str).map(str::to_string))
}

/// Render an agent thread: its header, then its messages (see the module
/// docs).
pub fn render_thread(row: &ThreadRow, thread: &Value) -> Vec<RenderedRecord> {
    let mut records = Records {
        thread: row.id.clone(),
        records: Vec::new(),
    };
    records.push("thread".to_string(), thread_header(row, thread));
    let messages: Vec<Value> =
        thread.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
    // The current shape tags each message; the legacy one gives it a role.
    let legacy = messages.iter().any(|message| message.get("role").is_some());
    let messages = if legacy {
        legacy_messages(&messages)
    } else {
        messages
    };
    for (index, message) in messages.iter().enumerate() {
        if message.get("role").is_some() {
            render_legacy(&mut records, index, message);
            continue;
        }
        match tagged(message) {
            Some(("User", body)) => render_user(&mut records, index, body),
            Some(("Agent", body)) => render_agent(&mut records, index, body),
            Some(("Resume", _)) => records.push(format!("{index}"), json!({"type": "resume"})),
            Some(("Compaction", body)) => records.push(
                format!("{index}"),
                json!({
                    "type": "compaction",
                    "kind": tagged(body).map(|(kind, _)| kind).unwrap_or("<untagged>"),
                }),
            ),
            Some((tag, _)) => records.push(
                format!("{index}"),
                json!({"type": "unknown_message", "shape": format!("tag {tag}")}),
            ),
            None => records.push(
                format!("{index}"),
                json!({"type": "unknown_message", "shape": "<untagged>"}),
            ),
        }
    }
    let first = row.created_at.clone().or_else(|| updated_at(row, thread));
    let last = updated_at(row, thread);
    records.finish(first.as_deref(), last.as_deref())
}

/// One message of a text thread: where it starts, and its metadata.
struct TextMessage {
    start: usize,
    role: String,
    status: Value,
}

/// The messages of a text thread, in buffer order, with their roles: from
/// each message's `metadata` (0.4.0) or the `message_metadata` entry of its
/// id (earlier versions). A message without metadata is left out, as Zed's
/// upgrade leaves it out.
fn text_messages(document: &Value) -> Vec<TextMessage> {
    let metadata_map = document.get("message_metadata").and_then(Value::as_object);
    let mut messages: Vec<TextMessage> = document
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|message| {
            let start = usize::try_from(message.get("start")?.as_u64()?).ok()?;
            let metadata = message.get("metadata").or_else(|| {
                let id = message.get("id")?;
                let key = match id {
                    Value::Number(number) => number.to_string(),
                    Value::String(text) => text.clone(),
                    _ => return None,
                };
                metadata_map?.get(&key)
            })?;
            Some(TextMessage {
                start,
                role: metadata.get("role").and_then(Value::as_str).unwrap_or("unknown").to_string(),
                status: metadata.get("status").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    messages.sort_by_key(|message| message.start);
    messages
}

/// The `[start, end)` ranges of a text thread's sections of `key`.
fn section_ranges(document: &Value, key: &str) -> Vec<(usize, usize)> {
    document
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|section| {
            let range = section.get("range")?;
            let start = usize::try_from(range.get("start")?.as_u64()?).ok()?;
            let end = usize::try_from(range.get("end")?.as_u64()?).ok()?;
            (start < end).then_some((start, end))
        })
        .collect()
}

/// The largest char boundary of `text` at or below `offset`.
fn floor_boundary(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

/// Render a text thread (see the module docs). `fallback_id` is the file's
/// stem, for a thread without an `id`; `modified` the file's modification
/// time (RFC 3339).
pub fn render_text_thread(
    document: &Value,
    fallback_id: &str,
    modified: Option<&str>,
) -> Vec<RenderedRecord> {
    let id = text_of(document, "id").unwrap_or(fallback_id).to_string();
    let mut records = Records {
        thread: id.clone(),
        records: Vec::new(),
    };
    records.push(
        "thread".to_string(),
        json!({
            "type": "thread",
            "session_id": id,
            "cwd": null,
            "title": document.get("summary"),
            "store": "text-thread",
            "version": document.get("version"),
            "updated_at": modified,
        }),
    );
    let text = document.get("text").and_then(Value::as_str).unwrap_or_default();
    let thoughts = section_ranges(document, "thought_process_output_sections");
    let slash = section_ranges(document, "slash_command_output_sections");
    let messages = text_messages(document);
    for (index, message) in messages.iter().enumerate() {
        let start = floor_boundary(text, message.start);
        let end = floor_boundary(
            text,
            messages.get(index + 1).map_or(text.len(), |next| next.start),
        );
        if start >= end {
            continue;
        }
        // Split the message at every section edge inside it; each piece is
        // thinking, a slash command's output, or the message's own text.
        let mut edges = vec![start, end];
        for &(a, b) in thoughts.iter().chain(&slash) {
            for edge in [a, b] {
                let edge = floor_boundary(text, edge);
                if edge > start && edge < end {
                    edges.push(edge);
                }
            }
        }
        edges.sort_unstable();
        edges.dedup();
        let own_type = match message.role.as_str() {
            "user" => "user_message",
            "assistant" => "agent_text",
            "system" => "system_message",
            _ => "unknown_message",
        };
        let mut pieces: Vec<(&'static str, usize, usize)> = Vec::new();
        for window in edges.windows(2) {
            let (a, b) = (window[0], window[1]);
            let inside = |ranges: &[(usize, usize)]| ranges.iter().any(|&(s, e)| s <= a && b <= e);
            let kind = if inside(&thoughts) {
                "thinking"
            } else if inside(&slash) {
                "slash_command_output"
            } else {
                own_type
            };
            match pieces.last_mut() {
                Some(last) if last.0 == kind => last.2 = b,
                _ => pieces.push((kind, a, b)),
            }
        }
        for (part, (kind, a, b)) in pieces.into_iter().enumerate() {
            let piece = text[a..b].trim_end_matches('\n');
            if piece.trim().is_empty() {
                continue;
            }
            let mut record = json!({"type": kind, "text": piece});
            if kind == "unknown_message" {
                record["shape"] = json!(format!("role {}", message.role));
            }
            if !message.status.is_null() && message.role == "assistant" {
                record["status"] = message.status.clone();
            }
            records.push(format!("{index}:{part}"), record);
        }
    }
    records.finish(modified, modified)
}

/// The number of messages of a text thread with text.
pub fn text_thread_message_count(records: &[RenderedRecord]) -> u64 {
    records.len().saturating_sub(1) as u64
}
