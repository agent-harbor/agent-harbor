// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! MiniMax Code (`mcode`) session file watcher.
//!
//! [`MinimaxCodeSessionWatcher`] follows one session's `messages.jsonl` and
//! turns its records into [`SessionFileEvent`]s. The format is documented in
//! `docs/research/MiniMax-Code-Session-File-Format.md` (captured from 0.7.6).
//!
//! # Session file location
//!
//! ```text
//! <data-dir>/v2/sessions/<YYYY>/<MM>/<DD>/<HH>-<mm>-<ss>-<mmm>-session_<b64>/messages.jsonl
//! ```
//!
//! `<data-dir>` is `MINIMAX_DATA_DIR`, by default `~/.minimax`; `<b64>` is the
//! session id (`mvs_<hex>`) in unpadded base64url. `manifest.json` beside the
//! log names the session id too, and is preferred.
//!
//! # Record format
//!
//! Each line is `{message_id, turn_id, message}`, where `message` is a pi
//! agent-loop message:
//!
//! | `message.role` | Event                                                      |
//! |----------------|------------------------------------------------------------|
//! | `user`         | `UserMessage`: the `canonicalTextRange` slice of its text  |
//! | `assistant`    | `AgentMessage` per `text`, thinking per `thinking`, `ToolUse` per `toolCall` |
//! | `toolResult`   | `ToolResult` (`toolCallId`, `isError`)                     |
//!
//! MiniMax Code puts its own `<system-reminder>` blocks in front of the user's
//! text in the same block and records the user's own text as
//! `canonicalTextRange` (JavaScript string offsets, i.e. UTF-16 code units).
//! A user message without the range is converted whole.
//!
//! # Tool ids
//!
//! A `toolCall` block's `id` is the provider's tool-use id (the Anthropic
//! `tool_use.id`, unchanged), and its `toolResult` carries the same id in
//! `toolCallId`, so event fusion pairs them with the proxied request.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ah_core::observed_events::AgentType;
use async_trait::async_trait;
use base64::Engine as _;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio::sync::mpsc;
use tracing::{debug, trace, warn};
use uuid::Uuid;

use super::open_session_file_async;
use super::{
    DEFAULT_POLL_INTERVAL, EntryParseFailures, IgnoredRecordReason, IncrementalJsonlParser,
    JsonlFramingLimits, SessionEntryType, SessionFileEvent, SessionFileWatcher,
    SessionWatcherError, SessionWatcherResult, read_bounded_blocking,
};

/// The file name of a MiniMax Code session's message history.
pub const MESSAGES_FILE: &str = "messages.jsonl";
/// The session metadata file beside it.
pub const MANIFEST_FILE: &str = "manifest.json";
/// The prefix of a session directory's name after its time stamp.
const SESSION_DIR_MARKER: &str = "-session_";

/// Whether `path` is a MiniMax Code session log:
/// `…/v2/sessions/<YYYY>/<MM>/<DD>/<HH>-<mm>-<ss>-<mmm>-session_<b64>/messages.jsonl`.
/// The data root itself may be anywhere (`MINIMAX_DATA_DIR`), so the dated
/// layout under `v2/sessions/` is what identifies it.
pub fn is_minimax_code_session_log(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    let parts: Vec<&str> = normalized.rsplit('/').take(7).collect();
    let [file, dir, day, month, year, sessions, v2] = parts.as_slice() else {
        return false;
    };
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    *file == MESSAGES_FILE
        && *sessions == "sessions"
        && *v2 == "v2"
        && digits(year, 4)
        && digits(month, 2)
        && digits(day, 2)
        && session_id_from_dir_name(dir).is_some()
}

/// The session id encoded in a session directory's name
/// (`<HH>-<mm>-<ss>-<mmm>-session_<base64url(id)>`), when it decodes to an
/// `mvs_` id.
pub fn session_id_from_dir_name(dir_name: &str) -> Option<String> {
    let (stamp, encoded) = dir_name.split_once(SESSION_DIR_MARKER)?;
    let stamp_ok = stamp.len() == 12
        && stamp.split('-').map(str::len).eq([2, 2, 2, 3])
        && stamp.bytes().all(|b| b.is_ascii_digit() || b == b'-');
    if !stamp_ok {
        return None;
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(encoded).ok()?;
    let id = String::from_utf8(bytes).ok()?;
    id.starts_with("mvs_").then_some(id)
}

/// The session id of the log at `session_path`: `manifest.json`'s
/// `sessionId` when it can be read, else the one the directory name encodes.
fn session_id_for_log(session_path: &Path) -> Option<String> {
    let dir = session_path.parent()?;
    // The manifest is one JSON document, as long as a record may be at
    // most: a larger one is not read.
    let manifest_limit = JsonlFramingLimits::SESSION_WATCHERS.max_line_bytes as u64;
    let from_manifest = read_bounded_blocking(&dir.join(MANIFEST_FILE), manifest_limit)
        .ok()
        .flatten()
        // A manifest too costly to parse (SEC-681) is not read either.
        .and_then(|bytes| crate::session_watchers::parse_json_checked::<Value>(&bytes))
        .and_then(|manifest| manifest.get("sessionId")?.as_str().map(str::to_string))
        .filter(|id| !id.trim().is_empty());
    from_manifest.or_else(|| session_id_from_dir_name(dir.file_name()?.to_str()?))
}

/// The `SessionHeader` for the log at `session_path`. MiniMax Code writes no
/// header record, and `mcode --session <id>` reopens the same directory, so
/// the id names the conversation across launches. The working directory is
/// not in the log; it is in the runtime database's `local_runtime_sessions`
/// row, which this watcher does not open while `mcode` holds it.
fn session_header_event(session_path: &Path) -> Option<SessionFileEvent> {
    let session_id = session_id_for_log(session_path)?;
    Some(SessionFileEvent::new(
        format!("minimax-code-session-{session_id}-{}", Uuid::new_v4()),
        SessionEntryType::SessionHeader {
            session_id,
            cwd: String::new(),
            metadata: serde_json::json!({}),
        },
        0,
        AgentType::MinimaxCode,
    ))
}

/// The part of `text` between UTF-16 code-unit offsets `start` and `end`
/// (how JavaScript measures strings), or `None` when the range does not fall
/// on character boundaries inside the text.
fn utf16_slice(text: &str, start: usize, end: usize) -> Option<&str> {
    if start > end {
        return None;
    }
    let mut units = 0usize;
    let mut start_byte = None;
    let mut end_byte = None;
    for (byte, ch) in text.char_indices() {
        if units == start {
            start_byte = Some(byte);
        }
        if units == end {
            end_byte = Some(byte);
            break;
        }
        units += ch.len_utf16();
    }
    if units == end && end_byte.is_none() {
        end_byte = Some(text.len());
    }
    if units == start && start_byte.is_none() {
        start_byte = Some(text.len());
    }
    text.get(start_byte?..end_byte?)
}

/// The text blocks of a message's `content` (`[{type: "text", text}]`, or a
/// bare string), joined with newlines.
fn text_blocks(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// MiniMax Code session file watcher.
#[derive(Debug)]
pub struct MinimaxCodeSessionWatcher {
    session_path: PathBuf,
    running: Arc<AtomicBool>,
    offset: Arc<AtomicU64>,
    /// Entries that failed to parse; see [`EntryParseFailures`].
    parse_failures: Arc<EntryParseFailures>,
    shutdown_tx: Option<mpsc::Sender<()>>,
}

impl MinimaxCodeSessionWatcher {
    /// A watcher for the `messages.jsonl` at `session_path`.
    pub fn new(session_path: PathBuf) -> Self {
        Self {
            session_path,
            running: Arc::new(AtomicBool::new(false)),
            offset: Arc::new(AtomicU64::new(0)),
            parse_failures: EntryParseFailures::new(),
            shutdown_tx: None,
        }
    }

    /// Parse one `messages.jsonl` line into its events (see the module docs).
    pub fn parse_entry(
        &self,
        line_offset: u64,
        json_line: &str,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        let record: Value =
            serde_json::from_str(json_line).map_err(|e| SessionWatcherError::JsonParse {
                offset: line_offset,
                message: format!("Failed to parse MiniMax Code messages.jsonl entry: {e}"),
            })?;
        let entries = Self::convert_record(&record);
        let mut events = Vec::with_capacity(entries.len());
        for entry in entries {
            let mut event = SessionFileEvent::new(
                format!("minimax-code-{}", Uuid::new_v4()),
                entry,
                line_offset,
                AgentType::MinimaxCode,
            );
            event.raw_json = Some(json_line.to_string());
            events.push(event);
        }
        super::number_record_parts(&mut events);
        Ok(events)
    }

    /// The entries one record converts to.
    fn convert_record(record: &Value) -> Vec<SessionEntryType> {
        let Some(message) = record.get("message") else {
            return vec![SessionEntryType::Unknown {
                description: "MiniMax Code messages.jsonl record without a message".to_string(),
            }];
        };
        match message.get("role").and_then(Value::as_str) {
            Some("user") => Self::user_prompt(message)
                .map(|content| SessionEntryType::UserMessage { content })
                .into_iter()
                .collect(),
            Some("assistant") => Self::assistant_entries(message),
            Some("toolResult") => Self::tool_result(message).into_iter().collect(),
            other => vec![SessionEntryType::Unknown {
                description: format!(
                    "Unknown MiniMax Code message role: {}",
                    other.unwrap_or("<none>")
                ),
            }],
        }
    }

    /// What the user typed: the `canonicalTextRange` of the message's text
    /// when it has one that falls inside it, else the whole text. `None` for
    /// an empty message.
    fn user_prompt(message: &Value) -> Option<String> {
        let text = text_blocks(message.get("content"));
        let range = message.get("canonicalTextRange");
        let offset = |key: &str| {
            range
                .and_then(|r| r.get(key))
                .and_then(Value::as_u64)
                .and_then(|n| usize::try_from(n).ok())
        };
        let prompt = match (offset("startOffset"), offset("endOffset")) {
            (Some(start), Some(end)) => utf16_slice(&text, start, end).unwrap_or(&text),
            _ => &text,
        };
        let prompt = prompt.trim();
        (!prompt.is_empty()).then(|| prompt.to_string())
    }

    /// An assistant message's text, thinking and tool-call blocks, in order.
    fn assistant_entries(message: &Value) -> Vec<SessionEntryType> {
        let Some(blocks) = message.get("content").and_then(Value::as_array) else {
            return Vec::new();
        };
        let mut entries = Vec::new();
        for block in blocks {
            let text = |key: &str| {
                block
                    .get(key)
                    .and_then(Value::as_str)
                    .filter(|t| !t.trim().is_empty())
                    .map(str::to_string)
            };
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(content) = text("text") {
                        entries.push(SessionEntryType::AgentMessage {
                            content,
                            is_thinking: false,
                        });
                    }
                }
                Some("thinking") => {
                    if let Some(content) = text("thinking") {
                        entries.push(SessionEntryType::AgentMessage {
                            content,
                            is_thinking: true,
                        });
                    }
                }
                Some("toolCall") => entries.push(SessionEntryType::ToolUse {
                    tool_name: block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                        .to_string(),
                    tool_id: block
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|id| !id.trim().is_empty())
                        .map(str::to_string),
                    args: block
                        .get("arguments")
                        .cloned()
                        .unwrap_or_else(|| Value::Object(serde_json::Map::new())),
                }),
                other => entries.push(SessionEntryType::Unknown {
                    description: format!(
                        "Unknown MiniMax Code assistant block: {}",
                        other.unwrap_or("<none>")
                    ),
                }),
            }
        }
        entries
    }

    /// A tool result, paired with its call by `toolCallId`.
    fn tool_result(message: &Value) -> Option<SessionEntryType> {
        let tool_id = message
            .get("toolCallId")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())?
            .to_string();
        Some(SessionEntryType::ToolResult {
            tool_id,
            content: text_blocks(message.get("content")),
            is_error: message.get("isError").and_then(Value::as_bool).unwrap_or(false),
        })
    }

    /// Why this reader converts `record` to no event, or `None` when it
    /// converts the record or does not know its shape. The import audit
    /// counts such a record as `ignored` under the reason.
    pub fn no_event_reason(record: &Value) -> Option<IgnoredRecordReason> {
        let message = record.get("message")?;
        match message.get("role").and_then(Value::as_str)? {
            "user" if Self::user_prompt(message).is_none() => {
                Some(IgnoredRecordReason::EmptyContent)
            }
            "assistant" if Self::assistant_entries(message).is_empty() => {
                Some(IgnoredRecordReason::EmptyContent)
            }
            _ => None,
        }
    }

    async fn watch_loop(
        session_path: PathBuf,
        running: Arc<AtomicBool>,
        offset: Arc<AtomicU64>,
        parse_failures: Arc<EntryParseFailures>,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        start_from_end: bool,
    ) {
        let watcher = MinimaxCodeSessionWatcher {
            session_path: session_path.clone(),
            running: running.clone(),
            offset: offset.clone(),
            parse_failures: Arc::clone(&parse_failures),
            shutdown_tx: None,
        };
        let mut parser = IncrementalJsonlParser::new(0)
            .counting_skipped_lines_in(Arc::clone(&parse_failures), "MinimaxCodeSessionWatcher");
        let mut buffer = vec![0u8; 8192];

        let mut file = loop {
            if !running.load(Ordering::Relaxed) {
                return;
            }
            if shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                return;
            }
            match open_session_file_async(&session_path).await {
                Ok(f) => break f,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    trace!(
                        "MinimaxCodeSessionWatcher: waiting for {}",
                        session_path.display()
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
                Err(e) => {
                    warn!(
                        "MinimaxCodeSessionWatcher: cannot open {}: {e}",
                        session_path.display()
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
            }
        };

        // The header names the conversation whether or not the file's
        // existing lines are skipped.
        if let Some(header) = session_header_event(&session_path) {
            if event_tx.send(header).await.is_err() {
                running.store(false, Ordering::Relaxed);
                return;
            }
        }
        if start_from_end {
            if let Ok(pos) = file.seek(SeekFrom::End(0)).await {
                offset.store(pos, Ordering::Relaxed);
                parser.reset(pos);
            }
        }

        loop {
            if !running.load(Ordering::Relaxed) {
                return;
            }
            if shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                return;
            }
            let current_offset = offset.load(Ordering::Relaxed);
            if let Err(e) = file.seek(SeekFrom::Start(current_offset)).await {
                warn!("MinimaxCodeSessionWatcher: seek failed: {e}");
                tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                continue;
            }
            match file.read(&mut buffer).await {
                Ok(0) => {
                    // A shorter file was rewritten (trimmed): start over. A
                    // longer one grew behind an open handle at EOF: reopen.
                    if let Ok(metadata) = tokio::fs::metadata(&session_path).await {
                        if metadata.len() < current_offset {
                            debug!("MinimaxCodeSessionWatcher: file truncated, resetting");
                            offset.store(0, Ordering::Relaxed);
                            parser.reset(0);
                        }
                        if metadata.len() != current_offset {
                            if let Ok(f) = open_session_file_async(&session_path).await {
                                file = f;
                            }
                        }
                    }
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
                Ok(bytes_read) => {
                    for (line_offset, json_line) in parser.parse_new_content(&buffer[..bytes_read])
                    {
                        match watcher.parse_entry(line_offset, &json_line) {
                            Ok(events) => {
                                for event in events {
                                    if event_tx.send(event).await.is_err() {
                                        running.store(false, Ordering::Relaxed);
                                        return;
                                    }
                                }
                            }
                            Err(e) => parse_failures.record(
                                "MinimaxCodeSessionWatcher",
                                Some(line_offset),
                                &e,
                            ),
                        }
                    }
                    offset.store(parser.offset(), Ordering::Relaxed);
                }
                Err(e) => {
                    warn!("MinimaxCodeSessionWatcher: read failed: {e}");
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
            }
        }
    }
}

/// Dropping a running watcher ends its watch task; see
/// [`super::signal_watch_task_stop`].
impl Drop for MinimaxCodeSessionWatcher {
    fn drop(&mut self) {
        super::signal_watch_task_stop(&self.running, &mut self.shutdown_tx);
    }
}

#[async_trait]
impl SessionFileWatcher for MinimaxCodeSessionWatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::MinimaxCode
    }

    fn session_path(&self) -> &Path {
        &self.session_path
    }

    async fn start(
        &mut self,
        start_from_end: bool,
    ) -> SessionWatcherResult<mpsc::Receiver<SessionFileEvent>> {
        if self.running.load(Ordering::Relaxed) {
            return Err(SessionWatcherError::Io(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "Watcher is already running",
            )));
        }
        let (event_tx, event_rx) = mpsc::channel(100);
        let (shutdown_tx, shutdown_rx) = mpsc::channel(1);
        self.running.store(true, Ordering::Relaxed);
        self.shutdown_tx = Some(shutdown_tx);
        tokio::spawn(Self::watch_loop(
            self.session_path.clone(),
            self.running.clone(),
            self.offset.clone(),
            Arc::clone(&self.parse_failures),
            event_tx,
            shutdown_rx,
            start_from_end,
        ));
        debug!(
            "MinimaxCodeSessionWatcher: watching {}",
            self.session_path.display()
        );
        Ok(event_rx)
    }

    async fn stop(&mut self) -> SessionWatcherResult<()> {
        if !self.running.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.running.store(false, Ordering::Relaxed);
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(()).await;
        }
        Ok(())
    }

    fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    fn current_offset(&self) -> u64 {
        self.offset.load(Ordering::Relaxed)
    }

    fn entry_parse_failures(&self) -> Option<Arc<EntryParseFailures>> {
        Some(Arc::clone(&self.parse_failures))
    }
}

/// Tests over the 0.7.6 capture in
/// `tests/fixtures/minimax-code/0.7.6/tools/` (a headless turn that ran one
/// `bash` call, paths redacted to `/home/user`).
#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::{Duration, timeout};

    const FIXTURE: &str =
        include_str!("../../tests/fixtures/minimax-code/0.7.6/tools/messages.jsonl");
    const MANIFEST: &str =
        include_str!("../../tests/fixtures/minimax-code/0.7.6/tools/manifest.json");
    const SESSION_DIR: &str =
        "17-45-44-684-session_bXZzX2U2N2NkYmRiMDg1ZjRlYmY5YWQ0YmUyN2ViMGNlZTEz";
    const SESSION_ID: &str = "mvs_e67cdbdb085f4ebf9ad4be27eb0cee13";

    /// A per-test log file; a failure names it instead of printing it.
    fn log_path(test: &str) -> PathBuf {
        let dir = std::env::temp_dir().join("ah-agents-minimax-code-watcher-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        std::fs::write(&path, "").expect("log file");
        path
    }

    fn entries(events: &[SessionFileEvent]) -> Vec<&SessionEntryType> {
        events.iter().map(|event| &event.entry_type).collect()
    }

    #[test]
    fn test_minimax_code_session_watcher_converts_captured_tool_turn() {
        let log = log_path("test_minimax_code_session_watcher_converts_captured_tool_turn");
        let watcher = MinimaxCodeSessionWatcher::new(PathBuf::from("messages.jsonl"));
        let mut all = Vec::new();
        for (index, line) in FIXTURE.lines().enumerate() {
            all.extend(watcher.parse_entry(index as u64, line).expect("parses"));
        }
        std::fs::write(&log, format!("{:#?}", entries(&all))).unwrap();
        let entries = entries(&all);
        let ok = matches!(
            entries.as_slice(),
            [
                SessionEntryType::UserMessage { content: prompt },
                SessionEntryType::ToolUse { tool_name, tool_id: Some(call), args },
                SessionEntryType::ToolResult { tool_id, content, is_error: false },
                SessionEntryType::AgentMessage { content: reply, is_thinking: false },
            ] if prompt == "run the marker command"
                && tool_name == "bash"
                && call == "toolu_poc_1"
                && args["command"] == "echo poc-tool-output"
                && tool_id == "toolu_poc_1"
                && content == "poc-tool-output\n"
                && reply == "done after tool"
        );
        assert!(ok, "unexpected events (log: {})", log.display());
    }

    #[test]
    fn minimax_code_user_prompt_uses_the_utf16_canonical_range() {
        // `é` and the emoji are 1 and 2 UTF-16 code units, 2 and 4 bytes.
        let text = "<system-reminder>x</system-reminder>\n\né 😀 hi";
        let start = "<system-reminder>x</system-reminder>\n\n".encode_utf16().count();
        let end = text.encode_utf16().count();
        let message = serde_json::json!({
            "role": "user",
            "content": [{ "type": "text", "text": text }],
            "canonicalTextRange": { "startOffset": start, "endOffset": end }
        });
        assert_eq!(
            MinimaxCodeSessionWatcher::user_prompt(&message).as_deref(),
            Some("é 😀 hi")
        );
        let unranged = serde_json::json!({ "role": "user", "content": "plain" });
        assert_eq!(
            MinimaxCodeSessionWatcher::user_prompt(&unranged).as_deref(),
            Some("plain")
        );
        let out_of_range = serde_json::json!({
            "role": "user", "content": "short",
            "canonicalTextRange": { "startOffset": 2, "endOffset": 99 }
        });
        assert_eq!(
            MinimaxCodeSessionWatcher::user_prompt(&out_of_range).as_deref(),
            Some("short"),
            "a range outside the text falls back to the whole text"
        );
        assert_eq!(utf16_slice("a😀b", 1, 2), None, "inside a surrogate pair");
        assert_eq!(utf16_slice("a😀b", 1, 3), Some("😀"));
    }

    #[test]
    fn minimax_code_session_paths_and_ids() {
        let log = format!("/home/u/.minimax/v2/sessions/2026/11/24/{SESSION_DIR}/messages.jsonl");
        assert!(is_minimax_code_session_log(&log));
        assert!(is_minimax_code_session_log(&log.replace('/', "\\")));
        assert_eq!(
            session_id_from_dir_name(SESSION_DIR).as_deref(),
            Some(SESSION_ID)
        );
        for not_a_log in [
            format!("/home/u/.minimax/v2/sessions/2026/11/24/{SESSION_DIR}/llm-call.json"),
            format!("/home/u/.minimax/sessions/2026/11/24/{SESSION_DIR}/messages.jsonl"),
            "/home/u/.minimax/v2/sessions/2026/11/24/not-a-session/messages.jsonl".to_string(),
            "/home/u/.grok/sessions/x/messages.jsonl".to_string(),
        ] {
            assert!(!is_minimax_code_session_log(&not_a_log), "{not_a_log}");
        }
        assert_eq!(
            session_id_from_dir_name("17-45-44-684-session_bm90LW12cw"),
            None,
            "an id that is not mvs_ is refused"
        );
        assert_eq!(
            super::super::infer_agent_type_from_path(Path::new(&log)),
            AgentType::MinimaxCode
        );
    }

    /// The watcher follows a live log in a session directory: the header
    /// comes from `manifest.json`, then each appended record's events.
    #[tokio::test]
    async fn minimax_code_watcher_follows_a_growing_log() {
        let home = tempfile::TempDir::new().unwrap();
        let dir = home.path().join(format!(".minimax/v2/sessions/2026/11/24/{SESSION_DIR}"));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(MANIFEST_FILE), MANIFEST).unwrap();
        let path = dir.join(MESSAGES_FILE);
        let mut lines = FIXTURE.lines();
        std::fs::write(&path, format!("{}\n", lines.next().unwrap())).unwrap();

        let mut watcher = MinimaxCodeSessionWatcher::new(path.clone());
        let mut rx = watcher.start(false).await.expect("start");
        async fn next_event(rx: &mut mpsc::Receiver<SessionFileEvent>) -> SessionFileEvent {
            timeout(Duration::from_secs(10), rx.recv())
                .await
                .expect("an event in time")
                .expect("the channel stays open")
        }
        let header = next_event(&mut rx).await;
        assert!(
            matches!(&header.entry_type, SessionEntryType::SessionHeader { session_id, .. } if session_id == SESSION_ID),
            "{:?}",
            header.entry_type
        );
        assert!(matches!(
            next_event(&mut rx).await.entry_type,
            SessionEntryType::UserMessage { .. }
        ));

        let rest: String = lines.map(|line| format!("{line}\n")).collect();
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        std::io::Write::write_all(&mut file, rest.as_bytes()).unwrap();
        assert!(matches!(
            next_event(&mut rx).await.entry_type,
            SessionEntryType::ToolUse { .. }
        ));
        assert!(matches!(
            next_event(&mut rx).await.entry_type,
            SessionEntryType::ToolResult { .. }
        ));
        assert!(matches!(
            next_event(&mut rx).await.entry_type,
            SessionEntryType::AgentMessage { .. }
        ));
        watcher.stop().await.unwrap();
    }

    #[test]
    fn minimax_code_unknown_shapes_stay_visible() {
        let watcher = MinimaxCodeSessionWatcher::new(PathBuf::from("messages.jsonl"));
        let events =
            watcher.parse_entry(0, r#"{"message":{"role":"system","content":[]}}"#).unwrap();
        assert!(matches!(
            entries(&events).as_slice(),
            [SessionEntryType::Unknown { .. }]
        ));
        assert!(watcher.parse_entry(1, "not json").is_err());
        let empty_user = serde_json::json!({"message":{"role":"user","content":[]}});
        assert_eq!(
            MinimaxCodeSessionWatcher::no_event_reason(&empty_user),
            Some(IgnoredRecordReason::EmptyContent)
        );
    }
}
