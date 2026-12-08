// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The roster of active sessions (Hub Hot-Path Performance, HHP-M3;
//! `specs/REST-Service/API.md` § Hot-path performance architecture).
//!
//! The roster is not a map of its own: it is the [`ActiveSessions`] topics
//! (HHP-M4), read through [`ActiveSessions::snapshot`]. This module owns
//! what a topic's metadata says of its session ([`ActiveSessionMeta::session`]
//! and [`ActiveSessionMeta::roster`]) and answers the running list from it,
//! so `GET /api/v1/sessions?status=running` costs the active sessions, never
//! the history.
//!
//! # What a topic's session is
//!
//! A topic's `session` is the session's **stored row reconciled with its
//! folded recording summary**, as the session list reconciles them
//! (`reconcile_session_with_event_summary_and_recorders`), but without the
//! live-recorder rule, which depends on the process table at the time of a
//! request. So the topic is `ended` exactly when the session cannot be
//! listed as active unless a live recorder revives it. The list adds those
//! revivals from the recorders running at the time of the request.
//!
//! # The feeds
//!
//! Every input of that projection reaches the topic as it changes:
//!
//! - **The store's writes**, through the session lifecycle journal
//!   ([`crate::session_lifecycle::SessionLifecycleJournal::feed_roster`]),
//!   which every write path of a store already reports to with the whole
//!   session and its owning team: creation, `update_session`, the recorder's
//!   terminal publication, a refresh from the durable row, and deletion
//!   ([`session_written`], [`session_removed`]). They are fed before the
//!   journal's de-duplication by status, so a write that changes no status
//!   (a title, a priority) still reaches the topic.
//! - **The recording summaries**, from the one writer of their rows
//!   ([`crate::recording_summaries::RecordingSummaryMaintainer`]), after the
//!   row's transaction commits ([`recording_folded`]).
//! - **The rows the roster has not seen** since the process started: a
//!   startup [`seed`] of the active rows and of the recently written active
//!   recordings, and a by-id resolution of a topic a recording entered
//!   before its row was known ([`RosterRow::Unknown`]), made once, by the
//!   first list that needs it.
//!
//! Topics are entered only for sessions whose projection is active; a write
//! to an ended session updates its topic if it still has one. Eviction is
//! the fan-out's ([`ActiveSessions::evict_ended`]); deletion removes the
//! topic at once.
//!
//! # Locks
//!
//! The feeds take only the topic map's shard locks and a topic's metadata
//! `watch` (both leaf locks, [`crate::active_session`] § Locks): they do no
//! I/O and never wait. The journal calls [`session_written`] under its own
//! lock, which orders the roster's updates of a session as the journal
//! orders its records.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use ah_local_db::RecordingSummaryRecord;
use ah_rest_api_contract::{FilterQuery, Session, SessionStatus};

use crate::active_session::{ActiveSessionMeta, ActiveSessions};
use crate::handlers::sessions::LegacySessionEventSummary;
use crate::models::PersistedAgentConfigState;
use crate::session_lifecycle::TeamScope;

/// What a topic's session is projected from (module docs). Lives in
/// [`ActiveSessionMeta::roster`]; written only by this module's feeds.
#[derive(Clone, Debug, Default)]
pub struct RosterFacts {
    /// The session's owning team, as the store recorded it (`None`: not
    /// known, which a team-scoped list treats as another team's).
    pub(crate) team: TeamScope,
    /// The session's stored row.
    pub(crate) row: RosterRow,
    /// The session's folded recording summary, when it has a listable one.
    pub(crate) recording: Option<Arc<RosterRecording>>,
    /// The session's Manager settings as its row stores them
    /// (`InternalSession::manager_request`, `specs/Manager-Agent.md`
    /// FM-AREQ8), kept current by the same writes as the row: what
    /// `InboxItem.manager` is filled from, with no read per inbox poll.
    pub(crate) manager: Option<Arc<ah_rest_api_contract::ManagerRequest>>,
    /// Incremented by every feed: the row check ([`check_rows`]) applies a
    /// row it read only when no feed wrote the topic since.
    pub(crate) generation: u64,
}

/// A session's stored row, as far as the roster knows it.
#[derive(Clone, Debug, Default)]
pub(crate) enum RosterRow {
    /// Not known yet: the topic was entered from a recording. The first list
    /// that needs it reads it by id ([`resolve_unknown_rows`]).
    #[default]
    Unknown,
    /// The store has no row for the session: it exists only as a recording.
    Absent,
    /// The row, and the state of its persisted agent configuration (which
    /// decides whether the recording may supply the session's agent).
    Present {
        session: Arc<Session>,
        agent_config: PersistedAgentConfigState,
    },
}

/// A recording's folded summary, as the session list reads it.
#[derive(Debug)]
pub(crate) struct RosterRecording {
    pub(crate) summary: LegacySessionEventSummary,
    /// The recording's modification time when it was folded, in
    /// milliseconds since the epoch: a recording-only session is listed
    /// under an active status filter only while this is within
    /// `ACTIVE_LEGACY_RECORDING_SCAN_WINDOW`, as the store path lists it.
    pub(crate) modified_ms: i64,
    /// The list cost of the row's stored usage fold
    /// ([`crate::recording_summaries::row_list_cost`]): what a watch card
    /// shows when the maintainer holds no ledger of the session (HHP-M6).
    pub(crate) list_cost: Option<ah_rest_api_contract::SessionListCost>,
}

impl RosterRecording {
    /// The listable summary of `row`, or `None` when the list would not
    /// show the row.
    pub(crate) fn of_row(row: &RecordingSummaryRecord) -> Option<Self> {
        Some(Self {
            summary: crate::recording_summaries::listed_summary_of(row)?,
            modified_ms: row.recording_modified_ms,
            list_cost: crate::recording_summaries::row_list_cost(row),
        })
    }
}

/// The roster's own state, kept beside the topics
/// ([`ActiveSessions::roster`]).
#[derive(Debug, Default)]
pub struct RosterState {
    /// Whether the startup [`seed`] completed: until it has, the roster may
    /// be missing sessions active before the process started, and lists are
    /// answered by the store.
    seeded: AtomicBool,
    /// Whether a seed is scheduled or running ([`seed_scheduled`], or the
    /// seed's start, until it ends): what [`await_seed`] waits for.
    seeding: AtomicBool,
    /// Notified when a seed ends, seeded or not.
    seed_ended: tokio::sync::Notify,
    /// While the seed runs, the sessions the feeds wrote: the seed's rows of
    /// these are older than what the feeds gave, and are not applied (a
    /// session ended by a write during the seed must not be entered from the
    /// row the seed read before it).
    written_while_seeding: std::sync::Mutex<Option<HashSet<String>>>,
}

impl RosterState {
    pub fn is_seeded(&self) -> bool {
        self.seeded.load(Ordering::Acquire)
    }

    /// A seed is scheduled or starts: the writes from now on are noted, and
    /// [`await_seed`] waits for its end. Scheduling and then starting the
    /// same seed keeps the writes noted since it was scheduled.
    fn begin_seeding(&self) {
        self.written().get_or_insert_with(HashSet::new);
        self.seeding.store(true, Ordering::Release);
    }

    /// End the seed; the roster answers lists from now on when it `seeded`.
    fn end_seeding(&self, seeded: bool) {
        *self.written() = None;
        if seeded {
            self.seeded.store(true, Ordering::Release);
        }
        self.seeding.store(false, Ordering::Release);
        self.seed_ended.notify_waiters();
    }

    /// Wait for a scheduled or running seed to end, at most `bound`, and say
    /// whether the roster is seeded then. Returns at once when it is seeded,
    /// or when no seed is scheduled (a store without one, a seed that already
    /// failed), uncounted: the store answers those. A seed that outlasts
    /// `bound` or ends unseeded is counted as a fallback.
    async fn await_seeded(&self, bound: Duration) -> bool {
        if self.is_seeded() {
            return true;
        }
        let deadline = tokio::time::Instant::now() + bound;
        loop {
            let ended = self.seed_ended.notified();
            tokio::pin!(ended);
            // Registered before the checks, so an end between a check and
            // the wait is not missed.
            ended.as_mut().enable();
            if self.is_seeded() {
                return true;
            }
            if !self.seeding.load(Ordering::Acquire) {
                return false;
            }
            if tokio::time::timeout_at(deadline, ended).await.is_err() {
                seed_fallback("timeout");
                return false;
            }
            if !self.is_seeded() && !self.seeding.load(Ordering::Acquire) {
                seed_fallback("failed");
                return false;
            }
        }
    }

    fn note_write(&self, session_id: &str) {
        if let Some(written) = self.written().as_mut() {
            written.insert(session_id.to_string());
        }
    }

    fn written_while_seeding(&self, session_id: &str) -> bool {
        self.written().as_ref().is_some_and(|written| written.contains(session_id))
    }

    fn written(&self) -> std::sync::MutexGuard<'_, Option<HashSet<String>>> {
        self.written_while_seeding
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// A stored row the store read for the roster
/// ([`crate::models::SessionStore::roster_rows`]).
#[derive(Clone, Debug)]
pub struct RosterRowRecord {
    pub session: Session,
    pub(crate) agent_config: PersistedAgentConfigState,
    pub team: TeamScope,
    /// The row's Manager settings ([`RosterFacts::manager`]).
    pub manager: Option<ah_rest_api_contract::ManagerRequest>,
}

/// What a write tells the roster of the session's Manager settings.
#[derive(Debug, Clone, Copy)]
pub enum ManagerWrite<'a> {
    /// The writer holds only the public session: the settings stay as the
    /// roster knows them.
    Unknown,
    /// The writer holds the whole session: these are its settings.
    Known(Option<&'a ah_rest_api_contract::ManagerRequest>),
}

/// Every status, for the seed's per-status reads and the filter check. A
/// test matches it exhaustively, so a new status cannot be missed.
pub(crate) const ALL_STATUSES: [SessionStatus; 15] = [
    SessionStatus::Queued,
    SessionStatus::Provisioning,
    SessionStatus::Running,
    SessionStatus::Pausing,
    SessionStatus::Paused,
    SessionStatus::Resuming,
    SessionStatus::Stopping,
    SessionStatus::Stopped,
    SessionStatus::Completed,
    SessionStatus::Failed,
    SessionStatus::Cancelled,
    SessionStatus::Finished,
    SessionStatus::Reclaimed,
    SessionStatus::Interrupted,
    SessionStatus::PausedByBudget,
];

/// The statuses a session may have while its topic is active.
pub(crate) fn active_statuses() -> impl Iterator<Item = SessionStatus> {
    ALL_STATUSES.into_iter().filter(|status| !status.is_terminal())
}

// ---------------------------------------------------------------------------
// The projection
// ---------------------------------------------------------------------------

/// The session a topic's facts describe (module docs), or `None` when they
/// describe none (no row known and no listable recording).
fn project(session_id: &str, facts: &RosterFacts) -> Option<Session> {
    match (&facts.row, &facts.recording) {
        (
            RosterRow::Present {
                session,
                agent_config,
            },
            recording,
        ) => {
            let mut session = Session::clone(session);
            if let Some(recording) = recording {
                crate::handlers::sessions::reconcile_with_summary(
                    &mut session,
                    &recording.summary,
                    *agent_config,
                    &HashSet::new(),
                );
            }
            Some(session)
        }
        (RosterRow::Absent | RosterRow::Unknown, Some(recording)) => {
            Some(crate::handlers::sessions::recording_only_projection(
                &default_tenant(),
                session_id,
                recording.summary.clone(),
                &HashSet::new(),
            ))
        }
        (RosterRow::Absent | RosterRow::Unknown, None) => None,
    }
}

fn default_tenant() -> ah_local_db::TenantContext {
    ah_local_db::TenantContext::default()
}

/// Change a session's facts with `change` and re-project its topic. Enters
/// the topic when it has none and the projection is active; removes it when
/// the facts describe no session.
fn update_facts(topics: &ActiveSessions, session_id: &str, change: impl Fn(&mut RosterFacts)) {
    if let Some(topic) = topics.get(session_id) {
        let mut gone = false;
        topic.update_meta(|meta| {
            change(&mut meta.roster);
            meta.roster.generation += 1;
            match project(session_id, &meta.roster) {
                Some(session) => meta.session = Arc::new(session),
                None => gone = true,
            }
        });
        if gone {
            topics.remove(session_id);
        }
        return;
    }
    let mut facts = RosterFacts::default();
    change(&mut facts);
    let Some(session) = project(session_id, &facts) else {
        return;
    };
    if session.status.is_terminal() {
        return;
    }
    let topic = topics.get_or_enter(session_id, || {
        let mut meta = ActiveSessionMeta::new(session.clone());
        meta.roster = facts.clone();
        // The roster does not know how many events the session has: the
        // publish path numbers the topic from the durable log before its
        // first publish (HHP-M4).
        (meta, crate::active_session::SEQ_UNKNOWN)
    });
    // Another feed entered the topic between the lookup and the entry: apply
    // this change over what it holds.
    topic.update_meta(|meta| {
        change(&mut meta.roster);
        meta.roster.generation += 1;
        if let Some(session) = project(session_id, &meta.roster) {
            meta.session = Arc::new(session);
        }
    });
}

// ---------------------------------------------------------------------------
// The feeds
// ---------------------------------------------------------------------------

/// The store wrote `session` (created, updated, refreshed or published a
/// status), owned by `team` when the store said so.
pub fn session_written(
    topics: &ActiveSessions,
    session: &Session,
    team: &TeamScope,
    manager: ManagerWrite<'_>,
) {
    topics.roster.note_write(&session.id);
    // HF4: an id found unknown is not answered from memory once written.
    crate::unknown_sessions::forget(&session.id);
    // A cached ended card of the session is dropped when the write changes
    // what it shows (HHP-M3; a resume writes the row back to an active
    // status).
    crate::ended_cards::session_row_written(
        &session.id,
        &session.status,
        session.org_id.as_deref(),
        team.as_ref().map(|team| team.as_deref()),
    );
    let row = Arc::new(session.clone());
    let manager = match manager {
        ManagerWrite::Unknown => None,
        ManagerWrite::Known(manager) => Some(manager.cloned().map(Arc::new)),
    };
    update_facts(topics, &session.id, |facts| {
        if let Some(manager) = &manager {
            facts.manager = manager.clone();
        }
        // A session written in this process carries the agent the request
        // path chose: its configuration is authoritative, as a cache-only
        // session's is in the store path.
        facts.row = RosterRow::Present {
            session: Arc::clone(&row),
            agent_config: PersistedAgentConfigState::Valid,
        };
        if team.is_some() {
            facts.team = team.clone();
        }
    });
}

/// The store changed the session's priority alone (`set_session_priority`,
/// which bypasses the journal).
pub fn priority_changed(
    topics: &ActiveSessions,
    session_id: &str,
    priority: ah_domain_types::SessionPriority,
) {
    if topics.get(session_id).is_none() {
        return;
    }
    update_facts(topics, session_id, |facts| {
        if let RosterRow::Present { session, .. } = &mut facts.row {
            Arc::make_mut(session).priority = priority;
        }
    });
}

/// A re-registration replaced the session's epoch start with its known one
/// (`DirectSessions` writes the row's `started_at` alone, outside the
/// journal; `handlers::direct_sessions::update_registered`). The roster's
/// copy of the row takes it, as its start and its creation time, and as its
/// update when that was older.
pub fn started_at_changed(
    topics: &ActiveSessions,
    session_id: &str,
    started_at: chrono::DateTime<chrono::Utc>,
) {
    if topics.get(session_id).is_none() {
        return;
    }
    update_facts(topics, session_id, |facts| {
        if let RosterRow::Present { session, .. } = &mut facts.row {
            let session = Arc::make_mut(session);
            session.started_at = Some(started_at);
            session.created_at = started_at;
            // A row with no end reads its update as its start
            // (`models::session_from_record`): the epoch one too.
            session.updated_at = session.updated_at.max(started_at);
        }
    });
}

/// The owning team the roster holds for `session_id` (read with its row),
/// `None` when it holds none: what a lifecycle record carries when the store
/// that wrote it could not state the team.
pub fn team_of(topics: &ActiveSessions, session_id: &str) -> TeamScope {
    topics.get(session_id).and_then(|topic| topic.meta().roster.team.clone())
}

/// The Manager settings the roster holds for `session_id`
/// ([`RosterFacts::manager`]); `None` when it holds the session without
/// settings, or does not hold it. What an inbox item's `manager`
/// (`specs/Manager-Agent.md` FM25) is filled from, with no read of the
/// session per poll.
pub fn manager_of(
    topics: &ActiveSessions,
    session_id: &str,
) -> Option<Arc<ah_rest_api_contract::ManagerRequest>> {
    topics.get(session_id).and_then(|topic| topic.meta().roster.manager.clone())
}

/// The store deleted the session.
pub fn session_removed(topics: &ActiveSessions, session_id: &str) {
    topics.roster.note_write(session_id);
    crate::ended_cards::dropped(session_id);
    topics.remove(session_id);
}

/// The recording summaries' writer committed `row` for `session_id` (or,
/// `None`, removed it: the recording is gone or the session deleted). Called
/// only after the row's transaction committed.
pub fn recording_folded(
    topics: Option<&Arc<ActiveSessions>>,
    session_id: &str,
    row: Option<&RecordingSummaryRecord>,
) {
    // HF4: a recording of the id (legacy material) ends its 404 from memory.
    if row.is_some() {
        crate::unknown_sessions::forget(session_id);
    }
    // A cached ended card of the session is dropped when its usage fold,
    // and so its cost, changed (HHP-M3). Whether or not the store keeps
    // topics.
    crate::ended_cards::summary_written(
        session_id,
        row.is_none(),
        row.and_then(|row| row.usage_fold.as_deref()),
    );
    let Some(topics) = topics else {
        return;
    };
    topics.recent_recordings.written(session_id, row);
    let recording = row.and_then(RosterRecording::of_row).map(Arc::new);
    update_facts(topics, session_id, |facts| {
        facts.recording = recording.clone()
    });
}

/// Rows the store read for the roster: each becomes its session's row.
/// `asked` are the ids that were read; those without a row are recorded as
/// [`RosterRow::Absent`].
fn rows_resolved(topics: &ActiveSessions, asked: &[String], rows: Vec<RosterRowRecord>) {
    let mut absent = asked.iter().map(String::as_str).collect::<HashSet<_>>();
    for record in rows {
        absent.remove(record.session.id.as_str());
        if topics.roster.written_while_seeding(&record.session.id) {
            continue;
        }
        let row = Arc::new(record.session);
        let manager = record.manager.map(Arc::new);
        update_facts(topics, &row.id.clone(), |facts| {
            // A write fed since the read is newer than the row read: keep it.
            let written = matches!(facts.row, RosterRow::Present { .. });
            if !written {
                facts.row = RosterRow::Present {
                    session: Arc::clone(&row),
                    agent_config: record.agent_config,
                };
            }
            if facts.team.is_none() {
                facts.team = record.team.clone();
            }
            // The row's settings, unless a write of the whole session gave
            // newer ones; a write that held only the public session left
            // them unknown, and the row fills them.
            if !written || facts.manager.is_none() {
                facts.manager = manager.clone();
            }
        });
    }
    for session_id in absent {
        update_facts(topics, session_id, |facts| {
            if matches!(facts.row, RosterRow::Unknown) {
                facts.row = RosterRow::Absent;
            }
        });
    }
}

// ---------------------------------------------------------------------------
// The seed
// ---------------------------------------------------------------------------

/// Enter the sessions that were active before this process started: the
/// active rows of the store, and the recordings written within
/// `ACTIVE_LEGACY_RECORDING_SCAN_WINDOW` whose summary is active. Once it
/// completes the roster answers the running list. A failure leaves the list
/// on the store path, logged; it is not retried (the next start seeds again).
pub async fn seed(state: &crate::state::AppState) {
    let Some(topics) = state.session_store.active_sessions() else {
        return;
    };
    let started = std::time::Instant::now();
    topics.roster.begin_seeding();
    let seeded = seed_topics(state, &topics).await;
    let seeded_after_ms = started.elapsed().as_millis() as u64;
    topics.roster.end_seeding(seeded.is_some());
    if seeded.is_some() {
        // HHP-M6: the seeded sessions' wait rows and card costs, read once
        // for the restart's reconnect batch.
        let ids = topics.snapshot().iter().map(|topic| topic.id().to_string()).collect::<Vec<_>>();
        crate::wait_state::take_startup_facts(state, &ids, crate::wait_state::STARTUP_FACTS_WINDOW)
            .await;
    }
    if let Some((rows, recordings)) = seeded {
        tracing::info!(
            rows,
            recordings,
            active = topics.len(),
            elapsed_ms = started.elapsed().as_millis() as u64,
            seeded_after_ms,
            "roster seeded after {seeded_after_ms} ms"
        );
    }
}

/// The startup [`seed`] of `state`'s roster is about to be spawned: from
/// now on, requests that read the roster [`await_seed`] it (bounded) rather
/// than find it unseeded, and the writes made before the seed task runs are
/// noted as made during it.
pub fn seed_scheduled(state: &crate::state::AppState) {
    if let Some(topics) = state.session_store.active_sessions() {
        topics.roster.begin_seeding();
    }
}

/// The longest a request waits for the startup seed ([`await_seed`]) before
/// it is answered without the roster.
pub const SEED_WAIT: Duration = Duration::from_secs(2);

/// Wait for the startup seed, at most [`SEED_WAIT`], and say whether the
/// roster is seeded. Called before [`session_for`] on a path that would
/// otherwise read the store: right after a start the seed may still be
/// running when a reconnecting batch arrives, and those requests are then
/// answered from memory too. A seed that outlasts the wait, or ends
/// unseeded, sends them to the store, counted
/// (`ah_hub_roster_seed_fallbacks_total{reason}`), so a stuck seed delays a
/// request by the bound and never hangs it.
pub async fn await_seed(topics: &ActiveSessions) -> bool {
    topics.roster.await_seeded(SEED_WAIT).await
}

fn seed_fallback(reason: &'static str) {
    SEED_FALLBACKS.fetch_add(1, Ordering::Relaxed);
    ah_hub_metrics::hub().roster_seed_fallbacks_total.with(&[reason]).inc();
}

static SEED_FALLBACKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many requests went without the roster because the seed outlasted
/// [`SEED_WAIT`] or ended unseeded (`ah_hub_roster_seed_fallbacks_total`).
pub fn seed_fallbacks_total() -> u64 {
    SEED_FALLBACKS.load(Ordering::Relaxed)
}

/// The seed's reads ([`seed`]): returns how many rows and recordings it
/// read, or `None` when a read failed (logged).
async fn seed_topics(
    state: &crate::state::AppState,
    topics: &Arc<ActiveSessions>,
) -> Option<(usize, usize)> {
    let rows = match state.session_store.roster_rows(None).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(
                "seeding the roster from the active session rows failed; the running list stays on the store: {error:#}"
            );
            return None;
        }
    };
    let row_count = rows.len();
    let ids = rows.iter().map(|row| row.session.id.clone()).collect::<Vec<_>>();
    rows_resolved(topics, &ids, rows);

    let mut recording_count = 0;
    if crate::handlers::sessions::lists_recordings(state) {
        let since =
            SystemTime::now().checked_sub(crate::handlers::sessions::active_recording_window());
        let recorded = crate::recording_summaries::listable_session_ids(state, since, None).await;
        match ah_local_db::RecordingSummaries::listable(state.db.pool(), &recorded).await {
            Ok(summaries) => {
                for summary in &summaries {
                    recording_folded(Some(topics), &summary.session_id, Some(summary));
                }
                recording_count = summaries.len();
            }
            Err(error) => {
                tracing::warn!(
                    "seeding the roster from the recording summaries failed; the running list stays on the store: {error:#}"
                );
                return None;
            }
        }
        // The rows of the sessions the recordings entered are read now, so
        // the first list after a start reads none.
        if let Err(error) = resolve_unknown_rows(state, topics, &topics.snapshot()).await {
            tracing::warn!(
                "reading the rows of the roster's recorded sessions failed; the running list stays on the store: {error:#}"
            );
            return None;
        }
    }
    Some((row_count, recording_count))
}

/// Read the rows of the `candidates` whose row the roster does not know,
/// in one by-id read.
async fn resolve_unknown_rows(
    state: &crate::state::AppState,
    topics: &ActiveSessions,
    candidates: &[Arc<crate::active_session::ActiveSession>],
) -> anyhow::Result<()> {
    let unknown = candidates
        .iter()
        .filter(|topic| matches!(topic.meta().roster.row, RosterRow::Unknown))
        .map(|topic| topic.id().to_string())
        .collect::<Vec<_>>();
    if unknown.is_empty() {
        return Ok(());
    }
    let rows = state.session_store.roster_rows(Some(&unknown)).await?;
    rows_resolved(topics, &unknown, rows);
    Ok(())
}

/// Enter the sessions of live recorders the roster has no topic for (a
/// recorder that revives a session the store and its recording call ended),
/// from their rows and summaries read by id. Usually none.
async fn enter_live_recorders(
    state: &crate::state::AppState,
    topics: &ActiveSessions,
    live: &HashSet<String>,
) -> anyhow::Result<()> {
    let missing = live.iter().filter(|id| topics.get(id).is_none()).cloned().collect::<Vec<_>>();
    if missing.is_empty() {
        return Ok(());
    }
    // A read of the list's path, on the read pool (HPA-AREQ4).
    let summaries =
        ah_local_db::RecordingSummaries::listable(state.db.read_pool(), &missing).await?;
    let rows = state.session_store.roster_rows(Some(&missing)).await?;
    // Ended projections are not entered by the feeds; these are, so that
    // the list can revive them. They are evicted like any ended topic.
    for session_id in &missing {
        let facts = {
            let mut facts = RosterFacts {
                row: RosterRow::Absent,
                recording: summaries
                    .iter()
                    .find(|row| &row.session_id == session_id)
                    .and_then(RosterRecording::of_row)
                    .map(Arc::new),
                ..RosterFacts::default()
            };
            if let Some(record) = rows.iter().find(|row| &row.session.id == session_id) {
                facts.row = RosterRow::Present {
                    session: Arc::new(record.session.clone()),
                    agent_config: record.agent_config,
                };
                facts.team = record.team.clone();
            }
            facts
        };
        let Some(session) = project(session_id, &facts) else {
            continue;
        };
        topics.get_or_enter(session_id, || {
            let mut meta = ActiveSessionMeta::new(session);
            meta.roster = facts;
            (meta, crate::active_session::SEQ_UNKNOWN)
        });
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The row check
// ---------------------------------------------------------------------------

/// How often the active sessions' rows are compared with the roster.
pub const ROW_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// Compare the stored rows of the roster's active sessions with the rows
/// the roster holds, and apply the ones that changed without a feed: some
/// writers change a session's status in the durable row directly (the
/// recorder aggregator marking a session `interrupted` when its recorder
/// disconnects, or reviving it; the daemon's start-up adoption). Before the
/// roster, every list read the rows and saw them at once. Now the roster sees
/// them within [`ROW_CHECK_INTERVAL`]. One by-id read of the active rows per
/// check, off the request path.
///
/// A changed row is first read through the store, whose refresh from the
/// durable row publishes the status to the lifecycle journal (so the
/// lifecycle feed and, through it, the roster hear it). When that changed
/// nothing, the row is applied directly, unless a feed wrote the topic since
/// it was read. Returns how many sessions changed.
///
/// TODO(HHP-M3 follow-up): this poll is a bridge. The writers that change a
/// session's status in its row without the session store (so without the
/// lifecycle journal and the roster) are the recorder aggregator's
/// `update_session_row` (`interrupted` on a recorder's disconnect,
/// `revive_interrupted_session`; `crates/ah-server/src/recorder.rs`), the
/// daemon's start-up adoption (`mark_running_sessions_interrupted_except`,
/// `crates/ah-server/src/session_adoption.rs`), the start-up settling of
/// sessions whose events ended (`crate::startup_reconciliation`) and the
/// daemon's VM-session failure at start (`mark_active_vm_sessions_failed`,
/// `crates/ah-cli/src/daemon/runtime.rs`). Once each publishes through the
/// store (or the journal), this check and its interval can go.
pub async fn check_rows(store: &dyn crate::models::SessionStore) -> anyhow::Result<usize> {
    let Some(topics) = store.active_sessions() else {
        return Ok(0);
    };
    if !topics.roster.is_seeded() {
        return Ok(0);
    }
    let held = topics
        .snapshot()
        .into_iter()
        .filter_map(|topic| {
            let meta = topic.meta();
            match &meta.roster.row {
                RosterRow::Present { session, .. } if meta.ended.is_none() => Some((
                    topic.id().to_string(),
                    (session.status.clone(), meta.roster.generation),
                )),
                _ => None,
            }
        })
        .collect::<std::collections::HashMap<_, _>>();
    if held.is_empty() {
        return Ok(0);
    }
    let ids = held.keys().cloned().collect::<Vec<_>>();
    let rows = store.roster_rows(Some(&ids)).await?;
    let mut changed = 0;
    for row in rows {
        let Some((status, generation)) = held.get(&row.session.id) else {
            continue;
        };
        if &row.session.status == status {
            continue;
        }
        changed += 1;
        // The store's own refresh publishes the change to the journal.
        if let Err(error) = store.get_session(&row.session.id).await {
            tracing::debug!(session_id = %row.session.id, "roster row check: refreshing the session failed: {error:#}");
        }
        let Some(topic) = topics.get(&row.session.id) else {
            continue;
        };
        if topic.meta().roster.generation != *generation {
            // A feed (the refresh above, or a write) brought it up to date.
            continue;
        }
        let session = Arc::new(row.session);
        update_facts(&topics, &session.id.clone(), |facts| {
            facts.row = RosterRow::Present {
                session: Arc::clone(&session),
                agent_config: row.agent_config,
            };
        });
    }
    Ok(changed)
}

/// Run [`check_rows`] every [`ROW_CHECK_INTERVAL`], for the server's life.
pub async fn run_row_checks(state: crate::state::AppState) {
    let mut interval = tokio::time::interval(ROW_CHECK_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        interval.tick().await;
        match check_rows(state.session_store.as_ref()).await {
            Ok(0) => {}
            Ok(changed) => tracing::info!(
                changed,
                "roster row check: applied status changes written to the rows directly"
            ),
            Err(error) => tracing::warn!("roster row check failed: {error:#}"),
        }
    }
}

// ---------------------------------------------------------------------------
// The running list
// ---------------------------------------------------------------------------

/// The sessions `GET /api/v1/sessions` lists under `filters`, from the
/// roster, reconciled and filtered as the store path lists them, newest
/// first; or `None` when the roster cannot answer this list and the store
/// path must: the list is not filtered to an active status, it filters by
/// task (a binding the topics do not hold), the server is not a single-user
/// server listing from recordings (where the store's own status index
/// answers already), the caller is another organization than the one the
/// roster seeds, or the roster is not seeded yet.
pub(crate) async fn list_active(
    state: &crate::state::AppState,
    org_id: &str,
    team: Option<&str>,
    filters: &FilterQuery,
    live: &HashSet<String>,
) -> anyhow::Result<Option<Vec<Session>>> {
    let Some(topics) = state.session_store.active_sessions() else {
        return Ok(None);
    };
    if !topics.roster.is_seeded()
        || !crate::handlers::sessions::lists_recordings(state)
        || !filters.status.as_deref().is_some_and(is_active_status)
        || filters.task_id.is_some()
        || org_id != ah_local_db::DEFAULT_TENANT_ID
        || filters.org_id.as_deref().is_some_and(|filter| filter != org_id)
    {
        return Ok(None);
    }
    enter_live_recorders(state, &topics, live).await?;
    let candidates = topics
        .snapshot()
        .into_iter()
        .filter(|topic| topic.meta().ended.is_none() || live.contains(topic.id()))
        .collect::<Vec<_>>();
    resolve_unknown_rows(state, &topics, &candidates).await?;

    let tenant_ctx = ah_local_db::TenantContext::default();
    let window_start_ms = recording_window_start_ms(SystemTime::now());
    let recording_only_admitted =
        crate::handlers::sessions::recording_only_admitted(filters, org_id);
    let mut sessions = Vec::with_capacity(candidates.len());
    for topic in &candidates {
        let meta = topic.meta();
        let facts = &meta.roster;
        let session = match &facts.row {
            RosterRow::Present {
                session,
                agent_config,
            } => {
                if !in_scope(session, &facts.team, org_id, team, true) {
                    continue;
                }
                let mut session = Session::clone(session);
                match &facts.recording {
                    Some(recording) => crate::handlers::sessions::reconcile_with_summary(
                        &mut session,
                        &recording.summary,
                        *agent_config,
                        live,
                    ),
                    None => crate::handlers::sessions::reconcile_with_live_recorder(
                        &mut session,
                        live,
                        None,
                    ),
                }
                session
            }
            RosterRow::Absent => {
                let Some(recording) = &facts.recording else {
                    continue;
                };
                if !recording_only_admitted || recording.modified_ms < window_start_ms {
                    continue;
                }
                crate::handlers::sessions::recording_only_projection(
                    &tenant_ctx,
                    topic.id(),
                    recording.summary.clone(),
                    live,
                )
            }
            // A row whose read failed is left to the next list: the error
            // above returned before this loop, so none is unknown here.
            RosterRow::Unknown => continue,
        };
        sessions.push(session);
    }
    attach_handles(state, &mut sessions).await?;
    crate::models::DatabaseSessionStore::apply_session_filters(&mut sessions, filters);
    Ok(Some(sessions))
}

/// Give `sessions` their handles, as a read of their rows does: a handle
/// lives in its own table (`Session-Handles.md` SH-AREQ6), which neither the
/// journal's sessions nor the roster's rows carry. One by-id read of that
/// table, before the list's filters, which match on handles.
async fn attach_handles(
    state: &crate::state::AppState,
    sessions: &mut [Session],
) -> anyhow::Result<()> {
    if sessions.is_empty() {
        return Ok(());
    }
    let ids = sessions.iter().map(|session| session.id.clone()).collect::<Vec<_>>();
    let ids = ids.iter().map(String::as_str).collect::<Vec<_>>();
    // The list's and the inbox's reads, on the read pool (HPA-AREQ4).
    let mut handles = crate::session_handles::handle_views_reading(
        &state.db,
        &ah_local_db::TenantContext::default(),
        &ids,
        true,
    )
    .await?;
    for session in sessions {
        session.handle = handles.remove(&session.id);
    }
    Ok(())
}

/// The stored row of `session_id` when the roster holds it in the caller's
/// scope (HHP-M6: a stream open's row check with no store read): `None`
/// when the roster is not seeded, holds no stored row of the session, or
/// the row is not in scope, and the caller asks the store as before. The
/// scope is the store's own rule ([`in_scope`]), as the inbox applies it,
/// for a session with an organization: a row with none (a single-user
/// server's unscoped rows) is not answered here, and the store decides it
/// by its `allow_unscoped` rule. (hub-perf-roster's planned `session_for`,
/// with its signature, without its bounded wait for the seed yet: the
/// bench's restart batch arrives after the seed.)
pub(crate) fn session_for(
    topics: &ActiveSessions,
    session_id: &str,
    org_id: &str,
    team: Option<&str>,
) -> Option<Arc<Session>> {
    if !topics.roster.is_seeded() {
        return None;
    }
    let topic = topics.get(session_id)?;
    let meta = topic.meta();
    let RosterRow::Present { session, .. } = &meta.roster.row else {
        return None;
    };
    in_scope(session, &meta.roster.team, org_id, team, false).then(|| Arc::clone(session))
}

/// Whether a list scoped to `org_id` and the selected `team` shows a session
/// of the store, by the store's own rules: its organization (or none, on a
/// single-user server), and in a team-scoped request an org-level or the
/// selected team's session, an unknown owner failing closed.
fn in_scope(
    session: &Session,
    owner: &TeamScope,
    org_id: &str,
    team: Option<&str>,
    allow_unscoped: bool,
) -> bool {
    if !crate::models::session_matches_tenant(session, org_id, allow_unscoped) {
        return false;
    }
    match team {
        None => true,
        Some(selected) => match owner {
            Some(Some(owning)) => owning == selected,
            Some(None) => true,
            None => false,
        },
    }
}

// ---------------------------------------------------------------------------
// The inbox
// ---------------------------------------------------------------------------

/// The waiting sessions the roster answers for the inbox
/// ([`inbox_sessions`]).
#[derive(Debug, Default)]
pub(crate) struct InboxSessions {
    /// The stored rows of the sessions in the caller's scope and filters,
    /// as `SessionStore::sessions_by_ids_for_team` returns them.
    pub(crate) sessions: Vec<Session>,
    /// Each answered session's status in the `sessions` table, which its
    /// wait-state row is re-projected with
    /// ([`crate::wait_state::waiting_at_status`]); out-of-scope sessions
    /// included.
    pub(crate) stored_status: std::collections::HashMap<String, SessionStatus>,
    /// The ids the roster does not hold a row of: the store answers these.
    pub(crate) missing: Vec<String>,
}

/// The stored rows of the waiting sessions `session_ids`, from the roster,
/// scoped and filtered as the store scopes and filters them; `None` when the
/// roster is not seeded (the store answers all of them).
pub(crate) async fn inbox_sessions(
    state: &crate::state::AppState,
    topics: &ActiveSessions,
    session_ids: &[String],
    filters: &FilterQuery,
    org_id: &str,
    team: Option<&str>,
    allow_unscoped: bool,
) -> anyhow::Result<Option<InboxSessions>> {
    if !topics.roster.is_seeded() {
        return Ok(None);
    }
    let mut answered = InboxSessions::default();
    if filters.org_id.as_deref().is_some_and(|filter| filter != org_id) {
        // The store lists nothing under another organization's filter.
        return Ok(Some(answered));
    }
    for session_id in session_ids {
        let Some(topic) = topics.get(session_id) else {
            answered.missing.push(session_id.clone());
            continue;
        };
        let meta = topic.meta();
        let RosterRow::Present { session, .. } = &meta.roster.row else {
            answered.missing.push(session_id.clone());
            continue;
        };
        answered.stored_status.insert(session_id.clone(), session.status.clone());
        if in_scope(session, &meta.roster.team, org_id, team, allow_unscoped) {
            answered.sessions.push(Session::clone(session));
        }
    }
    // The roster's copy of a status lags a write behind its back (the
    // daemon's recorder, its start-up interruption): the rows are re-projected
    // with the `sessions` table's status, read once for all of them, and their
    // handles are read in the same tenant read transaction: one read-pool
    // connection for the inbox (REST-Service/API.md HPA-AREQ4; the list and
    // the detail no longer write the row first, and the three agree at once).
    if !answered.stored_status.is_empty() {
        let tenant = ah_local_db::TenantContext::default();
        let org = tenant.org_id().as_str();
        let mut tx = state.db.begin_tenant_read_tx(org).await?;
        let ids = answered.stored_status.keys().cloned().collect::<Vec<_>>();
        let stored =
            ah_local_db::SessionWaitStateStore::session_statuses_on(tx.as_mut(), &ids).await?;
        for (session_id, status) in stored {
            if let Some(status) = SessionStatus::from_wire_str(&status) {
                answered.stored_status.insert(session_id, status);
            }
        }
        if !answered.sessions.is_empty() && crate::session_handles::serves_handles(&state.db) {
            let shown =
                answered.sessions.iter().map(|session| session.id.clone()).collect::<Vec<_>>();
            let shown = shown.iter().map(String::as_str).collect::<Vec<_>>();
            let mut handles =
                crate::session_handles::handle_views_on(tx.as_mut(), org, &shown).await?;
            for session in &mut answered.sessions {
                session.handle = handles.remove(&session.id);
            }
        }
        tx.commit().await?;
    }
    crate::models::DatabaseSessionStore::apply_session_filters(&mut answered.sessions, filters);
    Ok(Some(answered))
}

/// Whether `status` (a list's filter) names a status a session has while
/// active.
/// Whether every status the `status` filter names is active (a list of
/// statuses, `running,queued`, as well as one), so the roster holds all the
/// sessions it can match.
fn is_active_status(status: &str) -> bool {
    status.split(',').all(|entry| {
        active_statuses().any(|active| active.to_string().eq_ignore_ascii_case(entry.trim()))
    })
}

fn recording_window_start_ms(now: SystemTime) -> i64 {
    now.checked_sub(crate::handlers::sessions::active_recording_window())
        .and_then(|start| start.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |since| {
            i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
        })
}

#[cfg(test)]
#[path = "roster_tests.rs"]
pub(crate) mod tests;
