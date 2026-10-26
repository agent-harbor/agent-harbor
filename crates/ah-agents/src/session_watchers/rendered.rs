// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The watcher of a session that is read whole and rendered as records.
//!
//! Some agents rewrite a session's store whole instead of appending to it:
//! VS Code rewrites a flat Copilot Chat session file (and appends to a log
//! that only a full replay reads), Zed rewrites a thread's row of
//! `threads.db`. Their readers render the session as a list of JSON records
//! ([`RenderedRecord`]), each under a key that stays the same across
//! re-reads, and one converter per format turns a record into events
//! ([`Conversion`]). [`RenderedRecordWatcher`] is everything else, shared:
//! a live watcher renders the session again whenever its store changed
//! ([`RenderedSource::stamp`]) and emits the records it has not emitted
//! yet. A record that changed since it was emitted emits what it converts
//! to that was not emitted for it yet ([`newly_converted`]): a message that
//! streamed more text is emitted again whole, as the Gemini CLI watcher
//! re-emits a message appended again with more in it; a tool call whose
//! result arrived emits its `ToolResult` once, and never its `ToolUse`
//! again. A complete read sees every record once, in its final form.
//!
//! A record takes its own time (`timestamp`), else that of the latest
//! record that had one.
//!
//! [`Conversion`] is shared with the Cursor watcher
//! (`session_watchers/cursor.rs`), whose store records are
//! [`RenderedRecord`]s too (`cursor_session::CursorRecord`). Its watch loop
//! is not this one: it also tails an append-only agent transcript, reads a
//! store in a poll or a complete mode (`cursor_session::CliReadMode`), emits
//! each record key once, and is caught up only after a poll found nothing
//! new, because Cursor's SQLite stores (one of them the IDE-wide
//! `state.vscdb`, written for much else) have no stamp that changes only
//! when the conversation does.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use ah_core::observed_events::AgentType;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::Value;
use tokio::sync::mpsc;
use tracing::{debug, warn};
use uuid::Uuid;

use super::{
    DEFAULT_POLL_INTERVAL, EntryParseFailures, IgnoredRecordReason, SessionEntryType,
    SessionFileEvent, SessionFileWatcher, SessionWatcherError, SessionWatcherResult,
};

/// One rendered record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedRecord {
    /// A key stable across re-reads of a growing session (an id and a
    /// position), so that a watcher emits each record once. Never part of
    /// the record.
    pub key: String,
    /// The record as one line of JSON, without a newline.
    pub json: String,
}

/// What one record converts to.
#[derive(Debug, Clone, PartialEq)]
pub struct Conversion {
    pub(crate) entries: Vec<SessionEntryType>,
    /// Why the record converts to no event, when that is by design.
    pub(crate) reason: Option<IgnoredRecordReason>,
}

impl Conversion {
    pub(crate) fn events(entries: Vec<SessionEntryType>) -> Self {
        Self {
            entries,
            reason: None,
        }
    }

    /// A record of `format` not converted by design: one `Unknown` event
    /// keeps it, under `reason`.
    pub(crate) fn ignored(format: &str, reason: IgnoredRecordReason) -> Self {
        Self {
            entries: vec![SessionEntryType::Unknown {
                description: format!("{format} record not converted: {}", reason.as_str()),
            }],
            reason: Some(reason),
        }
    }

    /// A record the reader does not convert, without a reason.
    pub(crate) fn unknown(description: impl Into<String>) -> Self {
        Self {
            entries: vec![SessionEntryType::Unknown {
                description: description.into(),
            }],
            reason: None,
        }
    }

    /// `entries`, or a record of `format` not converted under `reason` when
    /// there are none.
    pub(crate) fn or_ignored(
        format: &str,
        entries: Vec<SessionEntryType>,
        reason: IgnoredRecordReason,
    ) -> Self {
        if entries.is_empty() {
            Self::ignored(format, reason)
        } else {
            Self::events(entries)
        }
    }

    /// `entry`, or a record of `format` with empty content when there is none.
    pub(crate) fn one_or_empty(format: &str, entry: Option<SessionEntryType>) -> Self {
        Self::or_ignored(
            format,
            entry.into_iter().collect(),
            IgnoredRecordReason::EmptyContent,
        )
    }
}

/// A format read whole and rendered as records (see the module docs).
pub trait RenderedSource: Send + Sync + std::fmt::Debug + 'static {
    /// The watcher's name, in logs and parse-failure reports.
    const WATCHER: &'static str;
    /// The prefix of the ids of the events it emits.
    const EVENT_PREFIX: &'static str;
    /// Why the session cannot be read.
    type Error: std::fmt::Display + Send + 'static;

    /// The agent the records are of.
    fn agent_type(&self) -> AgentType;

    /// Read the session at `path` whole and render it.
    ///
    /// # Errors
    ///
    /// [`Self::Error`] when it cannot be read.
    fn read(&self, path: &Path) -> Result<Vec<RenderedRecord>, Self::Error>;

    /// Convert one rendered record.
    fn convert(record: &Value) -> Conversion;

    /// What changes whenever the agent writes the session: by default the
    /// file's size and modification time.
    fn stamp(path: &Path) -> Option<Vec<(u64, SystemTime)>> {
        let metadata = std::fs::metadata(path).ok()?;
        Some(vec![(metadata.len(), metadata.modified().ok()?)])
    }
}

/// What a live watcher emitted for one record key: the record as it was
/// last rendered, and every entry emitted for it.
#[derive(Debug, Default)]
struct EmittedRecord {
    json: String,
    entries: Vec<SessionEntryType>,
}

/// Whether `entry`, converted from a record that changed since it was
/// emitted, is news: a message whose text differs from every text emitted
/// for that record (a streaming message grown, emitted again whole), or a
/// call, result or header of which none was emitted for it (a result that
/// arrived after its call). A call whose arguments changed (VS Code's model
/// rounds of a finished turn) is the same call, not a second one.
fn newly_converted(entry: &SessionEntryType, emitted: &[SessionEntryType]) -> bool {
    let same_variant =
        |other: &SessionEntryType| std::mem::discriminant(other) == std::mem::discriminant(entry);
    match entry {
        SessionEntryType::ToolUse { .. }
        | SessionEntryType::ToolResult { .. }
        | SessionEntryType::SessionHeader { .. } => !emitted.iter().any(same_variant),
        _ => !emitted.contains(entry),
    }
}

/// State the parse of consecutive records shares.
#[derive(Debug, Default)]
struct ParseState {
    /// The time of the latest record that had one.
    last_time: Option<DateTime<Utc>>,
}

/// The watcher of a session read whole (see the module docs).
#[derive(Debug)]
pub struct RenderedRecordWatcher<S: RenderedSource> {
    source: Arc<S>,
    session_path: PathBuf,
    running: Arc<AtomicBool>,
    /// The number of records emitted.
    offset: Arc<AtomicU64>,
    /// The session has been read once and every record of it emitted.
    read_once: Arc<AtomicBool>,
    parse_failures: Arc<EntryParseFailures>,
    parse_state: Arc<Mutex<ParseState>>,
    /// The session is read once, completely
    /// ([`SessionFileWatcher::prepare_complete_read`]).
    complete_read: bool,
    shutdown_tx: Option<mpsc::Sender<()>>,
}

impl<S: RenderedSource> RenderedRecordWatcher<S> {
    /// A watcher for the session `source` reads at `session_path`.
    pub fn with_source(session_path: PathBuf, source: S) -> Self {
        Self {
            source: Arc::new(source),
            session_path,
            running: Arc::new(AtomicBool::new(false)),
            offset: Arc::new(AtomicU64::new(0)),
            read_once: Arc::new(AtomicBool::new(false)),
            parse_failures: EntryParseFailures::new(),
            parse_state: Arc::new(Mutex::new(ParseState::default())),
            complete_read: false,
            shutdown_tx: None,
        }
    }

    /// Parse one rendered record into zero or more events.
    fn parse_record(
        &self,
        offset: u64,
        json_line: &str,
    ) -> SessionWatcherResult<Vec<SessionFileEvent>> {
        let record: Value =
            serde_json::from_str(json_line).map_err(|error| SessionWatcherError::JsonParse {
                offset,
                message: format!("Failed to parse a {} record: {error}", S::WATCHER),
            })?;
        let own_time = record
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(|stamp| DateTime::parse_from_rfc3339(stamp).ok())
            .map(|stamp| stamp.with_timezone(&Utc));
        let time = {
            let mut state = self.parse_state.lock().unwrap_or_else(|poison| poison.into_inner());
            if own_time.is_some() {
                state.last_time = own_time;
            }
            state.last_time
        };
        let agent_type = self.source.agent_type();
        let mut events: Vec<SessionFileEvent> = S::convert(&record)
            .entries
            .into_iter()
            .map(|entry| {
                let mut event = SessionFileEvent::new(
                    format!("{}-{}", S::EVENT_PREFIX, Uuid::new_v4()),
                    entry,
                    offset,
                    agent_type.clone(),
                );
                event.raw_json = Some(json_line.to_string());
                if let Some(time) = time {
                    event.detected_at = time;
                }
                event
            })
            .collect();
        super::number_record_parts(&mut events);
        Ok(events)
    }

    /// A second handle on this watcher's state, for its watch task.
    fn sibling(&self) -> Self {
        Self {
            source: Arc::clone(&self.source),
            session_path: self.session_path.clone(),
            running: Arc::clone(&self.running),
            offset: Arc::clone(&self.offset),
            read_once: Arc::clone(&self.read_once),
            parse_failures: Arc::clone(&self.parse_failures),
            parse_state: Arc::clone(&self.parse_state),
            complete_read: self.complete_read,
            shutdown_tx: None,
        }
    }

    /// Convert and send the `records` not emitted yet, and of those that
    /// changed since they were emitted what they newly convert to
    /// ([`newly_converted`]); when `skip`, only note them as emitted.
    /// `false` when the receiver is gone.
    async fn emit_records(
        &self,
        records: Vec<RenderedRecord>,
        emitted: &mut HashMap<String, EmittedRecord>,
        skip: bool,
        event_tx: &mpsc::Sender<SessionFileEvent>,
    ) -> bool {
        // The byte offset each record has in the records rendered as JSONL,
        // which is how `ah session-file audit` scans them.
        let mut offset = 0u64;
        for record in records {
            let record_offset = offset;
            offset += record.json.len() as u64 + 1;
            let previous = emitted.entry(record.key.clone()).or_default();
            if previous.json == record.json {
                continue;
            }
            if previous.json.is_empty() {
                self.offset.fetch_add(1, Ordering::Relaxed);
            }
            previous.json = record.json.clone();
            match self.parse_record(record_offset, &record.json) {
                Ok(events) => {
                    for event in events {
                        if !newly_converted(&event.entry_type, &previous.entries) {
                            continue;
                        }
                        previous.entries.push(event.entry_type.clone());
                        if !skip && event_tx.send(event).await.is_err() {
                            return false;
                        }
                    }
                }
                Err(error) => {
                    self.parse_failures.record(S::WATCHER, Some(record_offset), &error);
                }
            }
        }
        true
    }

    /// The watch loop: render the session whenever its store changed, emit
    /// the records not emitted yet.
    async fn watch_loop(
        watcher: Self,
        event_tx: mpsc::Sender<SessionFileEvent>,
        mut shutdown_rx: mpsc::Receiver<()>,
        start_from_end: bool,
    ) {
        let running = Arc::clone(&watcher.running);
        let mut emitted: HashMap<String, EmittedRecord> = HashMap::new();
        let mut skip = start_from_end;
        let mut last_stamp = None;
        loop {
            if !running.load(Ordering::Relaxed) {
                return;
            }
            if shutdown_rx.try_recv().is_ok() {
                running.store(false, Ordering::Relaxed);
                return;
            }
            let stamp = S::stamp(&watcher.session_path);
            if stamp.is_some() && stamp == last_stamp {
                tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                continue;
            }
            let path = watcher.session_path.clone();
            let source = Arc::clone(&watcher.source);
            let read = tokio::task::spawn_blocking(move || source.read(&path)).await;
            match read {
                Ok(Ok(records)) => {
                    last_stamp = stamp;
                    if !watcher.emit_records(records, &mut emitted, skip, &event_tx).await {
                        running.store(false, Ordering::Relaxed);
                        return;
                    }
                    skip = false;
                    watcher.read_once.store(true, Ordering::Release);
                    if watcher.complete_read {
                        // A complete session is read once.
                        while running.load(Ordering::Relaxed) && shutdown_rx.try_recv().is_err() {
                            tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
                        }
                        running.store(false, Ordering::Relaxed);
                        return;
                    }
                }
                Ok(Err(error)) if watcher.complete_read => {
                    // Nobody writes a complete session, so the read would
                    // fail again: count it, and end the read, which the
                    // reader reports as incomplete.
                    watcher.parse_failures.record(S::WATCHER, None, &error);
                    watcher.read_once.store(true, Ordering::Release);
                    running.store(false, Ordering::Relaxed);
                    return;
                }
                Ok(Err(error)) => {
                    // A store the agent is rewriting may be cut short: retry.
                    warn!(
                        "{}: cannot read {}: {error}",
                        S::WATCHER,
                        watcher.session_path.display()
                    );
                }
                Err(join_error) => {
                    warn!("{}: read task failed: {join_error}", S::WATCHER);
                }
            }
            tokio::time::sleep(DEFAULT_POLL_INTERVAL).await;
        }
    }
}

/// Dropping a running watcher ends its watch task; see
/// [`super::signal_watch_task_stop`].
impl<S: RenderedSource> Drop for RenderedRecordWatcher<S> {
    fn drop(&mut self) {
        super::signal_watch_task_stop(&self.running, &mut self.shutdown_tx);
    }
}

#[async_trait]
impl<S: RenderedSource> SessionFileWatcher for RenderedRecordWatcher<S> {
    fn agent_type(&self) -> AgentType {
        self.source.agent_type()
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
            self.sibling(),
            event_tx,
            shutdown_rx,
            start_from_end,
        ));
        debug!(
            "{}: started watching {}",
            S::WATCHER,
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

    /// Caught up once the session was read and every record emitted (the
    /// offset counts records, not bytes).
    fn is_caught_up(&self) -> bool {
        self.read_once.load(Ordering::Acquire)
    }

    fn has_read_to_end(&self) -> bool {
        self.is_caught_up()
    }

    fn entry_parse_failures(&self) -> Option<Arc<EntryParseFailures>> {
        Some(Arc::clone(&self.parse_failures))
    }

    fn prepare_complete_read(&mut self) {
        self.complete_read = true;
    }
}
