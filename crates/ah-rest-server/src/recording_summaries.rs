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
use tracing::{debug, info, warn};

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

/// How many recordings are decoded at once, on the blocking pool, where the
/// session event streams and the history loads decode too. Their rows are
/// written by the fold writer, outside this limit.
pub const FOLDS_AT_ONCE: usize = 2;

/// How often the backfill compares every recording with its row.
pub const RESCAN_INTERVAL: Duration = Duration::from_secs(10 * 60);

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

/// The pause between two background usage fills, each one recording folded
/// from its start: the fill never takes more than one recording at a time.
pub const USAGE_FILL_GAP: Duration = Duration::from_millis(250);

/// How long a checkpoint fill waits at most for the main pool to have a
/// connection to spare before it folds anyway (HHP-M6).
pub const CHECKPOINT_FILL_POOL_WAIT: Duration = Duration::from_secs(10);

/// Whether every connection of `pool` is in use and it may open no more.
fn main_pool_is_busy(pool: &sqlx::AnyPool) -> bool {
    pool.num_idle() == 0 && pool.size() >= pool.options().get_max_connections()
}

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
    /// The database whose high-water-mark group commits carry the fold
    /// writer's batches ([`Self::commit_with_appends`]); without one (a test's
    /// maintainer) each batch commits in a transaction of its own.
    group_commits: Mutex<Option<Arc<ah_local_db::Database>>>,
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
    /// The sessions whose next fold is a checkpoint fill: from the
    /// recording's start, whatever the row's usage fold
    /// ([`Self::fill_usage`], HHP-M6).
    checkpoints_wanted: Mutex<HashSet<String>>,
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
    /// Fold the recording from its start whatever the usage fold: a
    /// checkpoint fill ([`RecordingSummaryMaintainer::want_checkpoints`]).
    refold: bool,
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
    /// Sessions waiting for a checkpoint fill
    /// ([`RecordingSummaryMaintainer::want_checkpoints`]), each once.
    checkpoint_order: VecDeque<String>,
    checkpoint_queued: HashSet<String>,
    /// Whether the last fill taken was a checkpoint fill: with both queues
    /// waiting the fills alternate, so a wave of checkpoint fills after a
    /// deploy never holds back a new session's usage fill.
    last_was_checkpoint: bool,
    began: HashMap<String, Instant>,
    /// How many fills of each session began (tests).
    #[cfg(test)]
    fills: HashMap<String, u32>,
    /// How many checkpoint fills of each session began (tests).
    #[cfg(test)]
    checkpoint_fills: HashMap<String, u32>,
}

/// Which fill [`UsageFillQueue::next_fill`] took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FillKind {
    /// A session's usage fold, folded from its recording's start.
    Usage,
    /// A recording's event checkpoints, from a fold from its start (HHP-M6).
    Checkpoints,
}

impl UsageFillQueue {
    /// The next fill to make, alternating between the two queues while both
    /// wait.
    fn next_fill(&mut self) -> Option<(String, FillKind)> {
        let checkpoint = !self.checkpoint_order.is_empty()
            && (self.order.is_empty() || !self.last_was_checkpoint);
        let next = if checkpoint {
            let session_id = self.checkpoint_order.pop_front()?;
            self.checkpoint_queued.remove(&session_id);
            #[cfg(test)]
            {
                *self.checkpoint_fills.entry(session_id.clone()).or_default() += 1;
            }
            (session_id, FillKind::Checkpoints)
        } else {
            let session_id = self.order.pop_front()?;
            self.queued.remove(&session_id);
            #[cfg(test)]
            {
                *self.fills.entry(session_id.clone()).or_default() += 1;
            }
            (session_id, FillKind::Usage)
        };
        self.last_was_checkpoint = checkpoint;
        self.began.insert(next.0.clone(), Instant::now());
        if self.began.len() > 4 * USAGE_FILL_QUEUE_MAX {
            self.began.retain(|_, began| began.elapsed() < USAGE_FILL_RETRY_AFTER);
        }
        Some(next)
    }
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
    maintainer.commit_with_appends(Arc::clone(&state.db));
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
            folds: tokio::sync::Semaphore::new(FOLDS_AT_ONCE),
            row_writes: tokio::sync::Mutex::new(()),
            truncations: Mutex::new(HashMap::new()),
            #[cfg(test)]
            after_row_write: Mutex::new(None),
            #[cfg(test)]
            fail_wait_state: std::sync::atomic::AtomicBool::new(false),
            wait_changed: Mutex::new(None),
            roster,
            settled: tokio::sync::Notify::new(),
            fold_commits: std::sync::atomic::AtomicU64::new(0),
            rows: Mutex::new(RowQueue::default()),
            group_commits: Mutex::new(None),
            dropped: Arc::new(tokio::sync::Notify::new()),
            usage_ledgers: Mutex::new(UsageLedgers::default()),
            usage_fill: Mutex::new(UsageFillQueue::default()),
            usage_fill_wake: Arc::new(tokio::sync::Notify::new()),
            usage_wanted: Mutex::new(HashSet::new()),
            checkpoints_wanted: Mutex::new(HashSet::new()),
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

    /// Ask for `session_id`'s recording to be folded from its start in the
    /// background, to give it event checkpoints (HHP-M6): its row was
    /// written before checkpoints were kept, so its folds resume without
    /// the running maximum they need ([`Fold::checkpoint_cursor`]). Asked
    /// when such a row's session appends, so only active sessions are
    /// filled; ended ones stay as they are until something folds them from
    /// their start. Never blocks.
    pub(crate) fn want_checkpoints(&self, session_id: &str) {
        let mut fill = self.usage_fill.lock().unwrap_or_else(|poison| poison.into_inner());
        if fill.checkpoint_queued.contains(session_id)
            || fill
                .began
                .get(session_id)
                .is_some_and(|began| began.elapsed() < USAGE_FILL_RETRY_AFTER)
            || fill.checkpoint_queued.len() >= USAGE_FILL_QUEUE_MAX
        {
            // A full queue drops the request: the session's next append asks
            // again.
            return;
        }
        fill.checkpoint_queued.insert(session_id.to_string());
        fill.checkpoint_order.push_back(session_id.to_string());
        drop(fill);
        self.usage_fill_wake.notify_one();
    }

    /// How many checkpoint fills of `session_id` began (tests).
    #[cfg(test)]
    pub(crate) fn checkpoint_fills_of(&self, session_id: &str) -> u32 {
        let fill = self.usage_fill.lock().unwrap_or_else(|poison| poison.into_inner());
        fill.checkpoint_fills.get(session_id).copied().unwrap_or(0)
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
        // Fills made since the queue was last empty: logged when it empties
        // again, so a run can tell its fills are done (HHP-M6 restart pairs).
        let mut filled = 0_u64;
        let mut filling_since: Option<Instant> = None;
        loop {
            let Some(current) = maintainer.upgrade() else {
                return;
            };
            let next = current
                .usage_fill
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .next_fill();
            let Some((session_id, kind)) = next else {
                if filled > 0 {
                    info!(
                        filled,
                        elapsed_ms = filling_since.map_or(0, |since| {
                            u64::try_from(since.elapsed().as_millis()).unwrap_or(u64::MAX)
                        }),
                        "the usage fills are done: the fill queue is empty"
                    );
                    filled = 0;
                    filling_since = None;
                }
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
            let wanted = match kind {
                FillKind::Usage => &current.usage_wanted,
                FillKind::Checkpoints => {
                    // A checkpoint fill is not urgent: it waits for the main
                    // pool to have a connection to spare (at most
                    // CHECKPOINT_FILL_POOL_WAIT), as the backfills do.
                    let deadline = Instant::now() + CHECKPOINT_FILL_POOL_WAIT;
                    while main_pool_is_busy(&current.pool) && Instant::now() < deadline {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    &current.checkpoints_wanted
                }
            };
            wanted
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .insert(session_id.clone());
            let started = Instant::now();
            filling_since.get_or_insert(started);
            filled += 1;
            current.notify(&session_id);
            while current
                .folding
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .contains_key(&session_id)
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            wanted.lock().unwrap_or_else(|poison| poison.into_inner()).remove(&session_id);
            let elapsed = started.elapsed();
            let what = match kind {
                FillKind::Usage => "filled a session's usage fold from its recording",
                FillKind::Checkpoints => {
                    ah_hub_metrics::hub().recording_checkpoint_fills_total.with(&[]).inc();
                    "filled a recording's event checkpoints from its start"
                }
            };
            let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
            if elapsed >= Duration::from_secs(1) {
                tracing::info!(session_id = %session_id, elapsed_ms, "{what}");
            } else {
                debug!(session_id = %session_id, elapsed_ms, "{what}");
            }
            drop(current);
            let gap = match kind {
                FillKind::Usage => USAGE_FILL_GAP,
                // A 25 % duty cycle: three times the fill's own time idle.
                FillKind::Checkpoints => (elapsed * 3).max(USAGE_FILL_GAP),
            };
            tokio::select! {
                () = tokio::time::sleep(gap) => {}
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
    /// Commit the fold writer's batches inside `db`'s high-water-mark group
    /// commits, after the appends' bumps, instead of in transactions of
    /// their own (HHP-M5): a batch then shares the appends' fsync and never
    /// holds SQLite's write lock between two group commits.
    pub fn commit_with_appends(&self, db: Arc<ah_local_db::Database>) {
        *self.group_commits.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(db);
    }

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
        // A row written for a recording that grew, by a fold that could
        // keep no checkpoints: the session is active, so its recording is
        // given checkpoints in the background.
        let wants_checkpoints =
            matches!(&folded, Folded::Row(_, _, checkpoints) if checkpoints.cursorless);
        let again = self.write_fold(session_id, truncations, folded).await?;
        if again {
            return Ok(true);
        }
        if wants_checkpoints {
            self.want_checkpoints(session_id);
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
        let stored = RecordingSummaries::get(&self.pool, session_id).await?;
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
            refold: self
                .checkpoints_wanted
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
        let (row, wait, checkpoints) = match folded {
            Folded::Row(row, wait, checkpoints) => (row, wait, checkpoints),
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
        match self.write_row(session_id, truncations, row, wait, checkpoints).await? {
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
        checkpoints: RecordingCheckpoints,
    ) -> anyhow::Result<RowWritten> {
        let (done, written) = tokio::sync::oneshot::channel();
        let start_writer = {
            let mut queue = self.rows.lock().unwrap_or_else(|poison| poison.into_inner());
            queue.pending.push(QueuedRow {
                session_id: session_id.to_string(),
                truncations,
                row,
                wait,
                checkpoints,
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
    async fn write_queued_rows(self: &Arc<Self>) {
        let mut writing = Writing {
            maintainer: self.as_ref(),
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
    async fn write_rows(
        self: &Arc<Self>,
        batch: Vec<QueuedRow>,
        row_writes: tokio::sync::MutexGuard<'_, ()>,
    ) {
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
            let group_commits =
                self.group_commits.lock().unwrap_or_else(|poison| poison.into_inner()).clone();
            // HHP-M6: the wait rows the fold writes are installed in the
            // startup facts once the rows committed, by either path.
            let ((rows_back, result), written_waits) = crate::wait_state::collect_writes(async {
                match group_commits {
                    // Its outcome comes with the appends' group commit, whose
                    // own metrics count it (`ah_hub_group_commit_fold_batches_total`).
                    Some(db) => self.commit_rows_with_appends(&db, rows).await,
                    None => {
                        let transaction = std::time::Instant::now();
                        let result = self.commit_rows(&rows).await;
                        committed = Some((rows.len(), transaction.elapsed()));
                        (rows, result)
                    }
                }
            })
            .await;
            if result.is_ok() {
                crate::wait_state::install_writes(&written_waits);
            } else {
                crate::wait_state::forget_writes(&written_waits);
            }
            let rows = rows_back;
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

    /// [`Self::commit_rows`] inside the next group commit of `db`'s appends
    /// ([`ah_local_db::Database::run_in_group_commit`]): the rows' statements
    /// run on that transaction's connection after its bumps, under the same
    /// savepoints, and their outcomes count only once it has committed. The
    /// rows come back with the outcome. A batch the transaction never reached
    /// (a bump's statement failed first) comes back empty: its rows were
    /// dropped unanswered, which their folds see as an error.
    async fn commit_rows_with_appends(
        self: &Arc<Self>,
        db: &ah_local_db::Database,
        rows: Vec<QueuedRow>,
    ) -> (Vec<QueuedRow>, anyhow::Result<Vec<anyhow::Result<RowKept>>>) {
        type Outcome = (
            Vec<QueuedRow>,
            Result<(), String>,
            Vec<anyhow::Result<RowKept>>,
        );
        let (told, outcome) = tokio::sync::oneshot::channel::<Outcome>();
        let maintainer = Arc::clone(self);
        let work = ah_local_db::group_commit::group_work(move |conn| {
            Box::pin(async move {
                // HHP-M6: the rows run on the committer's task, outside the
                // caller's collection ([`crate::wait_state::collect_writes`]),
                // so their wait rows are collected here and installed in the
                // startup facts (or forgotten) once the group commit's outcome
                // is known.
                let (kept, written_waits) = crate::wait_state::collect_writes(async {
                    let mut kept = Vec::with_capacity(rows.len());
                    for row in &rows {
                        kept.push(maintainer.write_row_in(conn, row).await);
                    }
                    kept
                })
                .await;
                let done: ah_local_db::group_commit::GroupWorkDone = Box::new(move |committed| {
                    if committed.is_ok() {
                        crate::wait_state::install_writes(&written_waits);
                    } else {
                        crate::wait_state::forget_writes(&written_waits);
                    }
                    let _ = told.send((rows, committed, kept));
                });
                done
            })
        });
        if let Err(work) = db.run_in_group_commit(work) {
            // The committer is gone (its runtime ended): the batch commits in
            // a transaction of its own.
            let done = match ah_local_db::SessionWaitStateStore::begin_write(&self.pool).await {
                Ok(mut tx) => {
                    let done = work(&mut tx).await;
                    let committed = tx.commit().await.map_err(|error| error.to_string());
                    (done, committed)
                }
                Err(error) => {
                    return (
                        Vec::new(),
                        Err(anyhow::anyhow!("beginning the fold transaction: {error}")),
                    );
                }
            };
            (done.0)(done.1);
        }
        match outcome.await {
            Ok((rows, Ok(()), kept)) => {
                self.fold_commits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                (rows, Ok(kept))
            }
            Ok((rows, Err(error), _)) => (
                rows,
                Err(anyhow::anyhow!(
                    "the group commit carrying the fold rows failed: {error}"
                )),
            ),
            Err(_) => (
                Vec::new(),
                Err(anyhow::anyhow!(
                    "the group commit dropped the fold rows unrun"
                )),
            ),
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
        tx: &mut sqlx::AnyConnection,
        queued: &QueuedRow,
    ) -> anyhow::Result<RowKept> {
        let session_id = queued.session_id.as_str();
        let status = queued.row.status.as_deref().and_then(parse_status);
        let mut savepoint = sqlx::Connection::begin(&mut *tx).await?;
        upsert_row_in(&mut savepoint, queued).await?;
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
                let mut savepoint = sqlx::Connection::begin(&mut *tx).await?;
                upsert_row_in(&mut savepoint, queued).await?;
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
        let rebuilt = match crate::wait_state::rebuild_row(&self.pool, &source, session_id).await {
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
    /// [`FOLD_VERSION`], or a row whose recording is gone or deleted. The
    /// folds run in the background like any other; [`Self::settle`] waits
    /// for them.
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
        for recording in recordings {
            seen.insert(recording.session_id.clone());
            let position = positions.get(&recording.session_id);
            let current = match (&position, recording.deleted) {
                // A deleted session's recording has no row.
                (None, true) => true,
                (Some(_), true) | (None, false) => false,
                (Some(position), false) => {
                    position.fold_version == FOLD_VERSION
                        && Some(&position.file_identity) == recording.identity.as_ref()
                        && position.recording_len == recording.len
                        && position.recording_modified_ms == recording.modified_ms
                }
            };
            if !current {
                differing += 1;
                self.notify(&recording.session_id);
            }
        }
        for session_id in positions.keys().filter(|session_id| !seen.contains(*session_id)) {
            differing += 1;
            self.notify(session_id);
        }
        debug!(differing, "compared the recordings with their summaries");
        Ok(())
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
        self.backfill().await?;
        self.settle().await;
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
    /// The recording's event checkpoints the fold found, written with the
    /// row.
    checkpoints: RecordingCheckpoints,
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

/// A queued row's summary and its recording's event checkpoints, on `conn`.
async fn upsert_row_in(conn: &mut sqlx::AnyConnection, queued: &QueuedRow) -> anyhow::Result<()> {
    RecordingSummaries::upsert_in_tx(conn, ah_local_db::DEFAULT_TENANT_ID, &queued.row).await?;
    ah_local_db::RecordingEventCheckpoints::record_in_tx(
        conn,
        ah_local_db::DEFAULT_TENANT_ID,
        &queued.session_id,
        &queued.row.file_identity,
        queued.checkpoints.from_start,
        &queued.checkpoints.rows,
    )
    .await?;
    Ok(())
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
        RecordingCheckpoints,
    ),
}

/// The session's wait-state row as [`RecordingSummaryMaintainer::read_fold`]
/// found it before reading the recording.
#[derive(Debug, Clone, Copy)]
struct WaitBase {
    /// Its version; `None`: no row.
    version: Option<i64>,
    /// Its recording mark (0 without a row).
    mark: i64,
}

/// A session with no wait-state row, for tests that fold a recording alone
/// (today only Unix ones, which make a recording unreadable by its mode).
#[cfg(all(test, unix))]
const NO_WAIT_ROW: WaitBase = WaitBase {
    version: None,
    mark: 0,
};

/// A recording's fold: the summary and the agent events of every kind in the
/// blocks folded.
#[derive(Default)]
struct Fold {
    summary: LegacySessionEventSummary,
    agent_events: usize,
    /// Where the recording's event checkpoints stand at the fold's position;
    /// `None` for a row folded before they were kept, which writes none
    /// until its recording is folded from its start again.
    checkpoint_cursor: Option<CheckpointCursor>,
}

/// A recording's event checkpoints (`ah_local_db::RecordingEventCheckpoints`)
/// are kept every this many agent records (HHP-M6): a reader resuming after
/// an index decodes at most this many records before the ones it wants, plus
/// the rest of a block.
pub(crate) const CHECKPOINT_EVERY: usize = 64;

/// The running state of a recording's checkpoints at a fold's position:
/// the highest record index folded (-1 before any), and how many agent
/// records were folded since the last checkpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct CheckpointCursor {
    max_idx: i64,
    since: usize,
}

impl CheckpointCursor {
    /// At a recording's start.
    const START: Self = Self {
        max_idx: -1,
        since: 0,
    };

    /// The checkpoint at `block_off`, before a block, when it is due; then
    /// the block's agent records advance the cursor.
    fn fold_block(
        &mut self,
        block_off: u64,
        block_events: &[ah_recorder::ahr_events::AhrEvent],
    ) -> Option<ah_local_db::RecordingEventCheckpoint> {
        let due = (self.since >= CHECKPOINT_EVERY).then(|| {
            self.since = 0;
            ah_local_db::RecordingEventCheckpoint {
                block_off,
                max_idx_before: self.max_idx,
            }
        });
        for event in block_events {
            if let ah_recorder::ahr_events::AhrEvent::AgentEvent { event_idx, .. } = event {
                self.max_idx = self.max_idx.max(i64::from(*event_idx));
                self.since += 1;
            }
        }
        due
    }
}

/// The checkpoints a fold found, committed with its row.
#[derive(Debug, Default)]
struct RecordingCheckpoints {
    /// The fold read the file from its start: the file's stored checkpoints
    /// are replaced, not added to.
    from_start: bool,
    /// The fold resumed a row with no checkpoint cursor (written before
    /// checkpoints were kept), so it found none: a checkpoint fill gives the
    /// recording its own ([`RecordingSummaryMaintainer::want_checkpoints`]).
    cursorless: bool,
    rows: Vec<ah_local_db::RecordingEventCheckpoint>,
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
    /// [`Fold::checkpoint_cursor`] (HHP-M6). Optional and left out when
    /// `None`, so rows of fold version 3 written before it parse as they are
    /// (with no cursor), and no row is folded again for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkpoint_cursor: Option<CheckpointCursor>,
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
        refold: false,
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
    let stored = stored.filter(|row| row.fold_version == FOLD_VERSION);
    let table = crate::budget::price_table().ok();
    let UsageInput {
        ledger: resumed_usage,
        from_start: usage_from_start,
        refold,
    } = usage;
    // A fill folds the recording from its start, unless the usage fold is
    // already at the row's position; a checkpoint fill always does.
    let fill = refold || (usage_from_start && resumed_usage.is_none() && table.is_some());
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
        None => (
            SessionEventsTail::new(path.clone()),
            Fold {
                checkpoint_cursor: Some(CheckpointCursor::START),
                ..Fold::default()
            },
        ),
    };
    let mut checkpoints = RecordingCheckpoints {
        from_start,
        cursorless: !from_start && fold.checkpoint_cursor.is_none(),
        rows: Vec::new(),
    };
    let mut wait = crate::wait_state::RecordingBlocks {
        base_version: wait_base.version,
        from_start,
        restarted: false,
        untrusted: false,
        events: Vec::new(),
    };
    let mut wait_mark = wait_base.mark;
    // Whether the tail had a place in the file when it restarted: a tail
    // that starts from the beginning reports a restart before its first
    // block, which says nothing about the file.
    let mut placed = !from_start;
    let read = tail.read_new_blocks_at(|block, block_off| match block {
        TailBlock::Restart => {
            fold = Fold {
                checkpoint_cursor: Some(CheckpointCursor::START),
                ..Fold::default()
            };
            // Its checkpoints are made again from its start too.
            checkpoints = RecordingCheckpoints {
                from_start: true,
                cursorless: false,
                rows: Vec::new(),
            };
            // The whole file is read again from its start, so its usage is
            // folded from nothing.
            if table.is_some() {
                usage_state = Some(UsageFoldState::default());
                window_changed = true;
            }
            wait.events.clear();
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
            if let Some(cursor) = fold.checkpoint_cursor.as_mut() {
                checkpoints.rows.extend(cursor.fold_block(block_off, &block_events));
            }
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
                            wait.events.push((pos, event));
                        }
                    }
                },
            );
        }
    });
    tail.release_file();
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
            (Folded::Row(Box::new(row), wait, checkpoints), kept)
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
        checkpoint_cursor: fold.checkpoint_cursor,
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
        checkpoint_cursor: state.checkpoint_cursor,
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
    match RecordingSummaries::listable(state.db.pool(), session_ids).await {
        Ok(rows) => rows
            .iter()
            .filter_map(|row| Some((row.session_id.clone(), listed_summary_of(row)?)))
            .collect(),
        Err(error) => {
            warn!("reading the recording summaries failed: {error:#}");
            HashMap::new()
        }
    }
}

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

    /// HHP-M6: the checkpoint cursor rides in the fold state without a new
    /// fold version. A row written before it (no `checkpoint_cursor`) parses
    /// with none, and a row with one keeps it.
    #[test]
    fn the_checkpoint_cursor_is_an_optional_part_of_the_fold_state() {
        let before = row_of("sess", &Fold::default(), &position(), 0);
        assert!(!before.fold_state.contains("checkpoint_cursor"));
        assert_eq!(fold_of(&before).expect("parses").checkpoint_cursor, None);
        let cursor = CheckpointCursor {
            max_idx: 9_999,
            since: 17,
        };
        let fold = Fold {
            checkpoint_cursor: Some(cursor),
            ..Fold::default()
        };
        let row = row_of("sess", &fold, &position(), 0);
        assert_eq!(
            fold_of(&row).expect("parses").checkpoint_cursor,
            Some(cursor)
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

    /// Startup facts taken for `ids` on a fresh hub state (none has a wait
    /// row yet), for the group-commit tests below.
    async fn facts_for(ids: &[&str]) -> crate::state::AppState {
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock dependencies");
        let state = deps.into_state();
        let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
        crate::wait_state::take_startup_facts(
            &state,
            &ids,
            crate::wait_state::STARTUP_FACTS_WINDOW,
        )
        .await;
        for id in &ids {
            assert!(
                matches!(crate::wait_state::startup_wait(&state, id), Some(None)),
                "no row at the seed: {id}"
            );
        }
        state
    }

    /// HHP-M6 with HHP-M5's group commits, the restart storm's shape: the
    /// folds of appending sessions ride the appends' group commit, written on
    /// the committer's task, outside the fold writer's own collection. Each
    /// still installs its wait row in the startup facts once that commit
    /// succeeded, so every session's next card answers from them (no read).
    /// Revert check: without the collection in the group work, each write
    /// only drops its fact, and the facts no longer answer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn folds_in_the_appends_group_commit_keep_the_startup_facts_current() {
        let ids: Vec<String> = (0..20).map(|n| format!("sess-group-facts-{n}")).collect();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        let state = facts_for(&refs).await;
        let tmp = tempfile::tempdir().unwrap();
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        maintainer.commit_with_appends(Arc::new(db.clone()));
        let before = db.hwm_commit_breakdown();
        for id in &ids {
            record(&registry, id, 3);
        }
        maintainer.settle().await;
        let after = db.hwm_commit_breakdown();
        assert!(
            after.works > before.works,
            "premise: the folds rode group commits: {before:?} -> {after:?}"
        );
        let stored = ah_local_db::SessionWaitStateStore::get_many(db.pool(), &ids)
            .await
            .expect("read");
        assert_eq!(stored.len(), ids.len(), "every row stored");
        for row in stored {
            let installed = crate::wait_state::startup_wait(&state, &row.session_id)
                .flatten()
                .unwrap_or_else(|| {
                    panic!("{}: the group-committed row is installed", row.session_id)
                });
            assert_eq!(
                (installed.needs_input, &installed.status, &installed.fold),
                (row.needs_input, &row.status, &row.fold),
                "{}: the row the group commit stored",
                row.session_id
            );
        }
    }

    /// The per-row rule inside a committed group: a fold whose wait-state
    /// write fails rolls back to its savepoint and forgets that write, while
    /// the group commits the other sessions' rows. The failed session's fact
    /// is not installed (its card reads the row); the others' are.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_fold_rolled_back_inside_a_committed_group_installs_nothing() {
        let poisoned = "sess-group-poisoned";
        let healthy = "sess-group-healthy";
        let state = facts_for(&[poisoned, healthy]).await;
        let tmp = tempfile::tempdir().unwrap();
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        for statement in [
            "CREATE TRIGGER fanout_poison_insert BEFORE INSERT ON session_wait_state \
             WHEN NEW.session_id = 'sess-group-poisoned' BEGIN SELECT RAISE(ABORT, 'poisoned'); END",
            "CREATE TRIGGER fanout_poison_update BEFORE UPDATE ON session_wait_state \
             WHEN NEW.session_id = 'sess-group-poisoned' BEGIN SELECT RAISE(ABORT, 'poisoned'); END",
        ] {
            sqlx::query(statement).execute(db.pool()).await.expect("trigger");
        }
        maintainer.commit_with_appends(Arc::new(db.clone()));
        record(&registry, poisoned, 3);
        record(&registry, healthy, 3);
        maintainer.settle().await;
        assert!(
            RecordingSummaries::get(db.pool(), healthy).await.expect("read").is_some(),
            "premise: the group committed"
        );
        assert!(
            crate::wait_state::startup_wait(&state, healthy).flatten().is_some(),
            "the healthy session's row is installed"
        );
        assert!(
            crate::wait_state::startup_wait(&state, poisoned).flatten().is_none(),
            "the rolled-back write is forgotten, not installed"
        );
    }

    /// A group commit that fails installs nothing: the fold's wait-state
    /// write succeeds inside the transaction, but its COMMIT fails (a
    /// deferred foreign key the test's trigger violates), so the write is
    /// forgotten and the session's fact stays dropped (its card reads the
    /// row).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_group_commit_installs_nothing() {
        let doomed = "sess-group-doomed";
        let state = facts_for(&[doomed]).await;
        let tmp = tempfile::tempdir().unwrap();
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(db.pool())
            .await
            .expect("pragma");
        assert_eq!(foreign_keys, 1, "premise: foreign keys are enforced");
        for statement in [
            "CREATE TABLE fanout_doomed_parent (id TEXT PRIMARY KEY)",
            "CREATE TABLE fanout_doomed_child (parent TEXT REFERENCES fanout_doomed_parent(id) \
             DEFERRABLE INITIALLY DEFERRED)",
            "CREATE TRIGGER fanout_doom_insert AFTER INSERT ON session_wait_state \
             WHEN NEW.session_id = 'sess-group-doomed' \
             BEGIN INSERT INTO fanout_doomed_child (parent) VALUES ('missing'); END",
            "CREATE TRIGGER fanout_doom_update AFTER UPDATE ON session_wait_state \
             WHEN NEW.session_id = 'sess-group-doomed' \
             BEGIN INSERT INTO fanout_doomed_child (parent) VALUES ('missing'); END",
        ] {
            sqlx::query(statement).execute(db.pool()).await.expect("schema");
        }
        maintainer.commit_with_appends(Arc::new(db.clone()));
        let before = db.hwm_commit_breakdown();
        record(&registry, doomed, 3);
        maintainer.settle().await;
        let after = db.hwm_commit_breakdown();
        assert!(
            after.works > before.works,
            "premise: the fold rode a group commit"
        );
        assert!(
            ah_local_db::SessionWaitStateStore::get(db.pool(), doomed)
                .await
                .expect("read")
                .is_none(),
            "premise: the group commit failed, so no row was stored"
        );
        assert!(
            crate::wait_state::startup_wait(&state, doomed).flatten().is_none(),
            "nothing installed from a failed group commit"
        );
    }

    /// Write `count` running-status events numbered `first..`, a block per
    /// `per_block` of them (as appends flush their batches).
    fn record_blocks(
        registry: &ahr_events::AhrEventWriterRegistry,
        session_id: &str,
        first: u32,
        count: u32,
        per_block: u32,
        mut between: impl FnMut(u32),
    ) {
        for index in first..first + count {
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
            between(index);
            if (index - first) % per_block == per_block - 1 {
                registry.flush_session(session_id);
            }
        }
        registry.flush_session(session_id);
    }

    fn indexed_json(read: &ahr_events::EventsAfter) -> Vec<(u32, String)> {
        read.events
            .iter()
            .map(|(index, event)| (*index, serde_json::to_string(event).expect("encode")))
            .collect()
    }

    /// HHP-M6 deliverable 1: a reader resuming after an event index (an SSE
    /// follow's cursor after a restart, the ring cold) decodes from the
    /// checkpoint the fold stored before it, not from the recording's start.
    /// On a 10,000-event recording in blocks of 25, with a hub event mirrored
    /// in under a lower index (the hub's count) near the end, a read after
    /// 9,899 returns what a whole decode filtered by index returns, and
    /// decodes at most the 100 events it wants, the mirrored one, a
    /// checkpoint interval and one block. Without the checkpoint it decodes
    /// all 10,001.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_tail_read_from_a_cursor_decodes_only_the_blocks_after_it() {
        const PER_BLOCK: u32 = 25;
        let tmp = tempfile::tempdir().unwrap();
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        record_blocks(&registry, "long", 0, 10_000, PER_BLOCK, |index| {
            if index == 9_950 {
                registry
                    .write_event(
                        "long",
                        &ah_rest_api_contract::SessionEvent::status(SessionStatus::Running, 50_000),
                        5,
                    )
                    .expect("mirrored event");
            }
        });
        maintainer.notify("long");
        maintainer.settle().await;
        assert!(
            !ah_local_db::RecordingEventCheckpoints::all(db.pool(), "long")
                .await
                .expect("checkpoints")
                .is_empty(),
            "the fold stored checkpoints"
        );

        let path = ahr_events::events_ahr_path(tmp.path(), "long");
        let whole = ahr_events::read_session_events_after(&path, 0, Some(9_899), usize::MAX)
            .expect("whole decode");
        assert_eq!(
            whole.decoded, 10_001,
            "premise: the whole decode reads every event"
        );
        let read =
            ahr_events::session_events_after(&db, tmp.path(), "long", Some(9_899), usize::MAX)
                .await
                .expect("read after the cursor");
        assert_eq!(indexed_json(&read), indexed_json(&whole));
        assert_eq!(read.events.len(), 100);
        assert_eq!(read.events.first().map(|(index, _)| *index), Some(9_900));
        let bound = 100 + 1 + CHECKPOINT_EVERY + PER_BLOCK as usize;
        assert!(
            read.decoded <= bound,
            "decoded {} events from offset {} (at most {bound})",
            read.decoded,
            read.start
        );

        // A page: the first 10 after the cursor, and more follow.
        let page = ahr_events::session_events_after(&db, tmp.path(), "long", Some(9_899), 10)
            .await
            .expect("page");
        assert_eq!(indexed_json(&page), indexed_json(&whole)[..10].to_vec());
        assert!(page.more);
    }

    /// HHP-M6 (review of the incremental fold): a recording folded before
    /// checkpoints were kept has a row without a checkpoint cursor. Its later
    /// folds resume at the row's offset and do not know the running maximum
    /// of the blocks before it, so they write no checkpoints until the
    /// recording is folded from its start again. Here a hub event mirrored
    /// early in the file carries index 900, above the cursor of a later read
    /// (850). A checkpoint whose maximum counted only the blocks folded after
    /// the deploy would start the read after it and lose it; the read equals
    /// the whole decode filtered by index.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_recording_folded_before_checkpoints_gets_none_until_folded_from_its_start() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        record_blocks(&registry, "old", 0, 500, 25, |index| {
            if index == 100 {
                registry
                    .write_event(
                        "old",
                        &ah_rest_api_contract::SessionEvent::status(SessionStatus::Running, 90_000),
                        900,
                    )
                    .expect("mirrored event");
            }
        });
        maintainer.notify("old");
        maintainer.settle().await;
        // The row as a fold before checkpoints left it: no cursor, none
        // stored.
        let mut row = RecordingSummaries::get(db.pool(), "old")
            .await
            .expect("read")
            .expect("the summary row");
        let mut state: serde_json::Value = serde_json::from_str(&row.fold_state).expect("state");
        assert!(
            state.as_object_mut().expect("object").remove("checkpoint_cursor").is_some(),
            "premise: a fold from the start keeps a cursor"
        );
        row.fold_state = state.to_string();
        RecordingSummaries::upsert(db.pool(), ah_local_db::DEFAULT_TENANT_ID, &row)
            .await
            .expect("an older row");
        {
            let mut conn = db.pool().acquire().await.expect("connection");
            ah_local_db::RecordingEventCheckpoints::delete_on(&mut conn, "old")
                .await
                .expect("no checkpoints");
        }

        record_blocks(&registry, "old", 500, 500, 25, |_| {});
        maintainer.notify("old");
        maintainer.settle().await;
        // No fill runs here (this harness starts no fill loop), so these are
        // the incremental folds' own: none.
        assert_eq!(
            ah_local_db::RecordingEventCheckpoints::all(db.pool(), "old")
                .await
                .expect("checkpoints"),
            Vec::new(),
            "no checkpoint without the running maximum of the blocks before"
        );
        let path = ahr_events::events_ahr_path(tmp.path(), "old");
        let whole = ahr_events::read_session_events_after(&path, 0, Some(850), usize::MAX)
            .expect("whole decode");
        assert!(
            whole.events.iter().any(|(index, _)| *index == 900),
            "premise: the early mirrored event is after the cursor"
        );
        let read = ahr_events::session_events_after(&db, tmp.path(), "old", Some(850), usize::MAX)
            .await
            .expect("read after the cursor");
        assert_eq!(indexed_json(&read), indexed_json(&whole));
    }

    /// Make `session_id`'s row look written before checkpoints were kept:
    /// no checkpoint cursor in its fold state, and no checkpoints.
    async fn as_before_checkpoints(db: &ah_local_db::Database, session_id: &str) {
        let mut row = RecordingSummaries::get(db.pool(), session_id)
            .await
            .expect("read")
            .expect("the summary row");
        let mut state: serde_json::Value = serde_json::from_str(&row.fold_state).expect("state");
        assert!(
            state.as_object_mut().expect("object").remove("checkpoint_cursor").is_some(),
            "premise: a fold from the start keeps a cursor"
        );
        row.fold_state = state.to_string();
        RecordingSummaries::upsert(db.pool(), ah_local_db::DEFAULT_TENANT_ID, &row)
            .await
            .expect("an older row");
        let mut conn = db.pool().acquire().await.expect("connection");
        ah_local_db::RecordingEventCheckpoints::delete_on(&mut conn, session_id)
            .await
            .expect("no checkpoints");
    }

    /// HHP-M6 (coverage after the deploy): a recording whose row predates
    /// checkpoints gets them from one background fold from its start once
    /// its session appends (it is active), through the fill queue. A
    /// pre-deploy session that does not append (ended) is left alone. With
    /// no trigger the active one would have none until something else
    /// folded it from its start.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cursorless_recording_that_appends_gets_one_checkpoint_fill() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        for session in ["active", "ended"] {
            record_blocks(&registry, session, 0, 300, 25, |_| {});
            maintainer.notify(session);
        }
        maintainer.settle().await;
        for session in ["active", "ended"] {
            as_before_checkpoints(&db, session).await;
        }
        tokio::spawn(RecordingSummaryMaintainer::fill_usage(
            Arc::downgrade(&maintainer),
            Arc::clone(&maintainer.dropped),
        ));

        record_blocks(&registry, "active", 300, 100, 25, |_| {});
        maintainer.notify("active");
        maintainer.settle().await;
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let stored = ah_local_db::RecordingEventCheckpoints::all(db.pool(), "active")
                .await
                .expect("checkpoints");
            if !stored.is_empty() {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "the active recording got no checkpoint fill"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        maintainer.settle().await;
        assert_eq!(maintainer.checkpoint_fills_of("active"), 1);
        let row = RecordingSummaries::get(db.pool(), "active").await.expect("read").expect("row");
        assert!(
            fold_of(&row).expect("parses").checkpoint_cursor.is_some(),
            "the fill left a cursor, so later folds keep checkpoints"
        );
        let path = ahr_events::events_ahr_path(tmp.path(), "active");
        let whole = ahr_events::read_session_events_after(&path, 0, Some(350), usize::MAX)
            .expect("whole decode");
        let read =
            ahr_events::session_events_after(&db, tmp.path(), "active", Some(350), usize::MAX)
                .await
                .expect("read");
        assert_eq!(indexed_json(&read), indexed_json(&whole));
        assert!(read.start > 0, "read from a checkpoint");

        assert_eq!(
            maintainer.checkpoint_fills_of("ended"),
            0,
            "no fill without appends"
        );
        assert!(
            ah_local_db::RecordingEventCheckpoints::all(db.pool(), "ended")
                .await
                .expect("checkpoints")
                .is_empty()
        );
    }

    /// HHP-M6: right after a deploy every active pre-deploy session asks for
    /// a checkpoint fill at its first append. The fill queue alternates
    /// between them and the usage fills, so a new session's usage fill is
    /// never stuck behind the whole wave.
    #[test]
    fn checkpoint_fills_alternate_with_usage_fills() {
        let mut queue = UsageFillQueue::default();
        for index in 0..5 {
            let session = format!("old-{index}");
            queue.checkpoint_queued.insert(session.clone());
            queue.checkpoint_order.push_back(session);
        }
        for session in ["new-0", "new-1"] {
            queue.queued.insert(session.to_string());
            queue.order.push_back(session.to_string());
        }
        let taken: Vec<(String, FillKind)> = std::iter::from_fn(|| queue.next_fill()).collect();
        let kinds: Vec<FillKind> = taken.iter().map(|(_, kind)| *kind).collect();
        use FillKind::{Checkpoints as C, Usage as U};
        assert_eq!(kinds, [C, U, C, U, C, C, C]);
        assert_eq!(taken[1].0, "new-0");
        assert_eq!(taken[3].0, "new-1");
    }

    /// HHP-M6: checkpoints belong to one file. A recording replaced by
    /// another file (a re-import writes a new one) is read from its start
    /// until it is folded, never from the old file's offsets; its fold
    /// replaces the old file's checkpoints with its own.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_replaced_recording_ignores_the_old_files_checkpoints() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        record_blocks(&registry, "swap", 0, 1_000, 25, |_| {});
        maintainer.notify("swap");
        maintainer.settle().await;
        let path = ahr_events::events_ahr_path(tmp.path(), "swap");
        let old_identity = ahr_events::file_identity_key(&path).expect("identity");
        let stored = ah_local_db::RecordingEventCheckpoints::all(db.pool(), "swap")
            .await
            .expect("checkpoints");
        assert!(!stored.is_empty() && stored.iter().all(|(id, _)| *id == old_identity));

        let other = tempfile::tempdir().unwrap();
        {
            let writer = ahr_events::AhrEventWriterRegistry::new(
                other.path().to_path_buf(),
                ah_core::EventStoragePolicy::AhrOnly,
            );
            record_blocks(&writer, "swap", 0, 300, 25, |_| {});
            writer.finalize_session("swap");
        }
        std::fs::rename(ahr_events::events_ahr_path(other.path(), "swap"), &path)
            .expect("replace the recording");
        let new_identity = ahr_events::file_identity_key(&path).expect("identity");
        assert_ne!(new_identity, old_identity, "premise: another file");

        let whole = ahr_events::read_session_events_after(&path, 0, Some(250), usize::MAX)
            .expect("whole decode");
        let read = ahr_events::session_events_after(&db, tmp.path(), "swap", Some(250), usize::MAX)
            .await
            .expect("read the new file");
        assert_eq!(read.start, 0, "no checkpoint of the new file yet");
        assert_eq!(indexed_json(&read), indexed_json(&whole));
        assert_eq!(read.events.len(), 49);

        maintainer.notify("swap");
        maintainer.settle().await;
        let stored = ah_local_db::RecordingEventCheckpoints::all(db.pool(), "swap")
            .await
            .expect("checkpoints");
        assert!(
            !stored.is_empty() && stored.iter().all(|(id, _)| *id == new_identity),
            "only the new file's checkpoints: {stored:?}"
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

    /// HHP-M5: with the appends' group commits to ride
    /// ([`RecordingSummaryMaintainer::commit_with_appends`]), a fold's rows
    /// are written inside a high-water-mark group commit, not in a
    /// transaction of the fold writer's own: the summary and the wait-state
    /// row are there, and the group committer counted the batch as a work
    /// item of one of its commits.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fold_rows_ride_the_appends_group_commit() {
        use ah_rest_api_contract::SessionEvent;
        let tmp = tempfile::tempdir().unwrap();
        {
            let registry = ahr_events::AhrEventWriterRegistry::new(
                tmp.path().to_path_buf(),
                ah_core::EventStoragePolicy::AhrOnly,
            );
            record(&registry, "grouped", 2);
            registry
                .write_event(
                    "grouped",
                    &SessionEvent::status(SessionStatus::Completed, 2_000),
                    2,
                )
                .expect("write event");
            registry.flush_session("grouped");
        }
        let (db, maintainer, _registry) = maintained(tmp.path()).await;
        maintainer.commit_with_appends(Arc::new(db.clone()));
        let before = db.hwm_commit_breakdown();
        maintainer.notify("grouped");
        maintainer.settle().await;
        let after = db.hwm_commit_breakdown();
        assert!(
            after.works > before.works && after.commits > before.commits,
            "the fold batch rode a group commit: {before:?} -> {after:?}"
        );
        assert!(maintainer.fold_commits() >= 1);
        assert!(
            RecordingSummaries::get(db.pool(), "grouped").await.expect("read").is_some(),
            "the summary row"
        );
        let wait = ah_local_db::SessionWaitStateStore::get(db.pool(), "grouped")
            .await
            .expect("read")
            .expect("the wait-state row");
        assert_eq!(wait.state.as_deref(), Some("ended"));
    }

    /// 25.2 guard (HHP-M6 review): a usage fill folds a session's recording
    /// from its start again (its row has no usage fold at its position, as
    /// a list's cost asks for). For a session the startup reconciler marked
    /// interrupted (its recording's status event and its store row), and
    /// for one stopped through the store alone, while parked, the fill
    /// leaves the wait state and the listed status as they were: the row's
    /// guard refuses every event at or below its mark, so nothing is applied
    /// twice, and the status is the store's.
    #[tokio::test]
    async fn a_usage_fill_keeps_an_ended_sessions_wait_state_and_status() {
        use ah_rest_api_contract::SessionEvent;
        let tmp = tempfile::tempdir().unwrap();
        let (db, maintainer, registry) = maintained(tmp.path()).await;
        let pool = db.pool();
        assert!(
            crate::budget::price_table().is_ok(),
            "premise: a fill needs prices"
        );
        let sessions = ["interrupted", "stopped"];
        for session_id in sessions {
            ah_local_db::models::test_insert_minimal_session_row(
                pool,
                session_id,
                ah_local_db::DEFAULT_TENANT_ID,
            )
            .await
            .expect("session row");
            sqlx::query("UPDATE sessions SET status = 'running' WHERE id = ?")
                .bind(session_id)
                .execute(pool)
                .await
                .expect("running");
            for event in [
                SessionEvent::status(SessionStatus::Running, 1_000),
                SessionEvent::session_awaiting_input("stop-hook", 2_000),
            ] {
                registry.append_event(session_id, &event).expect("append");
            }
        }
        // The reconciler's interruption: its status event, then the row.
        registry
            .append_event(
                "interrupted",
                &SessionEvent::status(SessionStatus::Interrupted, 3_000),
            )
            .expect("interrupted");
        sqlx::query("UPDATE sessions SET status = 'interrupted' WHERE id = 'interrupted'")
            .execute(pool)
            .await
            .expect("interrupted row");
        maintainer.settle().await;
        // A stop the store made, with no recording event.
        sqlx::query("UPDATE sessions SET status = 'stopped' WHERE id = 'stopped'")
            .execute(pool)
            .await
            .expect("stopped row");
        crate::wait_state::set_status_now(pool, "stopped", SessionStatus::Stopped)
            .await
            .expect("stopped wait state");

        let wait_of = |session_id: &'static str| async move {
            ah_local_db::SessionWaitStateStore::get(pool, session_id)
                .await
                .expect("read")
                .expect("wait-state row")
        };
        let mut before = Vec::new();
        for session_id in sessions {
            let summary =
                RecordingSummaries::get(pool, session_id).await.expect("read").expect("summary");
            before.push((wait_of(session_id).await, summary));
        }
        assert_eq!(before[0].0.status.as_deref(), Some("interrupted"));
        assert_eq!(before[1].0.status.as_deref(), Some("stopped"));

        // No usage fold at the rows' positions (a build before it, or a
        // restart that let the ledgers go): a fill folds from the start.
        sqlx::query("UPDATE recording_summaries SET usage_fold = NULL, usage_window = NULL")
            .execute(pool)
            .await
            .expect("clear usage folds");
        maintainer.forget_usage_ledgers();
        for session_id in sessions {
            // What `Self::fill_usage` does for one session.
            maintainer.usage_wanted.lock().unwrap().insert(session_id.to_string());
            maintainer.notify(session_id);
            maintainer.settle().await;
            maintainer.usage_wanted.lock().unwrap().remove(session_id);
        }

        for (session_id, (wait, summary)) in sessions.into_iter().zip(before) {
            let after =
                RecordingSummaries::get(pool, session_id).await.expect("read").expect("summary");
            assert!(
                after.usage_fold.is_some(),
                "premise: {session_id}'s fill folded its usage from the start"
            );
            let wait_after = wait_of(session_id).await;
            // Every write raises `version` and `updated_at`: an equal row was
            // not written.
            assert_eq!(
                wait_after, wait,
                "{session_id}'s wait state is untouched by the fill"
            );
            assert_eq!(
                (
                    after.status.as_deref(),
                    after.status_at.as_deref(),
                    after.folded_offset
                ),
                (
                    summary.status.as_deref(),
                    summary.status_at.as_deref(),
                    summary.folded_offset
                ),
                "{session_id}'s listed status"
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
}
