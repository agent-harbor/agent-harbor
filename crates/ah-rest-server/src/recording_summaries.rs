// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Recording summaries kept as recordings are written
//! (`specs/Session-Activity-States.md` § "Recording summaries are kept as
//! recordings are written"; agent-harbor#673).
//!
//! The session list and the inbox read what a session's recording says (its
//! status, activity and wait state, agent, model and prompt) from the
//! session's `recording_summaries` row ([`ah_local_db::RecordingSummaries`]),
//! never from its `events.ahr`. Before, every `GET /api/v1/sessions` decoded
//! the recording of every session it listed.
//!
//! [`RecordingSummaryMaintainer`] keeps the rows:
//!
//! * The writer registry tells it of every change to a session's recording
//!   (the release of the session's events lock,
//!   [`crate::ahr_events::AhrEventWriterRegistry::set_recording_summaries`]).
//!   It then folds the blocks appended since the row's position into the
//!   row's fold ([`SessionEventsTail::resume`]). One fold per session at a
//!   time; a change during a fold makes one more fold after it. Folds decode
//!   on the blocking pool, [`FOLDS_AT_ONCE`] at a time, and no request waits
//!   for one.
//! * The rows of the folds that finished decoding are written together: one
//!   writer task writes every row queued by then in one transaction, each
//!   session's statements under its own savepoint, and commits once (Hub
//!   Hot-Path Performance HHP-M5, audit row I10: a commit per fold was an
//!   fsync per append burst of every session, on the SQLite writer the
//!   recordings' high-water marks commit on). A session whose wait-state row
//!   changed meanwhile rolls back to its savepoint and folds again; the
//!   others' rows commit.
//! * A recording that is not the one the row followed (another file, shorter,
//!   other first bytes or other bytes before the row's offset) is folded
//!   again from its start, and a gone or deleted one loses its row.
//! * The backfill ([`RecordingSummaryMaintainer::backfill`]), at start-up and
//!   every [`RESCAN_INTERVAL`], folds every recording whose row is missing,
//!   follows another file, has another length or modification time, or was
//!   written by an older [`FOLD_VERSION`]: the recordings written before the
//!   rows existed, and changes whose notification was lost.
//!
//! A fold that began reading a recording before a re-import truncated it must
//! not leave the old recording's row: the registry counts truncations per
//! session ([`RecordingSummaryMaintainer::truncated`]), and a fold keeps its
//! row only if none was counted since it began reading, checked before the
//! write and again after it, which may have waited for the re-import's
//! transaction. Only the registry this maintainer is installed in counts: a
//! truncation by another process sharing the recordings directory is noticed
//! by the stored position's checks alone.
//!
//! Only a single-user server lists sessions from their recordings, so only
//! one keeps the rows ([`start`]).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use ah_domain_types::agent::AgentChoice;
use ah_local_db::{RecordingSummaries, RecordingSummaryRecord};
use ah_rest_api_contract::SessionStatus;
use ah_rest_api_contract::types::SessionActivity;
use chrono::{DateTime, SecondsFormat, Utc};
use tracing::{debug, warn};

use crate::ahr_events::{self, SessionEventsTail, TailBlock, TailPosition};
use crate::handlers::sessions::LegacySessionEventSummary;
use crate::state::AppState;

/// The version of the fold's rules. Raise it when the fold
/// ([`LegacySessionEventSummary::observe`]) or what a row holds changes: the
/// backfill then folds every recording again from its start.
///
/// Version 3 (milestone M16) stopped keeping the wait ([`crate::inbox::WaitFold`]):
/// each session's wait is its persisted wait-state row ([`crate::wait_state`]),
/// which the readers copy.
pub const FOLD_VERSION: i64 = 3;

/// The oldest fold version whose rows are current under this one: a fold
/// resumes from such a row and the backfill leaves it as it is, and the row
/// is written at [`FOLD_VERSION`] when its recording next changes. Raise it
/// to [`FOLD_VERSION`] only when a bump changes what the blocks already
/// folded mean; a bump that changes only what a row keeps leaves it.
/// Version 2 differs from 3 only by the wait its fold state kept, which a
/// version 3 fold ignores ([`FoldState`] reads a version 2 state as it is).
/// Before this, the 2 -> 3 bump folded every recording again from its first
/// block: each live session's at its first append after the start, two at a
/// time and unpaced, and every other one by the backfill. On 25.3
/// (2026-11-30, about 29,500 recordings under a two-core quota) those
/// decodes took the hub's whole CPU.
pub const FOLD_COMPATIBLE_FROM: i64 = 2;

/// Whether a row of `fold_version` is current ([`FOLD_COMPATIBLE_FROM`]).
fn fold_current(fold_version: i64) -> bool {
    (FOLD_COMPATIBLE_FROM..=FOLD_VERSION).contains(&fold_version)
}

/// How many recordings are decoded at once, at most, on the blocking pool,
/// where the session event streams and the history loads decode too. Their
/// rows are written by the fold writer, outside this limit.
pub const FOLDS_AT_ONCE: usize = 2;

/// How many recordings are decoded at once on a host whose runtime may use
/// `parallelism` CPUs (`available_parallelism`, which honours a CPU quota):
/// one where there are two or fewer, so the decodes never take every CPU
/// the async workers have, else [`FOLDS_AT_ONCE`].
fn folds_at_once(parallelism: Option<usize>) -> usize {
    match parallelism {
        Some(cpus) if cpus <= 2 => 1,
        _ => FOLDS_AT_ONCE,
    }
}

/// How often the backfill compares every recording with its row.
pub const RESCAN_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// How many recordings a backfill folds between two passive WAL checkpoints
/// ([`RecordingSummaryMaintainer::backfill`]).
pub const BACKFILL_BATCH: usize = 64;

/// How often a backfill looks whether the fold it asked for has ended.
const BACKFILL_POLL: Duration = Duration::from_millis(5);

/// How many sessions' usage folds the maintainer keeps in memory (HHP-M2
/// L1): the sessions it folded lately, the active ones among them. A fold of
/// a session whose usage fold is not in memory restores it from the row
/// (`usage_fold` and `usage_window`), without reading the recording.
pub const USAGE_LEDGERS_KEPT: usize = 256;

/// How many of a session's most recent usage request ids its usage fold
/// keeps ([`UsageFoldState`]): a retransmitted usage record is counted once,
/// and a better record of its request in place of the earlier one, while
/// that request is among them. Retransmits come near the tail (a recorder
/// sending again after a reconnect), so the window is bounded, not the
/// session's whole history.
pub const USAGE_WINDOW: usize = 256;

/// A usage fill of a recording at least this long says its start at INFO,
/// a smaller one at DEBUG (S4): many fills are of short recordings, and
/// every long one is in the INFO log from its start.
const USAGE_FILL_START_INFO_BYTES: u64 = 64 * 1024 * 1024;

/// [`USAGE_FILL_START_INFO_BYTES`], which a test sets smaller.
#[cfg(test)]
static USAGE_FILL_START_INFO_BYTES_FOR_TESTS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(USAGE_FILL_START_INFO_BYTES);

fn usage_fill_start_info_bytes() -> u64 {
    #[cfg(test)]
    {
        USAGE_FILL_START_INFO_BYTES_FOR_TESTS.load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(not(test))]
    {
        USAGE_FILL_START_INFO_BYTES
    }
}

/// A recording's length in a log line: its bytes, or `unknown` when it could
/// not be read.
struct RecordingBytes(Option<u64>);

impl std::fmt::Display for RecordingBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some(bytes) => write!(f, "{bytes}"),
            None => f.write_str("unknown"),
        }
    }
}

/// The pause between two background usage fills, each one recording folded
/// from its start: the fill never takes more than one recording at a time.
pub const USAGE_FILL_GAP: Duration = Duration::from_millis(250);

/// The most sessions waiting for a usage fill; more are dropped and asked
/// for again by the next list or append that needs them. A sidebar shows 200
/// rows every 5 s: a page of rows without a usage fold must not queue 200
/// whole-recording decodes each time.
pub const USAGE_FILL_QUEUE_MAX: usize = 64;

/// How long after a session's fill began it is not asked for again: a fill
/// that failed, or a recording that has no usage fold to make, is not
/// retried by every poll of the page that shows it.
pub const USAGE_FILL_RETRY_AFTER: Duration = Duration::from_secs(10 * 60);

/// Keeps each recording's summary row as the recording is written (module
/// docs).
pub struct RecordingSummaryMaintainer {
    pool: sqlx::AnyPool,
    recordings_dir: PathBuf,
    /// Where folds are spawned: a notification can come from any thread
    /// that writes a recording, including the blocking pool's.
    runtime: tokio::runtime::Handle,
    /// The sessions with a fold queued or running, each with whether a
    /// change arrived since that fold started.
    folding: Mutex<HashMap<String, bool>>,
    folds: tokio::sync::Semaphore,
    /// The sessions the backfill asked to fold, which alone may fold a
    /// recording again from its start over a row of a version that is not
    /// current ([`fold_current`]). Taken by the session's next fold.
    refold_allowed: Mutex<HashSet<String>>,
    /// Held across a fold's check for the deletion marker and its row write,
    /// and across [`forget`]'s removal of a row: a fold that read the
    /// recording before its session was deleted cannot write the row back
    /// after the deletion removed it.
    row_writes: tokio::sync::Mutex<()>,
    /// How many truncations (re-imports) of each session's recording the
    /// registry made, so far: a fold that read a recording before one does not
    /// keep its row ([`Self::write_fold`]). Only truncated sessions have an
    /// entry.
    truncations: Mutex<HashMap<String, u64>>,
    /// Called once after a fold wrote its row, before it checks for a
    /// truncation: lets a test make one happen there.
    #[cfg(test)]
    after_row_write: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Each backfill fold, in order, with how many folds were queued or
    /// running when it began ([`Self::backfill`]).
    #[cfg(test)]
    backfill_folds: Mutex<Vec<(String, usize)>>,
    /// Makes the wait-state write of every fold fail ([`Self::fail_wait_state_writes`]).
    #[cfg(test)]
    fail_wait_state: std::sync::atomic::AtomicBool,
    /// Woken after a fold changed what a session waits on (its wait-state
    /// row's wait: [`crate::wait_state::wait_changed`]): the inbox's change
    /// signal ([`crate::inbox::InboxTracker::change_signal`]), so the
    /// cache-expiry notifier and the evaluation scheduler re-read the inbox
    /// when a recording parks or releases a session.
    wait_changed: Mutex<Option<Arc<tokio::sync::Notify>>>,
    /// The roster of active sessions (HHP-M3, [`crate::roster`]): told of
    /// every summary row after its transaction commits.
    roster: Option<Arc<crate::active_session::ActiveSessions>>,
    /// Told when [`Self::folding`] empties, for [`Self::settle`].
    settled: tokio::sync::Notify,
    /// How many transactions wrote fold rows ([`Self::fold_commits`]).
    fold_commits: std::sync::atomic::AtomicU64,
    /// The rows waiting for the fold writer ([`Self::write_row`]).
    rows: Mutex<RowQueue>,
    /// Told when the maintainer is dropped, which ends the backfill task.
    dropped: Arc<tokio::sync::Notify>,
    /// The usage ledgers of the sessions folded lately, each at the file
    /// identity and offset it was folded to ([`USAGE_LEDGERS_KEPT`]): a fold
    /// that resumes at that position folds the appended usage records into
    /// it, so a session's list cost is kept as its recording grows (HHP-M2
    /// L1).
    usage_ledgers: Mutex<UsageLedgers>,
    /// The sessions waiting for a background usage fill, the ones that
    /// append first ([`Self::want_usage`]).
    usage_fill: Mutex<UsageFillQueue>,
    /// Told when a session joins [`Self::usage_fill`].
    usage_fill_wake: Arc<tokio::sync::Notify>,
    /// The sessions whose next fold folds their recording from its start, to
    /// fill their usage fold.
    usage_wanted: Mutex<HashSet<String>>,
}

/// A session's usage ledger at the position it was folded to.
#[derive(Debug, Clone)]
pub(crate) struct UsageLedgerAt {
    file_identity: String,
    offset: i64,
    state: UsageFoldState,
}

/// A session's usage totals: what its list cost is made of
/// (`ah_llm_cost::session_cost::CostPair`), and the gap markers counted.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct UsageTotals {
    api_usd: f64,
    real_usd: f64,
    without_real: u64,
    requests: u64,
    gaps: u64,
}

/// `recording_summaries.usage_fold`: the totals and the recording position
/// they were folded to.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct StoredUsageFold {
    file_identity: String,
    offset: i64,
    #[serde(flatten)]
    totals: UsageTotals,
}

/// One request of [`UsageFoldState::recent`]: its id, the quality of the
/// record counted for it (from a proxy, not estimated), and what that record
/// added to the totals (API-equivalent USD, real USD, no real figure).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct RecentRequest(String, bool, bool, f64, f64, bool);

/// A session's usage fold (HHP-M2 L1): its totals, and its most recent
/// request ids ([`USAGE_WINDOW`]). The same figures as the usage summary's
/// ledger (`ah_llm_cost::live_usage::UsageLedger`), which counts each request
/// once and a better record of it in place of the earlier one, as long as
/// the duplicate's request is among the recent ones.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct UsageFoldState {
    totals: UsageTotals,
    recent: VecDeque<RecentRequest>,
}

impl UsageFoldState {
    /// Count `event`, a usage record, with `table`'s prices. Returns whether
    /// the recent request ids changed.
    pub(crate) fn count(
        &mut self,
        event: &ah_rest_api_contract::SessionEvent,
        table: &ah_llm_cost::PriceTable,
    ) -> bool {
        use ah_llm_cost::live_usage::UsageSource;
        use ah_llm_cost::session_cost::CostChoice;
        let ah_rest_api_contract::SessionEvent::LlmUsage(event) = event else {
            return false;
        };
        let record = ah_llm_usage::usage_record(event);
        if record.source == UsageSource::Gap {
            self.totals.gaps += 1;
            return false;
        }
        let cost = ah_llm_cost::session_cost::request_cost(&record, table);
        let api = cost.value(CostChoice::ApiEquivalent);
        let real = cost.value(CostChoice::Real);
        let without_real = cost.real.is_none() && cost.api_equivalent.is_some();
        let (proxy, exact) = (record.source.is_proxy(), !record.estimated);
        if record.request_id.is_empty() {
            self.add(api, real, without_real);
            self.totals.requests += 1;
            return false;
        }
        if let Some(counted) = self.recent.iter_mut().find(|counted| counted.0 == record.request_id)
        {
            if (proxy, exact) <= (counted.1, counted.2) {
                return false;
            }
            let (old_api, old_real, old_without_real) = (counted.3, counted.4, counted.5);
            *counted = RecentRequest(record.request_id, proxy, exact, api, real, without_real);
            self.totals.api_usd -= old_api;
            self.totals.real_usd -= old_real;
            self.totals.without_real -= u64::from(old_without_real);
            self.add(api, real, without_real);
            return true;
        }
        self.add(api, real, without_real);
        self.totals.requests += 1;
        self.recent.push_back(RecentRequest(
            record.request_id,
            proxy,
            exact,
            api,
            real,
            without_real,
        ));
        if self.recent.len() > USAGE_WINDOW {
            self.recent.pop_front();
        }
        true
    }

    fn add(&mut self, api: f64, real: f64, without_real: bool) {
        self.totals.api_usd += api;
        self.totals.real_usd += real;
        self.totals.without_real += u64::from(without_real);
    }

    /// The session's list cost; `None` without a usage source (no request
    /// and no gap marker counted, and not `announced` by a remote proxy).
    pub(crate) fn list_cost(
        &self,
        announced: bool,
    ) -> Option<ah_rest_api_contract::SessionListCost> {
        let totals = &self.totals;
        (announced || totals.requests > 0 || totals.gaps > 0).then(|| {
            ah_rest_api_contract::SessionListCost {
                api_equivalent_micro_usd: crate::usage_summary::micro_usd(totals.api_usd),
                real_micro_usd: crate::usage_summary::micro_usd(totals.real_usd),
                real_approximate: totals.without_real > 0,
            }
        })
    }

    fn stored_fold(&self, file_identity: &str, offset: i64) -> String {
        serde_json::to_string(&StoredUsageFold {
            file_identity: file_identity.to_string(),
            offset,
            totals: self.totals.clone(),
        })
        .unwrap_or_default()
    }

    fn window_json(&self) -> String {
        serde_json::to_string(&self.recent).unwrap_or_default()
    }

    /// The usage fold a row stores, when it is at the row's own position
    /// (`file_identity`, `offset`) and its window parses.
    fn restored(
        usage_fold: Option<&str>,
        usage_window: Option<&str>,
        file_identity: &str,
        offset: i64,
    ) -> Option<Self> {
        let stored: StoredUsageFold = serde_json::from_str(usage_fold?).ok()?;
        if stored.file_identity != file_identity || stored.offset != offset {
            return None;
        }
        let recent = serde_json::from_str(usage_window.unwrap_or("[]")).ok()?;
        Some(Self {
            totals: stored.totals,
            recent,
        })
    }
}

/// The usage records of `block_events` counted into `state`: the agent
/// messages whose payload is a `llm_usage` event, picked out by their tag and
/// the start of their payload, so no other record is decoded. Returns
/// whether the recent request ids changed.
fn fold_usage_records(
    block_events: &[ah_recorder::ahr_events::AhrEvent],
    state: &mut UsageFoldState,
    table: &ah_llm_cost::PriceTable,
) -> bool {
    const USAGE_PREFIX: &[u8] = br#"{"type":"llm_usage","#;
    let mut changed = false;
    for ahr_event in block_events {
        let ah_recorder::ahr_events::AhrEvent::AgentEvent {
            event_kind_tag,
            payload,
            ..
        } = ahr_event
        else {
            continue;
        };
        if *event_kind_tag != ah_recorder::format::EVENT_TAG_AGENT_MESSAGE
            || !payload.starts_with(USAGE_PREFIX)
        {
            continue;
        }
        if let Ok(event) = serde_json::from_slice::<ah_rest_api_contract::SessionEvent>(payload) {
            changed |= state.count(&event, table);
        }
    }
    changed
}

/// What a fold starts a session's usage from (HHP-M2 L1).
struct UsageInput {
    /// The usage fold at the stored row's position: the maintainer's, or
    /// the row's own. `None`: the row has none there.
    ledger: Option<UsageFoldState>,
    /// Fold the recording from its start to fill the usage fold (a
    /// background fill, [`RecordingSummaryMaintainer::fill_usage`]).
    from_start: bool,
}

/// [`RecordingSummaryMaintainer::usage_ledgers`]: at most
/// [`USAGE_LEDGERS_KEPT`], the least recently used one let go first.
#[derive(Debug, Default)]
struct UsageLedgers {
    by_session: HashMap<String, (UsageLedgerAt, u64)>,
    uses: u64,
}

impl UsageLedgers {
    fn keep(&mut self, session_id: &str, ledger: UsageLedgerAt) {
        self.uses += 1;
        self.by_session.insert(session_id.to_string(), (ledger, self.uses));
        if self.by_session.len() > USAGE_LEDGERS_KEPT {
            let oldest = self
                .by_session
                .iter()
                .min_by_key(|(_, (_, used))| *used)
                .map(|(session_id, _)| session_id.clone());
            if let Some(oldest) = oldest {
                self.by_session.remove(&oldest);
            }
        }
    }

    /// The ledger of `session_id` if it was folded to `file_identity` at
    /// `offset`, taken out for a fold that resumes there.
    fn take(
        &mut self,
        session_id: &str,
        file_identity: &str,
        offset: i64,
    ) -> Option<UsageFoldState> {
        let (ledger, _) = self.by_session.remove(session_id)?;
        (ledger.file_identity == file_identity && ledger.offset == offset).then_some(ledger.state)
    }

    fn snapshot(&self, session_id: &str) -> Option<UsageLedgerAt> {
        self.by_session.get(session_id).map(|(ledger, _)| ledger.clone())
    }
}

/// [`RecordingSummaryMaintainer::usage_fill`]: the sessions waiting, each
/// once, and when each recent fill began ([`USAGE_FILL_RETRY_AFTER`]).
#[derive(Debug, Default)]
struct UsageFillQueue {
    order: VecDeque<String>,
    queued: HashSet<String>,
    began: HashMap<String, Instant>,
    /// How many fills of each session began (tests).
    #[cfg(test)]
    fills: HashMap<String, u32>,
}

impl Drop for RecordingSummaryMaintainer {
    fn drop(&mut self) {
        // A stored permit: the backfill task may not be waiting yet.
        self.dropped.notify_one();
    }
}

impl std::fmt::Debug for RecordingSummaryMaintainer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordingSummaryMaintainer")
            .field("recordings_dir", &self.recordings_dir)
            .finish_non_exhaustive()
    }
}

/// Start keeping the recording summaries of `state`'s server, when it lists
/// sessions from their recordings (a single-user server with a recordings
/// directory, read-only replay servers included, whose lists read the rows
/// too): install the maintainer in the writer registry and start the
/// backfill, now and every [`RESCAN_INTERVAL`]. The backfill task ends when
/// the maintainer is dropped with the registry, so it needs no abort handle.
/// Returns whether this call started it.
pub fn start(state: &AppState) -> bool {
    if !crate::handlers::sessions::allow_unscoped_sessions(state) {
        return false;
    }
    let Some(registry) = state.ahr_event_writers.as_ref() else {
        return false;
    };
    let maintainer = Arc::new(RecordingSummaryMaintainer::new(
        state.db.pool().clone(),
        registry.recordings_dir().to_path_buf(),
        tokio::runtime::Handle::current(),
        state.session_store.active_sessions(),
    ));
    maintainer.wake_on_wait_change(state.inbox.change_signal());
    if !registry.set_recording_summaries(Arc::clone(&maintainer)) {
        return false;
    }
    let dropped = Arc::clone(&maintainer.dropped);
    tokio::spawn(ah_hub_metrics::in_background(
        ah_hub_metrics::Job::UsageFill,
        RecordingSummaryMaintainer::fill_usage(Arc::downgrade(&maintainer), Arc::clone(&dropped)),
    ));
    let maintainer = Arc::downgrade(&maintainer);
    tokio::spawn(async move {
        loop {
            let Some(current) = maintainer.upgrade() else {
                return;
            };
            // HHP-M1: timed as `summary_fold`, logged when over 1 s.
            if let Err(error) = ah_hub_metrics::time_job(
                ah_hub_metrics::Job::SummaryFold,
                // Its acquires are the backfill's (HHP-M6).
                ah_hub_metrics::in_background(
                    ah_hub_metrics::Job::StartupBackfill,
                    current.backfill(),
                ),
            )
            .await
            {
                warn!("comparing the recordings with their summaries failed: {error:#}");
            }
            drop(current);
            tokio::select! {
                () = tokio::time::sleep(RESCAN_INTERVAL) => {}
                () = dropped.notified() => return,
            }
        }
    });
    true
}

impl RecordingSummaryMaintainer {
    /// A maintainer of the summaries in `pool` of the recordings in
    /// `recordings_dir`, spawning its folds on `runtime`, telling `roster`
    /// (when given) of every row it commits.
    pub fn new(
        pool: sqlx::AnyPool,
        recordings_dir: PathBuf,
        runtime: tokio::runtime::Handle,
        roster: Option<Arc<crate::active_session::ActiveSessions>>,
    ) -> Self {
        Self {
            pool,
            recordings_dir,
            runtime,
            folding: Mutex::new(HashMap::new()),
            folds: tokio::sync::Semaphore::new(folds_at_once(
                std::thread::available_parallelism().ok().map(usize::from),
            )),
            refold_allowed: Mutex::new(HashSet::new()),
            row_writes: tokio::sync::Mutex::new(()),
            truncations: Mutex::new(HashMap::new()),
            #[cfg(test)]
            after_row_write: Mutex::new(None),
            #[cfg(test)]
            backfill_folds: Mutex::new(Vec::new()),
            #[cfg(test)]
            fail_wait_state: std::sync::atomic::AtomicBool::new(false),
            wait_changed: Mutex::new(None),
            roster,
            settled: tokio::sync::Notify::new(),
            fold_commits: std::sync::atomic::AtomicU64::new(0),
            rows: Mutex::new(RowQueue::default()),
            dropped: Arc::new(tokio::sync::Notify::new()),
            usage_ledgers: Mutex::new(UsageLedgers::default()),
            usage_fill: Mutex::new(UsageFillQueue::default()),
            usage_fill_wake: Arc::new(tokio::sync::Notify::new()),
            usage_wanted: Mutex::new(HashSet::new()),
        }
    }

    /// Ask for `session_id`'s usage to be folded from its recording's start
    /// in the background ([`Self::fill_usage`]): ahead of the others when
    /// `urgent` (a session that appends), else after them (a listed one).
    /// Never blocks.
    pub(crate) fn want_usage(&self, session_id: &str, urgent: bool) {
        let mut fill = self.usage_fill.lock().unwrap_or_else(|poison| poison.into_inner());
        if fill.queued.contains(session_id)
            || fill
                .began
                .get(session_id)
                .is_some_and(|began| began.elapsed() < USAGE_FILL_RETRY_AFTER)
        {
            return;
        }
        if fill.queued.len() >= USAGE_FILL_QUEUE_MAX {
            // A session that appends goes ahead of a listed one, which is
            // dropped and asked for again by a later page.
            if !urgent {
                return;
            }
            let Some(dropped) = fill.order.pop_back() else {
                return;
            };
            fill.queued.remove(&dropped);
        }
        fill.queued.insert(session_id.to_string());
        if urgent {
            fill.order.push_front(session_id.to_string());
        } else {
            fill.order.push_back(session_id.to_string());
        }
        drop(fill);
        self.usage_fill_wake.notify_one();
    }

    /// Let go of every usage fold held in memory, as a restart does (tests).
    #[cfg(test)]
    pub(crate) fn forget_usage_ledgers(&self) {
        *self.usage_ledgers.lock().unwrap_or_else(|poison| poison.into_inner()) =
            UsageLedgers::default();
    }

    /// How many usage fills of `session_id` began (tests).
    #[cfg(test)]
    pub(crate) fn usage_fills_of(&self, session_id: &str) -> u32 {
        let fill = self.usage_fill.lock().unwrap_or_else(|poison| poison.into_inner());
        fill.fills.get(session_id).copied().unwrap_or(0)
    }

    /// The usage ledger the maintainer holds for `session_id`, if any.
    pub(crate) fn usage_ledger(&self, session_id: &str) -> Option<UsageLedgerAt> {
        self.usage_ledgers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .snapshot(session_id)
    }

    /// Fill the usage folds [`Self::want_usage`] asked for, one recording at
    /// a time, until the maintainer is dropped: each is folded from its
    /// recording's start by the session's ordinary fold (so it never races
    /// another fold of the session), on the blocking pool like every fold,
    /// with [`USAGE_FILL_GAP`] between two. Nothing holds a database
    /// connection while a recording is decoded: the fold reads its row, then
    /// decodes, then writes in one short transaction.
    async fn fill_usage(maintainer: std::sync::Weak<Self>, dropped: Arc<tokio::sync::Notify>) {
        loop {
            let Some(current) = maintainer.upgrade() else {
                return;
            };
            let (next, queued) = {
                let mut fill =
                    current.usage_fill.lock().unwrap_or_else(|poison| poison.into_inner());
                let next = fill.order.pop_front();
                let queued = fill.order.len();
                if let Some(session_id) = &next {
                    fill.queued.remove(session_id);
                    fill.began.insert(session_id.clone(), Instant::now());
                    if fill.began.len() > 4 * USAGE_FILL_QUEUE_MAX {
                        fill.began.retain(|_, began| began.elapsed() < USAGE_FILL_RETRY_AFTER);
                    }
                    #[cfg(test)]
                    {
                        *fill.fills.entry(session_id.clone()).or_default() += 1;
                    }
                }
                (next, queued)
            };
            let Some(session_id) = next else {
                // Waits without holding the maintainer, so that dropping it
                // ends this task.
                let wake = Arc::clone(&current.usage_fill_wake);
                drop(current);
                // `dropped` holds one permit, which the backfill task may
                // take: the periodic look at the maintainer ends this one.
                tokio::select! {
                    () = wake.notified() => continue,
                    () = dropped.notified() => return,
                    () = tokio::time::sleep(Duration::from_secs(30)) => continue,
                }
            };
            current
                .usage_wanted
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .insert(session_id.clone());
            // Said when it starts too: a fill of a long recording takes
            // minutes, and its end line was the only one (S4, home-pc
            // 2026-12-06). The level comes from the size, the only measure
            // of its length known before it runs.
            let recording_bytes = std::fs::metadata(ahr_events::events_ahr_path(
                &current.recordings_dir,
                &session_id,
            ))
            .ok()
            .map(|metadata| metadata.len());
            if recording_bytes.is_some_and(|bytes| bytes >= usage_fill_start_info_bytes()) {
                tracing::info!(
                    session_id = %session_id,
                    recording_bytes = %RecordingBytes(recording_bytes),
                    queued,
                    "filling a session's usage fold from its recording"
                );
            } else {
                debug!(
                    session_id = %session_id,
                    recording_bytes = %RecordingBytes(recording_bytes),
                    queued,
                    "filling a session's usage fold from its recording"
                );
            }
            let started = Instant::now();
            current.notify(&session_id);
            while current
                .folding
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .contains_key(&session_id)
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            current
                .usage_wanted
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .remove(&session_id);
            let elapsed = started.elapsed();
            if elapsed >= Duration::from_secs(1) {
                tracing::info!(
                    session_id = %session_id,
                    elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
                    recording_bytes = %RecordingBytes(recording_bytes),
                    "filled a session's usage fold from its recording"
                );
            } else {
                debug!(
                    session_id = %session_id,
                    elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
                    recording_bytes = %RecordingBytes(recording_bytes),
                    "filled a session's usage fold from its recording"
                );
            }
            drop(current);
            tokio::select! {
                () = tokio::time::sleep(USAGE_FILL_GAP) => {}
                () = dropped.notified() => return,
            }
        }
    }

    /// [`crate::wait_state::advance_recording_reporting_in_tx`] in the
    /// fold's transaction (a test can make it fail,
    /// [`Self::fail_wait_state_writes`]).
    async fn advance_wait_state(
        &self,
        tx: &mut sqlx::AnyConnection,
        session_id: &str,
        wait: &crate::wait_state::RecordingBlocks,
        status: Option<SessionStatus>,
    ) -> anyhow::Result<Option<bool>> {
        #[cfg(test)]
        if self.fail_wait_state.load(std::sync::atomic::Ordering::SeqCst) {
            anyhow::bail!("an injected wait-state failure");
        }
        crate::wait_state::advance_recording_reporting_in_tx(tx, session_id, wait, status.as_ref())
            .await
    }

    /// Make every later wait-state write of a fold fail (tests of the
    /// summary's independence from it).
    #[cfg(test)]
    pub(crate) fn fail_wait_state_writes(&self, fail: bool) {
        self.fail_wait_state.store(fail, std::sync::atomic::Ordering::SeqCst);
    }

    /// How many transactions have written fold rows so far: each is one
    /// SQLite commit (an fsync under `synchronous=FULL`) that the writers of
    /// the recordings' high-water marks queue behind (Hub Hot-Path
    /// Performance HHP-M5, audit row I10).
    pub fn fold_commits(&self) -> u64 {
        self.fold_commits.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Wake `signal` after each fold that changes what a session waits on.
    pub fn wake_on_wait_change(&self, signal: Arc<tokio::sync::Notify>) {
        *self.wait_changed.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(signal);
    }

    /// `session_id`'s recording may have changed: fold it, after the fold
    /// running now, if any. Never blocks.
    pub fn notify(self: &Arc<Self>, session_id: &str) {
        {
            let mut folding = self.folding.lock().unwrap_or_else(|poison| poison.into_inner());
            if let Some(changed) = folding.get_mut(session_id) {
                *changed = true;
                return;
            }
            folding.insert(session_id.to_string(), false);
        }
        // Made before the spawn and moved into the task: it ends the session's
        // entry in `folding` however the task ends, a task that never ran
        // included (its runtime shut down).
        let run = FoldRun {
            maintainer: Arc::clone(self),
            session_id: session_id.to_string(),
            finished: false,
        };
        self.runtime.spawn(ah_hub_metrics::in_background(
            ah_hub_metrics::Job::SummaryFold,
            async move { run.fold_until_current().await },
        ));
    }

    /// Take `session_id` out of [`Self::folding`], and tell [`Self::settle`]
    /// when that empties it.
    /// Returns whether a change was waiting for another fold.
    fn finish_folding(&self, session_id: &str) -> bool {
        let mut folding = self.folding.lock().unwrap_or_else(|poison| poison.into_inner());
        let changed = folding.remove(session_id).unwrap_or(false);
        if folding.is_empty() {
            self.settled.notify_waiters();
        }
        changed
    }

    /// Returns whether the fold must be made again.
    async fn fold(self: &Arc<Self>, session_id: &str) -> bool {
        match self.try_fold(session_id).await {
            Ok(again) => again,
            Err(error) => {
                warn!(
                    session_id = %session_id,
                    "keeping the summary of a recording failed: {error:#}"
                );
                false
            }
        }
    }

    /// Fold `session_id`'s recording and write its row. Returns whether the
    /// fold must be made again because it was overtaken ([`Self::write_fold`]).
    async fn try_fold(self: &Arc<Self>, session_id: &str) -> anyhow::Result<bool> {
        if !ahr_events::is_safe_session_id_component(session_id) {
            return Ok(false);
        }
        // Before the recording is read: a truncation after this is seen by
        // the check before the write.
        let truncations = self.truncations(session_id);
        let (folded, usage) = {
            // Only the decode is limited: the folds that finished decoding
            // queue their rows for one transaction (module docs).
            let _permit = self
                .folds
                .acquire()
                .await
                .map_err(|_| anyhow::anyhow!("the fold limit was closed"))?;
            self.read_fold(session_id).await?
        };
        let row_written = matches!(folded, Folded::Row(..));
        let again = self.write_fold(session_id, truncations, folded).await?;
        if again {
            return Ok(true);
        }
        match usage {
            Some(ledger) => self
                .usage_ledgers
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .keep(session_id, ledger),
            // The recording grew and the row's usage fold stayed behind (the
            // row had none at its position): the session appends, so its
            // usage is filled first. Not again from the fill itself, nor
            // without prices (the fill would make none either).
            None if row_written
                && !self
                    .usage_wanted
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .contains(session_id)
                && crate::budget::price_table().is_ok() =>
            {
                self.want_usage(session_id, true);
            }
            None => {}
        }
        Ok(false)
    }

    /// How many truncations of `session_id`'s recording the registry made so
    /// far.
    fn truncations(&self, session_id: &str) -> u64 {
        let truncations = self.truncations.lock().unwrap_or_else(|poison| poison.into_inner());
        truncations.get(session_id).copied().unwrap_or(0)
    }

    /// The registry truncated `session_id`'s recording (a re-import), after it
    /// removed the file and while it holds the session's events lock.
    pub(crate) fn truncated(&self, session_id: &str) {
        let mut truncations = self.truncations.lock().unwrap_or_else(|poison| poison.into_inner());
        *truncations.entry(session_id.to_string()).or_insert(0) += 1;
    }

    /// What the recording of `session_id` makes of its stored row. Reads the
    /// recording without its events lock.
    async fn read_fold(&self, session_id: &str) -> anyhow::Result<(Folded, Option<UsageLedgerAt>)> {
        let refold_allowed = self
            .refold_allowed
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .remove(session_id);
        let stored = RecordingSummaries::get(&self.pool, session_id).await?;
        // A row of a version that is not current is kept, and listed as it
        // is, until the backfill folds its recording again, paced: an append
        // never folds a whole recording again (25.3, [`FOLD_COMPATIBLE_FROM`]).
        if let Some(row) = stored.as_ref().filter(|row| !fold_current(row.fold_version)) {
            if !refold_allowed {
                debug!(
                    session_id = %session_id,
                    fold_version = row.fold_version,
                    "a row of an older fold version is kept until the backfill folds it again"
                );
                return Ok((Folded::Unchanged, None));
            }
        }
        let mut ledger = stored.as_ref().and_then(|row| {
            self.usage_ledgers.lock().unwrap_or_else(|poison| poison.into_inner()).take(
                session_id,
                &row.file_identity,
                row.folded_offset,
            )
        });
        // Not in memory (a restart, or let go): the row's own usage fold, when
        // it is at the row's position, resumes without reading the recording.
        if ledger.is_none() {
            if let Some(row) = stored.as_ref().filter(|row| row.usage_fold.is_some()) {
                let window = RecordingSummaries::usage_window(&self.pool, session_id).await?;
                ledger = UsageFoldState::restored(
                    row.usage_fold.as_deref(),
                    window.as_deref(),
                    &row.file_identity,
                    row.folded_offset,
                );
            }
        }
        let usage = UsageInput {
            ledger,
            from_start: self
                .usage_wanted
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .contains(session_id),
        };
        // The session's wait-state row as it is before the recording is
        // read: only the events after its recording mark are kept for it, and
        // the row is written only if it is still this one (its version), so
        // a re-import's reset, a deletion or a status change that lands while
        // the recording is read makes the fold run again instead of writing
        // over it (review findings H6 and M8 of milestone M16).
        let wait_row = ah_local_db::SessionWaitStateStore::get(&self.pool, session_id).await?;
        let wait_base = WaitBase {
            version: wait_row.as_ref().map(|row| row.version),
            mark: wait_row.as_ref().map_or(0, |row| row.recording_seq),
            record: wait_row,
        };
        let recordings_dir = self.recordings_dir.clone();
        let owned_id = session_id.to_string();
        Ok(tokio::task::spawn_blocking(move || {
            fold_recording_with_usage(&recordings_dir, &owned_id, stored, wait_base, usage)
        })
        .await?)
    }

    /// Write what [`Self::read_fold`] made of the recording. `truncations` is
    /// [`Self::truncations`] from before the read; returns whether the fold
    /// must be made again.
    async fn write_fold(
        self: &Arc<Self>,
        session_id: &str,
        truncations: u64,
        folded: Folded,
    ) -> anyhow::Result<bool> {
        let (row, wait) = match folded {
            Folded::Row(row, wait) => (row, wait),
            other => {
                let gone = matches!(other, Folded::Gone);
                let _row_writes = self.row_writes.lock().await;
                // A re-import truncated a recording since this fold began
                // reading: what it read may be the old recording's. Nothing is
                // written; the fold is made again from the file as it is now.
                if self.truncations(session_id) != truncations {
                    return Ok(true);
                }
                if gone {
                    RecordingSummaries::delete(&self.pool, session_id).await?;
                    crate::roster::recording_folded(self.roster.as_ref(), session_id, None);
                    // The row's recording mark numbers the records of a file
                    // that is gone: a file created again for the session is
                    // numbered from its start, and the mark would skip its
                    // first records (review of milestone M16, finding 5). The
                    // row is forgotten with the summary; the next fold of a
                    // new file builds it from that file's start, and the
                    // backfill builds a store session's from its other
                    // history meanwhile.
                    crate::wait_state::delete(&self.pool, session_id).await?;
                }
                return Ok(false);
            }
        };
        match self.write_row(session_id, truncations, row, wait).await? {
            RowWritten::Again => Ok(true),
            RowWritten::Written { rebuild_delivered } => {
                if rebuild_delivered {
                    // Read without the write lock: other folds go on.
                    self.rebuild_delivered(session_id).await;
                }
                Ok(false)
            }
        }
    }

    /// Queue a fold's row for the fold writer, start the writer when none is
    /// running, and wait for the row's outcome.
    async fn write_row(
        self: &Arc<Self>,
        session_id: &str,
        truncations: u64,
        row: Box<RecordingSummaryRecord>,
        wait: crate::wait_state::RecordingBlocks,
    ) -> anyhow::Result<RowWritten> {
        let (done, written) = tokio::sync::oneshot::channel();
        let start_writer = {
            let mut queue = self.rows.lock().unwrap_or_else(|poison| poison.into_inner());
            queue.pending.push(QueuedRow {
                session_id: session_id.to_string(),
                truncations,
                row,
                wait,
                done,
            });
            !std::mem::replace(&mut queue.writing, true)
        };
        if start_writer {
            let maintainer = Arc::clone(self);
            self.runtime.spawn(ah_hub_metrics::in_background(
                ah_hub_metrics::Job::SummaryFold,
                async move { maintainer.write_queued_rows().await },
            ));
        }
        written
            .await
            .map_err(|_| anyhow::anyhow!("the fold writer stopped before this row"))?
    }

    /// The fold writer: write the queued rows, a transaction per batch, until
    /// none is left.
    async fn write_queued_rows(&self) {
        let mut writing = Writing {
            maintainer: self,
            finished: false,
        };
        loop {
            // The lock first: the rows queued while a deletion holds it join
            // this batch.
            let row_writes = self.row_writes.lock().await;
            let batch = {
                let mut queue = self.rows.lock().unwrap_or_else(|poison| poison.into_inner());
                if queue.pending.is_empty() {
                    queue.writing = false;
                    writing.finished = true;
                    return;
                }
                let take = queue.pending.len().min(ROWS_PER_COMMIT);
                queue.pending.drain(..take).collect::<Vec<_>>()
            };
            self.write_rows(batch, row_writes).await;
        }
    }

    /// Write `batch` in one transaction, under `row_writes`, and tell each
    /// row's fold its outcome.
    async fn write_rows(&self, batch: Vec<QueuedRow>, row_writes: tokio::sync::MutexGuard<'_, ()>) {
        let held = std::time::Instant::now();
        let mut committed: Option<(usize, std::time::Duration)> = None;
        let mut outcomes = Vec::with_capacity(batch.len());
        let mut rows = Vec::with_capacity(batch.len());
        for queued in batch {
            // A re-import truncated the recording since this fold began
            // reading: nothing is written; the fold is made again.
            if self.truncations(&queued.session_id) != queued.truncations {
                outcomes.push((queued.done, Ok(RowWritten::Again)));
            } else if crate::session_deletion::recording_marked_deleted(
                &self.recordings_dir,
                &queued.session_id,
            ) {
                // Deleted while it was read ([`forget`]).
                let deleted = RecordingSummaries::delete(&self.pool, &queued.session_id)
                    .await
                    .inspect(|_| {
                        crate::roster::recording_folded(
                            self.roster.as_ref(),
                            &queued.session_id,
                            None,
                        );
                    })
                    .map(|_| RowWritten::Written {
                        rebuild_delivered: false,
                    })
                    .map_err(anyhow::Error::from);
                outcomes.push((queued.done, deleted));
            } else {
                rows.push(queued);
            }
        }
        if !rows.is_empty() {
            let transaction = std::time::Instant::now();
            // HHP-M6: the wait rows the fold writes are installed in the
            // startup facts once the transaction committed.
            let (result, written_waits) =
                crate::wait_state::collect_writes(self.commit_rows(&rows)).await;
            if result.is_ok() {
                crate::wait_state::install_writes(&written_waits);
            } else {
                crate::wait_state::forget_writes(&written_waits);
            }
            committed = Some((rows.len(), transaction.elapsed()));
            match result {
                Ok(written) => {
                    if written.iter().any(|row| {
                        matches!(
                            row,
                            Ok(RowKept::Kept {
                                wait_changed: true,
                                ..
                            })
                        )
                    }) {
                        let signal = self
                            .wait_changed
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner())
                            .clone();
                        if let Some(signal) = signal {
                            signal.notify_waiters();
                        }
                    }
                    #[cfg(test)]
                    if let Some(hook) = self
                        .after_row_write
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner())
                        .take()
                    {
                        hook();
                    }
                    for (queued, kept) in rows.into_iter().zip(written) {
                        let outcome = match kept {
                            Ok(RowKept::Again) => Ok(RowWritten::Again),
                            Ok(RowKept::Kept {
                                rebuild_delivered, ..
                            }) => self.after_commit(&queued, rebuild_delivered).await,
                            Err(error) => Err(error),
                        };
                        outcomes.push((queued.done, outcome));
                    }
                }
                Err(error) => {
                    for queued in rows {
                        outcomes.push((
                            queued.done,
                            Err(anyhow::anyhow!(
                                "committing the fold rows failed: {error:#}"
                            )),
                        ));
                    }
                }
            }
        }
        drop(row_writes);
        if let Some((rows, transaction)) = committed {
            ah_hub_metrics::record_fold_commit(rows, transaction, held.elapsed());
        }
        for (done, outcome) in outcomes {
            // A fold that is gone (its runtime shut down) needs no answer.
            let _ = done.send(outcome);
        }
    }

    /// One transaction for `rows`: each session's summary and wait-state row
    /// under its own savepoint. Returns each row's outcome, in order; an
    /// error is the transaction's, and no row was kept.
    async fn commit_rows(
        &self,
        rows: &[QueuedRow],
    ) -> anyhow::Result<Vec<anyhow::Result<RowKept>>> {
        let mut tx = ah_local_db::SessionWaitStateStore::begin_write(&self.pool).await?;
        let mut kept = Vec::with_capacity(rows.len());
        for row in rows {
            kept.push(self.write_row_in(&mut tx, row).await);
        }
        tx.commit().await?;
        self.fold_commits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(kept)
    }

    /// `row`'s statements in `tx`, under a savepoint: the summary and the
    /// session's wait-state row, advanced from the same blocks, so the row's
    /// recording mark never trails or leads the summary's position. The
    /// recording is the session's one ordered event stream on a server that
    /// keeps one (`crate::wait_state`), and this is its only writer of the
    /// row's recording stream. A recording-only session has no store status,
    /// so the recording's own is projected with.
    async fn write_row_in(
        &self,
        tx: &mut sqlx::Transaction<'static, sqlx::Any>,
        queued: &QueuedRow,
    ) -> anyhow::Result<RowKept> {
        let session_id = queued.session_id.as_str();
        let status = queued.row.status.as_deref().and_then(parse_status);
        let mut savepoint = sqlx::Connection::begin(&mut **tx).await?;
        RecordingSummaries::upsert_in_tx(
            &mut savepoint,
            ah_local_db::DEFAULT_TENANT_ID,
            &queued.row,
        )
        .await?;
        let mark = crate::wait_state::writes_mark();
        match self.advance_wait_state(&mut savepoint, session_id, &queued.wait, status).await {
            Ok(Some(wait_changed)) => {
                savepoint.commit().await?;
                Ok(RowKept::Kept {
                    wait_changed,
                    // A delivery's events left the row `partial`: it is
                    // rebuilt from the merged history once this is written.
                    rebuild_delivered: queued.wait.untrusted,
                })
            }
            Ok(None) => {
                // The row was written since it was read: fold again from the
                // row as it is now.
                crate::wait_state::forget_writes_since(mark);
                savepoint.rollback().await?;
                Ok(RowKept::Again)
            }
            Err(error) => {
                // The row could not be advanced: the summary is still
                // written, and the row left for the backfill to rebuild
                // (`partial`), so one session's wait-state failure does not
                // hold its summary, and the list, at an old position (review
                // of milestone M16, finding 4). The row's mark then trails the
                // summary's position, which the rebuild resets.
                warn!(
                    session_id = %session_id,
                    "advancing a session's wait state failed; it is rebuilt: {error:#}"
                );
                crate::wait_state::forget_writes_since(mark);
                savepoint.rollback().await?;
                let mut savepoint = sqlx::Connection::begin(&mut **tx).await?;
                RecordingSummaries::upsert_in_tx(
                    &mut savepoint,
                    ah_local_db::DEFAULT_TENANT_ID,
                    &queued.row,
                )
                .await?;
                ah_local_db::SessionWaitStateStore::mark_partial_in_tx(&mut savepoint, session_id)
                    .await?;
                savepoint.commit().await?;
                Ok(RowKept::Kept {
                    wait_changed: true,
                    rebuild_delivered: false,
                })
            }
        }
    }

    /// A kept row after its transaction committed. The commit may have waited
    /// for the transaction of a re-import that began after the check before
    /// it (SQLite has one writer), and gone through after that transaction
    /// removed the row: a truncation counted by now means the row is the old
    /// recording's. Removed, and folded again from the file as it is.
    async fn after_commit(
        &self,
        queued: &QueuedRow,
        rebuild_delivered: bool,
    ) -> anyhow::Result<RowWritten> {
        if self.truncations(&queued.session_id) == queued.truncations {
            // Committed: the roster's copy follows.
            crate::roster::recording_folded(
                self.roster.as_ref(),
                &queued.session_id,
                Some(&*queued.row),
            );
            return Ok(RowWritten::Written { rebuild_delivered });
        }
        RecordingSummaries::delete(&self.pool, &queued.session_id).await?;
        crate::roster::recording_folded(self.roster.as_ref(), &queued.session_id, None);
        // The wait-state row too: it may hold the old recording's events; the
        // fold made again builds it from the new recording's start.
        crate::wait_state::delete(&self.pool, &queued.session_id).await?;
        Ok(RowWritten::Again)
    }

    /// How many rows wait for the fold writer.
    #[cfg(test)]
    fn queued_rows(&self) -> usize {
        self.rows.lock().unwrap_or_else(|poison| poison.into_inner()).pending.len()
    }

    /// Rebuild `session_id`'s row from its merged history now that a fold
    /// found a delivery's events in its recording and left the row
    /// `partial`, as one backfill step would ([`crate::wait_state::rebuild_row`]):
    /// an answer delivered through the journal leaves the inbox when its
    /// recording is folded, not when the backfill's queue reaches it (third
    /// review of milestone M16, gap 4). Only a row that still needs input is
    /// rebuilt here, since only there can a delivery change what the inbox
    /// lists; every delivered prompt marks its row, and the whole history of
    /// each is left to the backfill. A rebuild that fails or is overtaken by
    /// a later write leaves the row to the backfill too.
    async fn rebuild_delivered(&self, session_id: &str) {
        match ah_local_db::SessionWaitStateStore::get(&self.pool, session_id).await {
            Ok(Some(row))
                if row.needs_input && row.origin == ah_local_db::WaitStateOrigin::Partial => {}
            Ok(_) => return,
            Err(error) => {
                warn!(
                    session_id = %session_id,
                    "reading a delivered session's wait state failed; the backfill rebuilds it: {error:#}"
                );
                return;
            }
        }
        let source = crate::wait_state::HistorySource::Recordings(self.recordings_dir.clone());
        let rebuilt = match crate::wait_state::rebuild_row(
            &self.pool,
            &source,
            session_id,
            "recording_summaries",
        )
        .await
        {
            Ok(Some(rebuilt)) => rebuilt,
            Ok(None) => return,
            Err(error) => {
                warn!(
                    session_id = %session_id,
                    "rebuilding a delivered session's wait state failed; the backfill retries: {error:#}"
                );
                return;
            }
        };
        match crate::wait_state::commit_rebuilt(&self.pool, &rebuilt).await {
            Ok(true) => {
                let signal =
                    self.wait_changed.lock().unwrap_or_else(|poison| poison.into_inner()).clone();
                if let Some(signal) = signal {
                    signal.notify_waiters();
                }
            }
            Ok(false) => {}
            Err(error) => warn!(
                session_id = %session_id,
                "writing a delivered session's rebuilt wait state failed; the backfill retries: {error:#}"
            ),
        }
    }

    /// Compare every recording with its row and fold each one that differs:
    /// no row, another file, another length or modification time, an older
    /// [`FOLD_VERSION`], or a row whose recording is gone or deleted.
    ///
    /// The recordings that need a fold are folded at background priority,
    /// in this call: one at a time, the most recently written first (the
    /// active sessions before the history), each through the session's
    /// ordinary fold (so it never races a live append's), with a rest after
    /// each one ([`crate::background_pace`]: about a quarter of the time
    /// working, and longer while the database is busy) and a passive WAL
    /// checkpoint after every [`BACKFILL_BATCH`]. A new [`FOLD_VERSION`]
    /// makes every recording differ: on a production copy (23,395
    /// recordings, 25.2 staging, 2026-11-27) folding them all at once, two
    /// decodes at a time back to back, starved the hub for minutes and its
    /// writes outran the checkpoints. A row whose recording is gone is
    /// removed at once (no decode). Live appends fold as before, unpaced.
    pub async fn backfill(self: &Arc<Self>) -> anyhow::Result<()> {
        let recordings_dir = self.recordings_dir.clone();
        let recordings =
            tokio::task::spawn_blocking(move || recordings_in(&recordings_dir)).await??;
        let positions = RecordingSummaries::positions(&self.pool)
            .await?
            .into_iter()
            .map(|position| (position.session_id.clone(), position))
            .collect::<HashMap<_, _>>();
        let mut seen = HashSet::new();
        let mut differing = 0_usize;
        let mut to_fold: Vec<(i64, String)> = Vec::new();
        for recording in recordings {
            seen.insert(recording.session_id.clone());
            let position = positions.get(&recording.session_id);
            let current = match (&position, recording.deleted) {
                // A deleted session's recording has no row.
                (None, true) => true,
                (Some(_), true) | (None, false) => false,
                (Some(position), false) => {
                    fold_current(position.fold_version)
                        && Some(&position.file_identity) == recording.identity.as_ref()
                        && position.recording_len == recording.len
                        && position.recording_modified_ms == recording.modified_ms
                }
            };
            if !current {
                differing += 1;
                to_fold.push((recording.modified_ms, recording.session_id.clone()));
            }
        }
        for session_id in positions.keys().filter(|session_id| !seen.contains(*session_id)) {
            differing += 1;
            self.notify(session_id);
        }
        debug!(differing, "compared the recordings with their summaries");
        // The most recently written first: the active sessions' rows are the
        // ones the lists and the inbox show.
        to_fold.sort_unstable_by(|a, b| b.cmp(a));
        let pace = crate::background_pace::Pace::new(Some(self.pool.clone()));
        for (folded, (_, session_id)) in to_fold.into_iter().enumerate() {
            // The maintainer was dropped (its registry is gone): this pass,
            // which may run for hours on a large hub, holds it no longer. A
            // caller holds its own reference for the pass, as the start's
            // task does (an upgraded one) and [`Self::catch_up`] does: the
            // registry's alone is not this pass's.
            if Arc::strong_count(self) <= 1 {
                return Ok(());
            }
            let started = std::time::Instant::now();
            #[cfg(test)]
            {
                let running =
                    self.folding.lock().unwrap_or_else(|poison| poison.into_inner()).len();
                self.backfill_folds
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .push((session_id.clone(), running));
            }
            self.refold_allowed
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .insert(session_id.clone());
            self.fold_and_wait(&session_id).await;
            pace.rest_after(started.elapsed()).await;
            if (folded + 1) % BACKFILL_BATCH == 0 {
                self.checkpoint_passive().await;
            }
        }
        self.fill_latest_record_at(&pace).await
    }

    /// Give each row folded before `latest_record_at` existed its value: the
    /// row's own `recording_modified_ms`, when its file was last written
    /// (no file is read, nothing is folded again). A session that only waits
    /// (on a question, say) appends nothing, so no fold would give it one, and
    /// its `updatedAt` would stay its last status's. The roster's and the
    /// recent recordings' copies of a filled row are told, as a fold's are, so
    /// the list shows it at once.
    async fn fill_latest_record_at(
        self: &Arc<Self>,
        pace: &crate::background_pace::Pace,
    ) -> anyhow::Result<()> {
        let missing =
            RecordingSummaries::missing_latest_record_at(&self.pool, FILL_LATEST_RECORD_AT_MAX)
                .await?;
        debug!(
            rows = missing.len(),
            "filling when each folded recording last grew"
        );
        for (filled, (session_id, modified_ms)) in missing.into_iter().enumerate() {
            if Arc::strong_count(self) <= 1 {
                return Ok(());
            }
            let started = std::time::Instant::now();
            let Some(at) = DateTime::<Utc>::from_timestamp_millis(modified_ms) else {
                continue;
            };
            let row_writes = self.row_writes.lock().await;
            if RecordingSummaries::fill_latest_record_at(&self.pool, &session_id, &time_text(at))
                .await?
            {
                if let Some(row) = RecordingSummaries::get(&self.pool, &session_id).await? {
                    crate::roster::recording_folded(self.roster.as_ref(), &session_id, Some(&row));
                }
            }
            drop(row_writes);
            pace.rest_after(started.elapsed()).await;
            if (filled + 1) % BACKFILL_BATCH == 0 {
                self.checkpoint_passive().await;
            }
        }
        Ok(())
    }

    /// Fold `session_id` ([`Self::notify`]) and wait until no fold of it is
    /// queued or running: a backfill's folds then run one at a time.
    async fn fold_and_wait(self: &Arc<Self>, session_id: &str) {
        self.notify(session_id);
        while self
            .folding
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .contains_key(session_id)
        {
            tokio::time::sleep(BACKFILL_POLL).await;
        }
    }

    /// Ask SQLite for a passive WAL checkpoint, between two batches of a
    /// backfill, so its writes never run far ahead of the checkpoints. A
    /// passive checkpoint waits for no reader or writer. Not SQLite (the
    /// statement fails): nothing to do.
    async fn checkpoint_passive(&self) {
        if let Err(error) = sqlx::query("PRAGMA wal_checkpoint(PASSIVE)").execute(&self.pool).await
        {
            debug!("no passive checkpoint between backfill batches: {error}");
        }
    }

    /// Wait until no fold is queued or running.
    pub async fn settle(&self) {
        loop {
            let settled = self.settled.notified();
            tokio::pin!(settled);
            settled.as_mut().enable();
            if self.folding.lock().unwrap_or_else(|poison| poison.into_inner()).is_empty() {
                return;
            }
            settled.await;
        }
    }

    /// [`Self::backfill`], then [`Self::settle`]: every row matches its
    /// recording as the recordings directory is now.
    pub async fn catch_up(self: &Arc<Self>) -> anyhow::Result<()> {
        // Its own reference for the pass: called with the registry's
        // (`AhrEventWriterRegistry::recording_summaries` lends it), the
        // backfill took a count of one for a dropped maintainer and folded
        // nothing whenever the start's task was between passes.
        let this = Arc::clone(self);
        this.backfill().await?;
        this.settle().await;
        Ok(())
    }
}

/// The task that folds one session's recording until no change arrived
/// during the last fold ([`RecordingSummaryMaintainer::notify`]).
struct FoldRun {
    maintainer: Arc<RecordingSummaryMaintainer>,
    session_id: String,
    /// Whether the session's entry in `folding` was already removed: by the
    /// loop, atomically with its last look at the change flag, after which a
    /// new notification may have made another entry and task that this one
    /// must not remove.
    finished: bool,
}

impl FoldRun {
    async fn fold_until_current(mut self) {
        let maintainer = Arc::clone(&self.maintainer);
        loop {
            if maintainer.fold(&self.session_id).await {
                continue;
            }
            let mut folding =
                maintainer.folding.lock().unwrap_or_else(|poison| poison.into_inner());
            match folding.get_mut(&self.session_id) {
                Some(changed) if *changed => *changed = false,
                _ => {
                    folding.remove(&self.session_id);
                    if folding.is_empty() {
                        maintainer.settled.notify_waiters();
                    }
                    self.finished = true;
                    return;
                }
            }
        }
    }
}

impl Drop for FoldRun {
    /// The task ended without finishing: it was dropped before it ran, or
    /// while it ran, because its runtime shut down or it was aborted. A later
    /// notification must be able to fold the session, and `settle` must not
    /// wait for a fold that will never end.
    fn drop(&mut self) {
        if !self.finished && self.maintainer.finish_folding(&self.session_id) {
            // A change arrived that this fold was to make another for: a task
            // that is aborted must not lose it. Where the runtime is gone the
            // new task is dropped at once, and ends the same way.
            self.maintainer.notify(&self.session_id);
        }
    }
}

/// The most rows the fold writer writes in one transaction.
const ROWS_PER_COMMIT: usize = 64;

/// The rows waiting for the fold writer, and whether it runs.
#[derive(Default)]
struct RowQueue {
    pending: Vec<QueuedRow>,
    writing: bool,
}

/// A fold's row, queued for the fold writer.
struct QueuedRow {
    session_id: String,
    /// [`RecordingSummaryMaintainer::truncations`] from before the read.
    truncations: u64,
    row: Box<RecordingSummaryRecord>,
    wait: crate::wait_state::RecordingBlocks,
    done: tokio::sync::oneshot::Sender<anyhow::Result<RowWritten>>,
}

/// What became of a queued row.
enum RowWritten {
    /// It was not kept: the fold must be made again.
    Again,
    /// It was committed.
    Written {
        /// The session's wait-state row is to be rebuilt from the merged
        /// history ([`RecordingSummaryMaintainer::rebuild_delivered`]).
        rebuild_delivered: bool,
    },
}

/// A row's statements in the writer's transaction.
enum RowKept {
    /// Rolled back to its savepoint: the wait-state row changed since it was
    /// read.
    Again,
    Kept {
        wait_changed: bool,
        rebuild_delivered: bool,
    },
}

/// Marks the fold writer stopped if its task ends without finishing (its
/// runtime shut down): the queued rows' folds then get an error instead of
/// waiting, and the next row starts a writer again.
struct Writing<'a> {
    maintainer: &'a RecordingSummaryMaintainer,
    finished: bool,
}

impl Drop for Writing<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let mut queue =
                self.maintainer.rows.lock().unwrap_or_else(|poison| poison.into_inner());
            queue.writing = false;
            queue.pending.clear();
        }
    }
}

/// What a fold makes of a recording.
enum Folded {
    /// The row matches the recording.
    Unchanged,
    /// The recording is gone, or its session was deleted: no row.
    Gone,
    /// The recording's new row, and what the blocks folded mean for the
    /// session's wait-state row.
    Row(
        Box<RecordingSummaryRecord>,
        crate::wait_state::RecordingBlocks,
    ),
}

/// The session's wait-state row as [`RecordingSummaryMaintainer::read_fold`]
/// found it before reading the recording.
#[derive(Debug, Clone)]
struct WaitBase {
    /// Its version; `None`: no row.
    version: Option<i64>,
    /// Its recording mark (0 without a row).
    mark: i64,
    /// The row itself, which the fold folds the recording's wait-relevant
    /// events into as it reads them ([`crate::wait_state::RecordingWaitFold`]).
    record: Option<ah_local_db::SessionWaitStateRecord>,
}

/// A session with no wait-state row, for tests that fold a recording alone
/// (today only Unix ones, which make a recording unreadable by its mode).
#[cfg(all(test, unix))]
const NO_WAIT_ROW: WaitBase = WaitBase {
    version: None,
    mark: 0,
    record: None,
};

/// A recording's fold: the summary and the agent events of every kind in the
/// blocks folded.
#[derive(Default)]
struct Fold {
    summary: LegacySessionEventSummary,
    agent_events: usize,
}

/// The rest of a [`LegacySessionEventSummary`], beside the row's columns:
/// `recording_summaries.fold_state`.
#[derive(serde::Serialize, serde::Deserialize)]
struct FoldState {
    event_count: usize,
    agent: Option<AgentChoice>,
    workspace_path: Option<String>,
    workspace_provider: Option<String>,
    selected_model: Option<String>,
    activity: SessionActivity,
    /// [`LegacySessionEventSummary::agent_exit_recorded`] (fold version 2).
    #[serde(default)]
    agent_exit_recorded: bool,
    /// [`LegacySessionEventSummary::failed_in_latest_execution`] (fold
    /// version 2).
    #[serde(default)]
    failed_in_latest_execution: bool,
}

/// How many blocks the folds decoded, per recording (tests).
#[cfg(test)]
static FOLDED_BLOCKS: std::sync::LazyLock<Mutex<HashMap<PathBuf, usize>>> =
    std::sync::LazyLock::new(Default::default);

#[cfg(test)]
fn count_folded_block(path: &Path) {
    *FOLDED_BLOCKS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .entry(path.to_path_buf())
        .or_default() += 1;
}

/// How many blocks of the recording at `path` the folds decoded so far (tests).
#[cfg(test)]
fn folded_blocks(path: &Path) -> usize {
    FOLDED_BLOCKS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .get(path)
        .copied()
        .unwrap_or(0)
}

/// [`fold_recording_with_usage`] with no usage fold to resume (tests).
#[cfg(all(test, unix))]
fn fold_recording(
    recordings_dir: &Path,
    session_id: &str,
    stored: Option<RecordingSummaryRecord>,
    wait_base: WaitBase,
) -> Folded {
    let usage = UsageInput {
        ledger: None,
        from_start: false,
    };
    fold_recording_with_usage(recordings_dir, session_id, stored, wait_base, usage).0
}

/// Fold what was appended to `session_id`'s recording since `stored`, and
/// its usage records into `usage`'s fold when there is one (from the
/// recording's start when there is none and `usage.from_start`). Returns the
/// usage fold at the new row's position (at the stored row's when nothing
/// changed), `None` when there is none there. Blocking IO.
fn fold_recording_with_usage(
    recordings_dir: &Path,
    session_id: &str,
    stored: Option<RecordingSummaryRecord>,
    wait_base: WaitBase,
    usage: UsageInput,
) -> (Folded, Option<UsageLedgerAt>) {
    // A deleted session's recording is not a session (NI-OD6).
    if crate::session_deletion::recording_marked_deleted(recordings_dir, session_id) {
        return (Folded::Gone, None);
    }
    let path = ahr_events::events_ahr_path(recordings_dir, session_id);
    let metadata = match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => return (Folded::Gone, None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return (Folded::Gone, None);
        }
        Err(error) => {
            // Not proof that the recording is gone (an unmounted volume, a
            // permission error): keep the row and let the next change or
            // backfill try again.
            warn!(
                session_id = %session_id,
                path = %path.display(),
                error = %error,
                "statting a recording to keep its summary failed"
            );
            return (Folded::Unchanged, None);
        }
    };
    let modified_ms = modified_ms(&metadata);
    // The usage fold the row holds, kept as it is when this fold has none to
    // advance: the list shows it as the last one known.
    let stored_usage_fold = stored.as_ref().and_then(|row| row.usage_fold.clone());
    // A row of an older current version is folded on from its position and
    // written at this version ([`FOLD_COMPATIBLE_FROM`]).
    let stored = stored.filter(|row| fold_current(row.fold_version));
    let table = crate::budget::price_table().ok();
    let UsageInput {
        ledger: resumed_usage,
        from_start: usage_from_start,
    } = usage;
    // A fill folds the recording from its start, unless the usage fold is
    // already at the row's position.
    let fill = usage_from_start && resumed_usage.is_none() && table.is_some();
    if let Some(row) = &stored {
        let unchanged = ahr_events::file_identity_key(&path)
            .is_ok_and(|identity| identity == row.file_identity)
            && i64::try_from(metadata.len()).is_ok_and(|len| len == row.recording_len)
            && modified_ms == row.recording_modified_ms;
        if unchanged && !fill {
            let kept = resumed_usage.map(|state| UsageLedgerAt {
                file_identity: row.file_identity.clone(),
                offset: row.folded_offset,
                state,
            });
            return (Folded::Unchanged, kept);
        }
    }
    let resumed = if fill {
        None
    } else {
        stored.as_ref().and_then(|row| Some((position_of(row)?, fold_of(row)?)))
    };
    let from_start = resumed.is_none();
    // The usage fold advances with the summary's: from nothing when the
    // recording is folded from its start, else from the one at the row's
    // position. Without prices there is none.
    let mut usage_state = match &table {
        None => None,
        Some(_) if from_start => Some(UsageFoldState::default()),
        Some(_) => resumed_usage,
    };
    // The window is written when it changed, and always by a fold from the
    // start (the stored one is another fold's).
    let mut window_changed = from_start;
    let (mut tail, mut fold) = match resumed {
        Some((position, fold)) => (SessionEventsTail::resume(path.clone(), &position), fold),
        None => (SessionEventsTail::new(path.clone()), Fold::default()),
    };
    let mut wait = crate::wait_state::RecordingBlocks {
        base_version: wait_base.version,
        from_start,
        restarted: false,
        untrusted: false,
        events: Vec::new(),
        folded: None,
    };
    // The wait-relevant events are folded as they are read, not kept: a fold
    // from the start of a long recording held every one of them (decoded)
    // until its write (hub and daemon memory climbs, 2026-12-06).
    let mut wait_fold = crate::wait_state::RecordingWaitFold::new(
        session_id,
        wait_base.record.as_ref(),
        from_start && wait_base.version.is_none(),
    );
    let mut wait_mark = wait_base.mark;
    // Whether the tail had a place in the file when it restarted: a tail
    // that starts from the beginning reports a restart before its first
    // block, which says nothing about the file.
    let mut placed = !from_start;
    let read = tail.read_new_blocks(|block| match block {
        TailBlock::Restart => {
            fold = Fold::default();
            // The whole file is read again from its start, so its usage is
            // folded from nothing.
            if table.is_some() {
                usage_state = Some(UsageFoldState::default());
                window_changed = true;
            }
            wait_fold.restart(placed);
            wait.untrusted = false;
            if placed {
                // Another file than the one folded: its events are numbered
                // from its start again, so none of the row's is a mark for
                // them, and the row is built again from this file alone.
                wait.restarted = true;
                wait_mark = 0;
            }
        }
        TailBlock::Block(block_events) => {
            placed = true;
            // When the recording last grew, from the record headers alone:
            // the newest agent-event record time of the block.
            if let Some(at) = newest_agent_record_at(&block_events) {
                fold.summary.latest_record_at =
                    Some(fold.summary.latest_record_at.map_or(at, |known| known.max(at)));
            }
            #[cfg(test)]
            count_folded_block(&path);
            if let (Some(state), Some(table)) = (usage_state.as_mut(), table) {
                window_changed |= fold_usage_records(&block_events, state, table);
            }
            let first_ordinal = u64::try_from(fold.agent_events).unwrap_or(u64::MAX) + 1;
            fold.agent_events += ahr_events::visit_block_summary_and_wait_events(
                &path,
                block_events,
                first_ordinal,
                |ordinal, event, summary, delivered| {
                    if summary {
                        fold.summary.observe(&event);
                    }
                    let pos = i64::try_from(ordinal).unwrap_or(i64::MAX);
                    if pos > wait_mark && crate::inbox::WaitFold::is_relevant(&event) {
                        if delivered {
                            // Out of the session's order: the backfill
                            // rebuilds the row (`RecordingBlocks::untrusted`).
                            wait.untrusted = true;
                        } else {
                            wait_fold.apply(pos, &event);
                        }
                    }
                },
            );
        }
    });
    tail.release_file();
    wait.folded = Some(Box::new(wait_fold.finish()));
    if let Err(error) = read {
        if !tail.is_stalled() {
            // Not the recording's contents (it could not be opened or read
            // now): the next change or backfill tries again.
            warn!(
                session_id = %session_id,
                path = %path.display(),
                error = %error,
                "reading a recording to keep its summary failed"
            );
            return (Folded::Unchanged, None);
        }
    }
    if tail.is_stalled() {
        debug!(
            session_id = %session_id,
            path = %path.display(),
            "a recording has a block that cannot be decoded; its summary is not listed"
        );
    }
    match tail.position() {
        Some(position) => {
            let mut row = row_of(session_id, &fold, &position, modified_ms);
            let kept = match usage_state {
                Some(state) => {
                    row.usage_fold = Some(state.stored_fold(&row.file_identity, row.folded_offset));
                    if window_changed {
                        row.usage_window = Some(state.window_json());
                    }
                    Some(UsageLedgerAt {
                        file_identity: row.file_identity.clone(),
                        offset: row.folded_offset,
                        state,
                    })
                }
                None => {
                    row.usage_fold = stored_usage_fold;
                    None
                }
            };
            (Folded::Row(Box::new(row), wait), kept)
        }
        // Gone during the read.
        None => (Folded::Gone, None),
    }
}

/// The wait-relevant events of `session_id`'s whole recording, each at its
/// position in the session's wait-state recording stream (its ordinal among
/// the file's agent events, as the maintainer numbers them,
/// [`ahr_events::visit_block_summary_and_wait_events`]): the history the
/// wait-state backfill rebuilds a row from (`crate::wait_state::rebuild_row`).
/// No recording is no event. Also the number of agent events read (the last
/// ordinal): the row's recording mark once these are applied. `None` when the
/// recording cannot be read now. Blocking IO.
pub(crate) fn recording_wait_events(
    recordings_dir: &Path,
    session_id: &str,
) -> Option<(Vec<(i64, ah_rest_api_contract::SessionEvent)>, i64)> {
    if !ahr_events::is_safe_session_id_component(session_id) {
        return None;
    }
    let path = ahr_events::events_ahr_path(recordings_dir, session_id);
    if regular_file_metadata(&path).is_none() {
        return Some((Vec::new(), 0));
    }
    let mut tail = SessionEventsTail::new(path.clone());
    let mut agent_events = 0_usize;
    let mut events = Vec::new();
    let read = tail.read_new_blocks(|block| match block {
        // Another file than the one being read: start again from its first
        // block.
        TailBlock::Restart => {
            agent_events = 0;
            events.clear();
        }
        TailBlock::Block(block_events) => {
            let first_ordinal = u64::try_from(agent_events).unwrap_or(u64::MAX) + 1;
            agent_events += ahr_events::visit_block_summary_and_wait_events(
                &path,
                block_events,
                first_ordinal,
                |ordinal, event, _summary, _delivered| {
                    if crate::inbox::WaitFold::is_relevant(&event) {
                        events.push((i64::try_from(ordinal).unwrap_or(i64::MAX), event));
                    }
                },
            );
        }
    });
    tail.release_file();
    if let Err(error) = read {
        // A block that cannot be decoded ends the readable history, as it
        // ends the summary's fold; anything else is tried again later.
        if !tail.is_stalled() {
            warn!(
                session_id = %session_id,
                path = %path.display(),
                error = %error,
                "reading a recording to rebuild its wait state failed"
            );
            return None;
        }
    }
    Some((events, i64::try_from(agent_events).unwrap_or(i64::MAX)))
}

/// The recording summary [`Fold`] makes a row of.
fn row_of(
    session_id: &str,
    fold: &Fold,
    position: &TailPosition,
    modified_ms: i64,
) -> RecordingSummaryRecord {
    let summary = &fold.summary;
    let state = FoldState {
        event_count: summary.event_count,
        agent: summary.agent.clone(),
        workspace_path: summary.workspace_path.clone(),
        workspace_provider: summary.workspace_provider.clone(),
        selected_model: summary.selected_model.clone(),
        activity: summary.activity.clone(),
        agent_exit_recorded: summary.agent_exit_recorded,
        failed_in_latest_execution: summary.failed_in_latest_execution,
    };
    RecordingSummaryRecord {
        session_id: session_id.to_string(),
        fold_version: FOLD_VERSION,
        file_identity: position.file_identity.clone(),
        head_bytes: position.head.clone(),
        boundary_bytes: position.boundary.clone(),
        folded_offset: i64::try_from(position.offset).unwrap_or(i64::MAX),
        stalled: position.stalled,
        recording_len: i64::try_from(position.len).unwrap_or(i64::MAX),
        recording_modified_ms: modified_ms,
        agent_event_count: i64::try_from(fold.agent_events).unwrap_or(i64::MAX),
        status: summary.status.as_ref().and_then(status_text),
        status_at: summary.status_at.map(time_text),
        started_at: summary.started_at.map(time_text),
        latest_event_at: summary.latest_event_at.map(time_text),
        latest_record_at: summary.latest_record_at.map(time_text),
        task_prompt: summary.task_prompt.clone(),
        first_prompt_title: summary.first_prompt_title.clone(),
        // A fold state always serializes; an empty one would only make the
        // next fold start again from the recording's start.
        fold_state: serde_json::to_string(&state).unwrap_or_default(),
        // Set by the fold that keeps the session's usage
        // ([`fold_recording_with_usage`]).
        usage_fold: None,
        usage_window: None,
    }
}

/// The fold a row holds; `None` when it does not parse (the recording is
/// then folded again from its start).
fn fold_of(row: &RecordingSummaryRecord) -> Option<Fold> {
    let state: FoldState = serde_json::from_str(&row.fold_state).ok()?;
    let summary = LegacySessionEventSummary {
        event_count: state.event_count,
        started_at: parse_time(row.started_at.as_deref())?,
        latest_event_at: parse_time(row.latest_event_at.as_deref())?,
        // A row folded before the column has none: the next block read, or
        // the backfill's fill from the last block, gives it one.
        latest_record_at: parse_time(row.latest_record_at.as_deref()).flatten(),
        status: match row.status.as_deref() {
            Some(status) => Some(parse_status(status)?),
            None => None,
        },
        status_at: parse_time(row.status_at.as_deref())?,
        agent: state.agent,
        task_prompt: row.task_prompt.clone(),
        workspace_path: state.workspace_path,
        workspace_provider: state.workspace_provider,
        activity: state.activity,
        first_prompt_title: row.first_prompt_title.clone(),
        selected_model: state.selected_model,
        // Not kept since fold version 3: the session's wait is its
        // wait-state row's, which every reader copies.
        wait: crate::inbox::WaitFold::default(),
        agent_exit_recorded: state.agent_exit_recorded,
        failed_in_latest_execution: state.failed_in_latest_execution,
    };
    Some(Fold {
        summary,
        agent_events: usize::try_from(row.agent_event_count).ok()?,
    })
}

/// Where a row's fold stopped.
fn position_of(row: &RecordingSummaryRecord) -> Option<TailPosition> {
    Some(TailPosition {
        file_identity: row.file_identity.clone(),
        head: row.head_bytes.clone(),
        boundary: row.boundary_bytes.clone(),
        offset: u64::try_from(row.folded_offset).ok()?,
        stalled: row.stalled,
        len: u64::try_from(row.recording_len).ok()?,
    })
}

/// The summary the session list shows of a listable row
/// ([`RecordingSummaryRecord::is_listable`]): its fold, counting the agent
/// events of every kind, as decoding the whole recording does.
pub(crate) fn listed_summary_of(row: &RecordingSummaryRecord) -> Option<LegacySessionEventSummary> {
    // A row of an older `FOLD_VERSION` is listed as it is until the backfill
    // refolds it; dropping it would make recording-only sessions vanish from
    // the list for the minutes that takes.
    if !row.is_listable() {
        return None;
    }
    let fold = fold_of(row)?;
    let mut summary = fold.summary;
    summary.event_count = fold.agent_events;
    Some(summary)
}

fn status_text(status: &SessionStatus) -> Option<String> {
    match serde_json::to_value(status).ok()? {
        serde_json::Value::String(status) => Some(status),
        _ => None,
    }
}

fn parse_status(status: &str) -> Option<SessionStatus> {
    serde_json::from_value(serde_json::Value::String(status.to_string())).ok()
}

/// How many rows one backfill pass fills ([`RecordingSummaryMaintainer::fill_latest_record_at`]):
/// a pass at the backfill's pace, the rest on the next pass.
const FILL_LATEST_RECORD_AT_MAX: i64 = 100_000;

impl LegacySessionEventSummary {
    /// The session's latest activity: the later of its latest event's time
    /// and when its recording last grew (`latest_record_at`, the newest
    /// record header time the fold read, [`newest_agent_record_at`], without
    /// decoding a record for it; `None` where no recording was folded). What
    /// advances its `updatedAt` (Session-Analytics.md: "activity advances
    /// `updatedAt`").
    pub(crate) fn latest_activity_at(&self) -> Option<DateTime<Utc>> {
        match (self.latest_event_at, self.latest_record_at) {
            (Some(event), Some(record)) => Some(event.max(record)),
            (event, record) => event.or(record),
        }
    }
}

/// Raise a shown session's `updatedAt` to when its recording last grew, as
/// the list reads it from the same recording summary row, so the show and
/// the list agree: that one column, on a server whose list reads the summary
/// rows. A failed read leaves the events' time, logged.
pub(crate) async fn raise_to_latest_record(
    state: &AppState,
    session: &mut ah_rest_api_contract::Session,
) {
    if !crate::handlers::sessions::lists_recordings(state) {
        return;
    }
    match RecordingSummaries::latest_record_at_of(state.db.pool(), &session.id).await {
        Ok(Some(at)) => {
            if let Ok(at) = DateTime::parse_from_rfc3339(&at) {
                session.updated_at = session.updated_at.max(at.with_timezone(&Utc));
            }
        }
        Ok(None) => {}
        Err(error) => {
            debug!(session_id = %session.id, "reading when the recording last grew failed: {error:#}");
        }
    }
}

/// The newest agent-event record time of a block, from its record headers
/// (the time each record was written, nanoseconds since the epoch): when the
/// recording last grew. `None` for a block without an agent event or with
/// only zero times.
pub(crate) fn newest_agent_record_at(
    block_events: &[ah_recorder::ahr_events::AhrEvent],
) -> Option<DateTime<Utc>> {
    block_events
        .iter()
        .filter_map(|event| match event {
            ah_recorder::ahr_events::AhrEvent::AgentEvent { ts_ns, .. } if *ts_ns > 0 => {
                Some(*ts_ns)
            }
            _ => None,
        })
        .max()
        .and_then(|ts_ns| i64::try_from(ts_ns).ok())
        .map(DateTime::<Utc>::from_timestamp_nanos)
}

fn time_text(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

/// `Some(None)` for no time, `None` for text that is no time.
#[allow(clippy::option_option)]
fn parse_time(time: Option<&str>) -> Option<Option<DateTime<Utc>>> {
    match time {
        None => Some(None),
        Some(time) => DateTime::parse_from_rfc3339(time)
            .ok()
            .map(|time| Some(time.with_timezone(&Utc))),
    }
}

/// The metadata of the regular file at `path`, without following a symlink;
/// `None` when there is none.
fn regular_file_metadata(path: &Path) -> Option<std::fs::Metadata> {
    std::fs::symlink_metadata(path).ok().filter(std::fs::Metadata::is_file)
}

fn modified_ms(metadata: &std::fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(SystemTime::UNIX_EPOCH).ok())
        .and_then(|age| i64::try_from(age.as_millis()).ok())
        .unwrap_or(0)
}

/// A recording the backfill compares with its row.
struct Recording {
    session_id: String,
    /// Whether its session was deleted (its directory carries the marker).
    deleted: bool,
    identity: Option<String>,
    len: i64,
    modified_ms: i64,
}

/// Every recording in `recordings_dir`: one listing and a `stat` per
/// recording; none is opened. Blocking IO.
fn recordings_in(recordings_dir: &Path) -> std::io::Result<Vec<Recording>> {
    let entries = match std::fs::read_dir(recordings_dir) {
        Ok(entries) => entries,
        // No recordings yet.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        // An unlistable directory is not an empty one: the backfill would
        // take every row for a deleted recording's.
        Err(error) => return Err(error),
    };
    Ok(entries
        .flatten()
        // Follows a symlinked session directory, as listing recordings always did.
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .filter(|session_id| ahr_events::is_safe_session_id_component(session_id))
        .filter_map(|session_id| {
            let path = ahr_events::events_ahr_path(recordings_dir, &session_id);
            let metadata = regular_file_metadata(&path)?;
            Some(Recording {
                deleted: crate::session_deletion::recording_marked_deleted(
                    recordings_dir,
                    &session_id,
                ),
                identity: ahr_events::file_identity_key(&path).ok(),
                len: i64::try_from(metadata.len()).unwrap_or(i64::MAX),
                modified_ms: modified_ms(&metadata),
                session_id,
            })
        })
        .collect())
}

/// Wait until every recording summary of `state`'s server matches its
/// recording as the recordings directory is now
/// ([`RecordingSummaryMaintainer::catch_up`]); at once on a server that keeps
/// none. For tests, and for a caller that wrote recordings outside the
/// server's writer registry.
pub async fn catch_up(state: &AppState) -> anyhow::Result<()> {
    match state
        .ahr_event_writers
        .as_ref()
        .and_then(|registry| registry.recording_summaries())
    {
        Some(maintainer) => maintainer.catch_up().await,
        None => Ok(()),
    }
}

/// Remove the recording summary of `session_id`, whose recording was just
/// marked deleted, so that neither the list nor the inbox shows it. A fold
/// that read the recording before the marker was written either wrote its
/// row before this removal or finds the marker before writing
/// ([`RecordingSummaryMaintainer::row_writes`]). Best-effort: a failure is
/// logged, and the fold this queues removes the row.
pub(crate) async fn forget(state: &AppState, session_id: &str) {
    let Some(maintainer) = state
        .ahr_event_writers
        .as_ref()
        .and_then(|registry| registry.recording_summaries())
    else {
        return;
    };
    let removed = {
        let _row_writes = maintainer.row_writes.lock().await;
        // The session's persisted wait state goes with it.
        if let Err(error) = crate::wait_state::delete(&maintainer.pool, session_id).await {
            warn!(session_id = %session_id, "removing a deleted session's wait state failed: {error:#}");
        }
        RecordingSummaries::delete(&maintainer.pool, session_id).await
    };
    match removed {
        Ok(()) => crate::roster::recording_folded(maintainer.roster.as_ref(), session_id, None),
        Err(error) => warn!(
            session_id = %session_id,
            "removing a deleted session's recording summary failed: {error:#}"
        ),
    }
    maintainer.notify(session_id);
}

/// The list cost of each of `session_ids` from its row's usage fold (HHP-M2
/// L1), in one read for the whole page: `None` for a session whose usage
/// has no source (no chip), and no entry for one whose row has no usage fold
/// yet (no chip either). A usage fold missing or behind its row's position
/// is asked for in the background ([`RecordingSummaryMaintainer::want_usage`]);
/// one behind is still shown, as the last one known. No recording is read.
///
/// `None` when this server keeps no recording summaries: the caller computes
/// the costs itself.
pub(crate) async fn list_costs(
    state: &AppState,
    session_ids: &[String],
) -> Option<HashMap<String, Option<ah_rest_api_contract::SessionListCost>>> {
    let maintainer = Arc::clone(state.ahr_event_writers.as_ref()?.recording_summaries()?);
    let folds = match RecordingSummaries::usage_folds(state.db.pool(), session_ids).await {
        Ok(folds) => folds,
        Err(error) => {
            warn!("reading the listed sessions' usage folds failed: {error:#}");
            return Some(HashMap::new());
        }
    };
    let mut costs = HashMap::with_capacity(folds.len());
    for row in folds {
        let stored = row
            .usage_fold
            .as_deref()
            .and_then(|json| serde_json::from_str::<StoredUsageFold>(json).ok());
        let current = stored.as_ref().is_some_and(|stored| {
            stored.file_identity == row.file_identity && stored.offset == row.folded_offset
        });
        if !current {
            maintainer.want_usage(&row.session_id, false);
        }
        if let Some(stored) = stored {
            let state = UsageFoldState {
                totals: stored.totals,
                recent: VecDeque::new(),
            };
            costs.insert(row.session_id, state.list_cost(false));
        }
    }
    Some(costs)
}

/// `session_id`'s usage fold, for a reader that counts more records into it
/// (a remote proxy's backlog of the session): the maintainer's, else the
/// row's, else an empty one. Reads no recording.
pub(crate) async fn usage_fold_of(state: &AppState, session_id: &str) -> UsageFoldState {
    let maintainer = state
        .ahr_event_writers
        .as_ref()
        .and_then(|registry| registry.recording_summaries());
    if let Some(ledger) = maintainer.and_then(|maintainer| maintainer.usage_ledger(session_id)) {
        return ledger.state;
    }
    let pool = state.db.pool();
    let Ok(Some(row)) = RecordingSummaries::get(pool, session_id).await else {
        return UsageFoldState::default();
    };
    if row.usage_fold.is_none() {
        return UsageFoldState::default();
    }
    let window = RecordingSummaries::usage_window(pool, session_id).await.ok().flatten();
    UsageFoldState::restored(
        row.usage_fold.as_deref(),
        window.as_deref(),
        &row.file_identity,
        row.folded_offset,
    )
    .or_else(|| {
        // Behind the row: its totals still count, without its window.
        let stored: StoredUsageFold = serde_json::from_str(row.usage_fold.as_deref()?).ok()?;
        Some(UsageFoldState {
            totals: stored.totals,
            recent: VecDeque::new(),
        })
    })
    .unwrap_or_default()
}

/// The list cost `row`'s stored usage fold shows (its totals, at the row's
/// position or behind it, as [`list_costs`] shows them); `None` without a
/// fold or a usage source.
pub(crate) fn row_list_cost(
    row: &RecordingSummaryRecord,
) -> Option<ah_rest_api_contract::SessionListCost> {
    let stored: StoredUsageFold = serde_json::from_str(row.usage_fold.as_deref()?).ok()?;
    UsageFoldState {
        totals: stored.totals,
        recent: VecDeque::new(),
    }
    .list_cost(false)
}

/// A watch card's cost (HHP-M6), with no pooled read when the hub holds it:
/// the maintainer's ledger when it holds the session's; else `known`, the
/// cost of the roster's recording summary (folded from the same row, kept
/// current by each fold); else the row's stored fold, one read on the read
/// pool. A card shows the totals only, so the usage window is never read
/// ([`usage_fold_of`] reads both, on the main pool).
pub(crate) async fn card_cost_of(
    state: &AppState,
    session_id: &str,
    known: Option<Option<ah_rest_api_contract::SessionListCost>>,
) -> Option<ah_rest_api_contract::SessionListCost> {
    let maintainer = state
        .ahr_event_writers
        .as_ref()
        .and_then(|registry| registry.recording_summaries());
    if let Some(ledger) = maintainer.and_then(|maintainer| maintainer.usage_ledger(session_id)) {
        return ledger.state.list_cost(false);
    }
    if let Some(cost) = known {
        return cost;
    }
    if let Some(cost) = crate::wait_state::startup_cost(state, session_id) {
        return cost;
    }
    // Coalesced with the other cards that open at once (the restart batch):
    // one usage_folds read on the read pool for all of them.
    let pool = state.db.read_pool().clone();
    CARD_COSTS
        .load(
            std::sync::Arc::as_ptr(&state.db) as usize,
            session_id,
            move |ids| {
                Box::pin(async move {
                    match RecordingSummaries::usage_folds(&pool, &ids).await {
                        Ok(folds) => Some(
                            folds
                                .into_iter()
                                .map(|fold| {
                                    let cost = fold_list_cost(fold.usage_fold.as_deref());
                                    (fold.session_id, cost)
                                })
                                .collect(),
                        ),
                        Err(error) => {
                            warn!("reading the cards' usage folds failed: {error:#}");
                            None
                        }
                    }
                })
            },
        )
        .await
        .flatten()
}

/// The watch cards' cost reads, coalesced ([`card_cost_of`]).
static CARD_COSTS: std::sync::LazyLock<
    crate::coalesce::Coalescer<Option<ah_rest_api_contract::SessionListCost>>,
> = std::sync::LazyLock::new(Default::default);

/// The list cost of a stored usage fold (its totals), as [`row_list_cost`].
pub(crate) fn fold_list_cost(
    usage_fold: Option<&str>,
) -> Option<ah_rest_api_contract::SessionListCost> {
    let stored: StoredUsageFold = serde_json::from_str(usage_fold?).ok()?;
    UsageFoldState {
        totals: stored.totals,
        recent: VecDeque::new(),
    }
    .list_cost(false)
}

/// The summaries the session list shows of the recordings of `session_ids`
/// that have a listable row, read from their rows alone.
pub(crate) async fn listed_summaries(
    state: &AppState,
    session_ids: &[String],
) -> HashMap<String, LegacySessionEventSummary> {
    if session_ids.is_empty() {
        return HashMap::new();
    }
    // The newest recordings' summaries from memory (production 0.6.18 HF7,
    // [`crate::recent_recordings`]); only the others are read.
    if let Some(topics) = state.session_store.active_sessions() {
        if let Some((mut held, missing)) =
            topics.recent_recordings.summaries(state, session_ids).await
        {
            if !missing.is_empty() {
                held.extend(listed_summaries_from_store(state, &missing).await);
            }
            return held;
        }
    }
    listed_summaries_from_store(state, session_ids).await
}

/// How many times [`listed_summaries`] read the store (tests: each test runs in
/// its own process under the runner).
#[cfg(test)]
static STORE_SUMMARY_READS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// [`listed_summaries`] read from the store.
async fn listed_summaries_from_store(
    state: &AppState,
    session_ids: &[String],
) -> HashMap<String, LegacySessionEventSummary> {
    #[cfg(test)]
    STORE_SUMMARY_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    match RecordingSummaries::listed(state.db.pool(), session_ids).await {
        // Parsed on the blocking pool: a list's page of rows, each fold state
        // parsed one after another, held an async worker for 100-700 ms on
        // production (0.6.18, 2026-11-30, two lists in flight on its workers).
        Ok(rows) => match tokio::task::spawn_blocking(move || parse_listed(&rows)).await {
            Ok(summaries) => summaries,
            Err(error) => {
                warn!("parsing the recording summaries failed: {error}");
                HashMap::new()
            }
        },
        Err(error) => {
            warn!("reading the recording summaries failed: {error:#}");
            HashMap::new()
        }
    }
}

/// The summaries of the listable `rows` ([`listed_summaries`]). Blocking:
/// one fold state parse per row.
fn parse_listed(rows: &[RecordingSummaryRecord]) -> HashMap<String, LegacySessionEventSummary> {
    #[cfg(test)]
    PARSE_THREADS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .push(std::thread::current().name().unwrap_or_default().to_string());
    rows.iter()
        .filter_map(|row| Some((row.session_id.clone(), listed_summary_of(row)?)))
        .collect()
}

/// The thread each [`parse_listed`] ran on (tests).
#[cfg(test)]
pub(crate) static PARSE_THREADS: std::sync::LazyLock<Mutex<Vec<String>>> =
    std::sync::LazyLock::new(Default::default);

/// The sessions with a listable recording summary, newest recording first:
/// those whose recording was modified at or after `modified_since` when it
/// is given, at most `limit` when it is given.
pub(crate) async fn listable_session_ids(
    state: &AppState,
    modified_since: Option<SystemTime>,
    limit: Option<usize>,
) -> Vec<String> {
    let since_ms = modified_since.map(|since| {
        since
            .duration_since(SystemTime::UNIX_EPOCH)
            .ok()
            .and_then(|age| i64::try_from(age.as_millis()).ok())
            .unwrap_or(0)
    });
    // From memory when the newest recordings answer it (production 0.6.18
    // HF7, [`crate::recent_recordings`]).
    if let Some(topics) = state.session_store.active_sessions() {
        if let Some(ids) = topics.recent_recordings.listable_ids(state, since_ms, limit).await {
            return ids;
        }
    }
    match RecordingSummaries::listable_ids(state.db.pool(), since_ms, limit).await {
        Ok(ids) => ids,
        Err(error) => {
            warn!("listing the recording summaries failed: {error:#}");
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn position() -> TailPosition {
        TailPosition {
            file_identity: "identity".to_string(),
            head: vec![0; 16],
            boundary: vec![0; 16],
            offset: 16,
            stalled: false,
            len: 16,
        }
    }

    /// A row of an older `FOLD_VERSION` is listed until the backfill refolds
    /// it; dropping it made recording-only sessions vanish from the list
    /// after every version bump.
    #[test]
    fn a_row_of_an_older_fold_version_is_still_listed() {
        let fold = Fold {
            agent_events: 3,
            ..Fold::default()
        };
        let mut row = row_of("sess", &fold, &position(), 0);
        row.fold_version = FOLD_VERSION - 1;
        let summary = listed_summary_of(&row).expect("an older row is listed as it is");
        assert_eq!(summary.event_count, 3);
    }

    /// The fold state's JSON is stored. A field added to [`FoldState`]
    /// without bumping [`FOLD_VERSION`] makes every stored row unparsable
    /// and the backfill (which compares versions, not states) never repairs
    /// them: change this literal and `FOLD_VERSION` together.
    #[test]
    fn the_stored_fold_state_shape_is_pinned_to_the_fold_version() {
        assert_eq!(FOLD_VERSION, 3, "bump together with the literal below");
        // A bump states which older rows stay current: FOLD_COMPATIBLE_FROM
        // stays when the bump changes only what a row keeps, and becomes the
        // new FOLD_VERSION when it changes what the blocks folded mean (then
        // the backfill folds every recording again, paced; an append never
        // does).
        assert_eq!(
            (FOLD_VERSION, FOLD_COMPATIBLE_FROM),
            (3, 2),
            "a fold version bump states its compatible-from"
        );
        let row = row_of("sess", &Fold::default(), &position(), 0);
        let state: serde_json::Value = serde_json::from_str(&row.fold_state).unwrap();
        let mut keys: Vec<_> = state.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "activity",
                "agent",
                "agent_exit_recorded",
                "event_count",
                "failed_in_latest_execution",
                "selected_model",
                "workspace_path",
                "workspace_provider"
            ]
        );
    }

    /// A directory that cannot be listed is not an empty one: the backfill
    /// would take every row for a deleted recording's and drop it.
    #[cfg(unix)]
    #[test]
    fn an_unlistable_recordings_directory_is_an_error_not_an_empty_listing() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("recordings");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        let unlistable = std::fs::read_dir(&dir).is_err(); // false when run as root
        let listing = recordings_in(&dir);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        if unlistable {
            assert!(
                listing.is_err(),
                "an unlistable directory must not read as empty"
            );
        }
        assert!(recordings_in(&tmp.path().join("missing")).unwrap().is_empty());
    }

    /// Only a missing recording is gone: a `stat` that fails otherwise (an
    /// unmounted volume, a permission error) keeps the row.
    #[cfg(unix)]
    #[test]
    fn a_recording_that_cannot_be_statted_is_not_gone() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let session = tmp.path().join("sess");
        std::fs::create_dir(&session).unwrap();
        std::fs::write(session.join("events.ahr"), b"x").unwrap();
        std::fs::set_permissions(&session, std::fs::Permissions::from_mode(0o000)).unwrap();
        let blocked = std::fs::symlink_metadata(session.join("events.ahr")).is_err();
        let blocked_fold = fold_recording(tmp.path(), "sess", None, NO_WAIT_ROW);
        std::fs::set_permissions(&session, std::fs::Permissions::from_mode(0o700)).unwrap();
        if blocked {
            assert!(matches!(blocked_fold, Folded::Unchanged));
        }
        std::fs::remove_file(session.join("events.ahr")).unwrap();
        assert!(matches!(
            fold_recording(tmp.path(), "sess", None, NO_WAIT_ROW),
            Folded::Gone
        ));
    }
    /// A maintainer with a registry writing through it, over a fresh
    /// recordings directory and database.
    async fn maintained(
        dir: &Path,
    ) -> (
        ah_local_db::Database,
        Arc<RecordingSummaryMaintainer>,
        ahr_events::AhrEventWriterRegistry,
    ) {
        let db = ah_local_db::Database::open_in_memory().await.expect("database");
        let maintainer = Arc::new(RecordingSummaryMaintainer::new(
            db.pool().clone(),
            dir.to_path_buf(),
            tokio::runtime::Handle::current(),
            None,
        ));
        let registry = ahr_events::AhrEventWriterRegistry::new(
            dir.to_path_buf(),
            ah_core::EventStoragePolicy::AhrOnly,
        );
        assert!(registry.set_recording_summaries(Arc::clone(&maintainer)));
        (db, maintainer, registry)
    }

    /// What a test's thread logged (S4), one line per event: its level, its
    /// message and its fields as `name=value`.
    #[derive(Clone, Default)]
    struct CapturedLogs(Arc<Mutex<Vec<String>>>);

    impl CapturedLogs {
        fn install(&self) -> tracing::subscriber::DefaultGuard {
            use tracing_subscriber::layer::SubscriberExt;
            tracing::subscriber::set_default(tracing_subscriber::registry().with(self.clone()))
        }

        fn lines(&self) -> Vec<String> {
            self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
        }
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CapturedLogs {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _context: tracing_subscriber::layer::Context<'_, S>,
        ) {
            struct Line(String);
            impl tracing::field::Visit for Line {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    if field.name() == "message" {
                        self.0.push_str(&format!(" {value:?}"));
                    } else {
                        self.0.push_str(&format!(" {}={value:?}", field.name()));
                    }
                }
            }
            let mut line = Line(event.metadata().level().to_string());
            event.record(&mut line);
            self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).push(line.0);
        }
    }

    /// A usage fill says when it starts, with its recording's size, before its
    /// end line: at INFO for a recording at least
    /// [`USAGE_FILL_START_INFO_BYTES`] long, at DEBUG for a smaller one (S4).
    #[tokio::test]
    async fn a_usage_fill_says_its_start_with_its_recording_size() {
        let logs = CapturedLogs::default();
        let _guard = logs.install();
        let tmp = tempfile::tempdir().unwrap();
        let (_db, maintainer, registry) = maintained(tmp.path()).await;
        for (index, request) in (0_u32..).zip(["req_a", "req_b", "req_c"]) {
            let event = usage(request, "local-proxy", 1_000, u64::from(index) + 1);
            registry.write_event("long", &event, index).expect("write event");
        }
        registry
            .write_event("short", &usage("req_a", "local-proxy", 1_000, 1), 0)
            .expect("write event");
        registry.flush_session("long");
        registry.flush_session("short");
        maintainer.settle().await;
        let length = |session: &str| {
            std::fs::metadata(ahr_events::events_ahr_path(tmp.path(), session))
                .unwrap()
                .len()
        };
        let (long, short) = (length("long"), length("short"));
        assert!(short < long, "the short recording is shorter");
        USAGE_FILL_START_INFO_BYTES_FOR_TESTS.store(long, std::sync::atomic::Ordering::Relaxed);
        tokio::spawn(RecordingSummaryMaintainer::fill_usage(
            Arc::downgrade(&maintainer),
            Arc::clone(&maintainer.dropped),
        ));
        maintainer.want_usage("long", true);
        maintainer.want_usage("short", false);
        let ended = |session: &str| {
            logs.lines().iter().any(|line| {
                line.contains("filled a session's usage fold from its recording")
                    && line.contains(&format!("session_id={session}"))
            })
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        while !(ended("long") && ended("short")) {
            assert!(
                Instant::now() < deadline,
                "both fills end: {:#?}",
                logs.lines()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let lines = logs.lines();
        let position = |session: &str, message: &str| {
            lines.iter().position(|line| {
                line.contains(message) && line.contains(&format!("session_id={session}"))
            })
        };
        const START: &str = "filling a session's usage fold from its recording";
        const END: &str = "filled a session's usage fold from its recording";
        let start = position("long", START)
            .unwrap_or_else(|| panic!("no start line before the fill's end: {lines:#?}"));
        assert!(
            start < position("long", END).unwrap(),
            "the start line comes first"
        );
        assert!(lines[start].starts_with("INFO"), "{}", lines[start]);
        assert!(
            lines[start].contains(&format!("recording_bytes={long}")),
            "{}",
            lines[start]
        );
        let short_start = position("short", START).expect("the short fill's start line");
        assert!(
            lines[short_start].starts_with("DEBUG"),
            "{}",
            lines[short_start]
        );
    }

    /// A usage record of `request_id`, from `source` (`local-proxy`,
    /// `transcript`), costing `input` input tokens (HHP-M2 L1).
    fn usage(
        request_id: &str,
        source: &str,
        input: u64,
        completed_at_ms: u64,
    ) -> ah_rest_api_contract::SessionEvent {
        ah_rest_api_contract::SessionEvent::LlmUsage(ah_rest_api_contract::SessionLlmUsageEvent {
            request_id: request_id.as_bytes().to_vec(),
            role: b"main".to_vec(),
            model: b"claude-opus-5-5".to_vec(),
            source: source.as_bytes().to_vec(),
            usage: Some(Arc::new(ah_rest_api_contract::TokenUsage {
                input_tokens: Some(input),
                output_tokens: Some(10),
                ..Default::default()
            })),
            completed_at_ms,
            ..Default::default()
        })
    }

    /// The list cost the usage summary makes of `events`: the figure a list
    /// showed before HHP-M2 L1, from the session's whole history.
    fn summary_list_cost(
        events: &[ah_rest_api_contract::SessionEvent],
    ) -> Option<ah_rest_api_contract::SessionListCost> {
        let table = crate::budget::price_table().expect("prices");
        let mut state = crate::usage_summary::UsageSummaryState::new();
        for event in events {
            state.fold(event);
        }
        crate::usage_summary::list_cost(&state.summary("sess", 0, table))
    }

    /// The list cost `session_id`'s row holds; `None` without a usage fold.
    /// Asserts it is at the row's position.
    async fn stored_list_cost(
        db: &ah_local_db::Database,
        session_id: &str,
    ) -> Option<Option<ah_rest_api_contract::SessionListCost>> {
        let row = RecordingSummaries::get(db.pool(), session_id)
            .await
            .expect("read")
            .expect("row");
        let stored: StoredUsageFold =
            serde_json::from_str(row.usage_fold.as_deref()?).expect("json");
        assert_eq!(
            (stored.file_identity.as_str(), stored.offset),
            (row.file_identity.as_str(), row.folded_offset),
            "the usage fold is at the row's position"
        );
        let state = UsageFoldState {
            totals: stored.totals,
            recent: VecDeque::new(),
        };
        Some(state.list_cost(false))
    }

    /// The usage fold counts a request once, and a better record of it (from
    /// a proxy, over a transcript's) in place of the earlier one: the usage
    /// summary's figures. A request without an id is always counted.
    #[test]
    fn the_usage_fold_counts_each_request_once_as_the_summary_does() {
        let table = crate::budget::price_table().expect("prices");
        let events = [
            usage("req_a", "transcript", 1_000, 1),
            usage("req_b", "local-proxy", 2_000, 2),
            usage("req_a", "local-proxy", 1_500, 3),
            usage("req_a", "transcript", 9_000, 4),
            usage("req_b", "local-proxy", 2_000, 5),
            usage("", "transcript", 500, 6),
        ];
        let mut state = UsageFoldState::default();
        for event in &events {
            state.count(event, table);
        }
        assert_eq!(
            state.totals.requests, 3,
            "req_a, req_b and the one without an id"
        );
        assert_eq!(state.list_cost(false), summary_list_cost(&events));
        assert!(state.list_cost(false).is_some_and(|cost| cost.api_equivalent_micro_usd > 0));
        assert_eq!(
            UsageFoldState::default().list_cost(false),
            None,
            "no source, no chip"
        );
        // The window is bounded.
        for index in 0..(USAGE_WINDOW + 10) {
            state.count(&usage(&format!("req_{index}"), "local-proxy", 10, 7), table);
        }
        assert_eq!(state.recent.len(), USAGE_WINDOW);
    }

    /// Fill requests are deduplicated and bounded: each session waits once,
    /// at most [`USAGE_FILL_QUEUE_MAX`] wait (a listed one is dropped past
    /// that, a session that appends goes first and pushes the last listed one
    /// out), and a session whose fill began recently is not asked for again.
    #[tokio::test]
    async fn usage_fill_requests_are_deduplicated_and_bounded() {
        let tmp = tempfile::tempdir().unwrap();
        let (_db, maintainer, _registry) = maintained(tmp.path()).await;
        for _ in 0..3 {
            for index in 0..200 {
                maintainer.want_usage(&format!("listed-{index}"), false);
            }
        }
        maintainer.want_usage("appending", true);
        let fill = maintainer.usage_fill.lock().unwrap();
        assert_eq!(fill.order.len(), USAGE_FILL_QUEUE_MAX);
        assert_eq!(fill.queued.len(), USAGE_FILL_QUEUE_MAX);
        assert_eq!(fill.order.front().map(String::as_str), Some("appending"));
        assert_eq!(
            fill.order.iter().filter(|id| id.as_str() == "listed-0").count(),
            1,
            "each session waits once"
        );
        assert!(!fill.queued.contains(&format!("listed-{}", USAGE_FILL_QUEUE_MAX - 1)));
        drop(fill);

        maintainer
            .usage_fill
            .lock()
            .unwrap()
            .began
            .insert("recent".to_string(), Instant::now());
        maintainer.want_usage("recent", true);
        assert!(
            !maintainer.usage_fill.lock().unwrap().queued.contains("recent"),
            "a fill that began recently is not asked for again"
        );
    }

    /// The maintainer keeps a session's usage fold as its recording grows, in
    /// the row (HHP-M2 L1), with the usage summary's figures. After a restart
    /// (a maintainer with nothing in memory), the next fold resumes the usage
    /// fold from the row: a retransmitted request is still counted once, and
    /// no fill from the recording's start is asked for.
    #[tokio::test]
    async fn the_usage_fold_follows_appends_and_resumes_after_a_restart_from_the_row() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        let first = [
            usage("req_a", "local-proxy", 1_000, 1),
            usage("req_b", "transcript", 2_000, 2),
        ];
        for (index, event) in (0_u32..).zip(&first) {
            registry.write_event("sess", event, index).expect("write event");
        }
        registry.flush_session("sess");
        maintainer.settle().await;
        assert!(summary_list_cost(&first).is_some());
        assert_eq!(
            stored_list_cost(&db, "sess").await,
            Some(summary_list_cost(&first))
        );

        drop(registry);
        drop(maintainer);
        let maintainer = Arc::new(RecordingSummaryMaintainer::new(
            db.pool().clone(),
            tmp.path().to_path_buf(),
            tokio::runtime::Handle::current(),
            None,
        ));
        let registry = ahr_events::AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            ah_core::EventStoragePolicy::AhrOnly,
        );
        assert!(registry.set_recording_summaries(Arc::clone(&maintainer)));
        let later = [
            // A retransmit of req_b, then a better record of it, then a new request.
            usage("req_b", "transcript", 2_000, 2),
            usage("req_b", "local-proxy", 2_500, 3),
            usage("req_c", "local-proxy", 4_000, 4),
        ];
        for (index, event) in (2_u32..).zip(&later) {
            registry.write_event("sess", event, index).expect("write event");
        }
        registry.flush_session("sess");
        maintainer.settle().await;
        let all = first.iter().chain(&later).cloned().collect::<Vec<_>>();
        assert_eq!(
            stored_list_cost(&db, "sess").await,
            Some(summary_list_cost(&all))
        );
        let fill = maintainer.usage_fill.lock().unwrap();
        assert!(
            fill.order.is_empty(),
            "resumed from the row, not filled from the start: {:?}",
            fill.order
        );
    }

    /// HHP-M6: a card's cost without a pooled read. The row's stored fold
    /// gives the cost the whole history gives, and the roster's recording
    /// summary of that row carries the same cost, so a card of a folded
    /// session takes it from memory.
    #[tokio::test]
    async fn the_roster_recording_carries_the_rows_list_cost() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        let events = [
            ah_rest_api_contract::SessionEvent::status(SessionStatus::Running, 1_000),
            usage("req_a", "local-proxy", 1_000, 2),
            usage("req_b", "transcript", 2_000, 3),
        ];
        for (index, event) in (0_u32..).zip(&events) {
            registry.write_event("sess", event, index).expect("write event");
        }
        registry.flush_session("sess");
        maintainer.settle().await;
        let row = RecordingSummaries::get(db.pool(), "sess").await.expect("read").expect("row");
        let cost = summary_list_cost(&events);
        assert!(cost.is_some(), "a usage source");
        assert_eq!(row_list_cost(&row), cost, "the row's stored fold");
        let recording = crate::roster::RosterRecording::of_row(&row).expect("listable");
        assert_eq!(recording.list_cost, cost, "the roster's recording summary");
    }

    /// HHP-M6, keeping the startup facts current: a fold installs the wait
    /// row it wrote once its transaction committed, so a card of a session
    /// that appended since the seed still answers from the facts.
    #[tokio::test]
    async fn a_fold_installs_its_wait_row_in_the_startup_facts() {
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock dependencies");
        let state = deps.into_state();
        let id = "sess-fold-facts";
        crate::wait_state::take_startup_facts(
            &state,
            &[id.to_string()],
            crate::wait_state::STARTUP_FACTS_WINDOW,
        )
        .await;
        assert!(
            matches!(crate::wait_state::startup_wait(&state, id), Some(None)),
            "no row at the seed"
        );
        let tmp = tempfile::tempdir().unwrap();
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        record(&registry, id, 3);
        maintainer.settle().await;
        let installed = crate::wait_state::startup_wait(&state, id)
            .flatten()
            .expect("the fold's row is installed");
        let stored = ah_local_db::SessionWaitStateStore::get_many(db.pool(), &[id.to_string()])
            .await
            .expect("read")
            .pop()
            .expect("the stored row");
        assert_eq!(
            (installed.needs_input, &installed.status, &installed.fold),
            (stored.needs_input, &stored.status, &stored.fold),
            "the row the fold stored"
        );
    }

    fn record(registry: &ahr_events::AhrEventWriterRegistry, session_id: &str, count: u32) {
        for index in 0..count {
            registry
                .write_event(
                    session_id,
                    &ah_rest_api_contract::SessionEvent::status(
                        SessionStatus::Running,
                        1_000 + u64::from(index),
                    ),
                    index,
                )
                .expect("write event");
        }
        registry.flush_session(session_id);
    }

    /// The maintainer advances the session's persisted wait state from the
    /// blocks it folds (`crate::wait_state`, the local-recordings path), each
    /// event at its ordinal in the file, in the summary's transaction; a
    /// recording folded from its start with no row yet gives a complete row.
    /// A refold of the same blocks (the summary row lost, an older summary
    /// version) writes the row no more: its version does not move. (That is the
    /// fold's own filter of the records at or below the row's mark; the
    /// row's guard behind it is tested in `crate::wait_state`.) A legacy
    /// park released by the user's input is released in the row, even when
    /// the release is in a later fold than the park (review findings H1, H4).
    #[tokio::test]
    async fn folded_blocks_advance_the_wait_state_once() {
        use ah_rest_api_contract::SessionEvent;
        let tmp = tempfile::tempdir().unwrap();
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        let get = || async {
            ah_local_db::SessionWaitStateStore::get(db.pool(), "sess")
                .await
                .expect("read")
                .expect("row")
        };
        record(&registry, "sess", 2);
        registry
            .write_event(
                "sess",
                &SessionEvent::status(SessionStatus::Completed, 2_000),
                2,
            )
            .expect("write event");
        registry.flush_session("sess");
        maintainer.settle().await;
        let row = get().await;
        assert!(maintainer.fold_commits() >= 1, "the row was committed");
        assert_eq!(row.recording_seq, 3, "the third agent event of the file");
        assert_eq!(
            row.origin,
            ah_local_db::WaitStateOrigin::Backfill,
            "the whole file"
        );
        assert_eq!(row.state.as_deref(), Some("ended"));
        assert_eq!(row.status.as_deref(), Some("completed"));

        // The summary row lost: the whole recording is folded again, and the
        // row's guard refuses every event it already applied; nothing is
        // written.
        RecordingSummaries::delete(db.pool(), "sess").await.expect("delete");
        maintainer.notify("sess");
        maintainer.settle().await;
        assert_eq!(
            get().await.version,
            row.version,
            "nothing was applied twice"
        );

        // A legacy park, folded; then the user's input, folded in a later
        // fold: released.
        // Resumed first: a turn end does not outlive `completed`.
        let running = SessionEvent::status(SessionStatus::Running, 2_500);
        registry.append_event("sess", &running).expect("running");
        let park = SessionEvent::session_awaiting_input("stop-hook", 3_000);
        registry.append_event("sess", &park).expect("park");
        maintainer.settle().await;
        assert!(get().await.needs_input, "parked");
        let input = SessionEvent::user_input("go on".to_string(), "text", None, None, 3_001);
        registry.append_event("sess", &input).expect("input");
        maintainer.settle().await;
        let released = get().await;
        assert!(!released.needs_input, "the input released the park");
        assert_eq!(released.recording_seq, 6);
    }

    /// S2 (hub and daemon memory climbs, 2026-12-06): a fold of a long
    /// recording from its start (no wait row: a new summary row, a usage
    /// fill, a refold) holds none of its wait-relevant events until its
    /// write: each is folded into the one row as it is read. It held every
    /// one of them, decoded, before.
    #[cfg(unix)]
    #[test]
    fn a_fold_from_the_start_holds_no_wait_event_until_its_write() {
        use ah_rest_api_contract::{SessionAgentQuestionKind, SessionDeliverer, SessionEvent};
        const RELEVANT: usize = 100_000;
        const BATCH: usize = 1_000;
        let tmp = tempfile::tempdir().unwrap();
        let registry = ahr_events::AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            ah_core::EventStoragePolicy::AhrOnly,
        );
        let event = |index: usize| {
            let ts = 1_000_000 + u64::try_from(index).unwrap();
            if index.is_multiple_of(2) {
                SessionEvent::agent_question(
                    "q-1",
                    SessionAgentQuestionKind::FreeForm,
                    "Which branch?",
                    &[],
                    ts,
                )
            } else {
                SessionEvent::session_resumed(SessionDeliverer::Human, ts)
            }
        };
        for first in (0..RELEVANT).step_by(BATCH) {
            let batch: Vec<SessionEvent> = (first..first + BATCH).map(event).collect();
            registry.append_events("sess", &batch).expect("append").expect("written");
        }
        registry.flush_session("sess");

        let Folded::Row(_, blocks) = fold_recording(tmp.path(), "sess", None, NO_WAIT_ROW) else {
            panic!("a row");
        };
        assert!(
            blocks.events.len() <= 1,
            "a from-start fold held {} wait events at once",
            blocks.events.len()
        );
        let folded = blocks.folded.expect("the read folds the wait events");
        assert_eq!(
            folded.seen, RELEVANT,
            "every wait-relevant event was folded"
        );
        let row = folded.row.expect("a row");
        assert_eq!(
            row.recording_seq,
            i64::try_from(RELEVANT).unwrap(),
            "the row is folded to the file's last event"
        );
        assert!(
            !row.to_record().unwrap().needs_input,
            "the last event resumed it"
        );
    }

    /// 25.2 staging (2026-11-27): a new FOLD_VERSION made every recording of a
    /// production copy differ, and the backfill folded them all at once, two
    /// decodes at a time back to back, starving the hub. It now folds them one
    /// at a time, the most recently written first (the active sessions before
    /// the history), paced. Three recordings written at different times are
    /// folded newest first, each with no other fold queued or running, and
    /// all get their rows.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_backfill_folds_one_recording_at_a_time_newest_first() {
        let tmp = tempfile::tempdir().unwrap();
        let sessions = ["oldest", "middle", "newest"];
        {
            let registry = ahr_events::AhrEventWriterRegistry::new(
                tmp.path().to_path_buf(),
                ah_core::EventStoragePolicy::AhrOnly,
            );
            for session_id in sessions {
                record(&registry, session_id, 2);
            }
        }
        let now = std::time::SystemTime::now();
        for (hours, session_id) in [(3_u64, "oldest"), (2, "middle"), (1, "newest")] {
            std::fs::File::options()
                .write(true)
                .open(ahr_events::events_ahr_path(tmp.path(), session_id))
                .expect("open the recording")
                .set_modified(now - Duration::from_secs(hours * 3600))
                .expect("set its modification time");
        }
        let (db, maintainer, _registry) = maintained(tmp.path()).await;
        maintainer.backfill().await.expect("backfill");
        let folds = maintainer.backfill_folds.lock().unwrap().clone();
        assert_eq!(
            folds,
            vec![
                ("newest".to_string(), 0),
                ("middle".to_string(), 0),
                ("oldest".to_string(), 0)
            ],
            "newest first, one at a time"
        );
        for session_id in sessions {
            assert!(
                RecordingSummaries::get(db.pool(), session_id).await.expect("read").is_some(),
                "{session_id}'s row"
            );
        }
    }

    /// HHP-M5 I10: the rows of the folds that finished decoding while the
    /// fold writer waited commit in one transaction, each session's row its
    /// own (its wait state advanced from its own recording).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_rows_of_several_folds_share_one_commit() {
        let tmp = tempfile::tempdir().unwrap();
        let sessions = ["one", "two", "three", "four"];
        {
            // Written before the maintainer exists: each session folds once.
            let registry = ahr_events::AhrEventWriterRegistry::new(
                tmp.path().to_path_buf(),
                ah_core::EventStoragePolicy::AhrOnly,
            );
            for (count, session_id) in (1..).zip(sessions) {
                record(&registry, session_id, count);
                // An ending moves the wait state's recording mark to it.
                registry
                    .write_event(
                        session_id,
                        &ah_rest_api_contract::SessionEvent::status(
                            SessionStatus::Completed,
                            2_000,
                        ),
                        count,
                    )
                    .expect("write event");
                registry.flush_session(session_id);
            }
        }
        let (db, maintainer, _registry) = maintained(tmp.path()).await;
        // A deletion holds the row-write lock: every fold decodes and queues
        // its row meanwhile.
        let deletion = maintainer.row_writes.lock().await;
        for session_id in sessions {
            maintainer.notify(session_id);
        }
        tokio::time::timeout(Duration::from_secs(30), async {
            while maintainer.queued_rows() < sessions.len() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("every fold queues its row");
        assert_eq!(maintainer.fold_commits(), 0);
        drop(deletion);
        maintainer.settle().await;
        assert_eq!(
            maintainer.fold_commits(),
            1,
            "one transaction for the four sessions' rows"
        );
        for (count, session_id) in (1_i64..).zip(sessions) {
            assert!(
                RecordingSummaries::get(db.pool(), session_id).await.expect("read").is_some(),
                "{session_id}'s summary"
            );
            let wait = ah_local_db::SessionWaitStateStore::get(db.pool(), session_id)
                .await
                .expect("read")
                .expect("wait-state row");
            assert_eq!(wait.recording_seq, count + 1, "{session_id}'s own ending");
        }
    }

    /// HHP-M5 I10: in a shared transaction, a session whose wait-state row
    /// changed after its fold read it rolls back to its savepoint and folds
    /// again; the other sessions' rows commit in the first transaction.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_row_overtaken_in_a_shared_commit_folds_again_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let sessions = ["kept", "overtaken"];
        {
            let registry = ahr_events::AhrEventWriterRegistry::new(
                tmp.path().to_path_buf(),
                ah_core::EventStoragePolicy::AhrOnly,
            );
            for session_id in sessions {
                record(&registry, session_id, 2);
            }
        }
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        // Both sessions have wait-state rows, from a first fold each.
        for session_id in sessions {
            maintainer.notify(session_id);
        }
        maintainer.settle().await;
        let first = maintainer.fold_commits();

        // Each session ends; their folds queue while a deletion holds the
        // row-write lock.
        let deletion = maintainer.row_writes.lock().await;
        for session_id in sessions {
            registry
                .append_event(
                    session_id,
                    &ah_rest_api_contract::SessionEvent::status(SessionStatus::Completed, 2_000),
                )
                .expect("append");
        }
        tokio::time::timeout(Duration::from_secs(30), async {
            while maintainer.queued_rows() < sessions.len() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("both folds queue their rows");
        // Written after "overtaken"'s fold read its row: its version moves.
        assert!(
            ah_local_db::SessionWaitStateStore::mark_partial(db.pool(), "overtaken")
                .await
                .expect("mark")
        );
        drop(deletion);
        maintainer.settle().await;
        assert_eq!(
            maintainer.fold_commits() - first,
            2,
            "the shared commit, then the overtaken session's own fold again"
        );
        for session_id in sessions {
            assert!(
                RecordingSummaries::get(db.pool(), session_id).await.expect("read").is_some(),
                "{session_id}'s summary"
            );
            let wait = ah_local_db::SessionWaitStateStore::get(db.pool(), session_id)
                .await
                .expect("read")
                .expect("wait-state row");
            assert_eq!(wait.recording_seq, 3, "{session_id}'s ending");
            assert_eq!(wait.state.as_deref(), Some("ended"), "{session_id}");
        }
    }

    /// M16 review finding 4: a fold whose wait-state write fails still
    /// writes the recording's summary (the session list's), and leaves the
    /// row for the backfill to rebuild.
    #[tokio::test]
    async fn a_failed_wait_state_write_keeps_the_summary_and_marks_the_row() {
        use ah_rest_api_contract::SessionEvent;
        let tmp = tempfile::tempdir().unwrap();
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        let running = SessionEvent::status(SessionStatus::Running, 1_000);
        registry.append_event("sess", &running).expect("running");
        maintainer.settle().await;
        let before = RecordingSummaries::get(db.pool(), "sess").await.unwrap().expect("summary");

        maintainer.fail_wait_state_writes(true);
        let park = SessionEvent::session_awaiting_input("stop-hook", 2_000);
        registry.append_event("sess", &park).expect("park");
        maintainer.settle().await;
        let after = RecordingSummaries::get(db.pool(), "sess").await.unwrap().expect("summary");
        assert!(
            after.folded_offset > before.folded_offset,
            "the summary moved on although the row could not"
        );
        let row = ah_local_db::SessionWaitStateStore::get(db.pool(), "sess")
            .await
            .unwrap()
            .expect("row");
        assert_eq!(
            row.origin,
            ah_local_db::WaitStateOrigin::Partial,
            "left for the backfill"
        );
    }

    /// M16 review finding 5: a recording that goes away and comes back as a
    /// new file is folded from that file's start into the row: its first
    /// records are not skipped as if they were the old file's.
    #[tokio::test]
    async fn a_recording_gone_and_back_reaches_the_row_from_its_start() {
        use ah_rest_api_contract::{SessionAgentQuestionKind, SessionEvent};
        let tmp = tempfile::tempdir().unwrap();
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        let row =
            || async { ah_local_db::SessionWaitStateStore::get(db.pool(), "sess").await.unwrap() };
        registry
            .append_event("sess", &SessionEvent::status(SessionStatus::Running, 1_000))
            .expect("running");
        registry
            .append_event(
                "sess",
                &SessionEvent::session_awaiting_input("stop-hook", 2_000),
            )
            .expect("park");
        maintainer.settle().await;
        assert_eq!(
            row().await.expect("row").kind.as_deref(),
            Some("ended_turn")
        );

        // The file goes away, without a re-import, and the maintainer sees it.
        registry.finalize_session("sess");
        std::fs::remove_file(ahr_events::events_ahr_path(tmp.path(), "sess")).expect("remove");
        maintainer.notify("sess");
        maintainer.settle().await;

        // A new file: its first two records are a resume and a question.
        registry
            .append_event(
                "sess",
                &SessionEvent::session_resumed(
                    ah_rest_api_contract::SessionDeliverer::Human,
                    3_000,
                ),
            )
            .expect("resume");
        registry
            .append_event(
                "sess",
                &SessionEvent::agent_question(
                    "q-2",
                    SessionAgentQuestionKind::FreeForm,
                    "Which branch?",
                    &[],
                    4_000,
                ),
            )
            .expect("question");
        maintainer.settle().await;
        let row = row().await.expect("the new file's row");
        assert_eq!(row.kind.as_deref(), Some("blocked_question"), "{row:?}");
        assert_eq!(row.recording_seq, 2);
    }

    /// M16, third review gap 2: an ordinary (non-delivered) user input whose
    /// text names the delivery journal's reserved field is applied like any
    /// other record: it releases a legacy park and does not mark the row
    /// partial.
    #[tokio::test]
    async fn test_text_naming_the_delivery_field_is_no_delivery() {
        use ah_rest_api_contract::SessionEvent;
        let tmp = tempfile::tempdir().unwrap();
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        registry
            .append_event("sess", &SessionEvent::status(SessionStatus::Running, 1_000))
            .expect("running");
        registry
            .append_event(
                "sess",
                &SessionEvent::session_awaiting_input("stop-hook", 2_000),
            )
            .expect("park");
        maintainer.settle().await;
        let parked = ah_local_db::SessionWaitStateStore::get(db.pool(), "sess")
            .await
            .unwrap()
            .expect("row");
        assert!(parked.needs_input, "{parked:?}");
        registry
            .append_event(
                "sess",
                &SessionEvent::user_input(
                    "why does grep find _ah_delivery_operation_id here?".to_string(),
                    "text",
                    None,
                    None,
                    3_000,
                ),
            )
            .expect("input");
        maintainer.settle().await;
        let row = ah_local_db::SessionWaitStateStore::get(db.pool(), "sess")
            .await
            .unwrap()
            .expect("row");
        assert!(
            !row.needs_input,
            "the input released the legacy park: {row:?}"
        );
        assert_ne!(row.origin, ah_local_db::WaitStateOrigin::Partial, "{row:?}");
    }

    /// A fold that changes what a session waits on wakes the inbox's readers
    /// (the cache-expiry notifier, the evaluation scheduler wait on the
    /// signal), and one that changes no wait does not.
    #[tokio::test]
    async fn a_fold_that_changes_a_wait_wakes_the_inbox() {
        use ah_rest_api_contract::SessionEvent;
        let tmp = tempfile::tempdir().unwrap();
        let (_db, maintainer, registry) = maintained(tmp.path()).await;
        let signal = Arc::new(tokio::sync::Notify::new());
        maintainer.wake_on_wait_change(Arc::clone(&signal));

        let woken = signal.notified();
        tokio::pin!(woken);
        woken.as_mut().enable();
        let running = SessionEvent::status(SessionStatus::Running, 1_000);
        registry.append_event("sess", &running).expect("running");
        let park = SessionEvent::session_awaiting_input("stop-hook", 2_000);
        registry.append_event("sess", &park).expect("park");
        maintainer.settle().await;
        tokio::time::timeout(Duration::from_secs(10), woken)
            .await
            .expect("the park woke the inbox");

        let quiet = signal.notified();
        tokio::pin!(quiet);
        quiet.as_mut().enable();
        let again = SessionEvent::status(SessionStatus::Running, 3_000);
        registry.append_event("sess", &again).expect("running again");
        maintainer.settle().await;
        assert!(
            tokio::time::timeout(Duration::from_millis(300), quiet).await.is_err(),
            "a fold that changes no wait wakes nobody"
        );
    }

    /// A fold that read a recording before its re-import must not write the
    /// old recording's row after the re-import removed it: nothing would fold
    /// the new recording until it changed again, and a resumed fold could
    /// take the old row's state for the new file's.
    #[tokio::test]
    async fn a_fold_overtaken_by_a_re_import_does_not_write_its_row() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        record(&registry, "sess", 2);
        maintainer.settle().await;

        // A fold reads the recording of two events ...
        let truncations = maintainer.truncations("sess");
        let overtaken = maintainer.read_fold("sess").await.expect("read").0;
        // ... and the session is re-imported with one: truncated, its row
        // removed (in the import's transaction), the new recording written
        // and folded.
        registry.truncate_session("sess").expect("truncate");
        RecordingSummaries::delete(db.pool(), "sess").await.expect("delete");
        record(&registry, "sess", 1);
        maintainer.settle().await;

        // Only now does the overtaken fold write.
        let again = maintainer.write_fold("sess", truncations, overtaken).await.expect("write");
        assert!(again, "an overtaken fold asks to be made again");
        maintainer.settle().await;
        let row = RecordingSummaries::get(db.pool(), "sess").await.expect("get").expect("row");
        assert_eq!(
            row.agent_event_count, 1,
            "the row follows the new recording, not the old"
        );
    }

    /// A fold task that never finishes (its runtime shut down, the task
    /// aborted) must not leave its session marked as folding: later changes
    /// would never be folded and [`RecordingSummaryMaintainer::settle`] would
    /// never return.
    #[tokio::test]
    async fn a_fold_task_lost_with_its_runtime_does_not_wedge_the_session() {
        let tmp = tempfile::tempdir().unwrap();
        let db = ah_local_db::Database::open_in_memory().await.expect("database");
        // A runtime on its own thread that never runs the task, then is
        // dropped with it still queued.
        let (handle_tx, handle_rx) = std::sync::mpsc::channel();
        let (shutdown_tx, shutdown_rx) = std::sync::mpsc::channel::<()>();
        let runtime = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().build().expect("runtime");
            handle_tx.send(runtime.handle().clone()).expect("handle");
            shutdown_rx.recv().expect("shutdown");
            drop(runtime);
        });
        let handle = handle_rx.recv().expect("handle");
        let maintainer = Arc::new(RecordingSummaryMaintainer::new(
            db.pool().clone(),
            tmp.path().to_path_buf(),
            handle,
            None,
        ));
        maintainer.notify("lost");
        shutdown_tx.send(()).expect("shut down");
        runtime.join().expect("runtime thread");

        tokio::time::timeout(Duration::from_secs(5), maintainer.settle())
            .await
            .expect("no fold is pending once its task is gone");
    }
    /// A recording rewritten in place with the same length, the same first
    /// 16 bytes and the same last 16 bytes of what was folded is not the
    /// recording the row followed: the tail must start again, not resume.
    #[tokio::test]
    async fn a_tail_notices_a_rewrite_that_kept_the_first_and_last_16_bytes() {
        let tmp = tempfile::tempdir().unwrap();
        let (_db, _maintainer, registry) = maintained(tmp.path()).await;
        record(&registry, "sess", 3);
        let path = ahr_events::events_ahr_path(tmp.path(), "sess");
        let mut tail = SessionEventsTail::new(path.clone());
        tail.read_new_blocks(|_| {}).expect("read");
        let position = tail.position().expect("position");
        tail.release_file();
        let len = std::fs::metadata(&path).unwrap().len();
        assert!(
            len > 120,
            "premise: the recording has bytes between the two windows"
        );

        let mut bytes = std::fs::read(&path).unwrap();
        // Inside the first 256 bytes, outside the first 16 and the last 16.
        bytes[100] ^= 0xff;
        std::fs::write(&path, &bytes).unwrap();

        let mut restarted = false;
        let mut resumed = SessionEventsTail::resume(path, &position);
        let _ = resumed.read_new_blocks(|block| restarted |= matches!(block, TailBlock::Restart));
        assert!(
            restarted,
            "a rewritten recording is read again from its start"
        );
    }
    /// 25.3 (2026-11-30): FOLD_VERSION 2 -> 3 made every row stale, and each
    /// live session's first append folded its whole recording again. A
    /// version 2 row is current instead: unchanged, it is kept without a
    /// block decoded; after an append, only the appended block is decoded,
    /// and the row, written at this version, is the one a fold from the
    /// start makes.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_row_of_the_previous_fold_version_resumes_from_its_position() {
        let tmp = tempfile::tempdir().unwrap();
        let registry = ahr_events::AhrEventWriterRegistry::new(
            tmp.path().to_path_buf(),
            ah_core::EventStoragePolicy::AhrOnly,
        );
        record(&registry, "sess", 3);
        let path = ahr_events::events_ahr_path(tmp.path(), "sess");
        let Folded::Row(current, _) = fold_recording(tmp.path(), "sess", None, NO_WAIT_ROW) else {
            panic!("a row");
        };
        // A version 2 row: its fold state also kept the wait.
        let mut old = *current;
        old.fold_version = 2;
        let mut state: serde_json::Value = serde_json::from_str(&old.fold_state).unwrap();
        state["wait"] = serde_json::json!({ "needs_input": false });
        old.fold_state = state.to_string();

        let before = folded_blocks(&path);
        assert!(
            matches!(
                fold_recording(tmp.path(), "sess", Some(old.clone()), NO_WAIT_ROW),
                Folded::Unchanged
            ),
            "an unchanged version 2 row is current"
        );
        assert_eq!(folded_blocks(&path), before, "nothing decoded");

        record(&registry, "sess", 2);
        let before = folded_blocks(&path);
        let Folded::Row(resumed, _) = fold_recording(tmp.path(), "sess", Some(old), NO_WAIT_ROW)
        else {
            panic!("a row");
        };
        assert_eq!(resumed.fold_version, FOLD_VERSION);
        // `record` writes each event as a block of its own.
        assert_eq!(
            folded_blocks(&path) - before,
            2,
            "only the two appended blocks are decoded"
        );
        let before = folded_blocks(&path);
        let Folded::Row(full, _) = fold_recording(tmp.path(), "sess", None, NO_WAIT_ROW) else {
            panic!("a row");
        };
        assert_eq!(
            folded_blocks(&path) - before,
            5,
            "a fold from the start decodes all five"
        );
        // The usage fold is compared by the usage tests; this fold resumes
        // none (no ledger), as a fold from the start makes one.
        let without_usage = |row: Box<RecordingSummaryRecord>| RecordingSummaryRecord {
            usage_fold: None,
            usage_window: None,
            ..*row
        };
        assert_eq!(
            without_usage(resumed),
            without_usage(full),
            "the row a fold from the start makes"
        );
    }

    /// The backfill compares rows by the same rule: an unchanged version 2
    /// row is current, so the backfill folds nothing (25.3's backfill queued
    /// all of its 29,500 rows).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_backfill_leaves_an_unchanged_row_of_a_current_older_version() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        record(&registry, "sess", 3);
        maintainer.settle().await;
        sqlx::query("UPDATE recording_summaries SET fold_version = 2 WHERE session_id = ?")
            .bind("sess")
            .execute(db.pool())
            .await
            .expect("make the row a version 2 row");
        let path = ahr_events::events_ahr_path(tmp.path(), "sess");
        let before = folded_blocks(&path);
        maintainer.backfill().await.expect("backfill");
        assert!(
            maintainer.backfill_folds.lock().unwrap().is_empty(),
            "nothing in to_fold"
        );
        assert_eq!(folded_blocks(&path), before, "nothing decoded");
        let row = RecordingSummaries::get(db.pool(), "sess").await.expect("read").expect("row");
        assert_eq!(row.fold_version, 2, "the row is kept as it is");
    }

    /// The guard for a later bump that changes what folded blocks mean: an
    /// append over a row of a version no fold resumes from decodes nothing,
    /// and the row is still listed as it is; the backfill then folds the
    /// recording again from its start, paced.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_append_never_folds_a_recording_again_from_its_start() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        record(&registry, "sess", 3);
        maintainer.settle().await;
        sqlx::query("UPDATE recording_summaries SET fold_version = 1 WHERE session_id = ?")
            .bind("sess")
            .execute(db.pool())
            .await
            .expect("make the row's version one no fold resumes from");
        let path = ahr_events::events_ahr_path(tmp.path(), "sess");

        let before = folded_blocks(&path);
        record(&registry, "sess", 1);
        maintainer.settle().await;
        assert_eq!(
            folded_blocks(&path),
            before,
            "the append's fold decodes nothing"
        );
        let kept = RecordingSummaries::get(db.pool(), "sess").await.expect("read").expect("row");
        assert_eq!(kept.fold_version, 1, "the row is kept");
        assert_eq!(kept.agent_event_count, 3);
        assert!(listed_summary_of(&kept).is_some(), "and listed as it is");

        maintainer.backfill().await.expect("backfill");
        let refolded =
            RecordingSummaries::get(db.pool(), "sess").await.expect("read").expect("row");
        assert_eq!(refolded.fold_version, FOLD_VERSION);
        assert_eq!(refolded.agent_event_count, 4, "folded from the start");
        // `record` writes each event as a block of its own.
        assert_eq!(
            folded_blocks(&path) - before,
            4,
            "every block, by the backfill"
        );
    }

    /// Under a quota of two CPUs or fewer (which `available_parallelism`
    /// honours), one recording is decoded at a time.
    #[test]
    fn folds_are_one_at_a_time_on_two_cpus_or_fewer() {
        assert_eq!(folds_at_once(Some(1)), 1);
        assert_eq!(folds_at_once(Some(2)), 1);
        assert_eq!(folds_at_once(Some(4)), FOLDS_AT_ONCE);
        assert_eq!(folds_at_once(None), FOLDS_AT_ONCE);
    }

    /// `catch_up` with only the registry's reference to the maintainer (the
    /// start's task between passes, holding none) still folds: its backfill
    /// read a count of one as a dropped maintainer and returned at once, so
    /// `handlers::sessions::tests::the_backfill_builds_refolds_and_removes_recording_summaries`
    /// failed about one run in three.
    #[tokio::test]
    async fn catch_up_through_the_registrys_reference_folds() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        record(&registry, "sess", 3);
        maintainer.settle().await;
        drop(maintainer);
        sqlx::query("UPDATE recording_summaries SET fold_version = 1 WHERE session_id = ?")
            .bind("sess")
            .execute(db.pool())
            .await
            .expect("make the row's version one that is not current");
        let lent = registry.recording_summaries().expect("the registry's maintainer");
        assert_eq!(Arc::strong_count(lent), 1, "the registry's reference alone");
        lent.catch_up().await.expect("catch up");
        let row = RecordingSummaries::get(db.pool(), "sess").await.expect("read").expect("row");
        assert_eq!(row.fold_version, FOLD_VERSION, "folded again");
    }

    /// A row written with 16-byte windows resumes after an append without a
    /// fold from the start, and the next row it writes has the wide windows.
    #[tokio::test]
    async fn a_row_with_16_byte_windows_resumes_after_an_append() {
        let tmp = tempfile::tempdir().unwrap();
        let (_db, _maintainer, registry) = maintained(tmp.path()).await;
        record(&registry, "sess", 3);
        let path = ahr_events::events_ahr_path(tmp.path(), "sess");
        let mut tail = SessionEventsTail::new(path.clone());
        tail.read_new_blocks(|_| {}).expect("read");
        let mut position = tail.position().expect("position");
        tail.release_file();
        position.head.truncate(16);
        position.boundary = position.boundary[position.boundary.len() - 16..].to_vec();

        record(&registry, "sess", 1);
        let (mut restarted, mut blocks) = (false, 0);
        let mut resumed = SessionEventsTail::resume(path, &position);
        resumed
            .read_new_blocks(|block| match block {
                TailBlock::Restart => restarted = true,
                TailBlock::Block(_) => blocks += 1,
            })
            .expect("read");
        assert!(!restarted, "an unchanged prefix is not a rewrite");
        assert_eq!(blocks, 1, "only the appended block is decoded");
        assert_eq!(
            resumed.position().expect("position").head.len(),
            256.min(
                usize::try_from(
                    std::fs::metadata(ahr_events::events_ahr_path(tmp.path(), "sess"))
                        .unwrap()
                        .len()
                )
                .unwrap()
            )
        );
    }
    /// A re-import of one session leaves the folds of the others alone: one
    /// counter for all would discard, and make again, every fold in flight
    /// at each re-import of a bulk.
    #[tokio::test]
    async fn a_re_import_of_another_session_does_not_overtake_a_fold() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        record(&registry, "sess", 2);
        record(&registry, "other", 1);
        maintainer.settle().await;
        record(&registry, "sess", 1);
        let truncations = maintainer.truncations("sess");
        let folded = maintainer.read_fold("sess").await.expect("read").0;

        registry.truncate_session("other").expect("truncate");
        let again = maintainer.write_fold("sess", truncations, folded).await.expect("write");
        assert!(
            !again,
            "another session's truncation does not overtake this fold"
        );
        let row = RecordingSummaries::get(db.pool(), "sess").await.expect("get").expect("row");
        assert_eq!(row.agent_event_count, 3);
    }

    /// A fold that passed the check and then waited for a re-import's
    /// transaction writes its row after the row was removed: a truncation
    /// counted by the time the write is done removes the row again and asks
    /// for another fold.
    #[tokio::test]
    async fn a_row_written_across_a_re_import_is_removed_again() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        record(&registry, "sess", 2);
        maintainer.settle().await;
        // The row is gone (the re-import's transaction removed it), so the
        // fold of the old recording has a row to write.
        RecordingSummaries::delete(db.pool(), "sess").await.expect("delete");
        let truncations = maintainer.truncations("sess");
        let folded = maintainer.read_fold("sess").await.expect("read").0;
        let counting = Arc::clone(&maintainer);
        *maintainer.after_row_write.lock().unwrap() =
            Some(Box::new(move || counting.truncated("sess")));

        let again = maintainer.write_fold("sess", truncations, folded).await.expect("write");
        assert!(again, "the fold is made again");
        assert_eq!(
            RecordingSummaries::get(db.pool(), "sess").await.expect("get"),
            None,
            "the old recording's row is not left behind"
        );
    }

    /// When a recording last grew is kept as the fold reads its blocks, from
    /// their record headers, whatever the records are: here a status, then a
    /// log the summary does not fold. A row folded before the column has
    /// none; the backfill gives it when its file was last written, without
    /// reading the file or folding anything again.
    #[tokio::test]
    async fn a_row_knows_when_its_recording_last_grew_and_an_old_row_learns_it_from_its_file_time()
    {
        let tmp = tempfile::tempdir().unwrap();
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        let latest = || async {
            RecordingSummaries::get(db.pool(), "sess")
                .await
                .expect("read")
                .expect("row")
                .latest_record_at
        };
        record(&registry, "sess", 2);
        let before = Utc::now();
        registry
            .write_event(
                "sess",
                &ah_rest_api_contract::SessionEvent::log(
                    ah_rest_api_contract::SessionLogLevel::Info,
                    "working".into(),
                    None,
                    5_000,
                ),
                2,
            )
            .expect("write log");
        registry.flush_session("sess");
        let after = Utc::now();
        maintainer.settle().await;
        let folded = latest().await.expect("the fold kept when the recording last grew");
        let folded_at = DateTime::parse_from_rfc3339(&folded).expect("time").with_timezone(&Utc);
        assert!(
            folded_at >= before - chrono::Duration::milliseconds(1) && folded_at <= after,
            "the log's record time {folded_at}, in {before}..={after}"
        );

        // A row folded before the column: none. The backfill fills it with
        // when the file was last written, without reading the file.
        sqlx::query("UPDATE recording_summaries SET latest_record_at = NULL")
            .execute(db.pool())
            .await
            .expect("clear");
        let path = ahr_events::events_ahr_path(tmp.path(), "sess");
        let blocks_before = folded_blocks(&path);
        let modified_ms = RecordingSummaries::get(db.pool(), "sess")
            .await
            .expect("read")
            .expect("row")
            .recording_modified_ms;
        maintainer.catch_up().await.expect("backfill");
        assert_eq!(
            latest().await,
            Some(time_text(
                DateTime::<Utc>::from_timestamp_millis(modified_ms).expect("time")
            )),
            "filled with when the file was last written"
        );
        assert_eq!(
            folded_blocks(&path),
            blocks_before,
            "nothing was folded again"
        );
        assert!(
            RecordingSummaries::missing_latest_record_at(db.pool(), 10)
                .await
                .expect("missing")
                .is_empty(),
            "no row is left to fill"
        );

        // Folded normally afterwards: the next record's header time, newer
        // than the file's last write, takes over.
        let filled = latest().await.expect("filled");
        std::thread::sleep(std::time::Duration::from_millis(5));
        registry
            .write_event(
                "sess",
                &ah_rest_api_contract::SessionEvent::log(
                    ah_rest_api_contract::SessionLogLevel::Info,
                    "still working".into(),
                    None,
                    6_000,
                ),
                3,
            )
            .expect("write log");
        registry.flush_session("sess");
        maintainer.settle().await;
        let refolded = latest().await.expect("folded");
        let at = |text: &str| DateTime::parse_from_rfc3339(text).expect("time");
        assert!(
            at(&refolded) > at(&filled),
            "the fold's header time {refolded} takes over from the file time {filled}"
        );
    }
}

#[cfg(test)]
mod recent_recordings_tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use super::*;

    fn listable_row(session_id: &str, modified_ms: i64) -> RecordingSummaryRecord {
        let fold = Fold {
            agent_events: 3,
            ..Fold::default()
        };
        let position = TailPosition {
            file_identity: "identity".to_string(),
            head: vec![0; 16],
            boundary: vec![0; 16],
            offset: 16,
            stalled: false,
            len: 16,
        };
        row_of(session_id, &fold, &position, modified_ms)
    }

    /// Production 0.6.18 HF7: a session list's recording candidates and their
    /// summaries come from the newest recordings held in memory. After the
    /// first, 20 lists of 200 (the sidebar's page) make no store read of the
    /// summaries and load nothing again. A fold of a new recording (the
    /// maintainer's commit hook) is the next list's newest candidate, and a
    /// removed recording leaves the next list at once, neither by a reload.
    ///
    /// Revert check: answer nothing from memory (`listable_ids` and
    /// `summaries` returning `None`), and every list reads the store's
    /// summaries, with no load.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[serial_test::parallel(env)]
    async fn lists_read_the_newest_recordings_from_memory() {
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock dependencies");
        let mut state = deps.into_state();
        let tmp = tempfile::tempdir().expect("tempdir");
        state.db = Arc::new(
            ah_local_db::Database::open_sqlite_path(
                &tmp.path().join("hub.sqlite"),
                &Default::default(),
            )
            .await
            .expect("a file database"),
        );
        state.session_store = Arc::new(crate::models::DatabaseSessionStore::new(Arc::clone(
            &state.db,
        )));
        let topics = state.session_store.active_sessions().expect("a store with a roster");
        for index in 0..300_i64 {
            RecordingSummaries::upsert(
                state.db.pool(),
                ah_local_db::DEFAULT_TENANT_ID,
                &listable_row(&format!("rec-{index:03}"), 1_000 + index),
            )
            .await
            .expect("a row");
        }

        let first = listable_session_ids(&state, None, Some(200)).await;
        assert_eq!(first.len(), 200);
        assert_eq!(
            first[0], "rec-299",
            "newest first, as the store orders them"
        );
        assert_eq!(first[199], "rec-100");
        let summaries = listed_summaries(&state, &first).await;
        assert_eq!(summaries.len(), 200, "every candidate's summary");
        let reads = STORE_SUMMARY_READS.load(Ordering::Relaxed);
        for _ in 0..20 {
            let ids = listable_session_ids(&state, None, Some(200)).await;
            assert_eq!(ids, first);
            assert_eq!(listed_summaries(&state, &ids).await.len(), 200);
        }
        assert_eq!(
            STORE_SUMMARY_READS.load(Ordering::Relaxed),
            reads,
            "20 lists read no summary from the store"
        );
        assert_eq!(topics.recent_recordings.loads(), 1, "one load");

        // The maintainer folds a new recording: committed, then its hook.
        let new_row = listable_row("rec-new", 9_999);
        RecordingSummaries::upsert(state.db.pool(), ah_local_db::DEFAULT_TENANT_ID, &new_row)
            .await
            .expect("the new row");
        crate::roster::recording_folded(Some(&topics), "rec-new", Some(&new_row));
        let ids = listable_session_ids(&state, None, Some(200)).await;
        assert_eq!(ids[0], "rec-new", "the new recording, by the next list");
        assert!(listed_summaries(&state, &ids).await.contains_key("rec-new"));

        // The maintainer removes a recording's row: it leaves at once.
        RecordingSummaries::delete(state.db.pool(), "rec-299").await.expect("delete");
        crate::roster::recording_folded(Some(&topics), "rec-299", None);
        let ids = listable_session_ids(&state, None, Some(200)).await;
        assert!(
            !ids.contains(&"rec-299".to_string()),
            "a removed recording leaves at once"
        );
        assert_eq!(topics.recent_recordings.loads(), 1, "no reload for either");
    }
}
