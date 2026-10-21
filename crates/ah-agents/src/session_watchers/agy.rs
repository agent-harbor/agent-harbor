// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AntiGravity CLI Session File Watcher
//!
//! This module provides [`AntiGravitySessionWatcher`] for monitoring AntiGravity CLI
//! session files and parsing new entries as they're written.
//!
//! # Session File Location
//!
//! `agy` keeps no state under `~/.antigravity` — everything lives under
//! `~/.gemini`, in a *data root* named by `--app_data_dir`:
//!
//! ```text
//! ~/.gemini/<root>/brain/<conversation-id>/.system_generated/logs/transcript_full.jsonl  (complete)
//! ~/.gemini/<root>/brain/<conversation-id>/.system_generated/logs/transcript.jsonl       (lossy)
//! ~/.gemini/<root>/conversations/<conversation-id>.db                                    (authoritative)
//! ```
//!
//! Without `--app_data_dir`, `<root>` is `antigravity-cli` and holds real
//! directories. With `--app_data_dir=antigravity`, `<root>` is `antigravity`
//! and `~/.gemini/antigravity-cli/brain/<id>` is a symlink into it.
//!
//! The two transcripts carry the same steps. `transcript.jsonl` elides long
//! fields and lists them in `truncated_fields`; `transcript_full.jsonl` keeps
//! them. This watcher parses whichever file it is given (the line format is
//! the same). One-shot readers that convert a conversation resolve the
//! complete one first; see [`crate::agy_session::source`]. The live recorder
//! (`recorder_ingest`) applies the same precedence when it selects the file
//! to tail.
//!
//! The authoritative store is `conversations/<id>.db` (SQLite holding
//! undocumented protobuf blobs); we deliberately parse the plain-text
//! transcripts instead. See
//! [`docs/research/AntiGravity-Session-File-Format.md`] for the full derivation.
//!
//! # Entry Format
//!
//! One JSON object per line. Every entry carries `step_index`, `source`
//! (`SYSTEM` | `MODEL` | `USER_EXPLICIT`), `type`, `status` (`DONE` | `RUNNING`)
//! and `created_at`; most also carry `content`.
//!
//! - `{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT",...,"content":"<USER_REQUEST>…</USER_REQUEST>…"}`
//! - `{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE",...,"content":"…","thinking":"…","tool_calls":[{"name":"grep_search","args":{…}}]}`
//! - `{"step_index":10,"source":"MODEL","type":"RUN_COMMAND",...,"content":"Created At: …\nCompleted At: …"}`
//!
//! Two format properties drive the parsing below:
//!
//! * `tool_calls[].args` values are **JSON-encoded strings** (double-encoded),
//!   so each value is decoded once before being surfaced.
//! * There is **no native tool-call id**. Correlation is positional, so we
//!   synthesize `agy:<step_index>:<ordinal>` as the tool id and pair each
//!   tool-result entry with the most recent pending call.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ah_core::observed_events::AgentType;
use async_trait::async_trait;
use serde_json::Value;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio::sync::mpsc;
use tracing::{debug, trace, warn};
use uuid::Uuid;

use super::{
    DEFAULT_POLL_INTERVAL, EntryParseFailures, IncrementalJsonlParser, SessionEntryType,
    SessionFileEvent, SessionFileWatcher, SessionWatcherError, SessionWatcherResult,
};

/// Build the positional tool id used to correlate a call with its result.
///
/// `agy` emits no tool-call identifier, so AH derives one from the step index
/// that produced the call plus the call's ordinal within that step. Entries
/// written before `step_index` existed (or hand-built fixtures that omit it)
/// fall back to `unknown`, which still pairs consistently within a file.
fn synthetic_tool_id(step_index: Option<u64>, ordinal: usize) -> String {
    match step_index {
        Some(index) => format!("agy:{index}:{ordinal}"),
        None => format!("agy:unknown:{ordinal}"),
    }
}

/// Unwrap the `<USER_REQUEST>` envelope `agy` wraps around user turns.
///
/// Returns the inner request when the envelope is present, otherwise the input
/// unchanged so hand-written fixtures and future format changes degrade to
/// "pass the content through" rather than to an empty message.
fn extract_user_request(content: &str) -> &str {
    const OPEN: &str = "<USER_REQUEST>";
    const CLOSE: &str = "</USER_REQUEST>";
    let Some(start) = content.find(OPEN) else {
        return content;
    };
    let body = &content[start + OPEN.len()..];
    match body.find(CLOSE) {
        Some(end) => body[..end].trim(),
        None => body.trim(),
    }
}

/// Decode `tool_calls[].args`, whose values are JSON-encoded strings.
///
/// `agy` serializes each argument value a second time, so a boolean argument
/// arrives as the five characters `false` and a string argument arrives with
/// its own quotes embedded. Decoding once yields the value the model actually
/// passed; values that are not valid JSON are kept verbatim.
fn decode_tool_args(args: Option<&Value>) -> Value {
    let Some(Value::Object(map)) = args else {
        return args.cloned().unwrap_or_else(|| Value::Object(serde_json::Map::new()));
    };

    let decoded = map
        .iter()
        .map(|(key, value)| {
            let decoded = match value.as_str() {
                Some(raw) => serde_json::from_str::<Value>(raw).unwrap_or_else(|_| value.clone()),
                None => value.clone(),
            };
            (key.clone(), decoded)
        })
        .collect::<serde_json::Map<_, _>>();

    Value::Object(decoded)
}

/// AntiGravity CLI session file watcher.
///
/// Monitors one transcript (`transcript_full.jsonl` or `transcript.jsonl`)
/// and emits [`SessionFileEvent`]s for user messages, assistant text, tool
/// calls, and tool results.
#[derive(Debug)]
pub struct AntiGravitySessionWatcher {
    session_path: PathBuf,
    running: Arc<AtomicBool>,
    offset: Arc<AtomicU64>,
    /// Entries that failed to parse; see [`EntryParseFailures`].
    parse_failures: Arc<EntryParseFailures>,
    shutdown_tx: Option<mpsc::Sender<()>>,
}

impl AntiGravitySessionWatcher {
    /// Create a new AntiGravity session watcher for one transcript file.
    pub fn new(session_path: PathBuf) -> Self {
        Self {
            session_path,
            running: Arc::new(AtomicBool::new(false)),
            offset: Arc::new(AtomicU64::new(0)),
            parse_failures: EntryParseFailures::new(),
            shutdown_tx: None,
        }
    }

    /// Parse a single transcript line without running the watch loop.
    ///
    /// Exposed so the session writer's round-trip test can assert that what AH
    /// writes is what AH reads back — the property that actually matters for
    /// session forking, and the one a writer-only test cannot check.
    pub fn parse_entry_for_test(
        &self,
        line_offset: u64,
        json_line: &str,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        self.parse_entry(line_offset, json_line)
    }

    /// Parse a transcript line into one or more events.
    fn parse_entry(
        &self,
        line_offset: u64,
        json_line: &str,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        let value: Value =
            serde_json::from_str(json_line).map_err(|e| SessionWatcherError::JsonParse {
                offset: line_offset,
                message: format!("Failed to parse AntiGravity transcript entry: {e}"),
            })?;

        let entry_type = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let step_index = value.get("step_index").and_then(Value::as_u64);

        let events = match entry_type {
            // The only user-authored entry type. `content` is an envelope, not
            // the raw prompt, so unwrap `<USER_REQUEST>` and drop the trailing
            // `<ADDITIONAL_METADATA>` block (wall clock, workspace listing) —
            // otherwise a forked session replays a stale clock as user intent.
            "USER_INPUT" => match value.get("content").and_then(|v| v.as_str()) {
                Some(content) => vec![SessionEntryType::UserMessage {
                    content: extract_user_request(content).to_string(),
                }],
                None => Vec::new(),
            },

            // The assistant turn: prose in `content`, reasoning in `thinking`,
            // and zero or more calls in `tool_calls`.
            "PLANNER_RESPONSE" => {
                let mut entries = Vec::new();

                if let Some(thinking) =
                    value.get("thinking").and_then(|v| v.as_str()).filter(|t| !t.trim().is_empty())
                {
                    entries.push(SessionEntryType::AgentMessage {
                        content: thinking.to_string(),
                        is_thinking: true,
                    });
                }

                if let Some(content) =
                    value.get("content").and_then(|v| v.as_str()).filter(|c| !c.trim().is_empty())
                {
                    entries.push(SessionEntryType::AgentMessage {
                        content: content.to_string(),
                        is_thinking: false,
                    });
                }

                if let Some(tool_calls) = value.get("tool_calls").and_then(|v| v.as_array()) {
                    for (ordinal, tool_call) in tool_calls.iter().enumerate() {
                        entries.push(SessionEntryType::ToolUse {
                            tool_name: tool_call
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("unknown")
                                .to_string(),
                            // No native id exists; synthesize a positional one
                            // so the result entry below can pair with it.
                            tool_id: Some(synthetic_tool_id(step_index, ordinal)),
                            args: decode_tool_args(tool_call.get("args")),
                        });
                    }
                }

                if entries.is_empty() {
                    entries.push(SessionEntryType::Unknown {
                        description: "PLANNER_RESPONSE with no content, thinking, or tool_calls"
                            .to_string(),
                    });
                }

                entries
            }

            // Tool-result entries. `agy` names them after the tool that ran
            // rather than tagging them with a shared "result" type, so the set
            // is closed and must be kept in sync with the research spec.
            "VIEW_FILE" | "RUN_COMMAND" | "GREP_SEARCH" | "CODE_ACTION" | "LIST_DIRECTORY"
            | "FIND" | "SEARCH_WEB" | "READ_URL_CONTENT" | "INVOKE_SUBAGENT" | "GENERIC" => {
                let content =
                    value.get("content").and_then(|v| v.as_str()).unwrap_or_default().to_string();
                vec![SessionEntryType::ToolResult {
                    // Results carry no back-reference, so pair positionally
                    // with the call emitted by the preceding PLANNER_RESPONSE.
                    tool_id: synthetic_tool_id(step_index.map(|i| i.saturating_sub(1)), 0),
                    content,
                    is_error: false,
                }]
            }

            // SYSTEM-owned retry diagnostics do not identify a tool call and
            // commonly appear between model retries that later succeed. Treating
            // them as positional tool results invents failed executions and can
            // complete an unrelated pending call. The raw transcript remains the
            // diagnostic source; the structured timeline omits these rows until
            // its contract has a dedicated model-retry event.
            "ERROR_MESSAGE" => Vec::new(),

            "ASK_QUESTION" => match value.get("content").and_then(|v| v.as_str()) {
                Some(content) => vec![SessionEntryType::AgentMessage {
                    content: content.to_string(),
                    is_thinking: false,
                }],
                None => Vec::new(),
            },

            // Prompt scaffolding and context bookkeeping. These are real,
            // expected entry types — emitting `Unknown` for them would bury the
            // genuinely unrecognized ones under tens of thousands of events
            // (SYSTEM_MESSAGE alone is 60% of a transcript).
            "SYSTEM_MESSAGE" | "CHECKPOINT" | "CONVERSATION_HISTORY" => Vec::new(),

            other => vec![SessionEntryType::Unknown {
                description: format!("Unknown AntiGravity transcript type: {other}"),
            }],
        };

        let mut file_events = Vec::with_capacity(events.len());
        for entry in events {
            let event_id = format!("agy-{}", Uuid::new_v4());
            let mut event =
                SessionFileEvent::new(event_id, entry, line_offset, AgentType::AntiGravity);
            event.raw_json = Some(json_line.to_string());
            file_events.push(event);
        }

        Ok(file_events)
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
        let watcher = AntiGravitySessionWatcher {
            session_path: session_path.clone(),
            running: running.clone(),
            offset: offset.clone(),
            parse_failures: Arc::clone(&parse_failures),
            shutdown_tx: None,
        };

        let mut parser = IncrementalJsonlParser::new(0);
        let mut buffer = vec![0u8; 8192];

        let mut file = loop {
            if !running.load(Ordering::Relaxed) {
                return;
            }

            if shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                return;
            }

            match File::open(&session_path).await {
                Ok(f) => break f,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    trace!(
                        "AntiGravitySessionWatcher: File not found, waiting: {}",
                        session_path.display()
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
                Err(e) => {
                    warn!(
                        "AntiGravitySessionWatcher: Error opening file: {} - {}",
                        session_path.display(),
                        e
                    );
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
            }
        };

        if start_from_end {
            if let Ok(pos) = file.seek(SeekFrom::End(0)).await {
                offset.store(pos, Ordering::Relaxed);
                parser.reset(pos);
                debug!("AntiGravitySessionWatcher: Starting from end at offset {pos}");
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
                warn!("AntiGravitySessionWatcher: Error seeking: {e}");
                tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                continue;
            }

            match file.read(&mut buffer).await {
                Ok(0) => {
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                }
                Ok(bytes_read) => {
                    let data = &buffer[..bytes_read];
                    trace!(
                        "AntiGravitySessionWatcher: Read {bytes_read} bytes at offset {current_offset}"
                    );

                    let lines = parser.parse_new_content(data);

                    for (line_offset, json_line) in lines {
                        match watcher.parse_entry(line_offset, &json_line) {
                            Ok(events) => {
                                for event in events {
                                    if event_tx.send(event).await.is_err() {
                                        running.store(false, Ordering::Relaxed);
                                        return;
                                    }
                                }
                            }
                            Err(e) => {
                                parse_failures.record(
                                    "AntiGravitySessionWatcher",
                                    Some(line_offset),
                                    &e,
                                );
                            }
                        }
                    }

                    offset.store(parser.offset(), Ordering::Relaxed);
                }
                Err(e) => {
                    warn!("AntiGravitySessionWatcher: Error reading file: {e}");
                    tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;

                    if let Ok(metadata) = tokio::fs::metadata(&session_path).await {
                        if metadata.len() < current_offset {
                            debug!("AntiGravitySessionWatcher: File truncated, resetting");
                            offset.store(0, Ordering::Relaxed);
                            parser.reset(0);

                            if let Ok(f) = File::open(&session_path).await {
                                file = f;
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Dropping a running watcher ends its watch task; see
/// [`super::signal_watch_task_stop`].
impl Drop for AntiGravitySessionWatcher {
    fn drop(&mut self) {
        super::signal_watch_task_stop(&self.running, &mut self.shutdown_tx);
    }
}

#[async_trait]
impl SessionFileWatcher for AntiGravitySessionWatcher {
    fn agent_type(&self) -> AgentType {
        AgentType::AntiGravity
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

        let session_path = self.session_path.clone();
        let running = self.running.clone();
        let offset = self.offset.clone();
        let parse_failures = self.parse_failures.clone();

        tokio::spawn(async move {
            Self::watch_loop(
                session_path,
                running,
                offset,
                parse_failures,
                event_tx,
                shutdown_rx,
                start_from_end,
            )
            .await;
        });

        debug!(
            "AntiGravitySessionWatcher: Started watching {}",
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

        debug!(
            "AntiGravitySessionWatcher: Stopped watching {}",
            self.session_path.display()
        );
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The user turn round-trips with agent type tagged, against the real
    /// USER_INPUT shape rather than the `{"type":"user"}` an earlier revision
    /// invented.
    #[test]
    fn test_antigravity_parse_user_message() {
        let watcher = AntiGravitySessionWatcher::new(PathBuf::from("/tmp/transcript.jsonl"));
        let json = r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-07-17T11:59:54Z","content":"<USER_REQUEST>\nhello world\n</USER_REQUEST>"}"#;

        let events = watcher.parse_entry_for_test(0, json).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].agent_type, AgentType::AntiGravity);
        match &events[0].entry_type {
            SessionEntryType::UserMessage { content } => assert_eq!(content, "hello world"),
            other => panic!("Expected UserMessage, got {other:?}"),
        }
    }

    /// Tool results are typed after the tool that produced them; agy has no
    /// single "tool result" discriminator and no tool-call id, so results pair
    /// with their call positionally.
    #[test]
    fn test_antigravity_parse_tool_result() {
        let watcher = AntiGravitySessionWatcher::new(PathBuf::from("/tmp/transcript.jsonl"));
        let json = r#"{"step_index":11,"source":"MODEL","type":"RUN_COMMAND","status":"DONE","created_at":"2026-07-17T11:59:59Z","content":"the command completed successfully"}"#;

        let events = watcher.parse_entry_for_test(0, json).unwrap();
        assert_eq!(events.len(), 1);
        match &events[0].entry_type {
            SessionEntryType::ToolResult {
                tool_id,
                content,
                is_error,
            } => {
                assert_eq!(content, "the command completed successfully");
                assert!(!is_error);
                // Correlates with the PLANNER_RESPONSE at the preceding index.
                assert_eq!(tool_id, "agy:10:0");
            }
            other => panic!("Expected ToolResult, got {other:?}"),
        }
    }

    /// ERROR_MESSAGE is a SYSTEM retry diagnostic without a tool-call identity;
    /// it must not fabricate a failed tool result for the preceding call.
    #[test]
    fn test_antigravity_parse_error_entry() {
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/antigravity-session-watcher");
        std::fs::create_dir_all(&log_dir).expect("create AntiGravity watcher test log directory");
        let log_path = log_dir.join(format!(
            "error-message-is-not-tool-result-{}-{}.log",
            std::process::id(),
            Uuid::new_v4()
        ));
        std::fs::write(
            &log_path,
            b"parsing SYSTEM ERROR_MESSAGE retry diagnostic\n",
        )
        .expect("write AntiGravity watcher test log");
        let watcher = AntiGravitySessionWatcher::new(PathBuf::from("/tmp/transcript.jsonl"));
        let json = r#"{"step_index":5,"source":"SYSTEM","type":"ERROR_MESSAGE","status":"DONE","created_at":"2026-07-17T21:01:18Z","error":"invalid tool call","content":"Created At: ..."}"#;

        let events = watcher.parse_entry_for_test(0, json).unwrap();
        std::fs::write(&log_path, format!("projected_events={}\n", events.len()))
            .expect("write AntiGravity watcher result log");
        assert!(
            events.is_empty(),
            "SYSTEM retry diagnostics must not masquerade as tool results; log={}",
            log_path.display()
        );
    }

    /// M8: assistant turns must parse out of the real transcript shape —
    /// prose, reasoning, and calls all arrive on one PLANNER_RESPONSE line.
    #[test]
    fn test_agy_parse_assistant_message() {
        let watcher = AntiGravitySessionWatcher::new(PathBuf::from("transcript.jsonl"));
        let line = r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE",
            "status":"DONE","created_at":"2026-07-17T11:59:55Z",
            "content":"I will look for the file.","thinking":"Where is it?",
            "tool_calls":[{"name":"grep_search","args":{"Query":"\"needle\"","IsRegex":"false"}}]}"#
            .replace('\n', " ");

        let events = watcher.parse_entry_for_test(0, &line).expect("parses");
        let kinds: Vec<&SessionEntryType> = events.iter().map(|e| &e.entry_type).collect();

        // Reasoning is surfaced as thinking, not folded into the message.
        assert!(matches!(
            kinds[0],
            SessionEntryType::AgentMessage { is_thinking: true, content } if content == "Where is it?"
        ));
        assert!(matches!(
            kinds[1],
            SessionEntryType::AgentMessage { is_thinking: false, content }
                if content == "I will look for the file."
        ));
        // agy double-encodes arg values; the watcher must decode them.
        assert!(matches!(
            kinds[2],
            SessionEntryType::ToolUse { tool_name, args, .. }
                if tool_name == "grep_search"
                    && args["Query"] == "needle"
                    && args["IsRegex"] == false
        ));
    }

    /// USER_INPUT arrives wrapped in an envelope carrying a wall clock; a fork
    /// that replayed the metadata block would feed a stale clock back as user
    /// intent.
    #[test]
    fn test_agy_unwraps_user_request_envelope() {
        let watcher = AntiGravitySessionWatcher::new(PathBuf::from("transcript.jsonl"));
        let line = r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","status":"DONE","created_at":"2026-07-17T11:59:54Z","content":"<USER_REQUEST>\nFix the bug\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-07-17T14:59:54+03:00\n</ADDITIONAL_METADATA>"}"#;

        let events = watcher.parse_entry_for_test(0, line).expect("parses");
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0].entry_type,
            SessionEntryType::UserMessage { content } if content == "Fix the bug"
        ));
    }

    /// SYSTEM_MESSAGE is 60% of a real transcript. Emitting Unknown for it
    /// would bury genuinely unrecognized entries under tens of thousands of
    /// events.
    #[test]
    fn test_agy_ignores_prompt_scaffolding() {
        let watcher = AntiGravitySessionWatcher::new(PathBuf::from("transcript.jsonl"));
        for entry_type in ["SYSTEM_MESSAGE", "CHECKPOINT", "CONVERSATION_HISTORY"] {
            let line = format!(
                r#"{{"step_index":1,"source":"SYSTEM","type":"{entry_type}","status":"DONE","created_at":"2026-07-17T11:59:54Z","content":"scaffolding"}}"#
            );
            let events = watcher.parse_entry_for_test(0, &line).expect("parses");
            assert!(events.is_empty(), "{entry_type} must not emit an event");
        }
    }
}
