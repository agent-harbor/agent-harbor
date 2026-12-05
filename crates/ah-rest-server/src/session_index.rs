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

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_local_db::chat_history::session_index::{
    SESSION_INDEX_MAX_TEXT_BYTES, SESSION_INDEX_MAX_URLS, SESSION_INDEX_WRITE_BATCH_ROWS,
    extract_urls, truncate_for_index,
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
/// backlog is indexed in the background. 4, not 32 (0.6.18 HF-history-wal,
/// agent-upgrades' decision): after the stopgap's deploy every session with
/// events since 2026-12-01 01:58Z is stale, and each inline rebuild re-reads
/// its whole recording before the first search answers.
pub const CATCH_UP_BUDGET: usize = 4;

/// The background catch-up's read rate, bytes of recording per second
/// (0.6.18 HF-history-wal): each rebuild re-reads its session's whole
/// recording, and the backlog after the stopgap is every session with
/// events since 2026-12-01 01:58Z, so it is paced to a constant 8 MiB/s on
/// production's 4-core host instead of reading as fast as one rebuild can.
pub const CATCH_UP_BYTES_PER_SEC: u64 = 8 << 20;

/// The rate in force ([`CATCH_UP_BYTES_PER_SEC`]; a test lowers it).
static CATCH_UP_RATE: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(CATCH_UP_BYTES_PER_SEC);

/// Tests only: the background catch-up's byte rate (process-wide).
#[doc(hidden)]
pub fn set_catch_up_bytes_per_sec_for_tests(rate: u64) {
    CATCH_UP_RATE.store(rate.max(1), std::sync::atomic::Ordering::Relaxed);
}

/// Retries of the background reindex logged at INFO before they are logged
/// at WARN (0.6.18 HF-reindex-retry).
const REINDEX_RETRIES_BEFORE_WARN: u32 = 10;

/// The environment variable that sets the background catch-up's rate,
/// bytes of recording per second (0.6.18 HF-pacing; default
/// [`CATCH_UP_BYTES_PER_SEC`]). Read once, when the store opens, so a change
/// takes a restart, not a build.
pub const ENV_INDEX_CATCHUP: &str = "AH_HUB_INDEX_CATCHUP";

/// The environment variable that paces the background reindex and segment
/// upgrade (0.6.18 HF-pacing): `duty=<n>` (the pause after a batch, as a
/// multiple of the batch's own time; default 3) and `records-per-sec=<r>`
/// (a rate limit; default none) and `window=HH:MM-HH:MM` (UTC, may wrap
/// midnight: batches start only inside it; default always, 0.6.18
/// HF-reindex-window) and `restart=newest` (restart a rebuild an older build
/// left ascending as a newest-first walk; opt-in), comma separated, each may
/// be left out
/// (`ah_local_db::history::ReindexPacing`). Read once, when the store opens.
pub const ENV_SEGMENT_UPGRADE: &str = "AH_HUB_SEGMENT_UPGRADE";

/// [`ENV_INDEX_CATCHUP`]'s value: a positive whole number of bytes a second.
fn parse_catch_up_rate(value: &str) -> Result<u64, String> {
    match value.trim().parse::<u64>() {
        Ok(rate) if rate > 0 => Ok(rate),
        _ => Err(format!(
            "{ENV_INDEX_CATCHUP} must be a positive number of bytes a second"
        )),
    }
}

/// [`ENV_SEGMENT_UPGRADE`]'s value, over the default pacing.
fn parse_segment_upgrade_pacing(
    value: &str,
) -> Result<ah_local_db::history::ReindexPacing, String> {
    let mut pacing = ah_local_db::history::DEFAULT_REINDEX_PACING;
    for part in value.split(',').map(str::trim).filter(|part| !part.is_empty()) {
        let (key, raw) = part
            .split_once('=')
            .ok_or_else(|| format!("{ENV_SEGMENT_UPGRADE}: '{part}' is not key=value"))?;
        match key.trim() {
            "duty" => {
                pacing.duty = raw
                    .trim()
                    .parse()
                    .map_err(|_| format!("{ENV_SEGMENT_UPGRADE}: duty must be a whole number"))?;
            }
            "records-per-sec" => {
                let rate: f64 = raw.trim().parse().map_err(|_| {
                    format!("{ENV_SEGMENT_UPGRADE}: records-per-sec must be a number")
                })?;
                if !(rate.is_finite() && rate > 0.0) {
                    return Err(format!(
                        "{ENV_SEGMENT_UPGRADE}: records-per-sec must be above 0"
                    ));
                }
                pacing.records_per_sec = Some(rate);
            }
            // Read by `restart_newest_requested`: validated here.
            "restart" => {
                if raw.trim() != "newest" {
                    return Err(format!(
                        "{ENV_SEGMENT_UPGRADE}: restart takes only 'newest'"
                    ));
                }
            }
            "window" => {
                pacing.window = Some(
                    ah_local_db::history::ReindexWindow::parse(raw.trim())
                        .map_err(|error| format!("{ENV_SEGMENT_UPGRADE}: {error}"))?,
                );
            }
            other => return Err(format!("{ENV_SEGMENT_UPGRADE}: unknown key '{other}'")),
        }
    }
    Ok(pacing)
}

/// Whether `value` (of [`ENV_SEGMENT_UPGRADE`]) asks to restart a rebuild
/// an older build left ascending as a newest-first walk (`restart=newest`,
/// 0.6.18 HF-reindex-order). Opt-in, so a hub with a long walk done keeps
/// it.
fn restart_newest_requested(value: &str) -> bool {
    value
        .split(',')
        .filter_map(|part| part.split_once('='))
        .any(|(key, raw)| key.trim() == "restart" && raw.trim() == "newest")
}

/// Whether the environment asked for [`restart_newest_requested`]; set by
/// [`apply_pacing_from_env`] when the whole value parses.
static RESTART_NEWEST: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Apply the pacing the environment sets ([`ENV_INDEX_CATCHUP`],
/// [`ENV_SEGMENT_UPGRADE`]), keeping the defaults for a value that does not
/// parse, and log what is in force.
fn apply_pacing_from_env() {
    if let Ok(value) = std::env::var(ENV_INDEX_CATCHUP) {
        match parse_catch_up_rate(&value) {
            Ok(rate) => CATCH_UP_RATE.store(rate, std::sync::atomic::Ordering::Relaxed),
            Err(error) => warn!(error = %error, "session index: catch-up rate left at its default"),
        }
    }
    if let Ok(value) = std::env::var(ENV_SEGMENT_UPGRADE) {
        match parse_segment_upgrade_pacing(&value) {
            Ok(pacing) => {
                ah_local_db::history::set_reindex_pacing(pacing);
                RESTART_NEWEST.store(
                    restart_newest_requested(&value),
                    std::sync::atomic::Ordering::Relaxed,
                );
            }
            Err(error) => {
                warn!(error = %error, "session index: reindex pacing left at its default")
            }
        }
    }
    let pacing = ah_local_db::history::reindex_pacing();
    info!(
        catch_up_bytes_per_sec = CATCH_UP_RATE.load(std::sync::atomic::Ordering::Relaxed),
        reindex_duty = pacing.duty,
        reindex_records_per_sec = pacing.records_per_sec.unwrap_or(0.0),
        reindex_window_utc = pacing.window.map_or_else(|| "always".to_string(), |w| w.render()),
        reindex_restart_newest = RESTART_NEWEST.load(std::sync::atomic::Ordering::Relaxed),
        "session index: background pacing"
    );
}

/// Paces a run of rebuilds to [`CATCH_UP_RATE`] bytes per second on average:
/// after each, it sleeps until the bytes read so far are due at the rate.
struct BytePacer {
    started: Instant,
    bytes: u64,
}

impl BytePacer {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            bytes: 0,
        }
    }

    async fn read(&mut self, bytes: u64) {
        self.bytes += bytes;
        let rate = CATCH_UP_RATE.load(std::sync::atomic::Ordering::Relaxed) as f64;
        let due = Duration::from_secs_f64(self.bytes as f64 / rate);
        if let Some(rest) = due.checked_sub(self.started.elapsed()) {
            tokio::time::sleep(rest).await;
        }
    }
}

/// The size of `session_id`'s recording, which a rebuild reads whole; 0
/// without one.
fn recording_bytes(state: &AppState, session_id: &str) -> u64 {
    state
        .config
        .recordings_dir
        .as_ref()
        .and_then(|dir| std::fs::metadata(events_ahr_path(dir, session_id)).ok())
        .map_or(0, |metadata| metadata.len())
}

/// The ids of `org_id`'s running sessions: the background catch-up indexes
/// them first (what users look at now).
async fn running_session_ids(state: &AppState, org_id: &str) -> HashSet<String> {
    sqlx::query_scalar::<_, String>(
        "SELECT id FROM sessions WHERE status = 'running' AND (org_id = ? OR org_id IS NULL)",
    )
    .bind(org_id)
    .fetch_all(state.db.pool())
    .await
    .map(|ids| ids.into_iter().collect())
    .unwrap_or_default()
}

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

/// After the store failed to open for a reason other than a missing key, the
/// next caller tries again after this long.
const OPEN_OTHER_RETRY_AFTER: Duration = Duration::from_secs(5);

/// The longest title taken from a message.
const TITLE_CHARS: usize = 120;

/// The session index's state on one server: the store, opened once, the
/// tenants whose backlog is being indexed in the background, and the turn to
/// rebuild an entry.
pub struct SessionIndexService {
    /// The opened store. Held only to read or fill the slot, never across
    /// the open itself ([`start_background_open`]): the open can run the SDS3
    /// migration for hours.
    store: tokio::sync::Mutex<Option<IndexStore>>,
    /// Whether the one background open is running.
    opening: std::sync::atomic::AtomicBool,
    /// The last open that failed, kept for [`OPEN_RETRY_AFTER`].
    open_failure: Mutex<Option<OpenFailure>>,
    open_failed_at: Mutex<Option<Instant>>,
    background: Mutex<HashSet<String>>,
    /// The one rebuild that may run at a time ([`Self::rebuild_turn`]).
    rebuilds: tokio::sync::Semaphore,
    /// How many rebuilds and segment-upgrade steps run now, and the most
    /// that ever ran at once ([`Self::index_work_peak`]).
    index_work: IndexWork,
    /// Sessions with a rebuild scheduled and not yet finished
    /// ([`schedule_rebuild`]): at most one each.
    rebuild_pending: Mutex<HashSet<String>>,
    /// Sessions whose entry a rebuild is writing now, from its snapshot on
    /// ([`index_session_full`]), with how many rebuilds of each: their
    /// live-append frames wait in the queue meanwhile, since the rebuild
    /// replaces the entry they would be added to.
    rebuilding: Mutex<HashMap<String, usize>>,
    /// Frames of live appends waiting to be added to their session's entry
    /// ([`queue_appended_frames`]). A session has an entry here exactly while
    /// its one flusher is scheduled or running.
    append_queue: Mutex<HashMap<String, QueuedAppend>>,
    /// Payload bytes of every frame in [`Self::append_queue`], changed only
    /// under its lock ([`APPEND_QUEUE_MAX_BYTES`]).
    append_queue_bytes: std::sync::atomic::AtomicUsize,
    /// Sessions whose queued frames were dropped at the queue's bound since
    /// their scheduled rebuild last took its snapshot: it rebuilds again.
    queue_overflowed: Mutex<HashSet<String>>,
    /// Permits for live-append entry updates ([`ENTRY_UPDATES_AT_ONCE`],
    /// 0.6.18 HF-flush-bound); taken on the flusher side only.
    entry_updates: tokio::sync::Semaphore,
    /// Live-append entry updates running now, and the most at once.
    entry_update_work: IndexWork,
    /// Sessions whose entry is large ([`COALESCE_ENTRY_BYTES`]), with when
    /// it was last written whole or updated (0.6.18 HF-flush-coalesce).
    large_entries: Mutex<HashMap<String, Instant>>,
    /// Sessions whose last live-append update failed transiently: the retry
    /// count and when the flusher may try again (0.6.18 HF-append-requeue).
    append_backoff: Mutex<HashMap<String, (u32, Instant)>>,
    #[cfg(feature = "test-support")]
    hooks: Mutex<test_hooks::Hooks>,
}

/// The index work running now: entry rebuilds and steps of the segment
/// format upgrade (0.6.18 HF-history-wal, hub-perf-lead's option A). Both
/// take the rebuild turn, so at most one runs at a time and the background
/// work costs at most about one core on a hub at its CPU quota. Two atomics,
/// read by the turn's test.
#[derive(Default)]
struct IndexWork {
    running: std::sync::atomic::AtomicUsize,
    peak: std::sync::atomic::AtomicUsize,
}

/// One piece of index work, counted while it lives.
struct IndexWorkMark<'a>(&'a IndexWork);

impl IndexWork {
    fn enter(&self) -> IndexWorkMark<'_> {
        use std::sync::atomic::Ordering;
        let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(now, Ordering::SeqCst);
        IndexWorkMark(self)
    }
}

impl Drop for IndexWorkMark<'_> {
    fn drop(&mut self) {
        self.0.running.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// A session's live-append frames waiting for its flusher.
struct QueuedAppend {
    org_id: String,
    frames: Vec<IndexedFrame>,
    acknowledged_seq: u64,
    /// The recording generation of the queued imported frames (0.6.18
    /// HF-import-append); `None` for a live session's.
    generation: Option<u64>,
    /// Payload bytes of `frames`.
    bytes: usize,
    /// When an append last added frames (a large entry's session is idle
    /// after [`COALESCE_IDLE`] without one).
    last_arrival: Instant,
}

impl QueuedAppend {
    /// Take the frames out, giving their bytes back to the queue's total.
    fn take_frames(&mut self, total: &std::sync::atomic::AtomicUsize) -> Vec<IndexedFrame> {
        total.fetch_sub(self.bytes, std::sync::atomic::Ordering::Relaxed);
        self.bytes = 0;
        std::mem::take(&mut self.frames)
    }
}

/// Payload bytes of `frames`.
fn frames_bytes(frames: &[IndexedFrame]) -> usize {
    frames.iter().map(|frame| frame.payload.len()).sum()
}

/// The most frame payload the live-append queue holds across all sessions
/// (0.6.18 HF-append-queue-cap; Fleet-Session-Archive.md §4). The frames of
/// a session being rebuilt wait there until its entry is written, and a
/// rebuild of a giant session can take minutes: unbounded, the queue grew
/// with every live append meanwhile.
pub const APPEND_QUEUE_MAX_BYTES: usize = 256 << 20;

/// The queue bound in force ([`APPEND_QUEUE_MAX_BYTES`]; tests lower it).
static APPEND_QUEUE_MAX: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(APPEND_QUEUE_MAX_BYTES);

/// The stored payload size from which an entry is "large": its live-append
/// updates are coalesced (0.6.18 HF-flush-coalesce; Fleet-Session-Archive.md
/// §4). The entry's text bound: past it an append adds no text, yet every
/// update decrypts, reseals and re-tokenizes the whole entry.
pub const COALESCE_ENTRY_BYTES: u64 = SESSION_INDEX_MAX_TEXT_BYTES as u64;

/// A large entry is updated by live appends at most once per this window.
pub const COALESCE_WINDOW: Duration = Duration::from_secs(300);

/// A large entry's queued frames are added sooner once its session has sent
/// none for this long (it may have ended without a finalize).
pub const COALESCE_IDLE: Duration = Duration::from_secs(60);

/// The most live-append entry updates that run at once (0.6.18
/// HF-flush-bound). The order is the rebuild turn, then a permit; an update
/// never waits for the turn while it holds one.
pub const ENTRY_UPDATES_AT_ONCE: usize = 2;

/// The coalescing in force: size, window and idle time in ms (tests lower
/// them).
static COALESCING: [std::sync::atomic::AtomicU64; 3] = [
    std::sync::atomic::AtomicU64::new(COALESCE_ENTRY_BYTES),
    std::sync::atomic::AtomicU64::new(300_000),
    std::sync::atomic::AtomicU64::new(60_000),
];

fn coalescing() -> (u64, Duration, Duration) {
    use std::sync::atomic::Ordering;
    (
        COALESCING[0].load(Ordering::Relaxed),
        Duration::from_millis(COALESCING[1].load(Ordering::Relaxed)),
        Duration::from_millis(COALESCING[2].load(Ordering::Relaxed)),
    )
}

/// Tests only: set the coalescing's entry size, window and idle time.
#[doc(hidden)]
pub fn set_coalescing_for_tests(entry_bytes: u64, window: Duration, idle: Duration) {
    use std::sync::atomic::Ordering;
    COALESCING[0].store(entry_bytes, Ordering::Relaxed);
    COALESCING[1].store(
        u64::try_from(window.as_millis()).unwrap_or(u64::MAX),
        Ordering::Relaxed,
    );
    COALESCING[2].store(
        u64::try_from(idle.as_millis()).unwrap_or(u64::MAX),
        Ordering::Relaxed,
    );
}

/// Tests only: how long each entry update holds its permit beyond its work.
#[cfg(test)]
static ENTRY_UPDATE_DELAY_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether `queued`, the frames of `session_id`, wait for a later update: its
/// entry is large, was updated within the window, and the session is not idle.
fn update_deferred(service: &SessionIndexService, session_id: &str, queued: &QueuedAppend) -> bool {
    let (_, window, idle) = coalescing();
    let Some(last) = service
        .large_entries
        .lock()
        .ok()
        .and_then(|large| large.get(session_id).copied())
    else {
        return false;
    };
    last.elapsed() < window && queued.last_arrival.elapsed() < idle
}

/// The first retry delay of a live-append update that failed transiently
/// (0.6.18 HF-append-requeue); it doubles per failure.
pub const APPEND_RETRY_FIRST: Duration = Duration::from_secs(1);

/// The longest retry delay of a live-append update.
pub const APPEND_RETRY_MAX: Duration = Duration::from_secs(30);

/// Whether `session_id`'s flusher waits before retrying a failed update.
fn append_backing_off(service: &SessionIndexService, session_id: &str) -> bool {
    service
        .append_backoff
        .lock()
        .ok()
        .and_then(|backoff| backoff.get(session_id).map(|(_, until)| *until))
        .is_some_and(|until| Instant::now() < until)
}

/// Note a transient failure of `session_id`'s update: the next retry waits
/// [`APPEND_RETRY_FIRST`], doubling to [`APPEND_RETRY_MAX`]. The delay.
fn back_off_append(service: &SessionIndexService, session_id: &str) -> Duration {
    let Ok(mut backoff) = service.append_backoff.lock() else {
        return APPEND_RETRY_FIRST;
    };
    let attempt = backoff.get(session_id).map_or(0, |(attempt, _)| *attempt);
    let delay = APPEND_RETRY_FIRST.saturating_mul(1u32 << attempt.min(16)).min(APPEND_RETRY_MAX);
    backoff.insert(
        session_id.to_string(),
        (attempt + 1, Instant::now() + delay),
    );
    delay
}

/// Whether `session_id`'s large entry has an update queued for later
/// ([`update_deferred`]): current within the window, so a catch-up skips it.
fn update_pending(service: &SessionIndexService, session_id: &str) -> bool {
    let Ok(queue) = service.append_queue.lock() else {
        return false;
    };
    queue.get(session_id).is_some_and(|queued| {
        !queued.frames.is_empty()
            && service.large_entries.lock().is_ok_and(|large| large.contains_key(session_id))
    })
}

/// Note whether `session_id`'s entry is large now that it was written: its
/// stored payload size, read from the store.
async fn note_entry_size(
    state: &AppState,
    store: &IndexStore,
    org_id: &str,
    session_id: &str,
) -> Option<u64> {
    // history.sqlite's store asks its own pool: no connection of the main
    // pool, which production found exhausted (10/10) during long rebuilds.
    let bytes = store
        .session_index_entry_bytes(&state.db, org_id, session_id)
        .await
        .ok()
        .flatten();
    let (threshold, _, _) = coalescing();
    if let Ok(mut large) = state.session_index.large_entries.lock() {
        if bytes.is_some_and(|bytes| bytes >= threshold) {
            large.insert(session_id.to_string(), Instant::now());
        } else {
            large.remove(session_id);
        }
    }
    bytes
}

/// Tests only: set the live-append queue's bound.
#[doc(hidden)]
pub fn set_append_queue_max_bytes_for_tests(bytes: usize) {
    APPEND_QUEUE_MAX.store(bytes, std::sync::atomic::Ordering::Relaxed);
}

impl Default for SessionIndexService {
    fn default() -> Self {
        Self {
            store: tokio::sync::Mutex::default(),
            opening: std::sync::atomic::AtomicBool::new(false),
            open_failure: Mutex::default(),
            open_failed_at: Mutex::default(),
            background: Mutex::default(),
            rebuilds: tokio::sync::Semaphore::new(MAX_CONCURRENT_REBUILDS),
            index_work: IndexWork::default(),
            rebuild_pending: Mutex::default(),
            rebuilding: Mutex::default(),
            append_queue: Mutex::default(),
            append_queue_bytes: std::sync::atomic::AtomicUsize::new(0),
            queue_overflowed: Mutex::default(),
            entry_updates: tokio::sync::Semaphore::new(ENTRY_UPDATES_AT_ONCE),
            entry_update_work: IndexWork::default(),
            large_entries: Mutex::default(),
            append_backoff: Mutex::default(),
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

    /// The most rebuilds and segment-upgrade steps that ever ran at once on
    /// this server (0.6.18 HF-history-wal): 1 while they take turns.
    pub fn index_work_peak(&self) -> usize {
        self.index_work.peak.load(std::sync::atomic::Ordering::SeqCst)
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
        /// Per session: whole rebuilds that took the rebuild turn, and the
        /// finalize rebuilds skipped for a current entry (HF-finalize-current).
        pub(super) whole_rebuilds: HashMap<String, usize>,
        pub(super) rebuilds_skipped_current: HashMap<String, usize>,
        /// Per session: the debounced index appends made, and the frames
        /// they carried ([`super::queue_appended_frames`]).
        pub(super) index_appends: HashMap<String, (usize, usize)>,
        /// Holds every rebuild after its snapshot, until the test adds a
        /// permit; each held rebuild reports its session id first.
        pub(super) snapshot_hold: Option<(
            tokio::sync::mpsc::UnboundedSender<String>,
            std::sync::Arc<tokio::sync::Semaphore>,
        )>,
        /// Per session: the rebuilds whose entry a re-import made stale.
        pub(super) rebuild_discarded: HashMap<String, usize>,
        /// Per session: the entries created from queued frames.
        pub(super) created_from_frames: HashMap<String, usize>,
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

    /// How many whole rebuilds of `session_id` took the rebuild turn
    /// ([`index_session_full`]).
    pub fn whole_rebuilds(&self, session_id: &str) -> usize {
        self.hooks
            .lock()
            .ok()
            .and_then(|hooks| hooks.whole_rebuilds.get(session_id).copied())
            .unwrap_or(0)
    }

    /// How many finalize rebuilds of `session_id` found its entry current and
    /// refreshed its metadata instead (0.6.18 HF-finalize-current).
    pub fn rebuilds_skipped_current(&self, session_id: &str) -> usize {
        self.hooks
            .lock()
            .ok()
            .and_then(|hooks| hooks.rebuilds_skipped_current.get(session_id).copied())
            .unwrap_or(0)
    }

    fn count_whole_rebuild(&self, session_id: &str) {
        if let Ok(mut hooks) = self.hooks.lock() {
            *hooks.whole_rebuilds.entry(session_id.to_string()).or_default() += 1;
        }
    }

    fn count_rebuild_skipped_current(&self, session_id: &str) {
        if let Ok(mut hooks) = self.hooks.lock() {
            *hooks.rebuilds_skipped_current.entry(session_id.to_string()).or_default() += 1;
        }
    }

    /// How many debounced index appends `session_id` got, and how many
    /// frames they carried in all ([`queue_appended_frames`]).
    pub fn index_appends(&self, session_id: &str) -> (usize, usize) {
        self.hooks
            .lock()
            .ok()
            .and_then(|hooks| hooks.index_appends.get(session_id).copied())
            .unwrap_or((0, 0))
    }

    /// Whether `session_id` has frames queued or a flusher running.
    pub fn append_queued(&self, session_id: &str) -> bool {
        self.append_queue.lock().is_ok_and(|queue| queue.contains_key(session_id))
    }

    fn count_index_append(&self, session_id: &str, frames: usize) {
        if let Ok(mut hooks) = self.hooks.lock() {
            let entry = hooks.index_appends.entry(session_id.to_string()).or_default();
            entry.0 += 1;
            entry.1 += frames;
        }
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

    /// Hold every rebuild after it took its snapshot and released the
    /// session's events lock ([`super::index_session_full`]): each reports
    /// its session id on the returned channel, then waits for a permit of the
    /// returned semaphore.
    pub fn hold_rebuilds_after_snapshot(
        &self,
    ) -> (
        tokio::sync::mpsc::UnboundedReceiver<String>,
        Arc<tokio::sync::Semaphore>,
    ) {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let permits = Arc::new(tokio::sync::Semaphore::new(0));
        if let Ok(mut hooks) = self.hooks.lock() {
            hooks.snapshot_hold = Some((sender, Arc::clone(&permits)));
        }
        (receiver, permits)
    }

    /// How many rebuilds of `session_id` removed the entry they wrote, which a
    /// re-import made stale.
    pub fn rebuilds_discarded(&self, session_id: &str) -> usize {
        self.hooks
            .lock()
            .ok()
            .and_then(|hooks| hooks.rebuild_discarded.get(session_id).copied())
            .unwrap_or(0)
    }

    /// How many entries of `session_id` were created from its queued frames,
    /// with no rebuild.
    pub fn entries_created_from_frames(&self, session_id: &str) -> usize {
        self.hooks
            .lock()
            .ok()
            .and_then(|hooks| hooks.created_from_frames.get(session_id).copied())
            .unwrap_or(0)
    }

    async fn hold_after_snapshot(&self, session_id: &str) {
        let hold = self.hooks.lock().ok().and_then(|hooks| hooks.snapshot_hold.clone());
        if let Some((sender, permits)) = hold {
            let _ = sender.send(session_id.to_string());
            if let Ok(permit) = permits.acquire().await {
                permit.forget();
            }
        }
    }

    fn count_rebuild_discarded(&self, session_id: &str) {
        if let Ok(mut hooks) = self.hooks.lock() {
            *hooks.rebuild_discarded.entry(session_id.to_string()).or_default() += 1;
        }
    }

    fn count_created_from_frames(&self, session_id: &str) {
        if let Ok(mut hooks) = self.hooks.lock() {
            *hooks.created_from_frames.entry(session_id.to_string()).or_default() += 1;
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
    /// The store is still opening, which on the first start after an upgrade
    /// includes the SDS3 migration of the legacy history (`503`). Callers
    /// defer their indexing: an entry that is missing or stale is indexed by
    /// the next catch-up once the store is ready.
    #[error("{0}")]
    NotReady(String),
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
            SessionIndexError::NotReady(reason) => Self::ServiceUnavailable(reason),
            other => Self::Internal(format!("session index: {other}")),
        }
    }
}

type IndexResult<T> = Result<T, SessionIndexError>;

/// The session index of a server, behind the seam both chat-session stores
/// implement (`ah_local_db::history::SessionIndexStore`; SDS3 cutover).
pub type IndexStore = Arc<dyn SessionIndexStore>;

/// How long a caller waits for an open that is already running before it
/// answers "not ready". It absorbs the open of a normal start (key
/// derivation and schema), not a migration: no request waits for that.
///
/// Measured in a release build on gpu-server-002 (2026-11-26): restarting
/// over a host-size store (2.4 GB, 2,451 sessions) opens the chat store and
/// `history.sqlite` in 21-34 ms, but the first open of a fresh store, which
/// creates the segment and FTS5 tables, takes 0.2-0.45 s, and longer in a
/// debug build or on a loaded host. A bound of 2 s covers that first start
/// and still answers "not ready" well before a client times out; a store
/// that is migrating, or rebuilding its segment tables for other index
/// features (minutes on a large store), stays "not ready" for its whole run.
/// An upgrade from the previous segment format does not: the store serves at
/// once and rebuilds in the background ([`start_segment_upgrade`]).
const OPEN_GRACE: Duration = Duration::from_secs(2);

/// An open that failed, as kept for the callers that follow it.
#[derive(Debug, Clone)]
struct OpenFailure {
    at: Instant,
    /// No master key (`503 history-unavailable`), as against any other error.
    unavailable: bool,
    message: String,
}

/// The index store of `state`.
///
/// The store is opened once, by a background task ([`start_background_open`]),
/// because opening `history.sqlite` can run the SDS3 migration of the legacy
/// history, which takes hours on a large database. This never waits for that:
/// it returns the opened store, or [`SessionIndexError::NotReady`] while the
/// open runs. The slot's lock is never held across the open, so no finalize,
/// search or catch-up queues behind it.
///
/// # Errors
///
/// [`SessionIndexError::Unavailable`] without a master key;
/// [`SessionIndexError::NotReady`] while the store is opening.
pub async fn index_store(state: &AppState) -> IndexResult<IndexStore> {
    if let Some(store) = opened_store(state).await {
        return Ok(store);
    }
    // On PostgreSQL the entries live on the history content store's
    // `conversations` (FSA12, `ah_local_db::history::PgSessionIndex`), which
    // seals nothing, so no master key is needed there and there is no
    // migration to wait for. On a SQLite file they live in `history.sqlite`
    // (SDS3 cutover step 3).
    if state.db.backend() == DatabaseBackend::Postgres {
        let store: IndexStore = Arc::new(ah_local_db::history::PgSessionIndex::with_features(
            state.config.history_index_features.unwrap_or_default(),
        ));
        *state.session_index.store.lock().await = Some(Arc::clone(&store));
        return Ok(store);
    }
    if let Some(failure) = recent_open_failure(state) {
        return Err(failure.into_error());
    }
    start_background_open(state);
    // A start's open is quick; give it a moment rather than answer "not
    // ready" to the first request, but never wait for a migration.
    let deadline = Instant::now() + OPEN_GRACE;
    while Instant::now() < deadline {
        if let Some(store) = opened_store(state).await {
            return Ok(store);
        }
        if let Some(failure) = recent_open_failure(state) {
            return Err(failure.into_error());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    Err(SessionIndexError::NotReady(
        "the session index is still opening (the history migration may be running); try again \
         shortly"
            .to_string(),
    ))
}

/// [`index_store`], waiting up to `wait` for the store to be ready: for
/// tests, and for a command that has nothing to do but wait for it.
///
/// # Errors
///
/// As [`index_store`], when the store is still not ready after `wait`.
#[doc(hidden)]
pub async fn index_store_when_ready(state: &AppState, wait: Duration) -> IndexResult<IndexStore> {
    let deadline = Instant::now() + wait;
    loop {
        match index_store(state).await {
            Err(SessionIndexError::NotReady(_)) if Instant::now() < deadline => {}
            other => return other,
        }
    }
}

impl OpenFailure {
    /// A missing key is asked for again after [`OPEN_RETRY_AFTER`] (it asks
    /// the key store); any other failure soon, since it may be transient.
    fn retry_after(&self) -> Duration {
        if self.unavailable {
            OPEN_RETRY_AFTER
        } else {
            OPEN_OTHER_RETRY_AFTER
        }
    }

    fn into_error(self) -> SessionIndexError {
        if self.unavailable {
            SessionIndexError::Unavailable(self.message)
        } else {
            SessionIndexError::Other(anyhow::anyhow!(self.message))
        }
    }
}

/// Whether the store is not open and a request must not open it itself: it is
/// being opened right now (the first open after an upgrade, which can include
/// the SDS3 migration), or its open failed moments ago and is backing off. A
/// request that opened `history.sqlite` itself in the second case would re-run
/// a failing multi-hour migration inside the request. Unlike [`index_store`]
/// this starts nothing and asks nothing of the key store.
pub(crate) async fn is_opening(state: &AppState) -> bool {
    (state.session_index.opening.load(std::sync::atomic::Ordering::SeqCst)
        || recent_open_failure(state).is_some())
        && opened_store(state).await.is_none()
}

async fn opened_store(state: &AppState) -> Option<IndexStore> {
    state.session_index.store.lock().await.as_ref().map(Arc::clone)
}

fn recent_open_failure(state: &AppState) -> Option<OpenFailure> {
    state
        .session_index
        .open_failure
        .lock()
        .ok()
        .and_then(|failure| failure.clone())
        .filter(|failure| failure.at.elapsed() < failure.retry_after())
}

/// Open the index store in a background task, once. Idempotent: a second call
/// while the open runs does nothing, and after a failure it tries again only
/// when [`OPEN_RETRY_AFTER`] has passed (callers go through [`index_store`]).
///
/// The server calls this at startup, so the migration of the legacy history
/// starts when the server does and no request has to be the one that pays
/// for it.
pub fn start_background_open(state: &AppState) {
    // PostgreSQL has no history file to open or migrate; `index_store` makes
    // its index on first use.
    if state.db.backend() == DatabaseBackend::Postgres {
        return;
    }
    if state.session_index.opening.swap(true, std::sync::atomic::Ordering::SeqCst) {
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        // Clear the flag however the task ends, a panic included: otherwise
        // every later caller would be told "not ready" for the life of the
        // process.
        let _opening = OpeningGuard(Arc::clone(&state.session_index));
        let started = Instant::now();
        // An open can run for minutes (a migration, a WAL recovery, a
        // rebuild), and every caller meanwhile hears "not ready" at debug
        // only: the start and the end are logged (0.6.18 HF-rebuild-nometa).
        info!("session index: opening the store");
        match open_index_store(&state).await {
            Ok(store) => {
                *state.session_index.store.lock().await = Some(store);
                if let Ok(mut failure) = state.session_index.open_failure.lock() {
                    *failure = None;
                }
                info!(
                    elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    "session index: store ready"
                );
            }
            Err(error) => {
                let (unavailable, message) = match &error {
                    ChatHistoryError::KeyUnavailable(reason) => (true, reason.clone()),
                    other => (false, other.to_string()),
                };
                if unavailable {
                    if let Ok(mut failed) = state.session_index.open_failed_at.lock() {
                        *failed = Some(Instant::now());
                    }
                } else {
                    warn!(
                        error = %message,
                        elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                        "session index: the store failed to open"
                    );
                }
                if let Ok(mut failure) = state.session_index.open_failure.lock() {
                    *failure = Some(OpenFailure {
                        at: Instant::now(),
                        unavailable,
                        message,
                    });
                }
            }
        }
    });
}

/// Clears [`SessionIndexService::opening`] when the open task ends.
struct OpeningGuard(Arc<SessionIndexService>);

impl Drop for OpeningGuard {
    fn drop(&mut self) {
        self.0.opening.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Open the store (and, on the first open after an upgrade, migrate the
/// legacy history into `history.sqlite`).
async fn open_index_store(state: &AppState) -> Result<IndexStore, ChatHistoryError> {
    let store = EncryptedChatHistoryStore::open_for_session_index(
        state.db.pool().clone(),
        state.chat_history_keys.clone(),
    )
    .await?;
    // On a SQLite file the entries live in `history.sqlite` (SDS3 cutover
    // step 3); on PostgreSQL in its `chat_sessions`, as before.
    let backend =
        ah_local_db::history::open_history_backend_with(store, state.config.history_index_features)
            .await?;
    if let ah_local_db::history::HistoryBackend::Paged(store) = &backend {
        // `history.sqlite`'s WAL checkpointer (0.6.18 HF-history-wal): this
        // open runs once per process, and the process cache serves the rest.
        let _wal_checkpointer =
            store.spawn_wal_checkpointer(crate::dependencies::HUB_WAL_CHECKPOINT_INTERVAL);
        apply_pacing_from_env();
        start_segment_upgrade(state, store.clone());
    }
    Ok(backend.into_index_with(state.config.history_index_features))
}

/// Rebuild, in the background, the records of a `history.sqlite` that is
/// being upgraded from the previous segment format
/// (`specs/Encrypted-Chat-History-Database.md`, "A segment-format upgrade
/// keeps search available"). The store already serves: a search reads both
/// formats until the rebuild ends, so it never answers "still opening"
/// because of it. Nothing when there is no upgrade. A rebuild that fails or
/// stops (the process ends) resumes on the next open.
/// Count a failed session-index write to `history.sqlite` by `path` and
/// cause (`ah_hub_history_write_failures_total`, 0.6.18 HF-history-wal):
/// `busy` when the write lock stayed held past the busy timeout (SQLite's
/// "database is locked"), `other` otherwise. Before it, such failures were
/// warn lines outside the journal: production's index took no writes for a
/// day behind a never-committing upgrade transaction, and nothing counted it.
fn count_history_write_failure(path: &'static str, error: &dyn std::fmt::Display) {
    let text = error.to_string().to_ascii_lowercase();
    let cause = if is_pool_timeout(&text) {
        "pool"
    } else if text.contains("database is locked") || text.contains("busy") {
        "busy"
    } else {
        "other"
    };
    ah_hub_metrics::hub().history_write_failures_total.with(&[path, cause]).inc();
    if cause == "pool" {
        // `append`: a live append's entry update, by its flusher (the
        // append's request itself only queues).
        ah_hub_metrics::hub().history_pool_timeouts_total.with(&[path]).inc();
    }
}

/// Whether an error's lower-cased text is sqlx's pool acquire timeout.
fn is_pool_timeout(text: &str) -> bool {
    text.contains("pool timed out")
}

/// Count `error` in `ah_hub_history_pool_timeouts_total` under `caller` when
/// it is a pool acquire timeout (0.6.18 HF-pool-timeouts): which callers find
/// history.sqlite's 4-connection pool exhausted. A search counts its own.
pub fn count_history_pool_timeout(caller: &'static str, error: &dyn std::fmt::Display) {
    if is_pool_timeout(&error.to_string().to_ascii_lowercase()) {
        ah_hub_metrics::hub().history_pool_timeouts_total.with(&[caller]).inc();
    }
}

fn start_segment_upgrade(state: &AppState, store: ah_local_db::history::Fts5HistoryStore) {
    let service = Arc::clone(&state.session_index);
    tokio::spawn(async move { run_segment_upgrade(&service, &store).await });
}

/// An interrupted rebuild of the segment tables, finished in the background
/// after the store opened (0.6.18 HF-reindex): a bounded transaction at a
/// time, each under the rebuild turn, records too large for one transaction
/// deferred. On production the open resumed it inline, and its batch (64
/// whole records, a giant among them) never committed before the hub
/// restarted: no history open returned, and nothing was indexed.
async fn run_segment_reindex(
    service: &SessionIndexService,
    store: &ah_local_db::history::Fts5HistoryStore,
) {
    match store.reindex_pending().await {
        Ok(true) => {}
        Ok(false) => return,
        Err(error) => {
            warn!(error = %error, "session index: could not read the rebuild state");
            return;
        }
    }
    if RESTART_NEWEST.load(std::sync::atomic::Ordering::Relaxed) {
        match store.restart_reindex_newest_first().await {
            Ok(Some((old_cursor, done))) => info!(
                old_cursor = %old_cursor,
                done,
                "session index: the rebuild of the index restarts newest first (restart=newest)"
            ),
            Ok(None) => {}
            Err(error) => warn!(
                error = %error,
                "session index: could not restart the rebuild newest first; it goes on as it was"
            ),
        }
    }
    let started = Instant::now();
    info!("session index: finishing the interrupted rebuild of the index");
    let gauge = &ah_hub_metrics::hub().history_segment_reindex_records;
    let left_at_start = store.reindex_records_left().await.unwrap_or(0);
    gauge.with(&["left"]).set(left_at_start as f64);
    gauge.with(&["done"]).set(0.0);
    gauge.with(&["deferred"]).set(0.0);
    let bytes = &ah_hub_metrics::hub().history_segment_reindex_bytes;
    bytes.with(&["deferred"]).set(0.0);
    let mut before = ah_local_db::history::SegmentIndexReport::default();
    let progress = move |total: &ah_local_db::history::SegmentIndexReport| {
        gauge.with(&["done"]).set(total.records as f64);
        gauge.with(&["deferred"]).set(total.deferred as f64);
        bytes.with(&["deferred"]).set(total.deferred_bytes as f64);
        let left = left_at_start.saturating_sub(total.records + total.deferred);
        gauge.with(&["left"]).set(left as f64);
        // Each batch at INFO (0.6.18 HF-reindex-log): the totals carry across
        // retries, so a batch is the change since the last call.
        info!(
            records = total.records.saturating_sub(before.records),
            deferred = total.deferred.saturating_sub(before.deferred),
            bytes = total.bytes.saturating_sub(before.bytes),
            elapsed_ms = total.work_ms.saturating_sub(before.work_ms),
            done = total.records,
            left,
            "session index: a rebuild batch of the index committed"
        );
        before = *total;
    };
    let turn = move || async move { (service.rebuild_turn().await, service.index_work.enter()) };
    // A transient failure (a pool timeout, busy, locked) is retried with a
    // capped backoff instead of ending the reindex for the process's life
    // (0.6.18 HF-reindex-retry): INFO per retry, WARN past the tenth.
    let on_retry = |attempt: u32, delay: Duration, error: &ah_local_db::ChatHistoryError| {
        count_history_write_failure("reindex", error);
        let delay_s = delay.as_secs();
        if attempt > REINDEX_RETRIES_BEFORE_WARN {
            warn!(attempt, delay_s, error = %error, "session index: the rebuild of the index failed again; retrying");
        } else {
            info!(attempt, delay_s, error = %error, "session index: the rebuild of the index failed for now; retrying");
        }
    };
    match store
        .finish_reindex_retrying(
            turn,
            progress,
            ah_local_db::history::DEFAULT_REINDEX_RETRY,
            on_retry,
        )
        .await
    {
        Ok(done) => {
            gauge.with(&["left"]).set(0.0);
            info!(
                records = done.records,
                deferred = done.deferred,
                deferred_bytes = done.deferred_bytes,
                segments = done.segments,
                elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                "session index: the interrupted rebuild of the index finished"
            );
        }
        Err(error) => {
            count_history_write_failure("reindex", &error);
            warn!(
                error = %error,
                "session index: the interrupted rebuild stopped; the next open resumes it"
            );
        }
    }
}

/// The segment format upgrade, run to its end: each step takes the rebuild
/// turn (0.6.18 HF-history-wal, hub-perf-lead's option A), so it alternates
/// with the session index's rebuilds (a catch-up, a finalize) instead of
/// running beside them. Production's upgrade had run unpaced beside every
/// rebuild: with the catch-up stopgap's backlog the two would take about two
/// cores of the hub's three-core quota.
async fn run_segment_upgrade(
    service: &SessionIndexService,
    store: &ah_local_db::history::Fts5HistoryStore,
) {
    run_segment_reindex(service, store).await;
    match store.segment_upgrade_pending().await {
        Ok(true) => {}
        Ok(false) => return,
        Err(error) => {
            warn!(error = %error, "session index: could not read the segment upgrade state");
            return;
        }
    }
    let started = Instant::now();
    info!("session index: rebuilding the records of the previous segment format");
    // 0.6.18 HF-history-wal: done / deferred / left, from one count at the
    // start (the upgrade's partial index) and each step's totals.
    let gauge = &ah_hub_metrics::hub().history_segment_upgrade_records;
    let left_at_start = store.segment_upgrade_records_left().await.unwrap_or(0);
    gauge.with(&["left"]).set(left_at_start as f64);
    gauge.with(&["done"]).set(0.0);
    gauge.with(&["deferred"]).set(0.0);
    let progress = |total: &ah_local_db::history::SegmentUpgradeStep| {
        gauge.with(&["done"]).set(total.records as f64);
        gauge.with(&["deferred"]).set(total.deferred as f64);
        let left = left_at_start.saturating_sub(total.records + total.deferred);
        gauge.with(&["left"]).set(left as f64);
    };
    let turn = move || async move { (service.rebuild_turn().await, service.index_work.enter()) };
    match store.finish_segment_upgrade_in_turns(turn, progress).await {
        Ok(done) => info!(
            records = done.records,
            segments = done.segments,
            elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "session index: segment format upgrade finished"
        ),
        Err(error) => {
            count_history_write_failure("upgrade", &error);
            warn!(
                error = %error,
                "session index: the segment format upgrade stopped; the next open resumes it"
            );
        }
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
        // Deferred, not lost: a session whose entry is missing or stale is
        // indexed by the next catch-up once the store is ready.
        Err(SessionIndexError::NotReady(_)) => {
            debug!("session index: not ready; the upload is indexed by a later catch-up");
            None
        }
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
    /// The recording generation an imported upload wrote it under; `None`
    /// for a live session's (0.6.18 HF-import-append: a re-import restarts
    /// the event numbers, so an older generation's event never reaches the
    /// entry).
    pub generation: Option<u64>,
}

/// What a recording says, rendered for the index.
///
/// It holds at most what the entry keeps (0.6.18 HF-rebuild-bound): past
/// the entry's text bound ([`SESSION_INDEX_MAX_TEXT_BYTES`]) one item with no
/// text carries the newest event (all the store reads of such events), and
/// it stops collecting URLs at the entry's [`SESSION_INDEX_MAX_URLS`]. It kept
/// an item per event and every URL before, about 110 bytes per event of a
/// giant recording, until the entry was written.
#[derive(Debug, Default)]
pub struct IndexAccumulator {
    metadata: SessionIndexMetadata,
    entries: Vec<SessionIndexEntry>,
    urls: Vec<String>,
    url_set: HashSet<String>,
    text_bytes: usize,
    first_user_message: Option<String>,
    /// Events with text past the text bound (the last entry carries the
    /// newest of them).
    events_past_bound: u64,
    /// Tests only: keep an item per event past the bound and every URL, as
    /// before HF-rebuild-bound (the golden test's reference).
    #[cfg(test)]
    unbounded_for_tests: bool,
    /// Tests only: typed event parses made.
    #[cfg(test)]
    typed_parses: u64,
}

impl IndexAccumulator {
    /// Render one frame.
    pub fn push_frame(&mut self, frame: &IndexedFrame) {
        self.push_payload(frame.event_idx, frame.ts_ns, &frame.payload);
    }

    /// [`Self::push_frame`] with the payload borrowed: a rebuild reads each
    /// frame from the recording without copying it (0.6.18 HF-rebuild-parse).
    pub fn push_payload(&mut self, event_idx: u32, ts_ns: u64, payload: &[u8]) {
        self.push_payload_with(event_idx, ts_ns, payload, may_hold_url_or_import(payload));
    }

    /// Whether the entry holds its text bound's worth: past it a frame's
    /// event index is all its text item takes.
    fn past_text_bound(&self) -> bool {
        let past = self.text_bytes > SESSION_INDEX_MAX_TEXT_BYTES;
        #[cfg(test)]
        let past = past && !self.unbounded_for_tests;
        past
    }

    /// Whether a frame needs no typed parse: past the text bound, with the
    /// bound's item and the title's user message already taken.
    fn skips_typed_parse(&self) -> bool {
        self.past_text_bound() && self.events_past_bound > 0 && self.first_user_message.is_some()
    }

    /// An event past the text bound: one text-less item carries the newest
    /// such event (the store reads only its index).
    fn note_past_bound(&mut self, event_idx: u32, kind: IndexedTurnKind) {
        self.events_past_bound += 1;
        if self.events_past_bound > 1 {
            if let Some(last) = self.entries.last_mut() {
                last.event_idx = Some(last.event_idx.map_or(event_idx, |idx| idx.max(event_idx)));
                return;
            }
        }
        self.entries.push(SessionIndexEntry {
            event_idx: Some(event_idx),
            kind,
            text: String::new(),
            created_at: None,
        });
    }

    /// [`Self::push_frame`], parsing the frame untyped for its URLs and
    /// import extension only when `untyped` says so.
    #[cfg(test)]
    fn push_frame_with(&mut self, frame: &IndexedFrame, untyped: bool) {
        self.push_payload_with(frame.event_idx, frame.ts_ns, &frame.payload, untyped);
    }

    /// [`Self::push_payload`], parsing the frame untyped for its URLs and
    /// import extension only when `untyped` says so.
    fn push_payload_with(&mut self, event_idx: u32, ts_ns: u64, payload: &[u8], untyped: bool) {
        let created_at = timestamp(ts_ns);
        if let Some(at) = &created_at {
            self.metadata.merge_from(&SessionIndexMetadata {
                created_at: at.clone(),
                updated_at: at.clone(),
                ..SessionIndexMetadata::default()
            });
        }
        // The untyped parse serves only the URLs and the import extension
        // (0.6.18 HF-index-parse): a payload that cannot hold either skips it.
        let raw: Option<Value> = if untyped {
            serde_json::from_slice(payload).ok()
        } else {
            None
        };
        if let Some(raw) = &raw {
            let mut strings = Vec::new();
            collect_strings(raw, &mut strings);
            for text in strings {
                for url in extract_urls(text) {
                    if !self.keeps_another_url() {
                        break;
                    }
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
                        self.push(event_idx, IndexedTurnKind::Log, message, created_at);
                        return;
                    }
                    _ => {}
                }
            }
        }
        // Past the entry's text bound a frame's event index is all its text
        // item takes: no typed parse (0.6.18 HF-rebuild-parse). Its URLs were
        // taken above. The first event past the bound is still parsed (its
        // kind is the item's), and so is every event while the title has no
        // user message yet.
        if self.skips_typed_parse() {
            self.note_past_bound(event_idx, IndexedTurnKind::Log);
            return;
        }
        #[cfg(test)]
        {
            self.typed_parses += 1;
        }
        let Ok(event) = serde_json::from_slice::<SessionEvent>(payload) else {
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
            self.push(event_idx, kind, text, created_at);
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
        // Past the bound the store reads only an event's index (the newest
        // event the entry holds), so one item carries the newest.
        if self.past_text_bound() {
            self.note_past_bound(event_idx, kind);
            return;
        }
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

    /// Whether the entry would keep one more URL.
    fn keeps_another_url(&self) -> bool {
        #[cfg(test)]
        if self.unbounded_for_tests {
            return true;
        }
        self.urls.len() < SESSION_INDEX_MAX_URLS
    }

    /// Bytes of turn text held.
    pub fn text_bytes(&self) -> usize {
        self.text_bytes
    }

    /// Events with text past the entry's text bound.
    pub fn events_past_bound(&self) -> u64 {
        self.events_past_bound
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

/// Whether the JSON `payload` may hold a URL or the import extension
/// ([`IMPORT_EXTENSION_FIELD`]), which [`IndexAccumulator::push_frame`] reads
/// from its untyped parse (0.6.18 HF-index-parse). A URL is found only by its
/// `http://` / `https://` prefix (`extract_urls`), which JSON spells either
/// literally, with `\/` for `/`, or with `\u` escapes; the extension's key is
/// literal or `\u`-escaped too. So a payload with neither `http` nor
/// `ah_import` nor a `\u` escape holds neither, and its untyped parse would
/// find nothing. On production (2026-12-03) the two parses of every appended
/// frame were ~24% of the hub's CPU.
fn may_hold_url_or_import(payload: &[u8]) -> bool {
    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|window| window == needle)
    }
    contains(payload, b"http")
        || contains(payload, IMPORT_EXTENSION_FIELD.as_bytes())
        || contains(payload, b"\\u")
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

/// Read every `AgentEvent` record of a recording into `acc`, of its first
/// `limit` bytes when given (a length recorded at a block boundary: the
/// rebuild's snapshot, [`index_session_full`]). A recording whose last block
/// is cut short (a writer of another process mid-block) keeps what was read.
fn read_recording(
    path: &Path,
    limit: Option<u64>,
    acc: &mut IndexAccumulator,
) -> anyhow::Result<u32> {
    use std::io::Read as _;
    let mut last_event_idx = 0u32;
    if !path.exists() {
        return Ok(0);
    }
    let file = std::io::BufReader::new(std::fs::File::open(path)?);
    let source: Box<dyn std::io::Read> = match limit {
        Some(limit) => Box::new(file.take(limit)),
        None => Box::new(file),
    };
    let mut reader = AhrReader::from_reader(source);
    let visited = reader.visit_agent_event_records(|ts_ns, event_idx, _tag, payload| {
        last_event_idx = last_event_idx.max(event_idx);
        acc.push_payload(event_idx, ts_ns, payload);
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
/// The rebuild first waits for the server's rebuild turn, holding nothing.
/// It then takes the session's events lock only to flush the session's writer
/// and note what it will index: the recording's length, its acknowledged
/// sequence and its recording generation. Reading, rendering, sealing and
/// writing the entry run without the lock, so the session's appends go on
/// meanwhile (HHP-M5: in a daemon's upload shape, holding the lock for the
/// whole rebuild stalled a fresh session's appends for seconds). Their frames
/// reach the entry through the live-append queue once the rebuild has written
/// it ([`queue_appended_frames`], which keeps them while the rebuild runs).
/// A re-import while the lock is not held advances the generation; the
/// rebuild then removes the entry it wrote, which describes a recording the
/// session no longer has (Fleet-Session-Archive.md §4 "How a rebuild
/// writes").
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
    cause: RebuildCause,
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
    let _work = state.session_index.index_work.enter();
    let turn_taken = Instant::now();
    ah_hub_metrics::hub().session_index_rebuilds_total.with(&[cause.as_str()]).inc();
    #[cfg(feature = "test-support")]
    state.session_index.count_whole_rebuild(session_id);
    #[cfg(test)]
    if let Ok(mut seen) = REBUILD_CAUSES.lock() {
        seen.push((session_id.to_string(), cause));
    }
    let memory_before = crate::allocator::memory_mib();
    let sampler = RebuildPeakSampler::start(REBUILD_PEAK_SAMPLE_INTERVAL);
    let row = row_metadata(state, org_id, session_id, has_session_row).await?;
    let events_path =
        state.config.recordings_dir.as_ref().map(|dir| events_ahr_path(dir, session_id));
    let has_recording = events_path.as_ref().is_some_and(|path| path.exists());
    // What the rebuild indexes, noted under the session's events lock: no
    // write of it is in progress, so flushing a cached writer's last block
    // leaves the file at a block boundary, and the length read then is where
    // the recording the entry describes ends. The lock is taken only for an
    // existing recording: taking it creates the session's recording directory.
    // From here until the entry is written, the session's live-append frames
    // wait in its queue: added to the entry this rebuild replaces, those
    // newer than the snapshot would be lost.
    let rebuilding = Rebuilding::enter(&state.session_index, session_id);
    let snapshot = match (state.ahr_event_writers.as_ref(), events_path.as_ref()) {
        (Some(registry), Some(path)) if has_recording => {
            let guard =
                registry.lock_session(session_id).await.map_err(SessionIndexError::Other)?;
            guard.flush();
            let length = std::fs::metadata(path).map(|meta| meta.len()).ok();
            let source_seq = acknowledged_seq(state, session_id).await?;
            let generation = recording_generation(state, org_id, session_id).await?;
            drop(guard);
            Some(Snapshot {
                length,
                source_seq,
                generation,
            })
        }
        _ => None,
    };
    #[cfg(feature = "test-support")]
    state.session_index.hold_after_snapshot(session_id).await;
    let source_seq = match snapshot.as_ref() {
        Some(snapshot) => snapshot.source_seq,
        None => acknowledged_seq(state, session_id).await?,
    };
    let mut acc = IndexAccumulator::default();
    sampler.enter(RebuildPhase::Read);
    if let Some(path) = events_path.clone().filter(|_| has_recording) {
        let limit = snapshot.as_ref().and_then(|snapshot| snapshot.length);
        acc = tokio::task::spawn_blocking(move || {
            let mut acc = IndexAccumulator::default();
            read_recording(&path, limit, &mut acc).map(|_| acc)
        })
        .await
        .map_err(|e| SessionIndexError::Other(anyhow::anyhow!("reading the recording: {e}")))??;
        if acc.events_past_bound() > 0 {
            warn!(
                target: "ah_rest_server::session_index",
                session_id,
                text_bytes = acc.text_bytes(),
                events_past_bound = acc.events_past_bound(),
                "session index: a rebuild's entry reached its text bound; later events keep only their URLs"
            );
        }
    } else if has_session_row {
        // A server without a recordings directory keeps a session's events
        // in its session store only; they are the session's recording there.
        let events = state.session_store.get_session_events(session_id).await?;
        for (position, event) in events.iter().enumerate() {
            acc.push_frame(&IndexedFrame {
                generation: None,
                event_idx: u32::try_from(position + 1).unwrap_or(u32::MAX),
                ts_ns: event.timestamp().saturating_mul(1_000_000),
                payload: serde_json::to_vec(event).unwrap_or_default(),
            });
        }
    }
    let text_bytes = acc.text_bytes();
    let events = acc.entries.len() as u64 + acc.events_past_bound().saturating_sub(1);
    sampler.enter(RebuildPhase::Write);
    let written = write_whole_entry(
        state,
        store,
        org_id,
        session_id,
        row,
        acc,
        source_seq,
        has_recording,
    )
    .await;
    let peak = sampler.finish();
    after_whole_rebuild(
        session_id,
        cause,
        turn_taken.elapsed(),
        text_bytes,
        events,
        memory_before,
        &peak,
    )
    .await;
    written?;
    note_entry_size(state, store, org_id, session_id).await;
    if let (Some(snapshot), Some(registry)) = (snapshot, state.ahr_event_writers.as_ref()) {
        // A re-import between the snapshot and the write truncated the
        // recording and advanced its generation; it also removed the entry,
        // under this lock, but possibly before the write above. So the entry
        // written may describe the old recording: remove it. A re-import after
        // this check removes the entry itself.
        let _guard = registry.lock_session(session_id).await.map_err(SessionIndexError::Other)?;
        if recording_generation(state, org_id, session_id).await? != snapshot.generation {
            let mut tx = state.db.begin_tenant_tx(org_id).await?;
            delete_entry(state, tx.as_mut(), org_id, session_id).await?;
            tx.commit().await.map_err(ah_local_db::Error::from)?;
            #[cfg(feature = "test-support")]
            state.session_index.count_rebuild_discarded(session_id);
            debug!(
                session_id,
                "session index: a re-import changed the recording during the rebuild; its entry is removed"
            );
            return Ok(());
        }
    }
    // The frames appended while the rebuild ran wait in the session's queue:
    // add them now, so the entry ends where the recording does. Those the
    // snapshot already holds are skipped by their event index.
    drop(rebuilding);
    Box::pin(flush_queued_appends(state, org_id, Some(session_id))).await;
    Ok(())
}

/// A rebuild that held the rebuild turn longer than this is logged at INFO
/// (0.6.18 HF-reindex-log): the turn is what every other rebuild and the
/// segment-format upgrade wait for.
pub const REBUILD_TURN_HELD_LOG: Duration = Duration::from_secs(60);

/// Why a whole-entry rebuild ran (0.6.18 HF-append-requeue): the `cause` of
/// the turn-held INFO and of `ah_hub_session_index_rebuilds_total`, so a
/// train of rebuilds reads as what started them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebuildCause {
    /// A finalize that just finalized the recording.
    Finalize,
    /// A live append that found no entry to add to.
    LiveMissing,
    /// The live-append queue dropped the session's frames.
    QueueCap,
    /// A search's catch-up of missing and stale entries.
    SearchCatchUp,
    /// A listing's catch-up of missing entries.
    ListingCatchUp,
    /// The background catch-up of a tenant's backlog.
    BackgroundCatchUp,
    /// An excerpt's refresh of its session's stale entry.
    Excerpt,
}

impl RebuildCause {
    /// The label value.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Finalize => "finalize",
            Self::LiveMissing => "live_missing",
            Self::QueueCap => "queue_cap",
            Self::SearchCatchUp => "search_catch_up",
            Self::ListingCatchUp => "listing_catch_up",
            Self::BackgroundCatchUp => "background_catch_up",
            Self::Excerpt => "excerpt",
        }
    }
}

/// A rebuild whose entry held at least this much text gives the memory it
/// freed back to the system (0.6.18 HF-rebuild-bound).
pub const REBUILD_TRIM_TEXT_BYTES: usize = 8 << 20;

/// What follows a whole-entry rebuild, written or not: the turn-held INFO,
/// and for a large entry, the freed memory given back on the blocking pool
/// (`malloc_trim` walks the heap; with two arenas the freed blocks of a large
/// transient otherwise stay resident until a later trim).
async fn after_whole_rebuild(
    session_id: &str,
    cause: RebuildCause,
    held: Duration,
    text_bytes: usize,
    events: u64,
    memory_before: (u64, u64),
    peak: &RebuildPeak,
) {
    let memory_after = crate::allocator::memory_mib();
    let trimmed = if text_bytes >= REBUILD_TRIM_TEXT_BYTES {
        let trim_ms = release_off_runtime((), true).await;
        #[cfg(test)]
        REBUILD_TRIMS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let memory = crate::allocator::memory_mib();
        info!(
            target: "ah_rest_server::session_index",
            session_id,
            trim_ms = trim_ms.unwrap_or(0),
            anon_before_trim_mib = memory_after.1,
            anon_after_trim_mib = memory.1,
            "session index: gave a rebuild's freed memory back"
        );
        Some(memory)
    } else {
        None
    };
    if held > REBUILD_TURN_HELD_LOG {
        // Memory before the rebuild, after it, and after its trim (0.6.18
        // HF-memory-evidence): what a rebuild added, and what it kept.
        info!(
            target: "ah_rest_server::session_index",
            session_id,
            cause = cause.as_str(),
            held_s = held.as_secs(),
            text_bytes,
            events,
            rss_before_mib = memory_before.0,
            anon_before_mib = memory_before.1,
            rss_after_mib = memory_after.0,
            anon_after_mib = memory_after.1,
            anon_after_trim_mib = trimmed.map_or(memory_after.1, |m| m.1),
            anon_peak_mib = peak.anon_peak_mib,
            peak_at_s = peak.peak_at.as_secs(),
            peak_phase = peak.peak_phase.as_str(),
            rss_peak_mib = peak.rss_peak_mib,
            sqlite_peak_mib = peak.sqlite_used_peak_mib,
            sqlite_highwater_mib = peak.sqlite_highwater_mib,
            samples = peak.samples,
            "session index: a rebuild held the rebuild turn for over a minute"
        );
    }
}

/// How often a rebuild's memory is sampled while it holds the rebuild turn
/// (0.6.18 HF-rebuild-parse).
pub const REBUILD_PEAK_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

/// The part of a whole-entry rebuild running (0.6.18 HF-rebuild-parse): what
/// a memory peak is attributed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebuildPhase {
    /// Before the recording is read: the session's row and snapshot.
    Start,
    /// Reading and rendering the recording.
    Read,
    /// Removing the old entry's segments, in batches.
    Remove,
    /// Preparing and writing the new entry.
    Write,
}

impl RebuildPhase {
    /// The log value.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Read => "read",
            Self::Remove => "remove",
            Self::Write => "write",
        }
    }

    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Read,
            2 => Self::Write,
            3 => Self::Remove,
            _ => Self::Start,
        }
    }

    fn as_u8(self) -> u8 {
        match self {
            Self::Start => 0,
            Self::Read => 1,
            Self::Write => 2,
            Self::Remove => 3,
        }
    }

    /// The phase now: the rebuild's own, refined by the batched replace's
    /// while it writes (the store removes the old segments, then writes).
    fn now(own: u8) -> Self {
        match Self::from_u8(own) {
            Self::Write
                if ah_local_db::batched_replace_phase()
                    == ah_local_db::BATCHED_REPLACE_REMOVING =>
            {
                Self::Remove
            }
            phase => phase,
        }
    }
}

/// Where a rebuild's memory peaked while it held the rebuild turn (0.6.18
/// HF-rebuild-parse), for the turn-held INFO: the process's anonymous and
/// resident memory, and SQLite's own allocations (in use, and its high-water
/// mark, reset when the turn is taken). Sampled on a thread of its own, so a
/// stalled runtime does not stall the samples. The resident peak is there
/// in case an allocator bypasses SQLite's counters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebuildPeak {
    /// The largest anonymous memory sampled, MiB.
    pub anon_peak_mib: u64,
    /// When it was sampled, from the start of sampling.
    pub peak_at: Duration,
    /// The phase it was sampled in.
    pub peak_phase: RebuildPhase,
    /// The largest resident memory sampled, MiB.
    pub rss_peak_mib: u64,
    /// The most SQLite memory in use at a sample, MiB.
    pub sqlite_used_peak_mib: u64,
    /// SQLite's high-water mark at the end, MiB: the most it had in use
    /// between samples too.
    pub sqlite_highwater_mib: u64,
    /// How many samples were taken.
    pub samples: u64,
}

impl RebuildPeak {
    fn empty() -> Self {
        Self {
            anon_peak_mib: 0,
            peak_at: Duration::ZERO,
            peak_phase: RebuildPhase::Start,
            rss_peak_mib: 0,
            sqlite_used_peak_mib: 0,
            sqlite_highwater_mib: 0,
            samples: 0,
        }
    }

    fn sample(&mut self, started: Instant, phase: RebuildPhase) {
        let (rss, anon) = crate::allocator::memory_mib();
        let (sqlite_used, _) = ah_local_db::sqlite_memory_bytes();
        self.samples += 1;
        if anon > self.anon_peak_mib || self.samples == 1 {
            self.anon_peak_mib = anon;
            self.peak_at = started.elapsed();
            self.peak_phase = phase;
        }
        self.rss_peak_mib = self.rss_peak_mib.max(rss);
        self.sqlite_used_peak_mib =
            self.sqlite_used_peak_mib.max(u64::try_from(sqlite_used).unwrap_or(0) >> 20);
    }
}

/// Samples a rebuild's memory every interval until [`Self::finish`]
/// (0.6.18 HF-rebuild-parse). Dropped unfinished, it stops its thread.
struct RebuildPeakSampler {
    phase: Arc<std::sync::atomic::AtomicU8>,
    stop: Option<std::sync::mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<RebuildPeak>>,
}

impl RebuildPeakSampler {
    fn start(interval: Duration) -> Self {
        ah_local_db::reset_sqlite_memory_highwater();
        let phase = Arc::new(std::sync::atomic::AtomicU8::new(
            RebuildPhase::Start.as_u8(),
        ));
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let sampled = Arc::clone(&phase);
        let thread = std::thread::Builder::new()
            .name("ah-rebuild-peak".into())
            .spawn(move || {
                let started = Instant::now();
                let mut peak = RebuildPeak::empty();
                loop {
                    let own = sampled.load(std::sync::atomic::Ordering::Relaxed);
                    peak.sample(started, RebuildPhase::now(own));
                    match stopped.recv_timeout(interval) {
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                        _ => break,
                    }
                }
                let own = sampled.load(std::sync::atomic::Ordering::Relaxed);
                peak.sample(started, RebuildPhase::now(own));
                let (_, highwater) = ah_local_db::sqlite_memory_bytes();
                peak.sqlite_highwater_mib = u64::try_from(highwater).unwrap_or(0) >> 20;
                peak
            })
            .ok();
        Self {
            phase,
            stop: Some(stop),
            thread,
        }
    }

    fn enter(&self, phase: RebuildPhase) {
        self.phase.store(phase.as_u8(), std::sync::atomic::Ordering::Relaxed);
    }

    /// Stop sampling and return the peak (empty if the thread could not be
    /// started). Joining waits for at most one sample.
    fn finish(mut self) -> RebuildPeak {
        drop(self.stop.take());
        self.thread
            .take()
            .and_then(|thread| thread.join().ok())
            .unwrap_or_else(RebuildPeak::empty)
    }
}

impl Drop for RebuildPeakSampler {
    fn drop(&mut self) {
        // An early return (an error before the write): the thread sees the
        // sender gone and ends; nobody waits for it.
        drop(self.stop.take());
    }
}

/// What follows a live-append update of an entry that was or now is large
/// (0.6.18 HF-memory-evidence): an INFO with its size, time and the memory
/// after. No trim: glibc's `malloc_trim` locks each arena while it walks it,
/// so with two arenas a long trim stalls every allocating thread, and a trim
/// per update multiplies that (observability-mgr, hff12); the rebuilds' trim
/// stays, with its time logged.
async fn after_large_entry_update(
    session_id: &str,
    was_large: bool,
    entry_bytes: Option<u64>,
    update_time: Duration,
    frames: usize,
) {
    let (threshold, _, _) = coalescing();
    let bytes = entry_bytes.unwrap_or(0);
    if !was_large && bytes < threshold {
        return;
    }
    let memory_after = crate::allocator::memory_mib();
    info!(
        target: "ah_rest_server::session_index",
        session_id,
        entry_bytes = bytes,
        frames,
        update_ms = u64::try_from(update_time.as_millis()).unwrap_or(u64::MAX),
        rss_after_mib = memory_after.0,
        anon_after_mib = memory_after.1,
        "session index: a large entry took a live-append update"
    );
}

/// Drop `value` and, with `trim`, give the freed memory back to the system,
/// on the blocking pool, never on a runtime worker (0.6.18
/// HF-release-off-runtime): freeing a whole entry's copies (tens of MB of
/// small blocks) and walking the heap to trim it stalled a worker on
/// production (hff12: 14.8 s late while RSS fell 7.82 -> 2.49 GB). The trim's
/// time in ms, when it ran.
async fn release_off_runtime<T: Send + 'static>(value: T, trim: bool) -> Option<u64> {
    let release = move || {
        drop(value);
        trim.then(|| {
            let started = Instant::now();
            crate::allocator::trim_freed_memory();
            u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
        })
    };
    tokio::task::spawn_blocking(release).await.ok().flatten()
}

/// Tests only: each rebuild that took the turn, with its cause.
#[cfg(test)]
static REBUILD_CAUSES: Mutex<Vec<(String, RebuildCause)>> = Mutex::new(Vec::new());

/// Tests only: each value the backlog gauges were set to, with the session
/// the background catch-up was at (the first of a batch it read; the one it
/// just indexed).
#[cfg(test)]
static BACKLOG_SEEN: Mutex<Vec<(String, usize, u64)>> = Mutex::new(Vec::new());

/// Tests only: the trims [`after_whole_rebuild`] ran.
#[cfg(test)]
static REBUILD_TRIMS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A session's place in [`SessionIndexService::rebuilding`], given up when
/// dropped (however the rebuild ends).
struct Rebuilding {
    service: Arc<SessionIndexService>,
    session_id: String,
}

impl Rebuilding {
    fn enter(service: &Arc<SessionIndexService>, session_id: &str) -> Self {
        if let Ok(mut rebuilding) = service.rebuilding.lock() {
            *rebuilding.entry(session_id.to_string()).or_default() += 1;
        }
        Self {
            service: Arc::clone(service),
            session_id: session_id.to_string(),
        }
    }
}

impl Drop for Rebuilding {
    fn drop(&mut self) {
        if let Ok(mut rebuilding) = self.service.rebuilding.lock() {
            if let Some(count) = rebuilding.get_mut(&self.session_id) {
                *count -= 1;
                if *count == 0 {
                    rebuilding.remove(&self.session_id);
                }
            }
        }
    }
}

/// Whether a rebuild is writing `session_id`'s entry now.
fn rebuilding(state: &AppState, session_id: &str) -> bool {
    state
        .session_index
        .rebuilding
        .lock()
        .is_ok_and(|rebuilding| rebuilding.contains_key(session_id))
}

/// What a rebuild indexes, noted under the session's events lock
/// ([`index_session_full`]).
struct Snapshot {
    /// The recording's length then, at a block boundary (`None`: unreadable;
    /// the rebuild reads what it finds).
    length: Option<u64>,
    /// Its acknowledged sequence, the entry's `source_seq`.
    source_seq: i64,
    /// Its recording generation, which a re-import advances.
    generation: Option<i64>,
}

/// The acknowledged sequence of `session_id`'s recording (0 with no row).
async fn acknowledged_seq(state: &AppState, session_id: &str) -> IndexResult<i64> {
    Ok(RecordingsIndexStore::new(state.db.pool())
        .get(session_id)
        .await?
        .map_or(0, |record| record.acknowledged_seq))
}

/// The recording generation of `session_id` (`None`: not under recording
/// generations, or a database that cannot open a tenant transaction).
async fn recording_generation(
    state: &AppState,
    org_id: &str,
    session_id: &str,
) -> IndexResult<Option<i64>> {
    if !tenant_transactions_available(state) {
        return Ok(None);
    }
    let mut tx = state.db.begin_tenant_tx(org_id).await?;
    let generation = RecordingGenerations::get(tx.as_mut(), org_id, session_id).await?;
    tx.commit().await.map_err(ah_local_db::Error::from)?;
    Ok(generation)
}

/// Render, seal and tokenize the entry `acc` holds (on the blocking pool:
/// CPU seconds for a large session) and write it in place of the session's
/// entry, in batches.
#[allow(clippy::too_many_arguments)]
async fn write_whole_entry(
    state: &AppState,
    store: &IndexStore,
    org_id: &str,
    session_id: &str,
    row: SessionIndexMetadata,
    mut acc: IndexAccumulator,
    source_seq: i64,
    has_recording: bool,
) -> IndexResult<()> {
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
    let prepare_store = Arc::clone(store);
    let prepared = tokio::task::spawn_blocking(move || prepare_store.prepare_session_index(&doc))
        .await
        .map_err(|e| SessionIndexError::Other(anyhow::anyhow!("preparing the entry: {e}")))??;
    store
        .replace_session_index_in_batches(&state.db, &prepared, SESSION_INDEX_WRITE_BATCH_ROWS)
        .await?;
    debug!(
        session_id,
        turns = prepared.turn_count(),
        tokens = prepared.token_count(),
        "session index: wrote a whole entry"
    );
    // The prepared entry (rendered, sealed and tokenized: several copies of
    // up to 16 MiB) is freed off the runtime (HF-release-off-runtime).
    release_off_runtime(prepared, false).await;
    Ok(())
}

/// How long a session's first queued live-append frames wait for more
/// before they are added to its entry ([`queue_appended_frames`]).
pub const APPEND_DEBOUNCE: Duration = Duration::from_millis(500);

/// Queue the frames a live session's recording append wrote for its entry,
/// and return at once: the append does not wait for the index (Hub Hot-Path
/// Performance HHP-M5, audit row I8).
///
/// Each session has at most one flusher. It waits [`APPEND_DEBOUNCE`] for
/// more appends, then adds every frame queued meanwhile to the entry in one
/// [`index_appended_frames`], and again while frames keep arriving. So a
/// session appending many small batches costs one entry update per debounce
/// window instead of one per append. The index is derived state: frames
/// queued when the process stops are covered by the next search's catch-up,
/// which rebuilds a missing or stale entry (§4 "When").
///
/// TODO(sds3-fix): this only debounces. Each update still decrypts, merges,
/// reseals and re-tokenizes the whole entry
/// (`ah_local_db::chat_history::session_index`, build_session_index_append)
/// and that runs on an async worker. Append-only index rows, built on the
/// blocking pool, are sds3-fix's change to the index format (HHP-M5 I8 is
/// coordinated with home-pc:sds3-fix@agent-upgrades); once they land this
/// queue stays as the batching in front of them.
pub fn queue_appended_frames(
    state: &AppState,
    org_id: &str,
    session_id: &str,
    frames: Vec<IndexedFrame>,
    acknowledged_seq: u64,
) {
    if !state.config.index_recordings_on_upload || frames.is_empty() {
        return;
    }
    if enqueue_frames(state, org_id, session_id, frames, acknowledged_seq, false)
        != Enqueued::NewFlusher
    {
        return;
    }
    spawn_flusher(state, session_id);
}

/// Queue the events an imported upload under recording `generation` wrote
/// for the session's entry, as [`queue_appended_frames`] does a live
/// session's, each tagged with that generation (0.6.18 HF-import-append).
pub fn queue_imported_frames(
    state: &AppState,
    org_id: &str,
    session_id: &str,
    mut frames: Vec<IndexedFrame>,
    acknowledged_seq: u64,
    generation: u64,
) {
    for frame in &mut frames {
        frame.generation = Some(generation);
    }
    queue_appended_frames(state, org_id, session_id, frames, acknowledged_seq);
}

/// Drop the events queued for `session_id`'s entry (a re-import truncated its
/// recording and moved it to a new generation, 0.6.18 HF-import-append). Its
/// flusher, if any, finds nothing and ends.
pub fn discard_queued_appends(state: &AppState, session_id: &str) {
    if let Ok(mut queue) = state.session_index.append_queue.lock() {
        if let Some(queued) = queue.get_mut(session_id) {
            drop(queued.take_frames(&state.session_index.append_queue_bytes));
            queued.acknowledged_seq = 0;
            queued.generation = None;
        }
    }
}

/// What [`enqueue_frames`] did with a session's frames.
#[derive(Debug, PartialEq, Eq)]
enum Enqueued {
    /// Added to the session's queue, whose flusher takes them.
    Joined,
    /// Added as the session's new queue entry: start its flusher.
    NewFlusher,
    /// Dropped at the queue's bound, with the session's queued frames; a
    /// rebuild of its entry is scheduled.
    Dropped,
}

/// Add `frames` to `session_id`'s live-append queue, at its head (`front`,
/// a requeue) or tail, unless the queue's payload would cross its bound
/// ([`APPEND_QUEUE_MAX_BYTES`]). Then the session's queued frames and these
/// are dropped and its entry is rebuilt from the recording, which holds them
/// all; other sessions' frames stay (0.6.18 HF-append-queue-cap).
fn enqueue_frames(
    state: &AppState,
    org_id: &str,
    session_id: &str,
    mut frames: Vec<IndexedFrame>,
    acknowledged_seq: u64,
    front: bool,
) -> Enqueued {
    use std::sync::atomic::Ordering;
    let service = &state.session_index;
    let added = frames_bytes(&frames);
    let dropped = {
        let Ok(mut queue) = service.append_queue.lock() else {
            return Enqueued::Dropped;
        };
        let total = service.append_queue_bytes.load(Ordering::Relaxed);
        if total.saturating_add(added) > APPEND_QUEUE_MAX.load(Ordering::Relaxed) {
            // The queue entry stays, empty: its flusher finds nothing and ends.
            let queued = queue.get_mut(session_id).map_or(0, |queued| {
                frames_bytes(&queued.take_frames(&service.append_queue_bytes))
            });
            Some(queued + added)
        } else {
            service.append_queue_bytes.fetch_add(added, Ordering::Relaxed);
            if let Some(queued) = queue.get_mut(session_id) {
                // An imported upload's frames (0.6.18 HF-import-append): a
                // newer recording generation replaces the frames queued under
                // an older one (a re-import restarted the event numbers, so
                // their acknowledged sequence goes too); frames of an older
                // generation than the queued ones are dropped.
                if let Some(incoming) = frames.first().and_then(|frame| frame.generation) {
                    if queued.generation.is_some_and(|older| older < incoming) {
                        drop(queued.take_frames(&service.append_queue_bytes));
                        queued.acknowledged_seq = acknowledged_seq;
                    }
                    if queued.generation.is_some_and(|newer| newer > incoming) {
                        service.append_queue_bytes.fetch_sub(added, Ordering::Relaxed);
                        return Enqueued::Joined;
                    }
                    queued.generation = Some(incoming);
                }
                if front {
                    frames.append(&mut queued.frames);
                    queued.frames = frames;
                } else {
                    // Its flusher takes these with the rest.
                    queued.frames.extend(frames);
                    queued.last_arrival = Instant::now();
                }
                queued.bytes += added;
                queued.acknowledged_seq = queued.acknowledged_seq.max(acknowledged_seq);
                return Enqueued::Joined;
            }
            queue.insert(
                session_id.to_string(),
                QueuedAppend {
                    org_id: org_id.to_string(),
                    generation: frames.first().and_then(|frame| frame.generation),
                    frames,
                    acknowledged_seq,
                    bytes: added,
                    last_arrival: Instant::now(),
                },
            );
            None
        }
    };
    let Some(dropped) = dropped else {
        return Enqueued::NewFlusher;
    };
    info!(
        target: "ah_rest_server::session_index",
        session_id,
        dropped_bytes = dropped,
        queue_bound_bytes = APPEND_QUEUE_MAX.load(Ordering::Relaxed),
        "session index: the live-append queue is full; the session's queued frames are dropped and its entry is rebuilt"
    );
    if let Ok(mut overflowed) = service.queue_overflowed.lock() {
        overflowed.insert(session_id.to_string());
    }
    schedule_rebuild(state, org_id, session_id, RebuildCause::QueueCap);
    Enqueued::Dropped
}

/// The flusher of `session_id`'s live-append queue entry
/// ([`queue_appended_frames`]).
fn spawn_flusher(state: &AppState, session_id: &str) {
    let state = state.clone();
    let session_id = session_id.to_string();
    tokio::spawn(async move {
        // Clears the session's queue entry if the flusher panics, so a later
        // append starts a new one instead of queuing behind a dead flusher.
        struct ClearOnPanic<'a>(&'a AppState, &'a str);
        impl Drop for ClearOnPanic<'_> {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    if let Ok(mut queue) = self.0.session_index.append_queue.lock() {
                        if let Some(mut queued) = queue.remove(self.1) {
                            queued.take_frames(&self.0.session_index.append_queue_bytes);
                        }
                    }
                }
            }
        }
        let _clear = ClearOnPanic(&state, &session_id);
        loop {
            tokio::time::sleep(APPEND_DEBOUNCE).await;
            let taken = {
                let Ok(mut queue) = state.session_index.append_queue.lock() else {
                    return;
                };
                let Some(queued) = queue.get_mut(&session_id) else {
                    return;
                };
                if queued.frames.is_empty() {
                    // Nothing arrived while the last update ran: done. A later
                    // append finds no entry and starts a new flusher.
                    queue.remove(&session_id);
                    return;
                }
                // A large entry's frames wait for its window or its idle time
                // (0.6.18 HF-flush-coalesce).
                if update_deferred(&state.session_index, &session_id, queued)
                    || append_backing_off(&state.session_index, &session_id)
                {
                    None
                } else {
                    Some((
                        queued.org_id.clone(),
                        queued.take_frames(&state.session_index.append_queue_bytes),
                        queued.acknowledged_seq,
                    ))
                }
            };
            let Some((org_id, frames, acknowledged_seq)) = taken else {
                continue;
            };
            #[cfg(feature = "test-support")]
            state.session_index.count_index_append(&session_id, frames.len());
            index_appended_frames(&state, &org_id, &session_id, &frames, acknowledged_seq).await;
        }
    });
}

/// Add the live-append frames queued for `org_id`'s sessions (all of them,
/// or only `only`) to their entries now, instead of when their debounced
/// flushers wake ([`queue_appended_frames`]). A search and an excerpt run
/// this before their catch-up, so a session's text is found as soon as its
/// append is acknowledged (Fleet-Session-Archive.md §4: what was recorded
/// is what is found), while appends with no reader waiting keep sharing one
/// update per debounce window (HHP-M5, I8).
///
/// The frames are taken out of the queue; the session's flusher, which keeps
/// its queue entry, finds nothing left and ends, or takes what arrives
/// meanwhile. A flush racing the flusher's own update is safe: an append
/// adds only events newer than the entry holds, and retries a lost
/// compare-and-set.
pub async fn flush_queued_appends(state: &AppState, org_id: &str, only: Option<&str>) {
    let taken: Vec<(String, Vec<IndexedFrame>, u64)> = {
        let Ok(mut queue) = state.session_index.append_queue.lock() else {
            return;
        };
        queue
            .iter_mut()
            .filter(|(session_id, queued)| {
                queued.org_id == org_id
                    && !queued.frames.is_empty()
                    && match only {
                        Some(only) => only == session_id.as_str(),
                        // A search's flush leaves a large entry's frames for
                        // its window: its text cannot grow (HF-flush-coalesce).
                        None => {
                            !update_deferred(&state.session_index, session_id, queued)
                                && !append_backing_off(&state.session_index, session_id)
                        }
                    }
            })
            .map(|(session_id, queued)| {
                (
                    session_id.clone(),
                    queued.take_frames(&state.session_index.append_queue_bytes),
                    queued.acknowledged_seq,
                )
            })
            .collect()
    };
    for (session_id, frames, acknowledged_seq) in taken {
        #[cfg(feature = "test-support")]
        state.session_index.count_index_append(&session_id, frames.len());
        Box::pin(index_appended_frames(
            state,
            org_id,
            &session_id,
            &frames,
            acknowledged_seq,
        ))
        .await;
    }
}

/// Add every queued live-append frame of every tenant to its entry now, a
/// large entry's included (0.6.18 HF-flush-coalesce): a graceful shutdown
/// runs this before the server exits, so no coalesced update is lost.
pub async fn flush_all_queued_appends(state: &AppState) {
    let taken: Vec<(String, String, Vec<IndexedFrame>, u64)> = {
        let Ok(mut queue) = state.session_index.append_queue.lock() else {
            return;
        };
        queue
            .iter_mut()
            .filter(|(_, queued)| !queued.frames.is_empty())
            .map(|(session_id, queued)| {
                (
                    queued.org_id.clone(),
                    session_id.clone(),
                    queued.take_frames(&state.session_index.append_queue_bytes),
                    queued.acknowledged_seq,
                )
            })
            .collect()
    };
    let sessions = taken.len();
    for (org_id, session_id, frames, acknowledged_seq) in taken {
        Box::pin(index_appended_frames(
            state,
            &org_id,
            &session_id,
            &frames,
            acknowledged_seq,
        ))
        .await;
    }
    if sessions > 0 {
        info!(
            sessions,
            "session index: queued live-append frames added before shutdown"
        );
    }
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
    // A rebuild is replacing the entry: these frames are added after it
    // (`index_session_full` flushes the queue when it has written).
    if rebuilding(state, session_id) {
        requeue_frames(state, org_id, session_id, frames.to_vec(), acknowledged_seq);
        return;
    }
    // An imported upload's events reach the entry only under the session's
    // current recording generation (0.6.18 HF-import-append): a re-import
    // restarted the event numbers.
    let current_generation: Vec<IndexedFrame>;
    let frames = if frames.iter().any(|frame| frame.generation.is_some()) {
        match recording_generation(state, org_id, session_id).await {
            Ok(current) => {
                let current = current.and_then(|generation| u64::try_from(generation).ok());
                current_generation = frames
                    .iter()
                    .filter(|frame| frame.generation.is_none() || frame.generation == current)
                    .cloned()
                    .collect();
                if current_generation.len() < frames.len() {
                    debug!(
                        session_id,
                        dropped = frames.len() - current_generation.len(),
                        "session index: events of an older recording generation dropped"
                    );
                }
                if current_generation.is_empty() {
                    return;
                }
                &current_generation[..]
            }
            Err(error) => {
                warn!(session_id, error = %error, "session index: reading the recording generation failed; requeued");
                back_off_append(&state.session_index, session_id);
                requeue_frames(state, org_id, session_id, frames.to_vec(), acknowledged_seq);
                return;
            }
        }
    } else {
        frames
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
    // At most ENTRY_UPDATES_AT_ONCE updates at once (0.6.18 HF-flush-bound),
    // the permit held only for the update: never while waiting for the
    // rebuild turn (a missing entry is built below, after it is released).
    let large = state
        .session_index
        .large_entries
        .lock()
        .is_ok_and(|large| large.contains_key(session_id));
    let (outcome, update_time) = {
        let _permit = state.session_index.entry_updates.acquire().await.ok();
        let _work = state.session_index.entry_update_work.enter();
        let started = Instant::now();
        #[cfg(test)]
        {
            let delay = ENTRY_UPDATE_DELAY_MS.load(std::sync::atomic::Ordering::Relaxed);
            if delay > 0 {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
        }
        let outcome =
            store.append_session_index_retrying(&state.db, &append, APPEND_ATTEMPTS).await;
        (outcome, started.elapsed())
    };
    match outcome {
        Ok(SessionIndexAppendOutcome::Appended { added }) => {
            debug!(session_id, added, "session index: appended events");
            if let Ok(mut backoff) = state.session_index.append_backoff.lock() {
                backoff.remove(session_id);
            }
            let entry_bytes = note_entry_size(state, &store, org_id, session_id).await;
            after_large_entry_update(session_id, large, entry_bytes, update_time, frames.len())
                .await;
        }
        Ok(SessionIndexAppendOutcome::Conflict) => {
            warn!(
                session_id,
                "session index: the entry kept changing; the next search rebuilds it"
            );
        }
        Ok(SessionIndexAppendOutcome::Missing) => {
            if let Ok(mut large) = state.session_index.large_entries.lock() {
                large.remove(session_id);
            }
            // A rebuild running now reads the recording only up to its
            // snapshot, which may be older than these frames: keep them for
            // when it has written the entry ([`index_session_full`]).
            if rebuild_pending(state, session_id) {
                requeue_frames(state, org_id, session_id, frames.to_vec(), acknowledged_seq);
                return;
            }
            // A fresh session's first frames are its whole recording so far:
            // the entry is built from them, with no rebuild.
            if frames.iter().map(|frame| frame.event_idx).min() == Some(1)
                && Box::pin(create_entry_from_frames(
                    state,
                    &store,
                    org_id,
                    session_id,
                    frames,
                    acknowledged_seq,
                ))
                .await
            {
                return;
            }
            // Built whole in the background: the append does not wait for
            // the rebuild turn (§4 "When"). Its snapshot is taken after these
            // frames were written, so it holds them.
            schedule_rebuild(state, org_id, session_id, RebuildCause::LiveMissing);
        }
        Err(error) => {
            count_history_write_failure("append", &error);
            if ah_local_db::history::is_transient_reindex_error(&error) {
                // A transient failure never makes the entry stale (0.6.18
                // HF-append-requeue): its frames go back to the head of the
                // queue, bounded by the queue's cap, and the flusher retries
                // after a backoff; a dropped update made a stale entry that a
                // catch-up then rebuilt whole.
                let delay = back_off_append(&state.session_index, session_id);
                requeue_frames(state, org_id, session_id, frames.to_vec(), acknowledged_seq);
                info!(
                    session_id,
                    retry_in_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                    error = %error,
                    "session index: appending events failed for now; requeued"
                );
            } else {
                warn!(session_id, error = %error, "session index: appending events failed");
            }
        }
    }
}

/// Whether a rebuild of `session_id` is scheduled or running
/// ([`schedule_rebuild`], [`create_entry_from_frames`]).
fn rebuild_pending(state: &AppState, session_id: &str) -> bool {
    state
        .session_index
        .rebuild_pending
        .lock()
        .is_ok_and(|pending| pending.contains(session_id))
}

/// Put `frames` back at the head of `session_id`'s live-append queue, before
/// any queued after them, so they are added in recording order: the entry
/// skips an event at or below the newest it holds. Starts a flusher if the
/// session has none (a search's flush took the frames).
fn requeue_frames(
    state: &AppState,
    org_id: &str,
    session_id: &str,
    frames: Vec<IndexedFrame>,
    acknowledged_seq: u64,
) {
    if !state.config.index_recordings_on_upload || frames.is_empty() {
        return;
    }
    if enqueue_frames(state, org_id, session_id, frames, acknowledged_seq, true)
        == Enqueued::NewFlusher
    {
        spawn_flusher(state, session_id);
    }
}

/// Create the entry of a fresh live session from its queued `frames`, which
/// start at its first record and so are its whole recording so far: the
/// rebuild a missing entry otherwise takes reads, renders and seals what
/// these frames already hold. Only for a session still not under recording
/// generations (the live appends' kind; one under them is rebuilt from its
/// recording). It holds the session's place among the rebuilds and the
/// rebuild turn, and writes only while the entry is still missing, so it
/// never replaces a rebuild's. Returns whether the frames were taken care of
/// (written, or queued again behind a running rebuild); on `false` the caller
/// schedules a rebuild.
async fn create_entry_from_frames(
    state: &AppState,
    store: &IndexStore,
    org_id: &str,
    session_id: &str,
    frames: &[IndexedFrame],
    acknowledged_seq: u64,
) -> bool {
    match recording_generation(state, org_id, session_id).await {
        Ok(None) => {}
        Ok(Some(_)) => return false,
        Err(error) => {
            warn!(session_id, error = %error, "session index: reading the recording generation failed");
            return false;
        }
    }
    {
        let Ok(mut pending) = state.session_index.rebuild_pending.lock() else {
            return false;
        };
        if !pending.insert(session_id.to_string()) {
            drop(pending);
            requeue_frames(state, org_id, session_id, frames.to_vec(), acknowledged_seq);
            return true;
        }
    }
    let pending = PendingFinalize {
        service: Arc::clone(&state.session_index),
        session_id: session_id.to_string(),
    };
    let _turn = state.session_index.rebuild_turn().await;
    let _work = state.session_index.index_work.enter();
    let created: IndexResult<bool> = async {
        let exists = {
            let mut tx = state.db.begin_tenant_tx(org_id).await?;
            let entry = store.session_index_entry(tx.as_mut(), org_id, session_id).await?;
            tx.commit().await.map_err(ah_local_db::Error::from)?;
            entry.is_some()
        };
        if exists {
            // Written meanwhile (a search's catch-up): add the frames to it.
            return Ok(false);
        }
        let row = row_metadata(state, org_id, session_id, true).await?;
        let mut acc = IndexAccumulator::default();
        for frame in frames {
            acc.push_frame(frame);
        }
        let has_recording = state
            .config
            .recordings_dir
            .as_ref()
            .is_some_and(|dir| events_ahr_path(dir, session_id).exists());
        let source_seq = i64::try_from(acknowledged_seq).unwrap_or(i64::MAX);
        write_whole_entry(
            state,
            store,
            org_id,
            session_id,
            row,
            acc,
            source_seq,
            has_recording,
        )
        .await?;
        Ok(true)
    }
    .await;
    match created {
        Ok(true) => {
            #[cfg(feature = "test-support")]
            state.session_index.count_created_from_frames(session_id);
            true
        }
        Ok(false) => {
            drop(pending);
            requeue_frames(state, org_id, session_id, frames.to_vec(), acknowledged_seq);
            true
        }
        Err(error) => {
            warn!(session_id, error = %error, "session index: creating an entry from appended frames failed");
            false
        }
    }
}

/// How often a live append reads the entry again after another append
/// changed it first (Fleet-Session-Archive.md §4 "Never twice").
const APPEND_ATTEMPTS: usize = 3;

/// Rebuild a session's entry in the background (eager indexing only), for
/// `cause` ([`schedule_rebuild`]).
pub async fn index_finalized_recording(
    state: &AppState,
    org_id: &str,
    session_id: &str,
    cause: RebuildCause,
) {
    let Some(store) = eager_store(state).await else {
        return;
    };
    if let Err(error) = index_session_full(state, &store, org_id, session_id, true, cause).await {
        count_history_write_failure("rebuild", &error);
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
pub fn schedule_rebuild(state: &AppState, org_id: &str, session_id: &str, cause: RebuildCause) {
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
        // Again while the live-append queue dropped the session's frames
        // during a rebuild (0.6.18 HF-append-queue-cap): that rebuild's
        // snapshot may predate them. A drop before a rebuild's snapshot is
        // covered by it.
        let mut cause = cause;
        loop {
            take_queue_overflowed(&state.session_index, &session_id);
            // A finalize of an entry that is already current refreshes its
            // metadata instead of a whole rebuild (0.6.18 HF-finalize-current).
            if cause == RebuildCause::Finalize
                && refresh_current_entry(&state, &org_id, &session_id).await
            {
                #[cfg(feature = "test-support")]
                state.session_index.count_rebuild_skipped_current(&session_id);
            } else {
                index_finalized_recording(&state, &org_id, &session_id, cause).await;
            }
            if !take_queue_overflowed(&state.session_index, &session_id) {
                break;
            }
            cause = RebuildCause::QueueCap;
            #[cfg(feature = "test-support")]
            state.session_index.count_rebuild_scheduled(&session_id);
        }
        #[cfg(feature = "test-support")]
        state.session_index.count_rebuild_done(&session_id);
    });
}

/// Whether a finalize's whole rebuild of `session_id` can be skipped (0.6.18
/// HF-finalize-current), and if so its metadata refreshed. The session's
/// queued live-append frames go in first, past a large entry's deferral (a
/// finalize covers a session's end). Then the entry must exist and reach the
/// recording's acknowledged sequence (a re-import removed its entry), and a
/// merge must express the session's metadata ([`merge_expresses`]): the
/// metadata goes in with one entry update and no events, under an update
/// permit like any live append, and the answer is `true`. Anything else (no
/// store, an entry behind or missing, a metadata change a merge cannot make,
/// an error) answers `false`: the caller rebuilds the entry whole.
async fn refresh_current_entry(state: &AppState, org_id: &str, session_id: &str) -> bool {
    let Some(store) = eager_store(state).await else {
        return false;
    };
    if !tenant_transactions_available(state) {
        return false;
    }
    flush_queued_appends(state, org_id, Some(session_id)).await;
    let checked: IndexResult<Option<SessionIndexAppend>> = async {
        let Some(record) = RecordingsIndexStore::new(state.db.pool()).get(session_id).await? else {
            return Ok(None);
        };
        let acknowledged = record.acknowledged_seq;
        let (source_seq, entry) = {
            let mut tx = state.db.begin_tenant_tx(org_id).await?;
            let source_seq =
                store.session_index_source_seq(tx.as_mut(), org_id, session_id).await?;
            let entry = if source_seq.is_some_and(|seq| seq >= acknowledged) {
                store.session_index_entry(tx.as_mut(), org_id, session_id).await?
            } else {
                None
            };
            tx.commit().await.map_err(ah_local_db::Error::from)?;
            (source_seq, entry)
        };
        let (Some(source_seq), Some(entry)) = (source_seq, entry) else {
            return Ok(None);
        };
        let stored = SessionIndexMetadata::read_back(&entry);
        // A capped entry's decrypted copy is freed off the runtime.
        drop(tokio::task::spawn_blocking(move || drop(entry)));
        let row = row_metadata(state, org_id, session_id, true).await?;
        if !merge_expresses(&stored, &row) {
            return Ok(None);
        }
        Ok(Some(SessionIndexAppend {
            org_id: org_id.to_string(),
            session_id: session_id.to_string(),
            metadata: row,
            entries: Vec::new(),
            urls: Vec::new(),
            source_seq,
        }))
    }
    .await;
    let append = match checked {
        Ok(Some(append)) => append,
        Ok(None) => return false,
        Err(error) => {
            warn!(session_id, error = %error, "session index: checking a finalized entry failed; rebuilding it");
            return false;
        }
    };
    let outcome = {
        let _permit = state.session_index.entry_updates.acquire().await.ok();
        store.append_session_index_retrying(&state.db, &append, APPEND_ATTEMPTS).await
    };
    match outcome {
        Ok(SessionIndexAppendOutcome::Appended { .. }) => {
            ah_hub_metrics::hub()
                .session_index_rebuilds_skipped_total
                .with(&[RebuildCause::Finalize.as_str()])
                .inc();
            info!(
                target: "ah_rest_server::session_index",
                session_id,
                source_seq = append.source_seq,
                "session index: a finalized entry is current; its metadata was refreshed, no whole rebuild"
            );
            true
        }
        Ok(_) => false,
        Err(error) => {
            count_history_write_failure("append", &error);
            warn!(session_id, error = %error, "session index: refreshing a finalized entry failed; rebuilding it");
            false
        }
    }
}

/// Whether merging `row` into the `stored` metadata
/// ([`SessionIndexMetadata::merge_from`]) gives what a whole rebuild would
/// write: a merge never clears a field, so a provenance field the session no
/// longer carries (its origin node; with provenance, its origin host, native
/// session id or path) needs the rebuild. Times need none: a rebuild, like
/// the merge, keeps the earliest creation and the latest update time of the
/// row and the recorded events.
fn merge_expresses(stored: &SessionIndexMetadata, row: &SessionIndexMetadata) -> bool {
    let set = |value: &Option<String>| value.as_deref().is_some_and(|v| !v.trim().is_empty());
    let cleared = |stored: &Option<String>, row: &Option<String>| set(stored) && !set(row);
    if cleared(&stored.origin_node, &row.origin_node) {
        return false;
    }
    if set(&row.origin_node)
        && (cleared(&stored.origin_host, &row.origin_host)
            || cleared(&stored.native_session_id, &row.native_session_id)
            || cleared(&stored.native_path, &row.native_path))
    {
        return false;
    }
    true
}

/// Whether the live-append queue dropped `session_id`'s frames since this
/// was last asked ([`enqueue_frames`]).
fn take_queue_overflowed(service: &SessionIndexService, session_id: &str) -> bool {
    service
        .queue_overflowed
        .lock()
        .is_ok_and(|mut overflowed| overflowed.remove(session_id))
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
    // Appends acknowledged but still queued for the index first, so the
    // backlog judges the entries as the appends left them and the search
    // finds what was recorded.
    flush_queued_appends(state, org_id, None).await;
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
            RebuildCause::SearchCatchUp,
        )
        .await
        {
            count_history_write_failure("rebuild", &error);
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
            RebuildCause::ListingCatchUp,
        )
        .await
        {
            count_history_write_failure("rebuild", &error);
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
            // A large entry with an update queued is current within its
            // window: not rebuilt (HF-flush-coalesce). After a crash nothing
            // is queued, and a stale entry is rebuilt.
            .filter(|item| !update_pending(&state.session_index, &item.session_id))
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
            let mut initial = backlog(
                &state,
                &store,
                &org_id,
                SessionIndexBacklogScope::MissingOrStale,
                CATCH_UP_COUNT_LIMIT,
            )
            .await
            .unwrap_or_default();
            let total = initial.len();
            info!(org_id = %org_id, backlog = total, "session index: background catch-up started");
            // Running sessions first (0.6.18 HF-history-wal), the rest in the
            // backlog's order (most recently started first).
            let running = running_session_ids(&state, &org_id).await;
            initial.sort_by_key(|item| !running.contains(&item.session_id));
            let mut pacer = BytePacer::new();
            let mut tried: HashSet<String> = HashSet::new();
            let (mut indexed, mut failed) = (0usize, 0usize);
            let mut left = 0usize;
            let mut first = Some(initial);
            loop {
                // The whole backlog as it started, running sessions first; then
                // batches, for what became stale meanwhile.
                let batch = if let Some(initial) = first.take() {
                    initial
                } else {
                    match backlog(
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
                    }
                };
                let batch_len = batch.len();
                let (mut backlog_left, mut backlog_bytes) =
                    (batch_len, publish_backlog(&state, &batch).await);
                let pending: Vec<_> =
                    batch.into_iter().filter(|item| !tried.contains(&item.session_id)).collect();
                if pending.is_empty() {
                    // Every session still listed was tried: it failed, or its
                    // recording is live and moved on. They are what is left.
                    left = batch_len;
                    break;
                }
                for item in pending {
                    // HHP-M1: each session indexed is timed as `session_index`.
                    let result = ah_hub_metrics::time_job(
                        ah_hub_metrics::Job::SessionIndex,
                        index_session_full(
                            &state,
                            &store,
                            &org_id,
                            &item.session_id,
                            item.has_session_row,
                            RebuildCause::BackgroundCatchUp,
                        ),
                    )
                    .await;
                    match result {
                        Ok(()) => indexed += 1,
                        Err(error) => {
                            failed += 1;
                            count_history_write_failure("rebuild", &error);
                            warn!(session_id = %item.session_id, error = %error, "session index: background catch-up failed");
                        }
                    }
                    // Paced by the recording it read (0.6.18 HF-history-wal).
                    let bytes = recording_bytes(&state, &item.session_id);
                    backlog_left = backlog_left.saturating_sub(1);
                    backlog_bytes = backlog_bytes.saturating_sub(bytes);
                    set_backlog_gauges(&item.session_id, backlog_left, backlog_bytes);
                    pacer.read(bytes).await;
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

/// Publish the backlog the background catch-up just read (0.6.18
/// HF-append-requeue): its sessions and their recordings' bytes, read on the
/// blocking pool (a backlog can hold many sessions). Returns the bytes.
async fn publish_backlog(state: &AppState, items: &[ah_local_db::SessionIndexBacklogItem]) -> u64 {
    let dir = state.config.recordings_dir.clone();
    let ids: Vec<String> = items.iter().map(|item| item.session_id.clone()).collect();
    let bytes = tokio::task::spawn_blocking(move || {
        dir.map_or(0, |dir| {
            ids.iter()
                .filter_map(|id| std::fs::metadata(events_ahr_path(&dir, id)).ok())
                .map(|metadata| metadata.len())
                .sum::<u64>()
        })
    })
    .await
    .unwrap_or(0);
    set_backlog_gauges(
        items.first().map_or("", |item| item.session_id.as_str()),
        items.len(),
        bytes,
    );
    bytes
}

/// `ah_hub_session_index_backlog_entries` and `_bytes`.
fn set_backlog_gauges(_at: &str, entries: usize, bytes: u64) {
    #[cfg(test)]
    if let Ok(mut seen) = BACKLOG_SEEN.lock() {
        seen.push((_at.to_string(), entries, bytes));
    }
    let hub = ah_hub_metrics::hub();
    hub.session_index_backlog_entries.with(&[]).set(entries as f64);
    hub.session_index_backlog_bytes.with(&[]).set(bytes as f64);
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
    flush_queued_appends(state, org_id, Some(session_id)).await;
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
    index_session_full(
        state,
        store,
        org_id,
        session_id,
        has_session_row,
        RebuildCause::Excerpt,
    )
    .await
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
        // The store is still opening (the migration runs): the entry is in
        // `history.sqlite`, which this cannot reach yet. Remove what the
        // legacy table holds, if it still exists, and go on: a reimport must
        // not fail for as long as a migration runs, and the entry left behind
        // is older than the new recording, so the next catch-up rebuilds it.
        Err(SessionIndexError::NotReady(_)) => {
            if let Err(error) =
                EncryptedChatHistoryStore::delete_session_index(conn, org_id, session_id).await
            {
                debug!(error = %error, "session index: no legacy entry to remove while opening");
            }
            Ok(())
        }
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

    #[test]
    fn the_pacing_environment_parses_and_refuses_nonsense() {
        assert_eq!(parse_catch_up_rate("4194304"), Ok(4 << 20));
        assert!(parse_catch_up_rate("0").is_err());
        assert!(parse_catch_up_rate("fast").is_err());
        let default = ah_local_db::history::DEFAULT_REINDEX_PACING;
        assert_eq!(parse_segment_upgrade_pacing(""), Ok(default));
        assert_eq!(
            parse_segment_upgrade_pacing("duty=5, records-per-sec=20"),
            Ok(ah_local_db::history::ReindexPacing {
                duty: 5,
                records_per_sec: Some(20.0),
                window: None,
            })
        );
        assert_eq!(
            parse_segment_upgrade_pacing("records-per-sec=2.5"),
            Ok(ah_local_db::history::ReindexPacing {
                duty: default.duty,
                records_per_sec: Some(2.5),
                window: None,
            })
        );
        assert_eq!(
            parse_segment_upgrade_pacing("duty=3, restart=newest"),
            Ok(default)
        );
        assert!(restart_newest_requested("duty=3, restart=newest"));
        assert!(!restart_newest_requested("duty=3"));
        assert_eq!(
            parse_segment_upgrade_pacing("duty=5,window=22:00-06:00"),
            Ok(ah_local_db::history::ReindexPacing {
                duty: 5,
                window: Some(ah_local_db::history::ReindexWindow {
                    start: 22 * 60,
                    end: 6 * 60,
                }),
                ..default
            })
        );
        for bad in [
            "duty",
            "duty=x",
            "records-per-sec=0",
            "records-per-sec=nan",
            "speed=1",
            "window=22:00",
            "window=06:00-06:00",
            "restart=oldest",
        ] {
            assert!(parse_segment_upgrade_pacing(bad).is_err(), "{bad}");
        }
    }

    fn frame(event_idx: u32, payload: Value) -> IndexedFrame {
        IndexedFrame {
            generation: None,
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

    /// A server with a recordings directory, `n` running sessions each with
    /// a recording of about `kib` KiB, none indexed: the catch-up's backlog.
    async fn state_with_recordings(
        dir: &std::path::Path,
        prefix: &str,
        n: usize,
        kib: usize,
    ) -> (AppState, Vec<String>, u64) {
        state_with_recordings_indexing(dir, prefix, n, kib, false).await
    }

    /// [`state_with_recordings`], indexing live appends when `on_upload`.
    async fn state_with_recordings_indexing(
        dir: &std::path::Path,
        prefix: &str,
        n: usize,
        kib: usize,
        on_upload: bool,
    ) -> (AppState, Vec<String>, u64) {
        let config = crate::ServerConfig {
            deployment_mode: DeploymentMode::SingleUser,
            recordings_dir: Some(dir.to_path_buf()),
            index_recordings_on_upload: on_upload,
            ..crate::ServerConfig::default()
        };
        let mut state = crate::mock_dependencies::MockServerDependencies::new(config)
            .await
            .expect("mock dependencies")
            .into_state();
        state.chat_history_keys = Arc::new(FixedKey);
        let writers = crate::ahr_events::AhrEventWriterRegistry::new(
            dir.to_path_buf(),
            ah_core::EventStoragePolicy::AhrOnly,
        );
        let mut ids = Vec::new();
        let mut bytes = 0;
        for i in 0..n {
            let id = format!("{prefix}-0000-4000-8000-{i:012}");
            sqlx::query("INSERT INTO sessions (id, status, started_at) VALUES (?, 'running', ?)")
                .bind(&id)
                .bind(format!("2026-11-20T00:{i:02}:00Z"))
                .execute(state.db.pool())
                .await
                .expect("session row");
            // Text that does not compress away, in batches of events.
            let mut written = 0;
            let mut seq = 0u64;
            while written < kib * 1024 {
                let events: Vec<ah_rest_api_contract::SessionEvent> = (0..64)
                    .map(|j| {
                        seq += 1;
                        let text: String = (0..40)
                            .map(|k| {
                                format!("w{:x} ", (seq * 7919 + j * 31 + k * 104_729) % 1_000_003)
                            })
                            .collect();
                        ah_rest_api_contract::SessionEvent::log(
                            ah_rest_api_contract::SessionLogLevel::Info,
                            text,
                            None,
                            seq * 1_000_000,
                        )
                    })
                    .collect();
                writers.append_events(&id, &events).expect("recording");
                written =
                    std::fs::metadata(events_ahr_path(dir, &id)).map_or(0, |m| m.len() as usize);
            }
            writers.flush_session(&id);
            bytes += std::fs::metadata(events_ahr_path(dir, &id)).map_or(0, |m| m.len());
            ids.push(id);
        }
        (state, ids, bytes)
    }

    async fn wait_for_background(state: &AppState, org: &str) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
        while state
            .session_index
            .background
            .lock()
            .map(|running| running.contains(org))
            .unwrap_or(false)
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the background catch-up never finished"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// 0.6.18 HF-history-wal (agent-upgrades' decision for hub-hff4): the
    /// background catch-up reads recordings at a constant rate of bytes per
    /// second (`CATCH_UP_BYTES_PER_SEC`, 8 MiB/s on production, the on-disk
    /// recording bytes each rebuild reads whole), so the backlog the stopgap
    /// leaves (every session with events since 2026-12-01 01:58Z: 8.80 GiB of
    /// recordings) does not become a read storm. Here at 8 KiB/s over 192 KiB
    /// (six 32 KiB recordings), the observed rate stays within 10% of it. The
    /// rate is set well below what the rebuilds reach unpaced in a debug test
    /// build (~40 KB/s measured on a loaded host), so pacing binds.
    ///
    /// Revert check: no pacing (`BytePacer::read` returns at once), and the
    /// observed rate is far above the rate.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(catch_up_rate)]
    async fn the_background_catch_up_reads_recordings_at_its_byte_rate() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (state, ids, bytes) = state_with_recordings(dir.path(), "7a0c5e1f", 6, 32).await;
        let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
        const RATE: u64 = 8 << 10;
        set_catch_up_bytes_per_sec_for_tests(RATE);
        let started = Instant::now();
        catch_up(&state, &org, 0).await.expect("catch-up");
        wait_for_background(&state, &org).await;
        let elapsed = started.elapsed();
        set_catch_up_bytes_per_sec_for_tests(CATCH_UP_BYTES_PER_SEC);
        assert!(
            bytes >= 192 << 10,
            "the backlog's recordings: {bytes} bytes"
        );
        let observed = bytes as f64 / elapsed.as_secs_f64();
        assert!(
            observed <= RATE as f64 * 1.1,
            "the catch-up read {bytes} bytes of {} recordings in {elapsed:?}: {observed:.0} B/s, \
             over the rate {RATE} B/s by more than 10%",
            ids.len()
        );
        // Every session was indexed: nothing is left stale.
        let store = index_store(&state).await.expect("store");
        let left = backlog(
            &state,
            &store,
            &org,
            SessionIndexBacklogScope::MissingOrStale,
            100,
        )
        .await
        .expect("backlog");
        assert!(
            left.is_empty(),
            "left: {:?}",
            left.iter().map(|item| &item.session_id).collect::<Vec<_>>()
        );
    }

    /// 0.6.18 HF-history-wal, hub-perf-lead's option A: the segment format
    /// upgrade takes the rebuild turn for each of its steps, so with a
    /// catch-up and the upgrade both pending, at most one of them runs at
    /// any instant (the server's index-work peak stays 1), and both finish.
    /// Production's upgrade ran beside every rebuild: with the stopgap's
    /// catch-up backlog that is about two cores of the hub's three-core
    /// quota, where taking turns keeps the background work to about one.
    ///
    /// Here `history.sqlite` holds 192 records in the previous segment
    /// format (three upgrade steps of 64) and six sessions with 64 KiB
    /// recordings are missing from the index; the upgrade and the catch-up
    /// start together.
    ///
    /// Revert check: the upgrade's steps run outside the turn, and the peak
    /// shows the two running at once.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(catch_up_rate)]
    async fn the_segment_upgrade_and_the_catch_up_take_turns() {
        const RECORDS: usize = 192;
        let dir = tempfile::tempdir().expect("tempdir");
        let recordings = dir.path().join("recordings");
        std::fs::create_dir_all(&recordings).expect("recordings dir");
        let (state, ids, _) = state_with_recordings(&recordings, "7a0c5e22", 6, 64).await;
        let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
        // A history.sqlite being upgraded: records written, then rewritten in
        // the previous segment format, and opened again.
        let path = dir.path().join("history.sqlite");
        let key = || ah_local_db::SymmetricKey::from_bytes([0x5A; 32]);
        let store = ah_local_db::history::Fts5HistoryStore::open(&path, key())
            .await
            .expect("history.sqlite");
        let mut conn = state.db.pool().acquire().await.expect("conn");
        for n in 0..RECORDS {
            let doc = ah_local_db::SessionIndexDocument {
                org_id: org.clone(),
                session_id: format!("00000000-0000-4000-8000-{n:012}"),
                metadata: ah_local_db::SessionIndexMetadata {
                    title: format!("Upgraded {n}"),
                    agent: "codex".to_string(),
                    created_at: "2026-11-01T10:00:00Z".to_string(),
                    updated_at: "2026-11-02T11:00:00Z".to_string(),
                    ..ah_local_db::SessionIndexMetadata::default()
                },
                entries: vec![ah_local_db::SessionIndexEntry {
                    event_idx: Some(1),
                    kind: ah_local_db::IndexedTurnKind::UserMessage,
                    text: format!("the heron waded the estuary {n}"),
                    created_at: None,
                }],
                urls: Vec::new(),
                source_seq: 1,
            };
            store.replace_session_index(&mut conn, &doc).await.expect("a record");
        }
        drop(conn);
        store
            .rewrite_in_previous_segment_format_for_tests()
            .await
            .expect("the previous format");
        drop(store);
        let store = ah_local_db::history::Fts5HistoryStore::open(&path, key())
            .await
            .expect("reopen history.sqlite");
        assert!(store.segment_upgrade_pending().await.expect("pending"));
        assert_eq!(
            store.segment_upgrade_records_left().await.expect("left"),
            RECORDS as u64
        );
        *state.session_index.store.lock().await = Some(Arc::new(store.clone()) as IndexStore);
        assert_eq!(state.session_index.index_work_peak(), 0);

        // Both at once: the upgrade, and a catch-up of the six sessions.
        set_catch_up_bytes_per_sec_for_tests(u64::MAX / 2);
        let upgrade = {
            let (service, store) = (Arc::clone(&state.session_index), store.clone());
            tokio::spawn(async move { run_segment_upgrade(&service, &store).await })
        };
        catch_up(&state, &org, 0).await.expect("catch-up");
        wait_for_background(&state, &org).await;
        tokio::time::timeout(Duration::from_secs(120), upgrade)
            .await
            .expect("the upgrade finished")
            .expect("the upgrade task");
        set_catch_up_bytes_per_sec_for_tests(CATCH_UP_BYTES_PER_SEC);

        // Both finished.
        assert_eq!(
            store.segment_upgrade_records_left().await.expect("left"),
            0,
            "the upgrade rebuilt every record"
        );
        assert!(!store.segment_upgrade_pending().await.expect("pending"));
        let index: IndexStore = Arc::new(store.clone());
        let left = backlog(
            &state,
            &index,
            &org,
            SessionIndexBacklogScope::MissingOrStale,
            100,
        )
        .await
        .expect("backlog");
        assert!(
            left.is_empty(),
            "the catch-up indexed all {} sessions; left: {:?}",
            ids.len(),
            left.iter().map(|item| &item.session_id).collect::<Vec<_>>()
        );
        // Never both at once.
        assert_eq!(
            state.session_index.index_work_peak(),
            1,
            "at most one rebuild or upgrade step ran at any instant"
        );
    }

    /// 0.6.18 HF-history-wal: a search indexes at most `CATCH_UP_BUDGET` (4)
    /// stale sessions before it answers; the rest is the background's. The
    /// background is held (already running for the tenant) so what the
    /// search itself did is counted.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(catch_up_rate)]
    async fn a_search_rebuilds_at_most_four_stale_sessions_inline() {
        assert_eq!(CATCH_UP_BUDGET, 4);
        let dir = tempfile::tempdir().expect("tempdir");
        let (state, ids, _) = state_with_recordings(dir.path(), "7a0c5e20", 10, 16).await;
        let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
        state.session_index.background.lock().expect("background").insert(org.clone());
        let store = index_store(&state).await.expect("store");
        let stale = |state: &AppState| {
            let (state, store, org) = (state.clone(), store.clone(), org.clone());
            async move {
                backlog(
                    &state,
                    &store,
                    &org,
                    SessionIndexBacklogScope::MissingOrStale,
                    100,
                )
                .await
                .expect("backlog")
                .len()
            }
        };
        assert_eq!(stale(&state).await, ids.len());
        catch_up(&state, &org, CATCH_UP_BUDGET).await.expect("catch-up");
        assert_eq!(
            ids.len() - stale(&state).await,
            CATCH_UP_BUDGET,
            "the search rebuilt exactly the budget inline"
        );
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

    /// 0.6.18 HF-append-requeue (hub-perf-lead): every whole-entry rebuild
    /// names its cause, and the background catch-up publishes the backlog it
    /// works through, so production can tell whether a loop of stale entries
    /// drains. Three sessions with 8 KiB recordings have no entry; a search's
    /// catch-up with no budget hands them all to the background task. Each is
    /// rebuilt once with the cause `background_catch_up`, counted in
    /// `ah_hub_session_index_rebuilds_total`; the backlog gauges start at the
    /// three sessions and their recordings' bytes and fall to zero.
    ///
    /// Revert check: the background catch-up's rebuilds pass
    /// `RebuildCause::SearchCatchUp`, and the causes are wrong.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(catch_up_rate)]
    async fn a_background_catch_up_counts_its_rebuilds_and_its_backlog() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (state, ids, bytes) = state_with_recordings(dir.path(), "7a0c5e21", 3, 8).await;
        let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
        let counter = || {
            ah_hub_metrics::hub()
                .session_index_rebuilds_total
                .with(&["background_catch_up"])
                .get()
        };
        let counted_before = counter();
        catch_up(&state, &org, 0).await.expect("catch-up");
        wait_for_background(&state, &org).await;
        let ours = |id: &str| ids.iter().any(|ours| ours == id);
        let causes: Vec<(String, RebuildCause)> = REBUILD_CAUSES
            .lock()
            .expect("causes")
            .iter()
            .filter(|(id, _)| ours(id))
            .cloned()
            .collect();
        let mut rebuilt: Vec<&str> = causes.iter().map(|(id, _)| id.as_str()).collect();
        rebuilt.sort_unstable();
        assert_eq!(
            rebuilt,
            ids.iter().map(String::as_str).collect::<Vec<_>>(),
            "each session rebuilt once"
        );
        assert!(
            causes.iter().all(|(_, cause)| *cause == RebuildCause::BackgroundCatchUp),
            "the background catch-up's rebuilds name their cause: {causes:?}"
        );
        assert!(
            counter() - counted_before >= 3,
            "ah_hub_session_index_rebuilds_total{{cause=background_catch_up}} counted them"
        );
        let seen: Vec<(String, usize, u64)> = BACKLOG_SEEN
            .lock()
            .expect("backlog")
            .iter()
            .filter(|(id, _, _)| ours(id))
            .cloned()
            .collect();
        assert_eq!(
            seen.first().map(|(_, entries, bytes)| (*entries, *bytes)),
            Some((3, bytes)),
            "the backlog as the catch-up first read it: {seen:?}"
        );
        assert_eq!(
            seen.last().map(|(_, entries, bytes)| (*entries, *bytes)),
            Some((0, 0)),
            "the backlog drained: {seen:?}"
        );
    }

    /// HHP-M5 (I8): a live session's appends do not each update its index
    /// entry. 20 appends queued within the debounce window reach the store in
    /// at most two updates (one, unless the window closes between two
    /// queueings), carrying all 20 frames, and the queue drains.
    #[cfg(feature = "test-support")]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn appends_within_the_debounce_window_share_one_index_update() {
        let config = crate::ServerConfig {
            deployment_mode: DeploymentMode::SingleUser,
            index_recordings_on_upload: true,
            ..crate::ServerConfig::default()
        };
        let mut state = crate::mock_dependencies::MockServerDependencies::new(config)
            .await
            .expect("mock dependencies")
            .into_state();
        state.chat_history_keys = Arc::new(FixedKey);
        let session_id = "7a0c5e1e-0000-4000-8000-0000000c0042";
        sqlx::query("INSERT INTO sessions (id, status, started_at) VALUES (?, 'running', ?)")
            .bind(session_id)
            .bind("2026-11-24T20:00:00Z")
            .execute(state.db.pool())
            .await
            .expect("session row");
        let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();

        for seq in 1..=20_u32 {
            let message = serde_json::to_value(SessionEvent::log(
                ah_rest_api_contract::SessionLogLevel::Info,
                format!("append {seq}"),
                None,
                u64::from(seq),
            ))
            .expect("encode the event");
            queue_appended_frames(
                &state,
                &org,
                session_id,
                vec![frame(seq, message)],
                u64::from(seq),
            );
        }
        assert!(state.session_index.append_queued(session_id));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        while state.session_index.append_queued(session_id) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the queued frames were never flushed"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let (updates, frames) = state.session_index.index_appends(session_id);
        assert_eq!(frames, 20, "every queued frame reached the store");
        assert!(
            (1..=2).contains(&updates),
            "20 appends took {updates} index updates"
        );
    }

    /// After a failed background open the store is still not open, and a
    /// chat-history request must not open `history.sqlite` itself: that would
    /// re-run a failing SDS3 migration inside the request. The gate stays
    /// closed while the failure is recent and opens again once it ages out.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn a_recent_failed_open_keeps_requests_from_opening_the_store() {
        let config = crate::ServerConfig {
            deployment_mode: DeploymentMode::SingleUser,
            ..crate::ServerConfig::default()
        };
        let mut state = crate::mock_dependencies::MockServerDependencies::new(config)
            .await
            .expect("mock dependencies")
            .into_state();
        state.chat_history_keys = Arc::new(FixedKey);
        assert!(!is_opening(&state).await, "nothing is opening yet");
        *state.session_index.open_failure.lock().expect("lock") = Some(OpenFailure {
            at: Instant::now(),
            unavailable: false,
            message: "disk full".to_string(),
        });
        assert!(is_opening(&state).await, "a fresh failure closes the gate");
        *state.session_index.open_failure.lock().expect("lock") = Some(OpenFailure {
            at: Instant::now() - OPEN_OTHER_RETRY_AFTER - Duration::from_secs(1),
            unavailable: false,
            message: "disk full".to_string(),
        });
        assert!(
            !is_opening(&state).await,
            "an aged failure lets the next open retry"
        );
    }

    /// An upgrade of `history.sqlite` from the previous segment format never
    /// makes the session index answer "still opening"
    /// (Encrypted-Chat-History-Database.md, "A segment-format upgrade keeps
    /// search available"): the store is ready within the open's grace while
    /// records are still in the previous format, every search meanwhile
    /// finds every record, and the server rebuilds them in the background
    /// until the previous tables are gone. The store is a real SQLCipher
    /// `history.sqlite` beside a real `daemon.sqlite`, written in the
    /// previous format by that format's kept writer; the sessions are
    /// invented.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn a_segment_format_upgrade_never_makes_the_index_still_opening() {
        use ah_local_db::history::{Fts5HistoryStore, HISTORY_DATABASE_FILE_NAME};
        // Five rebuild batches (`UPGRADE_BATCH_RECORDS` is 64), each after a
        // pause of `SQLITE_WRITER_YIELD`: the rebuild outlasts the first
        // look at the store by several hundred milliseconds.
        const ENTRIES: usize = 300;
        let dir = tempfile::tempdir().expect("tempdir");
        let db = Arc::new(
            ah_local_db::Database::open_sqlite_path(
                &dir.path().join("daemon.sqlite"),
                &ah_local_db::PoolConfig::default(),
            )
            .await
            .expect("daemon.sqlite"),
        );
        let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
        let history_key = ah_local_db::history::history_database_key(
            &ah_local_db::SymmetricKey::from_bytes([0x23; 32]),
        );
        let history_path = dir.path().join(HISTORY_DATABASE_FILE_NAME);
        {
            let previous = Fts5HistoryStore::open(&history_path, history_key.clone())
                .await
                .expect("history.sqlite");
            let mut conn = db.pool().acquire().await.expect("conn");
            for n in 0..ENTRIES {
                let doc = SessionIndexDocument {
                    org_id: org.clone(),
                    session_id: format!("7a0c5e1e-0000-4000-8000-{n:012}"),
                    metadata: ah_local_db::SessionIndexMetadata {
                        title: format!("Fixture {n}"),
                        agent: "codex".to_string(),
                        created_at: "2026-11-27T10:00:00Z".to_string(),
                        updated_at: "2026-11-27T11:00:00Z".to_string(),
                        ..ah_local_db::SessionIndexMetadata::default()
                    },
                    entries: vec![ah_local_db::SessionIndexEntry {
                        event_idx: Some(1),
                        kind: ah_local_db::IndexedTurnKind::UserMessage,
                        text: format!("the okapi grazed by the river, fixture {n}"),
                        created_at: None,
                    }],
                    urls: Vec::new(),
                    source_seq: 1,
                };
                previous.replace_session_index(&mut conn, &doc).await.expect("entry");
            }
            previous
                .rewrite_in_previous_segment_format_for_tests()
                .await
                .expect("the previous format");
            previous.pool().close().await;
        }

        let config = crate::ServerConfig {
            deployment_mode: DeploymentMode::SingleUser,
            ..crate::ServerConfig::default()
        };
        let mut state = crate::mock_dependencies::MockServerDependencies::new(config)
            .await
            .expect("mock dependencies")
            .into_state();
        state.chat_history_keys = Arc::new(FixedKey);
        state.db = Arc::clone(&db);
        let store = match index_store_when_ready(&state, OPEN_GRACE).await {
            Ok(store) => store,
            Err(error) => panic!("the index was not ready within the open's grace: {error}"),
        };
        // A second connection to the same file, as another process would
        // open it, to watch the rebuild.
        let probe = Fts5HistoryStore::open(&history_path, history_key).await.expect("probe");
        let previous_left = || async {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM history_segments WHERE format = 2")
                .fetch_one(probe.pool())
                .await
                .expect("segments left")
        };
        assert!(
            previous_left().await > 0,
            "the index served before the rebuild ended"
        );
        let query = ah_local_db::SessionIndexQuery {
            query: "okapi".to_string(),
            agent: None,
            limit: ENTRIES,
        };
        let mut conn = db.pool().acquire().await.expect("conn");
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut searched_during = 0usize;
        loop {
            let pending = probe.segment_upgrade_pending().await.expect("pending");
            if let Err(error) = index_store(&state).await {
                panic!("the index answered {error} during the upgrade");
            }
            let found = store.search_session_index(&mut conn, &org, &query).await.expect("search");
            assert_eq!(found.hits.len(), ENTRIES, "every record is found");
            if !pending {
                break;
            }
            searched_during += 1;
            assert!(
                Instant::now() < deadline,
                "the background rebuild never ended"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(searched_during > 0, "searched while the upgrade ran");
        assert_eq!(previous_left().await, 0);
        let left: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = 'history_words_v2'",
        )
        .fetch_one(probe.pool())
        .await
        .expect("tables");
        assert_eq!(left, 0, "the previous word table is dropped");
        drop(conn);
        probe.pool().close().await;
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

    /// The fields an accumulator holds, comparable (its URL set's order is
    /// not).
    fn rendered(acc: &IndexAccumulator) -> String {
        format!(
            "{:?} {:?} {:?} {:?} {}",
            acc.entries, acc.urls, acc.metadata, acc.first_user_message, acc.text_bytes
        )
    }

    #[test]
    fn the_parse_prefilter_indexes_every_frame_as_before() {
        let cases: [(&str, &[u8], bool); 6] = [
            (
                "a URL",
                br#"{"type":"log","level":"info","message":"see https://example.test/a","timestamp":1}"#,
                true,
            ),
            (
                "an escaped URL",
                br#"{"type":"log","level":"info","message":"see https://example.test/b","timestamp":1}"#,
                true,
            ),
            (
                "a slash-escaped URL",
                br#"{"type":"log","level":"info","message":"see https:\/\/example.test/c","timestamp":1}"#,
                true,
            ),
            (
                "ah_import",
                br#"{"type":"log","level":"info","message":"m","timestamp":1,"ah_import":{"record":"native","native_type":"x"}}"#,
                false,
            ),
            (
                "an escaped ah_import",
                br#"{"type":"log","level":"info","message":"m","timestamp":1,"ah_import":{"record":"native","native_type":"x"}}"#,
                false,
            ),
            (
                "none of them",
                br#"{"type":"log","level":"info","message":"plain words","timestamp":1}"#,
                false,
            ),
        ];
        for (name, payload, has_url) in cases {
            let frame = IndexedFrame {
                generation: None,
                event_idx: 1,
                ts_ns: 1_760_000_000_000_000_000,
                payload: payload.to_vec(),
            };
            let mut before = IndexAccumulator::default();
            before.push_frame_with(&frame, true);
            assert_eq!(
                !before.urls.is_empty(),
                has_url,
                "{name}: the fixture finds its URL"
            );
            let mut filtered = IndexAccumulator::default();
            filtered.push_frame(&frame);
            assert_eq!(
                rendered(&filtered),
                rendered(&before),
                "a frame with {name} indexes as before"
            );
        }
        // The import record is read: its turn is a raw log, not the event's.
        let mut imported = IndexAccumulator::default();
        imported.push_frame(&IndexedFrame {
            generation: None,
            event_idx: 1,
            ts_ns: 1,
            payload: br#"{"type":"log","level":"info","message":"m","timestamp":1,"ah_import":{"record":"session_info","agent":"claude-code","cwd":"/w"}}"#.to_vec(),
        });
        assert_eq!(imported.metadata.working_directory.as_deref(), Some("/w"));
        assert!(!may_hold_url_or_import(
            br#"{"type":"log","message":"plain words"}"#
        ));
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
            generation: None,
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

    /// Log events of about `bytes` text each: `with_url` gets one distinct
    /// URL first (kept in the entry's text and URL list).
    fn log_frame(event_idx: u32, bytes: usize, url: Option<String>) -> IndexedFrame {
        let mut text = url.map(|url| format!("{url} ")).unwrap_or_default();
        let mut k = 0u64;
        while text.len() < bytes {
            text.push_str(&format!(
                "w{:x} ",
                (u64::from(event_idx) * 7919 + k * 104_729) % 1_000_003
            ));
            k += 1;
        }
        let event = SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Info,
            text,
            None,
            u64::from(event_idx) * 1_000_000,
        );
        IndexedFrame {
            generation: None,
            event_idx,
            ts_ns: 1_760_000_000_000_000_000 + u64::from(event_idx) * 1_000_000,
            payload: serde_json::to_vec(&event).expect("encode the event"),
        }
    }

    /// 0.6.18 HF-rebuild-bound (hub-perf-lead, Build G (a)): past the entry's
    /// 16 MiB text bound the accumulator keeps one item carrying the newest
    /// event, and at most the 4,096 URLs the entry keeps, where it kept an
    /// item per event and every URL; the entry it renders is the same, byte
    /// for byte (the payload its seal holds and an unseal gives back).
    ///
    /// Here 9,000 log events of 2 KiB cross the bound after about 8,200;
    /// 2,500 more follow it. Every fourth event before the bound and every
    /// event after it carries a distinct URL: 4,750 in all, about 1,850 of
    /// the 4,096 kept from events past the bound.
    ///
    /// Revert check: the accumulator keeps no item past the bound (the
    /// newest event the entry holds is then older), and the payloads differ.
    #[test]
    fn a_capped_entry_is_the_same_without_the_events_past_its_bound() {
        const BEFORE: u32 = 9_000;
        const AFTER: u32 = 2_500;
        let session_id = "7a0c5e2b-0000-4000-8000-000000000001";
        let mut bounded = IndexAccumulator::default();
        let mut unbounded = IndexAccumulator {
            unbounded_for_tests: true,
            ..IndexAccumulator::default()
        };
        let mut late_url = String::new();
        for idx in 1..=BEFORE + AFTER {
            let url = if idx > BEFORE || idx % 4 == 0 {
                Some(format!("https://example.test/e/{idx}"))
            } else {
                None
            };
            if idx == BEFORE + 100 {
                late_url = url.clone().expect("a URL");
            }
            let frame = log_frame(idx, 2_100, url);
            bounded.push_frame(&frame);
            unbounded.push_frame(&frame);
        }
        // The case is the one production met: the bound crossed, many events
        // past it, more URLs than the entry keeps.
        assert!(
            bounded.events_past_bound() > 2_500,
            "{}",
            bounded.events_past_bound()
        );
        assert!(
            unbounded.entries.len() > bounded.entries.len() + 2_500,
            "{} items unbounded, {} bounded",
            unbounded.entries.len(),
            bounded.entries.len()
        );
        // 2,250 URLs before the bound's events end, 2,500 after: 4,750.
        assert!(
            unbounded.urls.len() > SESSION_INDEX_MAX_URLS + 500,
            "{}",
            unbounded.urls.len()
        );
        assert_eq!(bounded.urls.len(), SESSION_INDEX_MAX_URLS);
        let render = |mut acc: IndexAccumulator| {
            let metadata = acc.finish_metadata(session_id);
            ah_local_db::chat_history::session_index::entry_payload_json_for_tests(
                &SessionIndexDocument {
                    org_id: "00000000-0000-0000-0000-000000000000".to_string(),
                    session_id: session_id.to_string(),
                    metadata,
                    entries: std::mem::take(&mut acc.entries),
                    urls: std::mem::take(&mut acc.urls),
                    source_seq: 7,
                },
            )
        };
        let with_bound = render(bounded);
        let without = render(unbounded);
        let first_difference = with_bound.iter().zip(&without).position(|(a, b)| a != b);
        assert!(
            with_bound == without,
            "the entries differ: {} and {} bytes, first at {first_difference:?}",
            with_bound.len(),
            without.len()
        );
        let payload: Value = serde_json::from_slice(&with_bound).expect("the payload");
        let text = payload.to_string();
        assert!(
            text.contains("\"index_truncated\":\"true\""),
            "the entry is marked truncated"
        );
        assert!(
            text.contains(&format!("\"index_last_event_idx\":\"{}\"", BEFORE + AFTER)),
            "the entry holds the newest event"
        );
        assert!(
            text.contains(&late_url),
            "a URL of an event past the bound is listed"
        );
    }

    /// 0.6.18 HF-rebuild-parse (hub-perf-lead, hff18 (3)): past the entry's
    /// text bound a rebuild does not parse events into their typed form: an
    /// event's index is all the entry keeps of it. The first event past the
    /// bound is still parsed (its kind is the item's), and so is every event
    /// while the title has no user message: a user message past the bound
    /// still titles the session.
    ///
    /// Here a user message, then 2 KiB log events past the bound and 2,000
    /// more.
    ///
    /// Revert check: parse every event (`skips_typed_parse` false): 2,000
    /// more typed parses.
    #[test]
    fn a_rebuild_does_not_parse_events_past_the_text_bound() {
        let user_input = |idx: u32, text: &str| {
            frame(
                idx,
                serde_json::to_value(SessionEvent::user_input(
                    text.to_string(),
                    "text",
                    None,
                    None,
                    u64::from(idx),
                ))
                .expect("encode the event"),
            )
        };
        let mut acc = IndexAccumulator::default();
        acc.push_frame(&user_input(1, "the title message"));
        let mut idx = 1;
        while acc.events_past_bound() == 0 {
            idx += 1;
            acc.push_frame(&log_frame(idx, 2_100, None));
        }
        let parsed_at_bound = acc.typed_parses;
        for _ in 0..2_000 {
            idx += 1;
            acc.push_frame(&log_frame(idx, 2_100, None));
        }
        assert_eq!(
            acc.typed_parses - parsed_at_bound,
            0,
            "a rebuild does not parse events past the text bound"
        );
        assert_eq!(acc.events_past_bound(), 2_001);
        assert_eq!(
            acc.entries.last().and_then(|item| item.event_idx),
            Some(idx)
        );
        assert_eq!(acc.first_user_message.as_deref(), Some("the title message"));

        // No user message before the bound: the events past it are parsed
        // until one titles the session.
        let mut untitled = IndexAccumulator::default();
        let mut idx = 0;
        while untitled.events_past_bound() < 2 {
            idx += 1;
            untitled.push_frame(&log_frame(idx, 2_100, None));
        }
        untitled.push_frame(&user_input(idx + 1, "a late title"));
        assert_eq!(untitled.first_user_message.as_deref(), Some("a late title"));
    }

    /// 0.6.18 HF-rebuild-parse (hub-perf-lead, hff18 (1)): the rebuild's
    /// memory sampler reports where the memory peaked: the largest anonymous
    /// memory, when and in which phase, the largest resident memory, and
    /// SQLite's memory in use and its high-water mark since the turn; the
    /// turn-held INFO carries them.
    ///
    /// Here the read phase holds 256 MiB, freed before the write phase.
    ///
    /// Revert check: the peak's phase not recorded (it stays `start`).
    #[tokio::test]
    #[tracing_test::traced_test]
    async fn the_rebuild_peak_sampler_reports_its_fields() {
        let sampler = RebuildPeakSampler::start(Duration::from_millis(10));
        std::thread::sleep(Duration::from_millis(50));
        sampler.enter(RebuildPhase::Read);
        let held = vec![1_u8; 256 << 20];
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(held.iter().map(|b| u64::from(*b)).sum::<u64>(), 256 << 20);
        drop(held);
        sampler.enter(RebuildPhase::Write);
        std::thread::sleep(Duration::from_millis(50));
        let peak = sampler.finish();
        assert!(peak.samples >= 5, "{peak:?}");
        if cfg!(target_os = "linux") {
            assert!(peak.anon_peak_mib >= 256, "{peak:?}");
            assert!(peak.rss_peak_mib >= peak.anon_peak_mib, "{peak:?}");
            assert_eq!(
                peak.peak_phase,
                RebuildPhase::Read,
                "the rebuild peak sampler records the peak's phase ({peak:?})"
            );
            assert!(
                peak.peak_at >= Duration::from_millis(50)
                    && peak.peak_at < Duration::from_millis(500),
                "{peak:?}"
            );
        }
        assert!(
            peak.sqlite_highwater_mib >= peak.sqlite_used_peak_mib,
            "{peak:?}"
        );

        after_whole_rebuild(
            "7a0c5e2b-0000-4000-8000-000000000002",
            RebuildCause::Finalize,
            REBUILD_TURN_HELD_LOG + Duration::from_secs(1),
            0,
            1,
            (0, 0),
            &peak,
        )
        .await;
        for field in [
            "anon_peak_mib=",
            "peak_at_s=",
            "peak_phase=",
            "rss_peak_mib=",
            "sqlite_peak_mib=",
            "sqlite_highwater_mib=",
            "samples=",
        ] {
            assert!(logs_contain(field), "the turn-held INFO has {field}");
        }
    }

    /// 0.6.18 HF-append-queue-cap (hub-perf-lead, Build G (b)): the
    /// live-append queue holds at most its bound of frame payload. An append
    /// that would cross it drops its session's queued frames and its own,
    /// schedules exactly one rebuild of that entry, which catches the entry
    /// up with the recording; another session's queued frames stay and reach
    /// its entry. Before, the queue grew with every live append for as long
    /// as the session's rebuild ran: minutes for a giant session.
    ///
    /// Here both sessions are being rebuilt (their frames wait in the
    /// queue); the bound is 16 KiB. Session B queues 2 KiB; session A
    /// queues 2 KiB frames until its append crosses the bound.
    ///
    /// Revert check: no bound (the queue takes every frame), and no rebuild
    /// is scheduled.
    #[cfg(feature = "test-support")]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(append_queue_cap)]
    async fn crossing_the_append_queue_cap_drops_only_that_sessions_frames() {
        const BOUND: usize = 16 << 10;
        let dir = tempfile::tempdir().expect("tempdir");
        let (state, ids, _) =
            state_with_recordings_indexing(dir.path(), "7a0c5e2c", 2, 8, true).await;
        let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
        let store = index_store(&state).await.expect("store");
        let writers = crate::ahr_events::AhrEventWriterRegistry::new(
            dir.path().to_path_buf(),
            ah_core::EventStoragePolicy::AhrOnly,
        );
        let recordings = RecordingsIndexStore::new(state.db.pool());
        let pool = state.db.pool();
        let root = dir.path();
        // The recording's newest event, acknowledged.
        let acknowledge = |id: String| {
            let path = events_ahr_path(root, &id);
            let recordings = &recordings;
            async move {
                let mut acc = IndexAccumulator::default();
                let last = read_recording(&path, None, &mut acc).expect("the recording");
                recordings
                    .ensure_row(&id, &path.to_string_lossy())
                    .await
                    .expect("recordings row");
                sqlx::query(
                    "UPDATE recordings_index SET acknowledged_seq = ? WHERE session_id = ?",
                )
                .bind(i64::from(last))
                .bind(&id)
                .execute(pool)
                .await
                .expect("acknowledge");
                last
            }
        };
        // One event appended to the recording, acknowledged, and its frame.
        let append = |id: String, bytes: usize| {
            let writers = &writers;
            let acknowledge = &acknowledge;
            async move {
                let mut acc = IndexAccumulator::default();
                let next = read_recording(&events_ahr_path(root, &id), None, &mut acc)
                    .expect("the recording")
                    + 1;
                let frame = log_frame(next, bytes, None);
                let event: SessionEvent = serde_json::from_slice(&frame.payload).expect("event");
                writers.append_events(&id, &[event]).expect("append");
                writers.flush_session(&id);
                let last = acknowledge(id).await;
                assert_eq!(last, next, "the frame is the recording's newest event");
                (vec![frame], u64::from(last))
            }
        };
        let stale = |state: &AppState, store: &IndexStore| {
            let (state, store, org) = (state.clone(), Arc::clone(store), org.clone());
            async move {
                backlog(
                    &state,
                    &store,
                    &org,
                    SessionIndexBacklogScope::MissingOrStale,
                    100,
                )
                .await
                .expect("backlog")
                .into_iter()
                .map(|item| item.session_id)
                .collect::<Vec<_>>()
            }
        };
        let (a, b) = (ids[0].clone(), ids[1].clone());
        for id in [&a, &b] {
            acknowledge(id.clone()).await;
            index_session_full(&state, &store, &org, id, true, RebuildCause::SearchCatchUp)
                .await
                .expect("an entry");
        }
        assert_eq!(
            stale(&state, &store).await,
            Vec::<String>::new(),
            "both entries are current"
        );

        set_append_queue_max_bytes_for_tests(BOUND);
        let rebuilding_a = Rebuilding::enter(&state.session_index, &a);
        let rebuilding_b = Rebuilding::enter(&state.session_index, &b);
        let (mut held, permits) = state.session_index.hold_rebuilds_after_snapshot();
        for _ in 0..2 {
            let (frames, seq) = append(b.clone(), 1_000).await;
            queue_appended_frames(&state, &org, &b, frames, seq);
        }
        let mut crossed = false;
        for _ in 0..64 {
            let (frames, seq) = append(a.clone(), 2_000).await;
            queue_appended_frames(&state, &org, &a, frames, seq);
            if state.session_index.rebuilds_scheduled(&a) > 0 {
                crossed = true;
                break;
            }
        }
        assert!(crossed, "session A's appends crossed the bound");
        // A's rebuild has its snapshot: hold it there.
        let snapshot_of = tokio::time::timeout(Duration::from_secs(60), held.recv())
            .await
            .expect("A's rebuild starts")
            .expect("a rebuild");
        assert_eq!(snapshot_of, a);
        let queued = |id: &str| {
            state
                .session_index
                .append_queue
                .lock()
                .expect("queue")
                .get(id)
                .map_or(0, |queued| queued.frames.len())
        };
        assert_eq!(queued(&a), 0, "A's queued frames are dropped");
        assert_eq!(
            state.session_index.rebuilds_scheduled(&b),
            0,
            "B keeps its frames"
        );
        assert!(
            state
                .session_index
                .append_queue_bytes
                .load(std::sync::atomic::Ordering::Relaxed)
                <= BOUND,
            "the queue stays within its bound"
        );
        assert!(
            stale(&state, &store).await.contains(&a),
            "A's entry is behind its recording"
        );

        // A's rebuild writes from its snapshot, which holds every dropped frame.
        permits.add_permits(1);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
        while state.session_index.rebuilds_done(&a) == 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "A's rebuild never ended"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        drop(rebuilding_a);
        drop(rebuilding_b);
        // B's frames, kept in the queue, reach its entry by its flusher.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        while state.session_index.append_queued(&b) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "B's frames were never flushed"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        set_append_queue_max_bytes_for_tests(APPEND_QUEUE_MAX_BYTES);
        assert_eq!(
            (
                state.session_index.rebuilds_scheduled(&a),
                state.session_index.rebuilds_done(&a),
                state.session_index.rebuilds_scheduled(&b),
            ),
            (1, 1, 0),
            "exactly one rebuild, of A only"
        );
        assert_eq!(
            stale(&state, &store).await,
            Vec::<String>::new(),
            "A's entry caught up with its recording (source_seq), and B's with its frames"
        );
    }

    /// A server indexing live appends, with `n` running sessions whose entries
    /// are current (built by a rebuild, recordings acknowledged).
    async fn current_entries(
        dir: &std::path::Path,
        prefix: &str,
        n: usize,
    ) -> (AppState, IndexStore, String, Vec<String>) {
        current_entries_in(dir, prefix, n, false).await
    }

    /// [`current_entries`]; with `history_file`, the entries live in a
    /// file-backed `history.sqlite` (`Fts5HistoryStore`, with its own
    /// 4-connection pool), production's store, instead of the in-memory
    /// SDS8 store the mock server's in-memory database selects.
    async fn current_entries_in(
        dir: &std::path::Path,
        prefix: &str,
        n: usize,
        history_file: bool,
    ) -> (AppState, IndexStore, String, Vec<String>) {
        let (state, ids, _) = state_with_recordings_indexing(dir, prefix, n, 8, true).await;
        let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
        if history_file {
            let history = ah_local_db::history::Fts5HistoryStore::open(
                &dir.join("history.sqlite"),
                ah_local_db::SymmetricKey::from_bytes([0x23; 32]),
            )
            .await
            .expect("history.sqlite");
            *state.session_index.store.lock().await = Some(Arc::new(history));
        }
        let store = index_store(&state).await.expect("store");
        for id in &ids {
            set_acknowledged(&state, dir, id, None).await;
            index_session_full(&state, &store, &org, id, true, RebuildCause::SearchCatchUp)
                .await
                .expect("an entry");
        }
        (state, store, org, ids)
    }

    /// Set `id`'s acknowledged sequence: `seq`, or its recording's newest event.
    async fn set_acknowledged(
        state: &AppState,
        dir: &std::path::Path,
        id: &str,
        seq: Option<u32>,
    ) -> u32 {
        let path = events_ahr_path(dir, id);
        let seq = match seq {
            Some(seq) => seq,
            None => {
                read_recording(&path, None, &mut IndexAccumulator::default()).expect("recording")
            }
        };
        RecordingsIndexStore::new(state.db.pool())
            .ensure_row(id, &path.to_string_lossy())
            .await
            .expect("recordings row");
        sqlx::query("UPDATE recordings_index SET acknowledged_seq = ? WHERE session_id = ?")
            .bind(i64::from(seq))
            .bind(id)
            .execute(state.db.pool())
            .await
            .expect("acknowledge");
        seq
    }

    async fn source_seq(state: &AppState, store: &IndexStore, org: &str, id: &str) -> Option<i64> {
        let mut tx = state.db.begin_tenant_tx(org).await.expect("tx");
        let seq = store.session_index_source_seq(tx.as_mut(), org, id).await.expect("source seq");
        tx.commit().await.expect("commit");
        seq
    }

    async fn stale_ids(state: &AppState, store: &IndexStore, org: &str) -> Vec<String> {
        backlog(
            state,
            store,
            org,
            SessionIndexBacklogScope::MissingOrStale,
            100,
        )
        .await
        .expect("backlog")
        .into_iter()
        .map(|item| item.session_id)
        .collect()
    }

    /// Queue one live frame for `id` at `idx` (its acknowledged sequence too).
    async fn live_append(state: &AppState, dir: &std::path::Path, org: &str, id: &str, idx: u32) {
        set_acknowledged(state, dir, id, Some(idx)).await;
        queue_appended_frames(
            state,
            org,
            id,
            vec![log_frame(idx, 300, None)],
            u64::from(idx),
        );
    }

    fn reset_coalescing() {
        set_coalescing_for_tests(COALESCE_ENTRY_BYTES, COALESCE_WINDOW, COALESCE_IDLE);
    }

    /// 0.6.18 HF-flush-coalesce (hub-perf-lead, hff13): a large entry's live
    /// appends update it once per window, all their frames in one update,
    /// where every debounce (500 ms) updated it before; each update of a
    /// capped entry decrypts and reseals the whole 16 MiB.
    ///
    /// Here every entry counts as large, the window is 3 s and the idle time
    /// long; the session appends every 100 ms for 5.5 s from the rebuild that
    /// wrote its entry: one update in that time (at the window's end).
    ///
    /// Revert check: no deferral, and the entry is updated per debounce.
    #[cfg(feature = "test-support")]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(coalescing)]
    async fn a_large_entry_takes_one_deferred_update_per_window() {
        set_coalescing_for_tests(1, Duration::from_secs(3), Duration::from_secs(60));
        let dir = tempfile::tempdir().expect("tempdir");
        let (state, store, org, ids) = current_entries(dir.path(), "7a0c5e4a", 1).await;
        let id = &ids[0];
        assert!(
            state.session_index.large_entries.lock().expect("large").contains_key(id),
            "the entry counts as large"
        );
        let start = read_recording(
            &events_ahr_path(dir.path(), id),
            None,
            &mut IndexAccumulator::default(),
        )
        .expect("recording");
        let mut idx = start;
        let begun = Instant::now();
        while begun.elapsed() < Duration::from_millis(5_500) {
            idx += 1;
            live_append(&state, dir.path(), &org, id, idx).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let (updates, frames) = state.session_index.index_appends(id);
        flush_all_queued_appends(&state).await;
        reset_coalescing();
        assert_eq!(
            updates, 1,
            "one deferred update per window: {updates} updates of {frames} frames in 5.5 s with a 3 s window"
        );
        assert!(
            frames >= 20,
            "the update carried the window's frames: {frames}"
        );
        assert_eq!(
            source_seq(&state, &store, &org, id).await,
            Some(i64::from(idx))
        );
    }

    /// 0.6.18 HF-flush-coalesce: a large entry's pending update is added once
    /// its session goes idle (no frame for COALESCE_IDLE), so a session that
    /// ends without a finalize is not left behind for the whole window.
    ///
    /// Here the window is 60 s and the idle time 1 s: one append, and the
    /// entry covers it within 5 s.
    ///
    /// Revert check: idleness does not end the deferral, and the update is
    /// still pending after 5 s.
    #[cfg(feature = "test-support")]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(coalescing)]
    async fn a_large_entrys_pending_update_is_flushed_when_the_session_goes_idle() {
        set_coalescing_for_tests(1, Duration::from_secs(60), Duration::from_secs(1));
        let dir = tempfile::tempdir().expect("tempdir");
        let (state, store, org, ids) = current_entries(dir.path(), "7a0c5e4b", 1).await;
        let id = &ids[0];
        let idx = read_recording(
            &events_ahr_path(dir.path(), id),
            None,
            &mut IndexAccumulator::default(),
        )
        .expect("recording")
            + 1;
        live_append(&state, dir.path(), &org, id, idx).await;
        let deadline = Instant::now() + Duration::from_secs(5);
        while source_seq(&state, &store, &org, id).await != Some(i64::from(idx))
            && Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let covered = source_seq(&state, &store, &org, id).await;
        flush_all_queued_appends(&state).await;
        reset_coalescing();
        assert_eq!(
            covered,
            Some(i64::from(idx)),
            "a pending update is flushed once the session goes idle"
        );
    }

    /// 0.6.18 HF-flush-coalesce: a graceful shutdown adds every queued frame,
    /// a large entry's deferred ones included, before the server exits
    /// (`flush_all_queued_appends`, run by `serve_with_shutdown`).
    #[cfg(feature = "test-support")]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(coalescing)]
    async fn a_graceful_shutdown_flushes_pending_updates() {
        set_coalescing_for_tests(1, Duration::from_secs(60), Duration::from_secs(60));
        let dir = tempfile::tempdir().expect("tempdir");
        let (state, store, org, ids) = current_entries(dir.path(), "7a0c5e4c", 1).await;
        let id = &ids[0];
        let before = source_seq(&state, &store, &org, id).await;
        let idx = read_recording(
            &events_ahr_path(dir.path(), id),
            None,
            &mut IndexAccumulator::default(),
        )
        .expect("recording")
            + 1;
        live_append(&state, dir.path(), &org, id, idx).await;
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        let deferred = source_seq(&state, &store, &org, id).await;
        flush_all_queued_appends(&state).await;
        let after = source_seq(&state, &store, &org, id).await;
        reset_coalescing();
        assert_eq!(deferred, before, "the large entry's update was deferred");
        assert_eq!(after, Some(i64::from(idx)), "the shutdown's flush added it");
    }

    /// 0.6.18 HF-flush-coalesce: a large entry with an update queued is
    /// current within its window, so a catch-up does not rebuild it; after a
    /// crash nothing is queued, the entry is older than its recording, and
    /// the catch-up rebuilds it.
    ///
    /// Here the crash is the queue's frames lost (a process's memory): the
    /// session is then in the backlog, and a catch-up brings it current.
    #[cfg(feature = "test-support")]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(coalescing)]
    async fn a_large_entrys_pending_update_is_lost_in_a_crash_and_the_catch_up_rebuilds_it() {
        set_coalescing_for_tests(1, Duration::from_secs(60), Duration::from_secs(60));
        let dir = tempfile::tempdir().expect("tempdir");
        let (state, store, org, ids) = current_entries(dir.path(), "7a0c5e4d", 1).await;
        let id = &ids[0];
        // The appended event is in the recording, as a live append writes it.
        let writers = crate::ahr_events::AhrEventWriterRegistry::new(
            dir.path().to_path_buf(),
            ah_core::EventStoragePolicy::AhrOnly,
        );
        let idx = read_recording(
            &events_ahr_path(dir.path(), id),
            None,
            &mut IndexAccumulator::default(),
        )
        .expect("recording")
            + 1;
        let frame = log_frame(idx, 300, None);
        let event: SessionEvent = serde_json::from_slice(&frame.payload).expect("event");
        writers.append_events(id, &[event]).expect("append");
        writers.flush_session(id);
        live_append(&state, dir.path(), &org, id, idx).await;
        let pending = stale_ids(&state, &store, &org).await;
        // The crash: the queued frames are gone.
        state.session_index.append_queue.lock().expect("queue").remove(id.as_str());
        state
            .session_index
            .append_queue_bytes
            .store(0, std::sync::atomic::Ordering::Relaxed);
        let after_crash = stale_ids(&state, &store, &org).await;
        catch_up(&state, &org, 32).await.expect("catch-up");
        let caught_up = source_seq(&state, &store, &org, id).await;
        reset_coalescing();
        assert!(
            pending.is_empty(),
            "a queued update keeps the entry out of the backlog: {pending:?}"
        );
        assert_eq!(
            after_crash,
            vec![id.clone()],
            "after a crash the entry is stale"
        );
        assert_eq!(caught_up, Some(i64::from(idx)), "the catch-up rebuilt it");
    }

    /// 0.6.18 HF-flush-bound (hub-perf-lead, hff13): at most
    /// ENTRY_UPDATES_AT_ONCE (2) live-append entry updates run at once,
    /// however many sessions append.
    ///
    /// Here six sessions append together and each update holds its permit
    /// 300 ms longer than its work: the most at once is 2 (and 2 were).
    ///
    /// Revert check: no permit, and more than 2 run at once.
    #[cfg(feature = "test-support")]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(coalescing)]
    async fn at_most_two_entry_updates_run_at_once() {
        reset_coalescing();
        let dir = tempfile::tempdir().expect("tempdir");
        let (state, _store, org, ids) = current_entries(dir.path(), "7a0c5e4e", 6).await;
        ENTRY_UPDATE_DELAY_MS.store(300, std::sync::atomic::Ordering::Relaxed);
        for id in &ids {
            let idx = read_recording(
                &events_ahr_path(dir.path(), id),
                None,
                &mut IndexAccumulator::default(),
            )
            .expect("recording")
                + 1;
            live_append(&state, dir.path(), &org, id, idx).await;
        }
        let deadline = Instant::now() + Duration::from_secs(60);
        while ids.iter().any(|id| state.session_index.append_queued(id))
            && Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        ENTRY_UPDATE_DELAY_MS.store(0, std::sync::atomic::Ordering::Relaxed);
        let peak = state
            .session_index
            .entry_update_work
            .peak
            .load(std::sync::atomic::Ordering::SeqCst);
        assert!(
            peak <= ENTRY_UPDATES_AT_ONCE,
            "at most 2 whole-entry updates at once: {peak}"
        );
        assert_eq!(peak, ENTRY_UPDATES_AT_ONCE, "the six updates overlapped");
    }

    /// 0.6.18 HF-flush-bound: an append is acknowledged without waiting for
    /// an update permit: the bound is on the flusher side only. With both
    /// permits held and six sessions' updates waiting, queueing an append
    /// still returns at once.
    #[cfg(feature = "test-support")]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(coalescing)]
    async fn appends_are_acknowledged_at_once_while_updates_wait_for_a_permit() {
        reset_coalescing();
        let dir = tempfile::tempdir().expect("tempdir");
        let (state, _store, org, ids) = current_entries(dir.path(), "7a0c5e4f", 6).await;
        let held = state
            .session_index
            .entry_updates
            .acquire_many(ENTRY_UPDATES_AT_ONCE as u32)
            .await
            .expect("permits");
        let mut slowest = Duration::ZERO;
        for round in 1..=10u32 {
            for id in &ids {
                let idx = 100_000 + round;
                let started = Instant::now();
                queue_appended_frames(
                    &state,
                    &org,
                    id,
                    vec![log_frame(idx, 300, None)],
                    u64::from(idx),
                );
                slowest = slowest.max(started.elapsed());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let waiting = state
            .session_index
            .entry_update_work
            .peak
            .load(std::sync::atomic::Ordering::SeqCst);
        drop(held);
        assert_eq!(waiting, 0, "every update waited for a permit");
        assert!(
            slowest < Duration::from_millis(50),
            "an append queues at once while updates wait: slowest {slowest:?}"
        );
    }

    /// 0.6.18 HF-flush-bound (hub-perf-lead, hff13 (a)): a flusher waiting
    /// for an update permit holds no connection of history.sqlite's pool (4
    /// connections): with both permits held and six sessions' updates
    /// waiting, six reads of the store, at once, each get a connection well
    /// within the pool's 10 s acquire timeout.
    #[cfg(feature = "test-support")]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(coalescing)]
    async fn a_flusher_waiting_for_a_permit_holds_no_history_connection() {
        reset_coalescing();
        let dir = tempfile::tempdir().expect("tempdir");
        // Production's store, with its own pool: the in-memory SDS8 store has
        // no pool of its own, and a revert could hold nothing in it.
        let (state, store, org, ids) = current_entries_in(dir.path(), "7a0c5e5a", 6, true).await;
        assert!(
            store.hold_connection_for_tests().await.is_some(),
            "the test's store has a pool of its own to exhaust"
        );
        let held = state
            .session_index
            .entry_updates
            .acquire_many(ENTRY_UPDATES_AT_ONCE as u32)
            .await
            .expect("permits");
        for id in &ids {
            queue_appended_frames(
                &state,
                &org,
                id,
                vec![log_frame(100_001, 300, None)],
                100_001,
            );
        }
        // Past the debounce: every flusher has taken its frames and waits.
        tokio::time::sleep(Duration::from_millis(1_500)).await;
        let taken: usize = ids.iter().map(|id| state.session_index.index_appends(id).0).sum();
        let started = Instant::now();
        let reads = futures::future::join_all(ids.iter().map(|id| {
            let (state, store, org) = (state.clone(), Arc::clone(&store), org.clone());
            async move {
                tokio::time::timeout(Duration::from_secs(3), source_seq(&state, &store, &org, id))
                    .await
            }
        }))
        .await;
        let took = started.elapsed();
        drop(held);
        assert_eq!(
            taken,
            ids.len(),
            "every flusher took its frames and waits for a permit"
        );
        assert!(
            reads.iter().all(Result::is_ok),
            "a flusher waiting for a permit holds no pooled connection: reads took {took:?}"
        );
    }

    /// 0.6.18 HF-release-off-runtime (observability-mgr via hub-perf-lead,
    /// hff13): a large release (freeing an entry's copies, many small blocks)
    /// and the trim after it run on the blocking pool, so a runtime worker
    /// stays on time. On hff12 a worker ran 14.8 s late while RSS fell.
    ///
    /// Here, on a one-worker runtime, a probe sleeps 10 ms at a time and
    /// records how late it wakes while six million small strings are freed
    /// and the heap trimmed: never 100 ms late.
    ///
    /// Revert check: the release runs on the calling worker, and the probe
    /// wakes late by the whole release.
    #[tokio::test(flavor = "current_thread")]
    async fn a_large_release_and_trim_leave_the_runtime_on_time() {
        let big: Vec<String> =
            (0..6_000_000u32).map(|i| format!("blk{i:08}-pad-pad-pad")).collect();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let probe = {
            let stop = Arc::clone(&stop);
            tokio::spawn(async move {
                let mut late = Duration::ZERO;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let due = Instant::now() + Duration::from_millis(10);
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    late = late.max(Instant::now().saturating_duration_since(due));
                }
                late
            })
        };
        // Let the probe start.
        tokio::time::sleep(Duration::from_millis(50)).await;
        let started = Instant::now();
        release_off_runtime(big, true).await;
        let took = started.elapsed();
        tokio::time::sleep(Duration::from_millis(50)).await;
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let late = probe.await.expect("probe");
        assert!(
            took >= Duration::from_millis(100),
            "the release was heavy enough to matter: {took:?}"
        );
        assert!(
            late < Duration::from_millis(100),
            "a runtime worker stays under 100 ms late while a large release and trim run: \
             {late:?} late, release {took:?}"
        );
    }

    /// 0.6.18 HF-flush-coalesce on production's store (hub-perf-lead,
    /// 2026-12-04): an entry in a file-backed history.sqlite pushed past the
    /// 16 MiB coalescing size (the REAL threshold, not a test's) is seen as
    /// large (Fts5HistoryStore::entry_bytes, its stored uncompressed_bytes),
    /// and its live appends then coalesce to one deferred update per window.
    /// If the store under-reported, coalescing would never engage on
    /// production.
    ///
    /// Revert check: the history.sqlite store reports 0 bytes, and the entry
    /// is not seen as large.
    #[cfg(feature = "test-support")]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(coalescing)]
    async fn a_large_history_sqlite_entry_is_seen_as_large_and_coalesces() {
        set_coalescing_for_tests(
            COALESCE_ENTRY_BYTES,
            Duration::from_secs(3),
            Duration::from_secs(60),
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let (state, store, org, ids) = current_entries_in(dir.path(), "7a0c5e8a", 1, true).await;
        let id = &ids[0];
        // Push the entry past 16 MiB of text: 9,000 log events of 2 KiB.
        let writers = crate::ahr_events::AhrEventWriterRegistry::new(
            dir.path().to_path_buf(),
            ah_core::EventStoragePolicy::AhrOnly,
        );
        let start = read_recording(
            &events_ahr_path(dir.path(), id),
            None,
            &mut IndexAccumulator::default(),
        )
        .expect("recording");
        for chunk in 0..9u32 {
            let batch: Vec<SessionEvent> = (1..=1_000u32)
                .map(|i| {
                    serde_json::from_slice(
                        &log_frame(start + chunk * 1_000 + i, 2_100, None).payload,
                    )
                    .expect("event")
                })
                .collect();
            writers.append_events(id, &batch).expect("recording");
        }
        writers.flush_session(id);
        set_acknowledged(&state, dir.path(), id, None).await;
        index_session_full(&state, &store, &org, id, true, RebuildCause::SearchCatchUp)
            .await
            .expect("a large entry");
        let bytes = store
            .session_index_entry_bytes(&state.db, &org, id)
            .await
            .expect("entry bytes")
            .unwrap_or(0);
        let large = state
            .session_index
            .large_entries
            .lock()
            .expect("large")
            .contains_key(id.as_str());
        assert!(
            bytes >= COALESCE_ENTRY_BYTES && large,
            "a large history.sqlite entry is seen as large: entry_bytes {bytes}, marked large {large}"
        );
        // Its live appends coalesce: one update in 5.5 s with a 3 s window.
        let mut idx = start + 9_000;
        let begun = Instant::now();
        while begun.elapsed() < Duration::from_millis(5_500) {
            idx += 1;
            live_append(&state, dir.path(), &org, id, idx).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let (updates, _) = state.session_index.index_appends(id);
        flush_all_queued_appends(&state).await;
        reset_coalescing();
        assert_eq!(
            updates, 1,
            "one deferred update per window through history.sqlite: {updates}"
        );
    }

    /// 0.6.18 HF-append-requeue (hub-perf-lead, hff16): a live-append update
    /// that fails transiently (here: no pooled connection of history.sqlite
    /// within its 10 s acquire timeout, every connection held) puts its
    /// frames back and retries after a backoff; once the pool is free the
    /// entry is current, and no rebuild was scheduled. A dropped update used
    /// to leave the entry stale for a catch-up to rebuild WHOLE, which on
    /// production fed long rebuild holds.
    ///
    /// Revert check: the frames are dropped on any failure, and the entry
    /// went stale.
    #[cfg(feature = "test-support")]
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::serial(coalescing)]
    async fn a_transient_update_failure_leaves_the_entry_current_with_no_rebuild() {
        reset_coalescing();
        let dir = tempfile::tempdir().expect("tempdir");
        let (state, store, org, ids) = current_entries_in(dir.path(), "7a0c5e9a", 1, true).await;
        let id = &ids[0];
        let idx = read_recording(
            &events_ahr_path(dir.path(), id),
            None,
            &mut IndexAccumulator::default(),
        )
        .expect("recording")
            + 1;
        // Every connection of history.sqlite's pool (4) held past the acquire
        // timeout: the update fails with a pool timeout.
        let mut held = Vec::new();
        for _ in 0..4 {
            held.push(store.hold_connection_for_tests().await.expect("a pooled connection"));
        }
        let pool_failures = || {
            ah_hub_metrics::hub()
                .history_write_failures_total
                .with(&["append", "pool"])
                .get()
        };
        let failures_before = pool_failures();
        live_append(&state, dir.path(), &org, id, idx).await;
        let deadline = Instant::now() + Duration::from_secs(40);
        while pool_failures() <= failures_before {
            assert!(
                Instant::now() < deadline,
                "the update never failed on the held pool"
            );
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let requeued = !state.session_index.append_backoff.lock().expect("backoff").is_empty();
        drop(held);
        let deadline = Instant::now() + Duration::from_secs(60);
        while source_seq(&state, &store, &org, id).await != Some(i64::from(idx))
            && Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let covered = source_seq(&state, &store, &org, id).await;
        let stale = stale_ids(&state, &store, &org).await;
        assert!(
            covered == Some(i64::from(idx)) && stale.is_empty(),
            "a transient update failure must not leave the entry behind; the entry went stale: \
             covers {covered:?}, wanted {idx}; stale {stale:?}"
        );
        assert!(requeued, "the failed update was requeued with a backoff");
        assert_eq!(
            state.session_index.rebuilds_scheduled(id),
            0,
            "no rebuild was scheduled"
        );
    }
}
