// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The server's session index: every recorded session, live or imported,
//! indexed whole from its recording (`specs/Fleet-Session-Archive.md` §4;
//! milestone FSA5).
//!
//! The index is the encrypted chat history store
//! (`ah_local_db::chat_history::session_index`): one sealed entry per session
//! under the session's tenant. This module decides what goes into an entry
//! and when it is written:
//!
//! - **What.** A session's `events.ahr`, read through its `AgentEvent`
//!   records, each rendered by [`IndexAccumulator::push_frame`]: user and
//!   assistant messages, thinking, tool calls (name and input), tool output
//!   (bounded per call), logs and the native records an import carried raw,
//!   every URL found in any string of any event, and the session's metadata:
//!   the title and agent of its session row, its repository and branch, its
//!   provenance where it has one (an imported session's origin and native
//!   ids: its `imported_sessions` row and the import's session-information
//!   frames), its cwd and model, and the pull request it is linked to.
//! - **When.** A live session's recording append adds the batch's events
//!   ([`index_appended_frames`]); every finalize rebuilds the entry from the
//!   recording ([`index_session_full`]); both only when
//!   [`crate::config::ServerConfig::index_recordings_on_upload`] is set. A
//!   search, an excerpt and the chat history routes first index the sessions
//!   of the tenant whose entry is missing or older than their recording
//!   ([`catch_up`]), which covers the sessions whose recording the server
//!   writes itself and any upload whose indexing failed. A re-import deletes
//!   the entry with the truncated recording, in the same transaction
//!   (`handlers::session_import`).
//!
//! An entry never holds an event twice: an append adds only events newer
//! than the newest the entry holds, and a rebuild replaces the entry. A
//! rebuild holds the session's events lock (the lock a re-import's
//! truncation holds) from reading the recording to committing the entry, so a
//! re-import can neither be indexed half-way nor be followed by an entry of
//! the recording it removed.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_local_db::chat_history::session_index::{
    SESSION_INDEX_MAX_TEXT_BYTES, SESSION_INDEX_WRITE_BATCH_ROWS, extract_urls, truncate_for_index,
};
use ah_local_db::history::SessionIndexStore;
use ah_local_db::{
    ChatHistoryError, DatabaseBackend, EncryptedChatHistoryStore, ImportedSessionRecord,
    ImportedSessions, IndexedTurnKind, RecordingGenerations, RecordingsIndexStore,
    SessionIndexAppend, SessionIndexAppendOutcome, SessionIndexBacklogScope, SessionIndexDocument,
    SessionIndexEntry, SessionIndexMetadata,
};
use ah_recorder::reader::AhrReader;
use ah_rest_api_contract::SessionEvent;
use chrono::{DateTime, TimeZone, Utc};
use serde_json::Value;
use tracing::{debug, info, warn};

use crate::ahr_events::events_ahr_path;
use crate::config::DeploymentMode;
use crate::state::AppState;

/// The key of the import's extension object in an imported frame's payload
/// (`ah-cli` `session_import::IMPORT_EXTENSION_FIELD`).
const IMPORT_EXTENSION_FIELD: &str = "ah_import";

/// The reasoning marker of a `Thought` that is thinking text, as the live
/// recorder and the import write it.
const THINKING_REASONING: &[u8] = b"session-file:thinking";

/// Sessions a search or an excerpt indexes before it answers; the rest of the
/// backlog is indexed in the background.
pub const CATCH_UP_BUDGET: usize = 32;

/// Entry rebuilds that run at once on a server (§4 "How a rebuild writes").
const MAX_CONCURRENT_REBUILDS: usize = 1;

/// Sessions one background catch-up pass reads per batch.
const BACKGROUND_BATCH: usize = 64;

/// The background catch-up logs its progress after this many sessions.
const CATCH_UP_PROGRESS_EVERY: usize = 25;

/// The most backlog sessions the background catch-up counts when it starts
/// (its `backlog`, for the progress log); a larger backlog is reported as
/// this many.
const CATCH_UP_COUNT_LIMIT: usize = 1_000_000;

/// After the store failed to open (no key), eager indexing waits this long
/// before trying again, so an upload does not ask the key store on every
/// append.
const OPEN_RETRY_AFTER: Duration = Duration::from_secs(60);

/// The longest title taken from a message.
const TITLE_CHARS: usize = 120;

/// The session index's state on one server: the store, opened once, the
/// tenants whose backlog is being indexed in the background, and the turn to
/// rebuild an entry.
pub struct SessionIndexService {
    store: tokio::sync::Mutex<Option<IndexStore>>,
    open_failed_at: Mutex<Option<Instant>>,
    background: Mutex<HashSet<String>>,
    /// The one rebuild that may run at a time ([`Self::rebuild_turn`]).
    rebuilds: tokio::sync::Semaphore,
    /// Sessions with a rebuild scheduled and not yet finished
    /// ([`schedule_rebuild`]): at most one each.
    rebuild_pending: Mutex<HashSet<String>>,
    #[cfg(feature = "test-support")]
    hooks: Mutex<test_hooks::Hooks>,
}

impl Default for SessionIndexService {
    fn default() -> Self {
        Self {
            store: tokio::sync::Mutex::default(),
            open_failed_at: Mutex::default(),
            background: Mutex::default(),
            rebuilds: tokio::sync::Semaphore::new(MAX_CONCURRENT_REBUILDS),
            rebuild_pending: Mutex::default(),
            #[cfg(feature = "test-support")]
            hooks: Mutex::default(),
        }
    }
}

impl SessionIndexService {
    /// Wait for this server's turn to rebuild an entry
    /// (Fleet-Session-Archive.md §4 "How a rebuild writes"): rebuilds take
    /// turns instead of competing for SQLite's one writer, and at most one
    /// rendered entry is held in memory at a time. A finalize does not wait
    /// for it: it schedules its rebuild ([`schedule_rebuild`]).
    /// `None` only if the semaphore was closed, which nothing does.
    pub async fn rebuild_turn(&self) -> Option<tokio::sync::SemaphorePermit<'_>> {
        self.rebuilds.acquire().await.ok()
    }
}

/// Test hooks of the session index service: what a test needs to observe to
/// make the rebuild-turn tests deterministic (`tests/session_import_api.rs`).
/// Inert unless a test reads them; compiled only with `test-support`.
#[cfg(feature = "test-support")]
mod test_hooks {
    use std::collections::HashMap;

    #[derive(Default)]
    pub(super) struct Hooks {
        pub(super) turn_waits: Option<tokio::sync::mpsc::UnboundedSender<String>>,
        pub(super) rebuild_scheduled: HashMap<String, usize>,
        pub(super) rebuild_done: HashMap<String, usize>,
    }
}

#[cfg(feature = "test-support")]
impl SessionIndexService {
    /// Report, on the returned channel, the session id of every rebuild that
    /// starts waiting for the rebuild turn.
    pub fn observe_turn_waits(&self) -> tokio::sync::mpsc::UnboundedReceiver<String> {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        if let Ok(mut hooks) = self.hooks.lock() {
            hooks.turn_waits = Some(sender);
        }
        receiver
    }

    /// How many rebuilds of `session_id` were scheduled ([`schedule_rebuild`]).
    pub fn rebuilds_scheduled(&self, session_id: &str) -> usize {
        self.hooks
            .lock()
            .ok()
            .and_then(|hooks| hooks.rebuild_scheduled.get(session_id).copied())
            .unwrap_or(0)
    }

    /// How many of those rebuilds finished.
    pub fn rebuilds_done(&self, session_id: &str) -> usize {
        self.hooks
            .lock()
            .ok()
            .and_then(|hooks| hooks.rebuild_done.get(session_id).copied())
            .unwrap_or(0)
    }

    fn count_rebuild_scheduled(&self, session_id: &str) {
        if let Ok(mut hooks) = self.hooks.lock() {
            *hooks.rebuild_scheduled.entry(session_id.to_string()).or_default() += 1;
        }
    }

    fn count_rebuild_done(&self, session_id: &str) {
        if let Ok(mut hooks) = self.hooks.lock() {
            *hooks.rebuild_done.entry(session_id.to_string()).or_default() += 1;
        }
    }

    fn observe_turn_wait(&self, session_id: &str) {
        if let Ok(hooks) = self.hooks.lock() {
            if let Some(sender) = hooks.turn_waits.as_ref() {
                let _ = sender.send(session_id.to_string());
            }
        }
    }
}

impl std::fmt::Debug for SessionIndexService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionIndexService").finish_non_exhaustive()
    }
}

/// Why the index could not be used.
#[derive(Debug, thiserror::Error)]
pub enum SessionIndexError {
    /// No chat history master key (`503 history-unavailable`).
    #[error("{0}")]
    Unavailable(String),
    #[error("{0}")]
    Store(#[from] ChatHistoryError),
    #[error("{0}")]
    Database(#[from] ah_local_db::Error),
    #[error("{0}")]
    Other(#[from] anyhow::Error),
}

impl From<SessionIndexError> for crate::error::ServerError {
    fn from(error: SessionIndexError) -> Self {
        match error {
            SessionIndexError::Unavailable(reason) => Self::HistoryUnavailable(reason),
            other => Self::Internal(format!("session index: {other}")),
        }
    }
}

type IndexResult<T> = Result<T, SessionIndexError>;

/// The session index of a server, behind the seam both chat-session stores
/// implement (`ah_local_db::history::SessionIndexStore`; SDS3 cutover).
pub type IndexStore = Arc<dyn SessionIndexStore>;

/// The index store of `state`, opened on first use.
///
/// # Errors
///
/// [`SessionIndexError::Unavailable`] without a master key.
pub async fn index_store(state: &AppState) -> IndexResult<IndexStore> {
    let mut slot = state.session_index.store.lock().await;
    if let Some(store) = slot.as_ref() {
        return Ok(Arc::clone(store));
    }
    // On PostgreSQL the entries live on the history content store's
    // `conversations` (FSA12, `ah_local_db::history::PgSessionIndex`), which
    // seals nothing, so no master key is needed there. On a SQLite file they
    // live in `history.sqlite` (SDS3 cutover step 3).
    if state.db.backend() == DatabaseBackend::Postgres {
        let store: IndexStore = Arc::new(ah_local_db::history::PgSessionIndex::new());
        *slot = Some(Arc::clone(&store));
        return Ok(store);
    }
    let opened = match EncryptedChatHistoryStore::open_for_session_index(
        state.db.pool().clone(),
        state.chat_history_keys.clone(),
    )
    .await
    {
        Ok(store) => ah_local_db::history::open_history_backend(store)
            .await
            .map(ah_local_db::history::HistoryBackend::into_index),
        Err(error) => Err(error),
    };
    match opened {
        Ok(store) => {
            *slot = Some(Arc::clone(&store));
            Ok(store)
        }
        Err(ChatHistoryError::KeyUnavailable(reason)) => {
            if let Ok(mut failed) = state.session_index.open_failed_at.lock() {
                *failed = Some(Instant::now());
            }
            Err(SessionIndexError::Unavailable(reason))
        }
        Err(other) => Err(other.into()),
    }
}

/// The store for eager indexing, or `None` when eager indexing is off or the
/// store failed to open moments ago.
async fn eager_store(state: &AppState) -> Option<IndexStore> {
    if !state.config.index_recordings_on_upload {
        return None;
    }
    let recently_failed = state
        .session_index
        .open_failed_at
        .lock()
        .ok()
        .and_then(|failed| *failed)
        .is_some_and(|at| at.elapsed() < OPEN_RETRY_AFTER);
    if recently_failed {
        return None;
    }
    match index_store(state).await {
        Ok(store) => Some(store),
        Err(error) => {
            warn!(error = %error, "session index: not indexing uploads");
            None
        }
    }
}

/// Whether recordings without a session row are indexed and found: a
/// single-user server holds its own recorder's recordings that way.
pub fn indexes_rowless_recordings(state: &AppState) -> bool {
    matches!(state.config.deployment_mode, DeploymentMode::SingleUser)
}

/// Whether tenant transactions can be opened on this database (a PostgreSQL
/// database without an org-context provider cannot; it then holds no tenant
/// data the index could reach).
fn tenant_transactions_available(state: &AppState) -> bool {
    state.db.backend() != DatabaseBackend::Postgres || state.db.has_tenant_transaction_context()
}

/// One `AgentEvent` record of a recording.
#[derive(Debug, Clone)]
pub struct IndexedFrame {
    pub event_idx: u32,
    pub ts_ns: u64,
    pub payload: Vec<u8>,
}

/// What a recording says, rendered for the index.
#[derive(Debug, Default)]
pub struct IndexAccumulator {
    metadata: SessionIndexMetadata,
    entries: Vec<SessionIndexEntry>,
    urls: Vec<String>,
    url_set: HashSet<String>,
    text_bytes: usize,
    first_user_message: Option<String>,
}

impl IndexAccumulator {
    /// Render one frame.
    pub fn push_frame(&mut self, frame: &IndexedFrame) {
        let created_at = timestamp(frame.ts_ns);
        if let Some(at) = &created_at {
            self.metadata.merge_from(&SessionIndexMetadata {
                created_at: at.clone(),
                updated_at: at.clone(),
                ..SessionIndexMetadata::default()
            });
        }
        let raw: Option<Value> = serde_json::from_slice(&frame.payload).ok();
        if let Some(raw) = &raw {
            let mut strings = Vec::new();
            collect_strings(raw, &mut strings);
            for text in strings {
                for url in extract_urls(text) {
                    if self.url_set.insert(url.clone()) {
                        self.urls.push(url);
                    }
                }
            }
            if let Some(extension) = raw.get(IMPORT_EXTENSION_FIELD).and_then(Value::as_object) {
                match extension.get("record").and_then(Value::as_str) {
                    Some("session_info") => {
                        self.metadata.merge_from(&import_metadata(extension));
                        return;
                    }
                    Some("native") => {
                        let message = raw
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        self.push(frame.event_idx, IndexedTurnKind::Log, message, created_at);
                        return;
                    }
                    _ => {}
                }
            }
        }
        let Ok(event) = serde_json::from_slice::<SessionEvent>(&frame.payload) else {
            return;
        };
        if let Some((kind, text)) = render_event(&event) {
            if kind == IndexedTurnKind::UserMessage && self.first_user_message.is_none() {
                self.first_user_message = text
                    .lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .map(|l| l.chars().take(TITLE_CHARS).collect());
            }
            self.push(frame.event_idx, kind, text, created_at);
        }
    }

    fn push(
        &mut self,
        event_idx: u32,
        kind: IndexedTurnKind,
        text: String,
        created_at: Option<String>,
    ) {
        if text.trim().is_empty() {
            return;
        }
        // The store bounds the entry; stop holding text it would drop anyway.
        let text = if self.text_bytes > SESSION_INDEX_MAX_TEXT_BYTES {
            String::new()
        } else {
            truncate_for_index(kind, &text)
        };
        self.text_bytes += text.len();
        self.entries.push(SessionIndexEntry {
            event_idx: Some(event_idx),
            kind,
            text,
            created_at,
        });
    }

    /// Merge what the session row and the import registration state.
    pub fn merge_metadata(&mut self, metadata: &SessionIndexMetadata) {
        self.metadata.merge_from(metadata);
    }

    fn finish_metadata(&mut self, session_id: &str) -> SessionIndexMetadata {
        let mut metadata = self.metadata.clone();
        if metadata.title.trim().is_empty() {
            metadata.title = self.first_user_message.clone().unwrap_or_else(|| {
                match (&metadata.native_session_id, metadata.agent.is_empty()) {
                    (Some(native), false) => format!("{} session {native}", metadata.agent),
                    _ => format!("Session {session_id}"),
                }
            });
        }
        if metadata.agent.trim().is_empty() {
            metadata.agent = "unknown".to_string();
        }
        metadata
    }
}

/// The session fields an import's session-information frame states.
fn import_metadata(extension: &serde_json::Map<String, Value>) -> SessionIndexMetadata {
    let get = |key: &str| extension.get(key).and_then(Value::as_str).map(str::to_string);
    SessionIndexMetadata {
        agent: get("agent").unwrap_or_default(),
        agent_version: get("agent_version"),
        model: get("model"),
        working_directory: get("cwd"),
        branch: get("git_branch"),
        origin_host: get("origin_host"),
        native_session_id: get("native_session_id"),
        native_path: get("native_path"),
        pull_requests: get("pr_url").into_iter().collect(),
        ..SessionIndexMetadata::default()
    }
}

/// Every string of a JSON value, in document order.
fn collect_strings<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::String(text) => out.push(text),
        Value::Array(items) => items.iter().for_each(|item| collect_strings(item, out)),
        Value::Object(map) => map.values().for_each(|item| collect_strings(item, out)),
        _ => {}
    }
}

/// An RFC 3339 time from AHR nanoseconds; `None` for 0 (unknown).
fn timestamp(ts_ns: u64) -> Option<String> {
    if ts_ns == 0 {
        return None;
    }
    let nanos = i64::try_from(ts_ns).ok()?;
    Some(Utc.timestamp_nanos(nanos).to_rfc3339())
}

fn utf8(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A tool's input as text: an object's fields one per line (`key: value`,
/// strings verbatim, so a command or a pull request body reads as written),
/// anything else as JSON.
fn render_tool_input(args: &[u8]) -> String {
    match serde_json::from_slice::<Value>(args) {
        Ok(Value::Object(map)) => map
            .iter()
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

/// Whether a tool call opens a pull request: `gh pr create`, `hub
/// pull-request`, a `gh api` POST to a repository's `pulls`, or a tool whose
/// name says it creates one (an MCP server's `create_pull_request`).
pub fn is_pull_request_creation(tool_name: &str, input: &str) -> bool {
    let name = tool_name.to_lowercase();
    if name.contains("create_pull_request") || name.contains("pull_request_create") {
        return true;
    }
    let input = input.to_lowercase();
    if input.contains("gh pr create") || input.contains("hub pull-request") {
        return true;
    }
    input.contains("gh api")
        && input.contains("/pulls")
        && (input.contains("-x post")
            || input.contains("--method post")
            || input.contains("-f title"))
}

/// The kind and text of one event, or `None` for an event with no text the
/// index keeps (status changes, turn bookkeeping).
fn render_event(event: &SessionEvent) -> Option<(IndexedTurnKind, String)> {
    Some(match event {
        SessionEvent::UserInput(input) => (IndexedTurnKind::UserMessage, utf8(&input.content)),
        SessionEvent::Thought(thought) => {
            let kind = if thought.reasoning.as_deref() == Some(THINKING_REASONING) {
                IndexedTurnKind::Thinking
            } else {
                IndexedTurnKind::AssistantMessage
            };
            (kind, utf8(&thought.thought))
        }
        SessionEvent::ToolUse(call) => {
            let name = utf8(&call.tool_name);
            let input = render_tool_input(&call.tool_args);
            let kind = if is_pull_request_creation(&name, &input) {
                IndexedTurnKind::PullRequestCall
            } else {
                IndexedTurnKind::ToolCall
            };
            (kind, format!("{name}\n{input}"))
        }
        SessionEvent::ToolResult(result) => (
            IndexedTurnKind::ToolResult,
            format!("{}: {}", utf8(&result.tool_name), utf8(&result.tool_output)),
        ),
        SessionEvent::Log(log) => (IndexedTurnKind::Log, utf8(&log.message)),
        SessionEvent::Error(error) => (IndexedTurnKind::Log, utf8(&error.message)),
        SessionEvent::FileEdit(edit) => {
            let mut text = format!("edited {}", utf8(&edit.file_path));
            if let Some(description) = &edit.description {
                text.push_str(": ");
                text.push_str(&utf8(description));
            }
            (IndexedTurnKind::Log, text)
        }
        _ => return None,
    })
}

/// Read every `AgentEvent` record of a recording into `acc`. A recording
/// whose last block is cut short (a writer of another process mid-block)
/// keeps what was read.
fn read_recording(path: &Path, acc: &mut IndexAccumulator) -> anyhow::Result<u32> {
    let mut last_event_idx = 0u32;
    if !path.exists() {
        return Ok(0);
    }
    let mut reader = AhrReader::new(path)?;
    let visited = reader.visit_agent_event_records(|ts_ns, event_idx, _tag, payload| {
        last_event_idx = last_event_idx.max(event_idx);
        acc.push_frame(&IndexedFrame {
            event_idx,
            ts_ns,
            payload: payload.to_vec(),
        });
        Ok(())
    });
    if let Err(error) = visited {
        warn!(path = %path.display(), error = %error, "session index: the recording ended early");
    }
    Ok(last_event_idx)
}

/// What the server knows of `session_id` apart from its session row: its
/// provenance (its `imported_sessions` row, descriptive only) and whether
/// only its origin node uploads its recording (its recording generation).
struct SessionSideFacts {
    provenance: Option<ImportedSessionRecord>,
    origin_uploaded: bool,
}

/// The [`SessionSideFacts`] of `session_id`, read in one signed tenant
/// transaction; none on a database that cannot open one.
async fn side_facts(
    state: &AppState,
    org_id: &str,
    session_id: &str,
) -> IndexResult<SessionSideFacts> {
    if !tenant_transactions_available(state) {
        return Ok(SessionSideFacts {
            provenance: None,
            origin_uploaded: false,
        });
    }
    let mut tx = state.db.begin_tenant_tx(org_id).await?;
    let provenance = ImportedSessions::get(tx.as_mut(), org_id, session_id).await?;
    let origin_uploaded =
        RecordingGenerations::get(tx.as_mut(), org_id, session_id).await?.is_some();
    tx.commit().await.map_err(ah_local_db::Error::from)?;
    Ok(SessionSideFacts {
        provenance,
        origin_uploaded,
    })
}

/// What the session row, its provenance and its recording say about a
/// session.
async fn row_metadata(
    state: &AppState,
    org_id: &str,
    session_id: &str,
    has_session_row: bool,
) -> IndexResult<SessionIndexMetadata> {
    let mut metadata = SessionIndexMetadata::default();
    let facts = side_facts(state, org_id, session_id).await?;
    // A row the session store cannot load is indexed from its recording
    // alone, so a session that keeps failing to load never stays at the head
    // of the backlog; whether a caller may see it is decided at search time.
    let internal = if has_session_row {
        state
            .session_store
            .get_session_for_tenant(session_id, org_id, indexes_rowless_recordings(state))
            .await?
    } else {
        None
    };
    if let Some(internal) = internal {
        let session = &internal.session;
        metadata.title = session
            .task
            .prompt
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(|line| line.chars().take(TITLE_CHARS).collect())
            .unwrap_or_default();
        metadata.agent = session.agent.agent.software.to_string();
        metadata.repository = session.vcs.repo_url.clone();
        metadata.branch = session.vcs.branch.clone();
        metadata.task_id = Some(session.id.clone());
        // A recording its origin uploads was written after the session ran:
        // the row is as old as the registration, and the recording's own
        // timestamps say when the session ran.
        if !facts.origin_uploaded {
            metadata.created_at = session.created_at.to_rfc3339();
            metadata.updated_at = session.updated_at.to_rfc3339();
        }
    }
    if let Some(provenance) = facts.provenance {
        metadata.merge_from(&SessionIndexMetadata {
            agent: provenance.agent.clone(),
            agent_version: provenance.agent_version.clone(),
            model: provenance.model.clone(),
            origin_node: Some(provenance.origin_node.clone()),
            origin_host: provenance.origin_host.clone(),
            native_session_id: Some(provenance.native_session_id.clone()),
            native_path: provenance.native_path.clone(),
            ..SessionIndexMetadata::default()
        });
    }
    Ok(metadata)
}

/// Rebuild the entry of `session_id` from its session row and its whole
/// recording, in `org_id`.
///
/// The rebuild first waits for the server's rebuild turn, holding nothing,
/// then takes the session's events lock and holds it until the entry is
/// written, so a re-import cannot truncate the recording under it
/// (Fleet-Session-Archive.md §4 "How a rebuild writes"). Waiting for the turn
/// with the lock held would stop the session's uploads for as long as the
/// rebuilds ahead of it run, which on the fleet hub's catch-up was minutes.
///
/// # Errors
///
/// The store, database or recording error; the caller logs it and leaves the
/// entry stale, so the next search tries again.
pub async fn index_session_full(
    state: &AppState,
    store: &IndexStore,
    org_id: &str,
    session_id: &str,
    has_session_row: bool,
) -> IndexResult<()> {
    // A deleted session's recording is not a session (NI-OD6,
    // `crate::session_deletion`): it gets no entry, whichever caller asks.
    if !has_session_row && crate::session_deletion::deleted_on(state, session_id) {
        return Ok(());
    }
    // One rebuild at a time on this server (§4 "How a rebuild writes"), waited
    // for holding nothing. No holder of an events lock waits for the turn, so
    // the rebuild holding the turn never waits for a lock a waiter holds. The
    // session's row and recording are read once the turn is held: the wait
    // can last minutes.
    #[cfg(feature = "test-support")]
    state.session_index.observe_turn_wait(session_id);
    let _turn = state.session_index.rebuild_turn().await;
    let row = row_metadata(state, org_id, session_id, has_session_row).await?;
    let events_path =
        state.config.recordings_dir.as_ref().map(|dir| events_ahr_path(dir, session_id));
    let has_recording = events_path.as_ref().is_some_and(|path| path.exists());
    // Taken only for an existing recording: taking it creates the session's
    // recording directory.
    let taken = match (state.ahr_event_writers.as_ref(), has_recording) {
        (Some(registry), true) => {
            Some(registry.lock_session(session_id).await.map_err(SessionIndexError::Other)?)
        }
        _ => None,
    };
    if let Some(guard) = taken.as_ref() {
        // Under the session's lock no other write of it is in progress, so
        // this only writes out a cached writer's last block.
        guard.flush();
    }
    let source_seq = RecordingsIndexStore::new(state.db.pool())
        .get(session_id)
        .await?
        .map_or(0, |record| record.acknowledged_seq);
    let mut acc = IndexAccumulator::default();
    if let Some(path) = events_path.filter(|_| has_recording) {
        acc = tokio::task::spawn_blocking(move || {
            let mut acc = IndexAccumulator::default();
            read_recording(&path, &mut acc).map(|_| acc)
        })
        .await
        .map_err(|e| SessionIndexError::Other(anyhow::anyhow!("reading the recording: {e}")))??;
    } else if has_session_row {
        // A server without a recordings directory keeps a session's events
        // in its session store only; they are the session's recording there.
        let events = state.session_store.get_session_events(session_id).await?;
        for (position, event) in events.iter().enumerate() {
            acc.push_frame(&IndexedFrame {
                event_idx: u32::try_from(position + 1).unwrap_or(u32::MAX),
                ts_ns: event.timestamp().saturating_mul(1_000_000),
                payload: serde_json::to_vec(event).unwrap_or_default(),
            });
        }
    }
    acc.merge_metadata(&row);
    let mut metadata = acc.finish_metadata(session_id);
    if let Some(path) = state.config.recordings_dir.as_ref().filter(|_| has_recording) {
        metadata.ahr_path = Some(events_ahr_path(path, session_id).to_string_lossy().into_owned());
    }
    let doc = SessionIndexDocument {
        org_id: org_id.to_string(),
        session_id: session_id.to_string(),
        metadata,
        entries: std::mem::take(&mut acc.entries),
        urls: std::mem::take(&mut acc.urls),
        source_seq,
    };
    // Rendering, sealing and tokenizing an entry takes CPU seconds for a
    // large session: on the blocking pool, never on an async worker.
    let prepare_store = Arc::clone(store);
    let prepared = tokio::task::spawn_blocking(move || prepare_store.prepare_session_index(&doc))
        .await
        .map_err(|e| SessionIndexError::Other(anyhow::anyhow!("preparing the entry: {e}")))??;
    store
        .replace_session_index_in_batches(&state.db, &prepared, SESSION_INDEX_WRITE_BATCH_ROWS)
        .await?;
    drop(taken);
    debug!(
        session_id,
        turns = prepared.turn_count(),
        tokens = prepared.token_count(),
        "session index: rebuilt an entry"
    );
    Ok(())
}

/// Index the frames a live session's recording append wrote: add them to the
/// session's entry, or build the entry whole when it has none.
pub async fn index_appended_frames(
    state: &AppState,
    org_id: &str,
    session_id: &str,
    frames: &[IndexedFrame],
    acknowledged_seq: u64,
) {
    let Some(store) = eager_store(state).await else {
        return;
    };
    let mut acc = IndexAccumulator::default();
    for frame in frames {
        acc.push_frame(frame);
    }
    let append = SessionIndexAppend {
        org_id: org_id.to_string(),
        session_id: session_id.to_string(),
        metadata: acc.metadata.clone(),
        entries: std::mem::take(&mut acc.entries),
        urls: std::mem::take(&mut acc.urls),
        source_seq: i64::try_from(acknowledged_seq).unwrap_or(i64::MAX),
    };
    match store.append_session_index_retrying(&state.db, &append, APPEND_ATTEMPTS).await {
        Ok(SessionIndexAppendOutcome::Appended { added }) => {
            debug!(session_id, added, "session index: appended events");
        }
        Ok(SessionIndexAppendOutcome::Conflict) => {
            warn!(
                session_id,
                "session index: the entry kept changing; the next search rebuilds it"
            );
        }
        Ok(SessionIndexAppendOutcome::Missing) => {
            // Built whole in the background: the append does not wait for
            // the rebuild turn (§4 "When").
            schedule_rebuild(state, org_id, session_id);
        }
        Err(error) => {
            warn!(session_id, error = %error, "session index: appending events failed");
        }
    }
}

/// How often a live append reads the entry again after another append
/// changed it first (Fleet-Session-Archive.md §4 "Never twice").
const APPEND_ATTEMPTS: usize = 3;

/// Rebuild a finalized recording's entry (eager indexing only).
pub async fn index_finalized_recording(state: &AppState, org_id: &str, session_id: &str) {
    let Some(store) = eager_store(state).await else {
        return;
    };
    if let Err(error) = index_session_full(state, &store, org_id, session_id, true).await {
        warn!(session_id, error = %error, "session index: indexing a finalized recording failed");
    }
}

/// Schedule a rebuild of `session_id`'s entry and return at once
/// (Fleet-Session-Archive.md §4 "When"): for a finalize that just finalized
/// the recording, and for a live append that found no entry to add to. Neither
/// waits for the server's rebuild turn. A session has at most one rebuild
/// scheduled or running this way; scheduling another meanwhile does nothing,
/// and a retried finalize of a finalized recording does not get here.
///
/// A request folded into a running rebuild (a re-import's new generation
/// finalized while the old one's rebuild runs) can leave the entry older than
/// the recording; the next search's catch-up rebuilds it.
pub fn schedule_rebuild(state: &AppState, org_id: &str, session_id: &str) {
    if !state.config.index_recordings_on_upload {
        return;
    }
    {
        let Ok(mut pending) = state.session_index.rebuild_pending.lock() else {
            return;
        };
        if !pending.insert(session_id.to_string()) {
            debug!(
                session_id,
                "session index: a rebuild of the session is already pending"
            );
            return;
        }
    }
    #[cfg(feature = "test-support")]
    state.session_index.count_rebuild_scheduled(session_id);
    let state = state.clone();
    let org_id = org_id.to_string();
    let session_id = session_id.to_string();
    tokio::spawn(async move {
        // Cleared however the rebuild ends, a panic included, so a session is
        // never left pending for good.
        let _pending = PendingFinalize {
            service: Arc::clone(&state.session_index),
            session_id: session_id.clone(),
        };
        index_finalized_recording(&state, &org_id, &session_id).await;
        #[cfg(feature = "test-support")]
        state.session_index.count_rebuild_done(&session_id);
    });
}

/// A session's place in [`SessionIndexService::rebuild_pending`], given up
/// when dropped.
struct PendingFinalize {
    service: Arc<SessionIndexService>,
    session_id: String,
}

impl Drop for PendingFinalize {
    fn drop(&mut self) {
        if let Ok(mut pending) = self.service.rebuild_pending.lock() {
            pending.remove(&self.session_id);
        }
    }
}

/// Index up to `budget` sessions of `org_id` whose entry is missing or older
/// than their recording, most recently started first, and hand the rest of
/// the backlog to a background task.
///
/// # Errors
///
/// [`SessionIndexError::Unavailable`] without a key, or the database error
/// of the backlog query. A session that fails to index is logged and left.
pub async fn catch_up(state: &AppState, org_id: &str, budget: usize) -> IndexResult<()> {
    let store = index_store(state).await?;
    if !tenant_transactions_available(state) {
        return Ok(());
    }
    let backlog = backlog(
        state,
        &store,
        org_id,
        SessionIndexBacklogScope::MissingOrStale,
        budget + 1,
    )
    .await?;
    let more = backlog.len() > budget;
    for item in backlog.into_iter().take(budget) {
        if let Err(error) = index_session_full(
            state,
            &store,
            org_id,
            &item.session_id,
            item.has_session_row,
        )
        .await
        {
            warn!(session_id = %item.session_id, error = %error, "session index: catch-up failed");
        }
    }
    if more {
        spawn_background_catch_up(state, store, org_id);
    }
    Ok(())
}

/// The catch-up of a listing (the chat-history routes,
/// Fleet-Session-Archive.md §4 "When"): index up to `budget` sessions of
/// `org_id` that have no entry, most recently started first, and hand the
/// rest of the backlog, stale entries included, to the background task.
///
/// A listing shows entries, so only a session without one is missing from
/// it. An entry that is only older than its recording is listed as it is:
/// rebuilding it first made the list cost the backlog rather than its page,
/// and every live session's entry is stale between its appends (issue
/// `2026-11-14-the-chat-history-list-rebuilds-stale-index-entries-before-it-answers`).
///
/// # Errors
///
/// As [`catch_up`].
pub async fn catch_up_unlisted(state: &AppState, org_id: &str, budget: usize) -> IndexResult<()> {
    let store = index_store(state).await?;
    if !tenant_transactions_available(state) {
        return Ok(());
    }
    let unlisted = backlog(
        state,
        &store,
        org_id,
        SessionIndexBacklogScope::Missing,
        budget,
    )
    .await?;
    for item in unlisted {
        if let Err(error) = index_session_full(
            state,
            &store,
            org_id,
            &item.session_id,
            item.has_session_row,
        )
        .await
        {
            warn!(session_id = %item.session_id, error = %error, "session index: catch-up failed");
        }
    }
    // The background task reads the whole backlog itself and ends at once
    // when it is empty; one runs per tenant at a time.
    spawn_background_catch_up(state, store, org_id);
    Ok(())
}

/// Up to `limit` sessions of `org_id`'s backlog in `scope`, without the recordings of
/// deleted sessions (`crate::session_deletion`): a deleted session is in no
/// channel, so its recording, which stays on disk, is not indexed again. Each
/// recording skipped widens the query by one, so skipped recordings never
/// take the place of a session that needs indexing.
async fn backlog(
    state: &AppState,
    store: &IndexStore,
    org_id: &str,
    scope: SessionIndexBacklogScope,
    limit: usize,
) -> IndexResult<Vec<ah_local_db::SessionIndexBacklogItem>> {
    let mut fetch = limit;
    loop {
        let mut tx = state.db.begin_tenant_tx(org_id).await?;
        let items = store
            .session_index_backlog_scoped(
                tx.as_mut(),
                org_id,
                indexes_rowless_recordings(state),
                scope,
                fetch,
            )
            .await?;
        tx.commit().await.map_err(ah_local_db::Error::from)?;
        let exhausted = items.len() < fetch;
        let mut kept: Vec<_> = items
            .into_iter()
            .filter(|item| {
                item.has_session_row
                    || !crate::session_deletion::deleted_on(state, &item.session_id)
            })
            .collect();
        if exhausted || kept.len() >= limit {
            kept.truncate(limit);
            return Ok(kept);
        }
        fetch += limit - kept.len();
    }
}

/// Index the rest of a tenant's backlog, one task per tenant at a time. Each
/// session is tried at most once per task (a session still recording stays
/// stale, and one that fails would fail again), and the task ends when a
/// batch holds no session it has not tried.
fn spawn_background_catch_up(state: &AppState, store: IndexStore, org_id: &str) {
    {
        let Ok(mut running) = state.session_index.background.lock() else {
            return;
        };
        if !running.insert(org_id.to_string()) {
            return;
        }
    }
    let state = state.clone();
    let org_id = org_id.to_string();
    // The task's lines carry the span of the request that started it, so its
    // progress is read beside that request.
    let span = tracing::Span::current();
    tokio::spawn(tracing::Instrument::instrument(
        async move {
            let started = Instant::now();
            let total = backlog(
                &state,
                &store,
                &org_id,
                SessionIndexBacklogScope::MissingOrStale,
                CATCH_UP_COUNT_LIMIT,
            )
            .await
            .map(|items| items.len())
            .unwrap_or(0);
            info!(org_id = %org_id, backlog = total, "session index: background catch-up started");
            let mut tried: HashSet<String> = HashSet::new();
            let (mut indexed, mut failed) = (0usize, 0usize);
            let mut left = 0usize;
            loop {
                let batch = match backlog(
                    &state,
                    &store,
                    &org_id,
                    SessionIndexBacklogScope::MissingOrStale,
                    BACKGROUND_BATCH + tried.len(),
                )
                .await
                {
                    Ok(batch) => batch,
                    Err(error) => {
                        warn!(error = %error, "session index: background catch-up stopped");
                        break;
                    }
                };
                let batch_len = batch.len();
                let pending: Vec<_> =
                    batch.into_iter().filter(|item| !tried.contains(&item.session_id)).collect();
                if pending.is_empty() {
                    // Every session still listed was tried: it failed, or its
                    // recording is live and moved on. They are what is left.
                    left = batch_len;
                    break;
                }
                for item in pending {
                    let result = index_session_full(
                        &state,
                        &store,
                        &org_id,
                        &item.session_id,
                        item.has_session_row,
                    )
                    .await;
                    match result {
                        Ok(()) => indexed += 1,
                        Err(error) => {
                            failed += 1;
                            warn!(session_id = %item.session_id, error = %error, "session index: background catch-up failed");
                        }
                    }
                    tried.insert(item.session_id);
                    left = total.saturating_sub(tried.len());
                    if tried.len().is_multiple_of(CATCH_UP_PROGRESS_EVERY) {
                        info!(
                            org_id = %org_id,
                            indexed,
                            failed,
                            left,
                            elapsed_s = started.elapsed().as_secs(),
                            "session index: background catch-up progress"
                        );
                    }
                }
            }
            info!(
                org_id = %org_id,
                indexed,
                failed,
                left,
                elapsed_s = started.elapsed().as_secs(),
                "session index: background catch-up finished"
            );
            if let Ok(mut running) = state.session_index.background.lock() {
                running.remove(&org_id);
            }
        },
        span,
    ));
}

/// Bring one session's entry up to date before it is excerpted.
///
/// # Errors
///
/// As [`index_session_full`].
pub async fn refresh_session(
    state: &AppState,
    store: &IndexStore,
    org_id: &str,
    session_id: &str,
    has_session_row: bool,
) -> IndexResult<()> {
    let acknowledged = RecordingsIndexStore::new(state.db.pool())
        .get(session_id)
        .await?
        .map_or(0, |record| record.acknowledged_seq);
    let mut tx = state.db.begin_tenant_tx(org_id).await?;
    let stored = store.session_index_source_seq(tx.as_mut(), org_id, session_id).await?;
    tx.commit().await.map_err(ah_local_db::Error::from)?;
    if stored.is_some_and(|seq| seq >= acknowledged) {
        return Ok(());
    }
    index_session_full(state, store, org_id, session_id, has_session_row).await
}

/// Remove `session_id`'s entry from the session index on `conn` (the
/// caller's tenant transaction): through the server's index store, which on
/// `history.sqlite` removes it there at once; without a key (no store), from
/// `conn` as before, which is where the SDS8 store keeps it.
///
/// # Errors
///
/// The database error.
pub(crate) async fn delete_entry(
    state: &AppState,
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    session_id: &str,
) -> Result<(), ChatHistoryError> {
    match index_store(state).await {
        Ok(store) => store.delete_session_index(conn, org_id, session_id).await,
        Err(_) => EncryptedChatHistoryStore::delete_session_index(conn, org_id, session_id).await,
    }
}

/// Parse an entry's RFC 3339 time, else now.
pub fn parse_time(raw: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(raw)
        .map(|t| t.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::SessionToolStatus;

    fn frame(event_idx: u32, payload: Value) -> IndexedFrame {
        IndexedFrame {
            event_idx,
            ts_ns: 1_760_000_000_000_000_000 + u64::from(event_idx),
            payload: serde_json::to_vec(&payload).expect("payload"),
        }
    }

    /// A fixed chat-history master key, so the mock server opens its index.
    #[derive(Debug)]
    struct FixedKey;

    impl ah_local_db::ChatHistoryKeySource for FixedKey {
        fn load_master_key(
            &self,
        ) -> ah_local_db::chat_history::ChatHistoryResult<ah_local_db::SymmetricKey> {
            Ok(ah_local_db::SymmetricKey::from_bytes([0x23; 32]))
        }
    }

    /// The background catch-up reports its progress: how many sessions it
    /// found to index, and as it goes how many it indexed, how many failed
    /// and how many are left (Fleet-Session-Archive.md §4, "When"). After a
    /// history store cutover the backlog is every session the server holds,
    /// and on the fleet hub nothing said how far it had come or when it
    /// would end (2026-11-20).
    #[tokio::test(flavor = "multi_thread")]
    #[tracing_test::traced_test]
    #[serial_test::parallel(env)]
    async fn the_background_catch_up_logs_the_sessions_left() {
        let config = crate::ServerConfig {
            deployment_mode: DeploymentMode::SingleUser,
            ..crate::ServerConfig::default()
        };
        let mut state = crate::mock_dependencies::MockServerDependencies::new(config)
            .await
            .expect("mock dependencies")
            .into_state();
        state.chat_history_keys = Arc::new(FixedKey);
        let sessions = [
            "7a0c5e1e-0000-4000-8000-0000000c0001",
            "7a0c5e1e-0000-4000-8000-0000000c0002",
            "7a0c5e1e-0000-4000-8000-0000000c0003",
        ];
        for (offset, id) in sessions.iter().enumerate() {
            sqlx::query("INSERT INTO sessions (id, status, started_at) VALUES (?, 'running', ?)")
                .bind(*id)
                .bind(format!("2026-11-20T0{offset}:00:00Z"))
                .execute(state.db.pool())
                .await
                .expect("session row");
        }
        let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
        catch_up(&state, &org, 0).await.expect("catch-up");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            let running = state
                .session_index
                .background
                .lock()
                .map(|running| running.contains(&org))
                .unwrap_or(false);
            if !running {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the background catch-up never finished"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        logs_assert(|lines: &[&str]| {
            let progress: Vec<&&str> = lines
                .iter()
                .filter(|line| line.contains("session index: background catch-up"))
                .collect();
            let started = progress
                .iter()
                .any(|line| line.contains("started") && line.contains("backlog=3"));
            let finished = progress.iter().any(|line| {
                line.contains("finished")
                    && line.contains("indexed=3")
                    && line.contains("failed=0")
                    && line.contains("left=0")
            });
            if started && finished {
                Ok(())
            } else {
                Err(format!(
                    "no start and end of the catch-up's progress in {progress:?}"
                ))
            }
        });
    }

    #[test]
    fn pull_request_creation_is_recognized_from_the_command() {
        assert!(is_pull_request_creation(
            "Bash",
            "command: gh pr create --title T --body B"
        ));
        assert!(is_pull_request_creation(
            "exec_command",
            "cmd: gh api repos/example-org/demo/pulls -X POST -f title=T"
        ));
        assert!(is_pull_request_creation(
            "mcp__github__create_pull_request",
            "{}"
        ));
        assert!(!is_pull_request_creation(
            "Bash",
            "command: gh pr list --state open"
        ));
        assert!(!is_pull_request_creation("Bash", "command: gh pr view 7"));
    }

    #[test]
    fn import_frames_render_metadata_raw_records_and_tool_calls() {
        let mut acc = IndexAccumulator::default();
        acc.push_frame(&frame(
            1,
            serde_json::json!({
                "type": "log", "level": "info", "message": "native session metadata",
                "timestamp": 1,
                "ah_import": {"record": "session_info", "agent": "claude-code",
                              "cwd": "/work/demo", "git_branch": "main",
                              "native_session_id": "n-1", "pr_url": "https://github.com/example-org/demo/pull/9"}
            }),
        ));
        acc.push_frame(&frame(
            2,
            serde_json::json!({
                "type": "log", "level": "debug", "message": "{\"type\":\"queue-operation\",\"url\":\"https://example.test/q\"}",
                "timestamp": 2,
                "ah_import": {"record": "native", "native_type": "queue-operation", "reason": "no_session_event"}
            }),
        ));
        let call = SessionEvent::ToolUse(ah_rest_api_contract::SessionToolUseEvent {
            tool_name: b"Bash".to_vec(),
            tool_args: br#"{"command":"gh pr create --body 'A unique body sentence.'"}"#.to_vec(),
            tool_execution_id: b"c1".to_vec(),
            status: SessionToolStatus::Started,
            timestamp: 3,
        });
        acc.push_frame(&IndexedFrame {
            event_idx: 3,
            ts_ns: 3,
            payload: serde_json::to_vec(&call).expect("call"),
        });
        let metadata = acc.finish_metadata("s-1");
        assert_eq!(metadata.working_directory.as_deref(), Some("/work/demo"));
        assert_eq!(metadata.branch.as_deref(), Some("main"));
        assert_eq!(
            metadata.pull_requests,
            vec!["https://github.com/example-org/demo/pull/9"]
        );
        let kinds: Vec<_> = acc.entries.iter().map(|e| e.kind).collect();
        assert_eq!(
            kinds,
            vec![IndexedTurnKind::Log, IndexedTurnKind::PullRequestCall]
        );
        assert!(acc.entries[1].text.contains("A unique body sentence."));
        assert!(acc.urls.contains(&"https://example.test/q".to_string()));
    }
}
