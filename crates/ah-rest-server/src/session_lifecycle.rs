// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The server's session lifecycle journal (Federated-Remote-Daemon M2): the
//! source of `GET /api/v1/session-lifecycle/events`
//! ([`ah_rest_api_contract::session_lifecycle`], `specs/Remote-Mode.md` §3.2).
//!
//! The session store records every lifecycle change here at the places a
//! session's status changes: creation, `update_session` (the choke point
//! every status transition goes through), the recorder's terminal-status
//! publication, a refresh that finds a newer status in the durable row, and
//! deletion. The journal
//!
//! - numbers each change (`seq`, from 1) within an **epoch**, minted for a
//!   new journal and kept by a restored one, so a cursor of another journal
//!   (another replica, or a restart without the persisted journal) is
//!   recognized as foreign instead of being misread as a position in this
//!   numbering;
//! - keeps the last [`DEFAULT_REPLAY_WINDOW`] changes, from which a client
//!   reconnecting with a cursor gets exactly the changes it missed (diff
//!   recovery); an older cursor gets a `resync` and lists the sessions;
//! - drops a change that would repeat the status it last published for that
//!   session, so a store that writes a session several times without a
//!   status change (workspace metadata, priority) publishes nothing.
//!
//! Every record carries the session's organization, and its owning team when
//! the store knows it, so the endpoint can scope the feed the way the session
//! list is scoped without reading the store per change.
//!
//! The journal is held in memory and written beside the server's database as
//! it changes ([`crate::session_lifecycle_persist`], HHP-M3 L9). A starting
//! server continues it, epoch included, so a client's cursor survives a
//! restart; without a readable file, the server starts a new epoch, and the
//! first reconnect after it resyncs from the session list.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use ah_rest_api_contract::{
    Session, SessionLifecycleCursor, SessionLifecycleEvent, SessionLifecycleKind,
    SessionLifecycleResyncReason, SessionStatus,
};
use chrono::Utc;
use tokio::sync::broadcast;

/// How many recent changes the journal keeps for replay.
pub const DEFAULT_REPLAY_WINDOW: usize = 4096;

/// How many live changes a slow subscriber may fall behind before it
/// recovers from the replay window (or resyncs).
const LIVE_CHANNEL_CAPACITY: usize = 1024;

/// A session's owning-team scope as the store recorded it: `Some(None)` is an
/// org-level session, `Some(Some(team))` a team-owned one, and `None` means
/// the store did not say (the endpoint then asks the store).
pub type TeamScope = Option<Option<String>>;

/// One recorded change.
#[derive(Debug, Clone, PartialEq)]
pub struct LifecycleRecord {
    pub seq: u64,
    /// The session's organization (`Session::org_id`).
    pub org_id: Option<String>,
    pub team: TeamScope,
    pub event: SessionLifecycleEvent,
}

/// Where a new subscription starts.
#[derive(Debug)]
pub enum SubscriptionStart {
    /// The cursor is valid: these are the changes after it, in order.
    Replay(Vec<Arc<LifecycleRecord>>),
    /// The client must rebuild its view from the session list, then continue
    /// with the live changes after [`LifecycleSubscription::head`].
    Resync(SessionLifecycleResyncReason),
}

/// A subscription to the journal, taken atomically with its starting point:
/// no change is both replayed and received live, and none falls between.
#[derive(Debug)]
pub struct LifecycleSubscription {
    pub start: SubscriptionStart,
    /// The sequence number of the last change recorded when the subscription
    /// was taken. Live records numbered at or below it are already covered.
    pub head: u64,
    pub live: broadcast::Receiver<Arc<LifecycleRecord>>,
}

/// The session lifecycle journal. Cheap to clone; clones share the journal.
#[derive(Clone)]
pub struct SessionLifecycleJournal {
    inner: Arc<JournalInner>,
}

/// A synchronous observer of every change the journal records
/// ([`SessionLifecycleJournal::observe`]).
pub type LifecycleObserver = Arc<dyn Fn(&SessionLifecycleEvent) + Send + Sync>;

struct JournalInner {
    /// Called with every recorded change, in order, after it is recorded.
    /// Every status a store writes, by any of its write paths (a full update,
    /// a recorder's terminal publication, a refresh from the durable row, a
    /// deletion), is recorded here, so an observer sees each of them.
    observers: Mutex<Vec<LifecycleObserver>>,
    /// The topics of the store's active sessions, fed with every write the
    /// journal is told of, before its de-duplication by status
    /// ([`SessionLifecycleJournal::feed_roster`], HHP-M3).
    roster: std::sync::OnceLock<Arc<crate::active_session::ActiveSessions>>,
    /// Minted on first use, or restored from the persisted journal before it
    /// ([`SessionLifecycleJournal::restore`], HHP-M3 L9).
    epoch: std::sync::OnceLock<String>,
    capacity: usize,
    state: Mutex<JournalState>,
    live: broadcast::Sender<Arc<LifecycleRecord>>,
}

#[derive(Default)]
struct JournalState {
    /// The last sequence number assigned (0 before the first change).
    head: u64,
    window: VecDeque<Arc<LifecycleRecord>>,
    /// The status last published for each session, for de-duplication.
    published: HashMap<String, SessionStatus>,
    /// The organization and team of each session whose last published
    /// status is active: what the persisted journal keeps of it, so that a
    /// change made while the server was down is published after a restart
    /// ([`crate::session_lifecycle_persist`]).
    active_scopes: HashMap<String, (Option<String>, TeamScope)>,
    /// After a restore: the sequence numbers after the last persisted one
    /// that the previous process may have assigned and lost
    /// (`(persisted, restored)`; this process numbers from `restored`). A
    /// cursor among them cannot be replayed.
    lost: Option<(u64, u64)>,
    /// The enrolled executor each session runs on (Hub Hot-Path Performance
    /// L9), as the writes that decide it report it
    /// ([`SessionLifecycleJournal::executor_routed`],
    /// [`SessionLifecycleJournal::executor_placed`]): a record names it when
    /// it is published, so a frame costs no lookup.
    executors: ExecutorIndex,
    /// The last change published for each session whose status is active:
    /// what a change of its executor is published as, with the status
    /// unchanged.
    last_active: HashMap<String, SessionLifecycleEvent>,
}

/// Which enrolled executor each session runs on: the request router's route
/// first, then the placement's assignment, as
/// `crate::handlers::sessions::session_executor_id` reads them.
#[derive(Default)]
struct ExecutorIndex {
    routed: HashMap<String, String>,
    placed: HashMap<String, String>,
    /// Whether every write that decides an executor reaches this index
    /// (the router reports its routes, and placements are written in this
    /// process). When not (a hosted gateway's router reads its routes from
    /// the database another process writes), the feed looks up the executor
    /// of a record published without one, as it did before.
    complete: bool,
}

impl ExecutorIndex {
    fn of(&self, session_id: &str) -> Option<String> {
        self.routed.get(session_id).or_else(|| self.placed.get(session_id)).cloned()
    }
}

/// What the persisted journal holds ([`SessionLifecycleJournal::snapshot`]).
#[derive(Debug, Clone, PartialEq)]
pub struct JournalSnapshot {
    pub epoch: String,
    pub head: u64,
    pub window: Vec<LifecycleRecord>,
    /// The sessions whose last published status is active, with that
    /// status, organization and team.
    pub active: Vec<(String, SessionStatus, Option<String>, TeamScope)>,
}

/// How far the sequence numbers jump at a restore, past any the previous
/// process assigned and did not persist (it persists within about a second;
/// no server records a million changes in one).
pub const RESTORE_GAP: u64 = 1 << 20;

impl Default for SessionLifecycleJournal {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for SessionLifecycleJournal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionLifecycleJournal")
            .field("epoch", &self.inner.epoch.get())
            .field("head", &self.head())
            .finish_non_exhaustive()
    }
}

impl SessionLifecycleJournal {
    /// A journal keeping [`DEFAULT_REPLAY_WINDOW`] changes.
    pub fn new() -> Self {
        Self::with_replay_window(DEFAULT_REPLAY_WINDOW)
    }

    /// A journal keeping the last `capacity` changes (at least one).
    pub fn with_replay_window(capacity: usize) -> Self {
        let (live, _) = broadcast::channel(LIVE_CHANNEL_CAPACITY);
        Self {
            inner: Arc::new(JournalInner {
                observers: Mutex::new(Vec::new()),
                roster: std::sync::OnceLock::new(),
                epoch: std::sync::OnceLock::new(),
                capacity: capacity.max(1),
                state: Mutex::new(JournalState::default()),
                live,
            }),
        }
    }

    /// Call `observer` with every change recorded from now on, in sequence
    /// order, synchronously and under the journal's lock: it must not call
    /// back into the journal and should be quick. Clones of the journal share
    /// their observers.
    pub fn observe(&self, observer: LifecycleObserver) {
        self.inner
            .observers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(observer);
    }

    /// Feed `topics` (the roster of active sessions, [`crate::roster`]) with
    /// every session the store writes or removes, from now on. The journal
    /// is where every write path of a store reports, so the roster misses
    /// none. Writes that change no status are fed too. A journal feeds one
    /// roster; a second call is ignored.
    pub fn feed_roster(&self, topics: Arc<crate::active_session::ActiveSessions>) {
        let _ = self.inner.roster.set(topics);
    }

    /// This journal's epoch: an opaque, alphanumeric token unique to this
    /// journal, minted on first use unless a restore gave it the persisted
    /// one.
    pub fn epoch(&self) -> &str {
        self.inner
            .epoch
            .get_or_init(|| uuid::Uuid::new_v4().simple().to_string()[..16].to_string())
    }

    /// What to persist of the journal now (HHP-M3 L9,
    /// [`crate::session_lifecycle_persist`]).
    pub fn snapshot(&self) -> JournalSnapshot {
        let epoch = self.epoch().to_string();
        let state = self.lock();
        JournalSnapshot {
            epoch,
            head: state.head,
            window: state.window.iter().map(|record| LifecycleRecord::clone(record)).collect(),
            active: state
                .active_scopes
                .iter()
                .filter_map(|(session_id, (org_id, team))| {
                    let status = state.published.get(session_id)?;
                    Some((
                        session_id.clone(),
                        status.clone(),
                        org_id.clone(),
                        team.clone(),
                    ))
                })
                .collect(),
        }
    }

    /// Continue the persisted journal `snapshot` (a server restart): its
    /// epoch, its replay window and what it last published of the active
    /// sessions; numbering resumes [`RESTORE_GAP`] past its head, so that a
    /// cursor naming a change the previous process made after it last
    /// persisted is resynced rather than mistaken for a position in this one.
    /// Only a journal that has recorded nothing and whose epoch nobody has
    /// read can be restored; returns whether this one was.
    pub fn restore(&self, snapshot: JournalSnapshot) -> bool {
        let mut state = self.lock();
        if state.head != 0 || self.inner.epoch.set(snapshot.epoch).is_err() {
            return false;
        }
        let restored = snapshot.head.saturating_add(RESTORE_GAP);
        state.head = restored;
        state.lost = Some((snapshot.head, restored));
        let capacity = self.inner.capacity;
        let skip = snapshot.window.len().saturating_sub(capacity);
        state.window = snapshot.window.into_iter().skip(skip).map(Arc::new).collect();
        for (session_id, status, org_id, team) in snapshot.active {
            state.published.insert(session_id.clone(), status);
            state.active_scopes.insert(session_id, (org_id, team));
        }
        // The last change of each active session still in the window: what
        // a change of its executor is published as. One that fell out of the
        // window publishes its next executor change with its next status.
        let last_active = state
            .window
            .iter()
            .filter(|record| state.active_scopes.contains_key(&record.event.session_id))
            .map(|record| (record.event.session_id.clone(), record.event.clone()))
            .collect::<HashMap<_, _>>();
        state.last_active = last_active;
        true
    }

    /// The sessions the restored journal last published as active, with
    /// that status, organization and team: what a restart compares with the
    /// rows (HHP-M3 L9).
    pub fn published_active(&self) -> Vec<(String, SessionStatus, Option<String>, TeamScope)> {
        self.snapshot().active
    }

    /// The sequence number of the last change recorded.
    pub fn head(&self) -> u64 {
        self.lock().head
    }

    /// The cursor naming position `seq` of this journal.
    pub fn cursor(&self, seq: u64) -> String {
        SessionLifecycleCursor {
            epoch: self.epoch().to_string(),
            seq,
        }
        .to_string()
    }

    /// A session became known to the store (created or inserted).
    pub fn session_created(&self, session: &Session, team: TeamScope) {
        self.record(
            session,
            None,
            team,
            true,
            crate::roster::ManagerWrite::Unknown,
        );
    }

    /// [`Self::session_created`] of a session the store holds whole: its
    /// Manager settings reach the roster with it (`InboxItem.manager`).
    pub fn internal_session_created(
        &self,
        session: &crate::models::InternalSession,
        team: TeamScope,
    ) {
        self.record(
            &session.session,
            None,
            team,
            true,
            crate::roster::ManagerWrite::Known(session.manager_request.as_ref()),
        );
    }

    /// The store wrote `session`; its status was `previous` before (when the
    /// store knew it). Records a change only when the status differs from the
    /// one last published for the session.
    pub fn session_updated(
        &self,
        session: &Session,
        previous: Option<&SessionStatus>,
        team: TeamScope,
    ) {
        self.record(
            session,
            previous,
            team,
            false,
            crate::roster::ManagerWrite::Unknown,
        );
    }

    /// [`Self::session_updated`] of a session the store holds whole.
    pub fn internal_session_updated(
        &self,
        session: &crate::models::InternalSession,
        previous: Option<&SessionStatus>,
        team: TeamScope,
    ) {
        self.record(
            &session.session,
            previous,
            team,
            false,
            crate::roster::ManagerWrite::Known(session.manager_request.as_ref()),
        );
    }

    /// The session was deleted. `last` is its last known state, when the
    /// store still had it; without it the removal carries the last published
    /// status, and a session never published is not announced.
    pub fn session_removed(
        &self,
        session_id: &str,
        last: Option<&Session>,
        org_id: Option<String>,
        team: TeamScope,
    ) {
        let mut state = self.lock();
        if let Some(topics) = self.inner.roster.get() {
            crate::roster::session_removed(topics, session_id);
        }
        let published = state.published.remove(session_id);
        state.active_scopes.remove(session_id);
        state.last_active.remove(session_id);
        state.executors.placed.remove(session_id);
        let at = Utc::now();
        let event = match last {
            Some(session) => SessionLifecycleEvent::of_session(
                SessionLifecycleKind::SessionRemoved,
                session,
                published,
                at,
            ),
            None => {
                let Some(status) = published else {
                    return;
                };
                SessionLifecycleEvent {
                    kind: SessionLifecycleKind::SessionRemoved,
                    session_id: session_id.to_string(),
                    status,
                    previous_status: None,
                    agent: None,
                    repo: None,
                    created_at: None,
                    updated_at: None,
                    ended_at: None,
                    executor: None,
                    // The store passes the session's last state whenever it
                    // still has the row, so this fallback (a session it no
                    // longer holds) has no origin to report.
                    origin_front_end: Default::default(),
                    host: None,
                    title: None,
                    description: None,
                    handle: None,
                    branch: None,
                    withheld: Vec::new(),
                    at,
                }
            }
        };
        let org_id = last.and_then(|session| session.org_id.clone()).or(org_id);
        self.append(&mut state, org_id, team, event);
    }

    fn record(
        &self,
        session: &Session,
        previous: Option<&SessionStatus>,
        team: TeamScope,
        created: bool,
        manager: crate::roster::ManagerWrite<'_>,
    ) {
        let mut state = self.lock();
        // Under the journal's lock, so the roster sees a session's writes in
        // the order the journal records them; before the de-duplication by
        // status, so a write that changes no status still reaches it.
        let mut team = team;
        if let Some(topics) = self.inner.roster.get() {
            crate::roster::session_written(topics, session, &team, manager);
            // A store that could not state the owning team leaves it to the
            // roster, which read it with the session's row: the record then
            // carries it, and no reader of the feed looks it up.
            if team.is_none() {
                team = crate::roster::team_of(topics, &session.id);
            }
        }
        let published = state.published.get(&session.id).cloned();
        if published.as_ref() == Some(&session.status) {
            return;
        }
        let previous = published.or_else(|| previous.cloned());
        let kind = if created && previous.is_none() {
            SessionLifecycleKind::SessionCreated
        } else if session.status.is_terminal() {
            SessionLifecycleKind::SessionCompleted
        } else {
            SessionLifecycleKind::SessionStatusChanged
        };
        // A store that does not know the previous status of an existing
        // session (it was loaded from the durable row after a restart) and
        // reports an unchanged one would otherwise publish a spurious change.
        if !created && previous.as_ref() == Some(&session.status) {
            state.published.insert(session.id.clone(), session.status.clone());
            Self::note_scope(&mut state, session, &team);
            return;
        }
        state.published.insert(session.id.clone(), session.status.clone());
        Self::note_scope(&mut state, session, &team);
        let mut event = SessionLifecycleEvent::of_session(kind, session, previous, Utc::now());
        // Resolved once, here, not per frame and subscriber (L9).
        event.executor = state.executors.of(&session.id);
        if session.status.is_terminal() {
            state.last_active.remove(&session.id);
            // The ended session's record names its executor; the assignment
            // is not needed after it (a route goes with the router's).
            state.executors.placed.remove(&session.id);
        } else {
            state.last_active.insert(session.id.clone(), event.clone());
        }
        self.append(&mut state, session.org_id.clone(), team, event);
    }

    /// The request router routes `session_id` to `executor` (`None`: the
    /// route was forgotten). See [`Self::executor_placed`].
    pub fn executor_routed(&self, session_id: &str, executor: Option<&str>) {
        let mut state = self.lock();
        let before = state.executors.of(session_id);
        match executor {
            Some(executor) => {
                state.executors.routed.insert(session_id.to_string(), executor.to_string())
            }
            None => state.executors.routed.remove(session_id),
        };
        self.executor_changed(&mut state, session_id, before);
    }

    /// Placement assigned `session_id` to `executor`
    /// (`hosted_executor_assignments`, written in this process).
    ///
    /// When that changes the executor of a session whose status is active,
    /// the change is published as a `session_status_changed` record with the
    /// status unchanged and the new executor, so a follower learns where the
    /// session runs now from the feed. An ended session publishes nothing:
    /// its last record stands.
    pub fn executor_placed(&self, session_id: &str, executor: &str) {
        let mut state = self.lock();
        let before = state.executors.of(session_id);
        state.executors.placed.insert(session_id.to_string(), executor.to_string());
        self.executor_changed(&mut state, session_id, before);
    }

    /// Enter the assignments that were open when this process started, as
    /// placements, publishing nothing (no follower missed them: the records
    /// before the restart named them, or the session list's `/info`).
    pub fn seed_placements(&self, placements: impl IntoIterator<Item = (String, String)>) {
        let mut state = self.lock();
        for (session_id, executor) in placements {
            state.executors.placed.entry(session_id).or_insert(executor);
        }
    }

    /// Whether every write that decides an executor reaches this journal
    /// (see [`ExecutorIndex::complete`]); set when the server starts.
    pub fn set_executors_complete(&self, complete: bool) {
        self.lock().executors.complete = complete;
    }

    pub fn executors_complete(&self) -> bool {
        self.lock().executors.complete
    }

    /// `session_id` was renamed and now holds `handle`
    /// (`specs/Session-Handles.md` SH-AREQ8).
    ///
    /// Published like an executor change: a `session_status_changed` record
    /// with the status unchanged and the new handle. Frames carry the handle
    /// (FES-M2), so a follower's session list (the WebUI sidebar, a federated
    /// daemon) shows the new name without reading the session again. An
    /// ended session publishes nothing (it cannot be renamed), and neither
    /// does a handle the last record already carries.
    pub fn handle_changed(
        &self,
        session_id: &str,
        handle: ah_rest_api_contract::SessionHandleView,
    ) {
        let mut state = self.lock();
        let Some(last) = state.last_active.get(session_id) else {
            return;
        };
        if last.handle.as_ref() == Some(&handle) {
            return;
        }
        let mut event = last.clone();
        event.kind = SessionLifecycleKind::SessionStatusChanged;
        event.previous_status = Some(event.status.clone());
        event.handle = Some(handle);
        event.at = Utc::now();
        state.last_active.insert(session_id.to_string(), event.clone());
        let (org_id, team) = state.active_scopes.get(session_id).cloned().unwrap_or((None, None));
        self.append(&mut state, org_id, team, event);
    }

    fn executor_changed(&self, state: &mut JournalState, session_id: &str, before: Option<String>) {
        let now = state.executors.of(session_id);
        if now == before {
            return;
        }
        let Some(last) = state.last_active.get(session_id) else {
            return;
        };
        let mut event = last.clone();
        event.kind = SessionLifecycleKind::SessionStatusChanged;
        event.previous_status = Some(event.status.clone());
        event.executor = now;
        event.at = Utc::now();
        state.last_active.insert(session_id.to_string(), event.clone());
        let (org_id, team) = state.active_scopes.get(session_id).cloned().unwrap_or((None, None));
        self.append(state, org_id, team, event);
    }

    /// Keep (or drop, once it ended) the scope of a session whose status was
    /// just published.
    fn note_scope(state: &mut JournalState, session: &Session, team: &TeamScope) {
        if session.status.is_terminal() {
            state.active_scopes.remove(&session.id);
        } else {
            state
                .active_scopes
                .insert(session.id.clone(), (session.org_id.clone(), team.clone()));
        }
    }

    fn append(
        &self,
        state: &mut JournalState,
        org_id: Option<String>,
        team: TeamScope,
        event: SessionLifecycleEvent,
    ) {
        state.head += 1;
        let record = Arc::new(LifecycleRecord {
            seq: state.head,
            org_id,
            team,
            event,
        });
        state.window.push_back(Arc::clone(&record));
        while state.window.len() > self.inner.capacity {
            state.window.pop_front();
        }
        // Sent under the state lock, so live order is sequence order and a
        // concurrent `subscribe` sees each record either in its replay or on
        // its receiver, never both and never neither. No receiver is fine.
        let observers = self
            .inner
            .observers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for observer in &observers {
            observer(&record.event);
        }
        let _ = self.inner.live.send(record);
    }

    /// Subscribe from `after` (a cursor a client sent, or `None`).
    pub fn subscribe(&self, after: Option<&str>) -> LifecycleSubscription {
        let state = self.lock();
        let live = self.inner.live.subscribe();
        let head = state.head;
        let start = match after.map(str::trim).filter(|value| !value.is_empty()) {
            None => SubscriptionStart::Resync(SessionLifecycleResyncReason::NoCursor),
            Some(value) => match value.parse::<SessionLifecycleCursor>() {
                Err(_) => SubscriptionStart::Resync(SessionLifecycleResyncReason::InvalidCursor),
                // A cursor ahead of this journal cannot be one of its own.
                Ok(cursor) if cursor.epoch != self.epoch() || cursor.seq > head => {
                    SubscriptionStart::Resync(SessionLifecycleResyncReason::UnknownEpoch)
                }
                // A change the previous process made and never persisted.
                Ok(cursor)
                    if state.lost.is_some_and(|(persisted, restored)| {
                        cursor.seq > persisted && cursor.seq < restored
                    }) =>
                {
                    SubscriptionStart::Resync(SessionLifecycleResyncReason::CursorExpired)
                }
                Ok(cursor) => match Self::after(&state, cursor.seq) {
                    Some(records) => SubscriptionStart::Replay(records),
                    None => SubscriptionStart::Resync(SessionLifecycleResyncReason::CursorExpired),
                },
            },
        };
        LifecycleSubscription { start, head, live }
    }

    /// The changes after `seq`, or `None` when some of them have left the
    /// replay window (a subscriber that lagged that far must resync).
    pub fn replay_after(&self, seq: u64) -> Option<Vec<Arc<LifecycleRecord>>> {
        Self::after(&self.lock(), seq)
    }

    fn after(state: &JournalState, seq: u64) -> Option<Vec<Arc<LifecycleRecord>>> {
        if seq >= state.head {
            return Some(Vec::new());
        }
        let oldest = state.window.front().map(|record| record.seq)?;
        if seq + 1 < oldest {
            return None;
        }
        Some(state.window.iter().filter(|record| record.seq > seq).cloned().collect())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, JournalState> {
        self.inner.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_harness::rest_harness::RestHarness;

    /// A session as the server builds one, with `id` and `status`.
    fn session(id: &str, status: SessionStatus) -> Session {
        static TEMPLATE: std::sync::OnceLock<Session> = std::sync::OnceLock::new();
        // Built on a thread of its own, so the helper works inside a Tokio
        // test as well as outside one.
        let template = TEMPLATE
            .get_or_init(|| std::thread::spawn(build_template).join().expect("template thread"));
        let mut session = template.clone();
        session.id = id.to_string();
        session.status = status;
        session
    }

    fn build_template() -> Session {
        {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            runtime.block_on(async {
                use crate::models::SessionStore;
                let store = crate::models::InMemorySessionStore::new();
                let id = store
                    .create_session(&RestHarness::sample_task_request())
                    .await
                    .expect("create")
                    .remove(0);
                store.get_session(&id).await.expect("read").expect("session").session
            })
        }
    }

    fn kinds(records: &[Arc<LifecycleRecord>]) -> Vec<(u64, SessionLifecycleKind)> {
        records.iter().map(|record| (record.seq, record.event.kind)).collect()
    }

    #[test]
    fn changes_are_numbered_classified_and_deduplicated() {
        let journal = SessionLifecycleJournal::new();
        let mut running = session("s-1", SessionStatus::Queued);
        journal.session_created(&running, Some(None));
        // A second publication of the same state is not a change.
        journal.session_created(&running, Some(None));
        journal.session_updated(&running, Some(&SessionStatus::Queued), Some(None));
        running.status = SessionStatus::Running;
        journal.session_updated(&running, Some(&SessionStatus::Queued), Some(None));
        running.status = SessionStatus::Failed;
        journal.session_updated(&running, None, Some(None));
        journal.session_removed("s-1", None, None, Some(None));
        // Never published: a removal is not announced.
        journal.session_removed("s-unknown", None, None, None);

        let SubscriptionStart::Replay(records) = journal.subscribe(Some(&journal.cursor(0))).start
        else {
            panic!("a cursor at 0 of this epoch replays");
        };
        assert_eq!(
            kinds(&records),
            vec![
                (1, SessionLifecycleKind::SessionCreated),
                (2, SessionLifecycleKind::SessionStatusChanged),
                (3, SessionLifecycleKind::SessionCompleted),
                (4, SessionLifecycleKind::SessionRemoved),
            ]
        );
        assert_eq!(
            records[1].event.previous_status,
            Some(SessionStatus::Queued)
        );
        assert_eq!(records[2].event.status, SessionStatus::Failed);
        assert_eq!(records[3].event.status, SessionStatus::Failed);
    }

    #[test]
    fn an_update_of_an_unknown_session_with_its_previous_status_unchanged_is_not_a_change() {
        let journal = SessionLifecycleJournal::new();
        let loaded = session("s-old", SessionStatus::Running);
        journal.session_updated(&loaded, Some(&SessionStatus::Running), None);
        assert_eq!(journal.head(), 0);
        // But the status is now known, so a real change is classified.
        let mut done = loaded.clone();
        done.status = SessionStatus::Completed;
        journal.session_updated(&done, None, None);
        assert_eq!(journal.head(), 1);
        let SubscriptionStart::Replay(records) = journal.subscribe(Some(&journal.cursor(0))).start
        else {
            panic!("replay");
        };
        assert_eq!(
            records[0].event.kind,
            SessionLifecycleKind::SessionCompleted
        );
        assert_eq!(
            records[0].event.previous_status,
            Some(SessionStatus::Running)
        );
    }

    #[test]
    fn cursors_replay_exactly_the_missed_changes_or_ask_for_a_resync() {
        let journal = SessionLifecycleJournal::with_replay_window(3);
        for index in 0..5 {
            journal.session_created(&session(&format!("s-{index}"), SessionStatus::Queued), None);
        }
        // The window holds 3, 4 and 5.
        let replay = |after: &str| match journal.subscribe(Some(after)).start {
            SubscriptionStart::Replay(records) => Ok(kinds(&records)),
            SubscriptionStart::Resync(reason) => Err(reason),
        };
        assert_eq!(
            replay(&journal.cursor(2)).map(|r| r.len()),
            Ok(3),
            "the change after 2 is still in the window"
        );
        assert_eq!(replay(&journal.cursor(4)).map(|r| r[0].0), Ok(5));
        assert_eq!(replay(&journal.cursor(5)), Ok(vec![]));
        assert_eq!(
            replay(&journal.cursor(1)),
            Err(SessionLifecycleResyncReason::CursorExpired)
        );
        assert_eq!(
            replay(&journal.cursor(6)),
            Err(SessionLifecycleResyncReason::UnknownEpoch)
        );
        assert_eq!(
            replay("0123456789abcdef-1"),
            Err(SessionLifecycleResyncReason::UnknownEpoch)
        );
        assert_eq!(
            replay("not a cursor"),
            Err(SessionLifecycleResyncReason::InvalidCursor)
        );
        assert!(matches!(
            journal.subscribe(None).start,
            SubscriptionStart::Resync(SessionLifecycleResyncReason::NoCursor)
        ));
        assert_eq!(journal.replay_after(1), None);
        assert_eq!(journal.replay_after(3).map(|r| r.len()), Some(2));
    }

    #[tokio::test]
    async fn a_subscription_sees_every_later_change_live_and_none_twice() {
        let journal = SessionLifecycleJournal::new();
        journal.session_created(&session("s-1", SessionStatus::Queued), None);
        let mut subscription = journal.subscribe(Some(&journal.cursor(0)));
        assert_eq!(subscription.head, 1);
        journal.session_created(&session("s-2", SessionStatus::Queued), None);
        let live = subscription.live.recv().await.expect("live record");
        assert_eq!(live.seq, 2);
        assert_eq!(live.event.session_id, "s-2");
        match subscription.start {
            SubscriptionStart::Replay(records) => assert_eq!(kinds(&records).len(), 1),
            SubscriptionStart::Resync(reason) => panic!("unexpected resync: {reason:?}"),
        }
    }

    /// The database store, as the server runs it, records a session's
    /// creation, its status transitions and its deletion.
    #[tokio::test]
    async fn the_database_store_records_creation_transitions_and_deletion() {
        use crate::models::SessionStore;
        let controller: Arc<dyn crate::dependencies::TaskController> =
            Arc::new(crate::test_harness::test_controller::TestTaskController::new());
        let harness = RestHarness::start(controller).await;
        let store = &harness.session_store;
        let journal = store.session_lifecycle().expect("the database store keeps a journal");

        let id = harness.create_session().await;
        let mut internal = store.get_session(&id).await.expect("read").expect("session");
        internal.session.status = SessionStatus::Running;
        store.update_session(&id, &internal).await.expect("update");
        // A write that does not change the status records nothing.
        store.update_session(&id, &internal).await.expect("update");
        store
            .publish_recorder_terminal_status(&id, SessionStatus::Completed)
            .await
            .expect("terminal");
        store.delete_session(&id).await.expect("delete");

        let SubscriptionStart::Replay(records) = journal.subscribe(Some(&journal.cursor(0))).start
        else {
            panic!("replay");
        };
        let ours: Vec<_> = records
            .iter()
            .filter(|record| record.event.session_id == id)
            .map(|record| (record.event.kind, record.event.status.clone()))
            .collect();
        assert_eq!(
            ours,
            vec![
                (SessionLifecycleKind::SessionCreated, SessionStatus::Queued),
                (
                    SessionLifecycleKind::SessionStatusChanged,
                    SessionStatus::Running
                ),
                (
                    SessionLifecycleKind::SessionCompleted,
                    SessionStatus::Completed
                ),
                (
                    SessionLifecycleKind::SessionRemoved,
                    SessionStatus::Completed
                ),
            ]
        );
        assert_eq!(records[0].event.agent.as_deref(), Some("claude"));
    }

    /// Every record of `journal`, in order.
    fn all(journal: &SessionLifecycleJournal) -> Vec<Arc<LifecycleRecord>> {
        journal.replay_after(0).expect("the window holds every record")
    }

    /// Hub Hot-Path Performance L9: a record names the executor the session
    /// ran on when it was published, routed or placed.
    #[test]
    fn a_record_names_the_executor_it_was_published_with() {
        let journal = SessionLifecycleJournal::new();
        journal.executor_routed("s-routed", Some("exec-a"));
        journal.session_created(&session("s-routed", SessionStatus::Queued), Some(None));
        journal.executor_placed("s-placed", "exec-b");
        journal.session_created(&session("s-placed", SessionStatus::Queued), Some(None));
        journal.session_created(&session("s-local", SessionStatus::Queued), Some(None));
        // A route goes before a placement, as `/info` reads them.
        journal.executor_placed("s-routed", "exec-c");
        let executors = all(&journal)
            .iter()
            .map(|record| {
                (
                    record.event.session_id.clone(),
                    record.event.executor.clone(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            executors,
            vec![
                ("s-routed".to_string(), Some("exec-a".to_string())),
                ("s-placed".to_string(), Some("exec-b".to_string())),
                ("s-local".to_string(), None),
            ],
            "a placement under a route changes no executor and records nothing"
        );
    }

    /// A session placed after it was created: the change is published with
    /// the status unchanged and the new executor, once; a repeat of the same
    /// executor records nothing, and the next status change keeps it.
    #[test]
    fn an_executor_change_of_an_active_session_is_published_with_its_status_unchanged() {
        let journal = SessionLifecycleJournal::new();
        let mut running = session("s-1", SessionStatus::Queued);
        journal.session_created(&running, Some(None));
        journal.executor_placed("s-1", "exec-a");
        journal.executor_placed("s-1", "exec-a");
        running.status = SessionStatus::Running;
        journal.session_updated(&running, Some(&SessionStatus::Queued), Some(None));
        journal.executor_routed("s-1", Some("exec-b"));
        journal.executor_routed("s-1", None);
        let records = all(&journal);
        let seen = records
            .iter()
            .map(|record| {
                (
                    record.event.kind,
                    record.event.previous_status.clone(),
                    record.event.status.clone(),
                    record.event.executor.clone(),
                )
            })
            .collect::<Vec<_>>();
        use SessionLifecycleKind::*;
        assert_eq!(
            seen,
            vec![
                (SessionCreated, None, SessionStatus::Queued, None),
                (
                    SessionStatusChanged,
                    Some(SessionStatus::Queued),
                    SessionStatus::Queued,
                    Some("exec-a".to_string())
                ),
                (
                    SessionStatusChanged,
                    Some(SessionStatus::Queued),
                    SessionStatus::Running,
                    Some("exec-a".to_string())
                ),
                (
                    SessionStatusChanged,
                    Some(SessionStatus::Running),
                    SessionStatus::Running,
                    Some("exec-b".to_string())
                ),
                (
                    SessionStatusChanged,
                    Some(SessionStatus::Running),
                    SessionStatus::Running,
                    Some("exec-a".to_string())
                ),
            ],
            "the route forgotten, the placement names the executor again"
        );
        assert!(
            records
                .iter()
                .all(|record| record.org_id == running.org_id && record.team == Some(None)),
            "the executor-only records carry the session's scope"
        );
    }

    /// An ended session's executor change publishes nothing: no second
    /// `session_completed` (which would make the credentials' observer, or a
    /// follower, act on the end again).
    #[test]
    fn an_ended_session_publishes_no_executor_change() {
        let journal = SessionLifecycleJournal::new();
        let completions = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = Arc::clone(&completions);
        journal.observe(Arc::new(move |event| {
            if event.kind == SessionLifecycleKind::SessionCompleted {
                observed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }));
        let mut done = session("s-1", SessionStatus::Running);
        journal.executor_placed("s-1", "exec-a");
        journal.session_created(&done, Some(None));
        done.status = SessionStatus::Completed;
        journal.session_updated(&done, Some(&SessionStatus::Running), Some(None));
        let head = journal.head();
        journal.executor_placed("s-1", "exec-b");
        journal.executor_routed("s-1", Some("exec-c"));
        journal.executor_routed("s-1", None);
        assert_eq!(journal.head(), head, "nothing recorded after the end");
        assert_eq!(completions.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(
            all(&journal).last().expect("records").event.executor.as_deref(),
            Some("exec-a"),
            "the completion names the executor the session ended on"
        );
    }

    fn handle_view(name: &str) -> ah_rest_api_contract::SessionHandleView {
        ah_rest_api_contract::SessionHandleView {
            scope: ah_domain_types::session_handle::HandleScopeKind::Host,
            qualifier: "build-07".to_string(),
            name: name.to_string(),
            display: format!("build-07:{name}"),
            superseded: false,
        }
    }

    /// SH-AREQ8, WSID-AREQ1: a rename of an active session is published like
    /// an executor change, with the status unchanged and the new handle, so a
    /// follower (the WebUI sidebar) shows the new name; the same handle again
    /// publishes nothing, nor does a rename of an ended session, and the next
    /// status change carries the new handle on.
    #[test]
    fn sh_areq8_a_rename_is_published_with_the_status_unchanged() {
        let journal = SessionLifecycleJournal::new();
        let mut running = session("s-1", SessionStatus::Running);
        journal.session_created(&running, Some(None));
        journal.handle_changed("s-1", handle_view("fix-lexer@mgr"));
        journal.handle_changed("s-1", handle_view("fix-lexer@mgr"));
        journal.handle_changed("s-unknown", handle_view("nobody"));
        running.status = SessionStatus::Completed;
        journal.session_updated(&running, Some(&SessionStatus::Running), Some(None));
        let head = journal.head();
        journal.handle_changed("s-1", handle_view("too-late"));
        assert_eq!(journal.head(), head, "an ended session publishes no rename");

        let records = all(&journal);
        use SessionLifecycleKind::*;
        let seen = records
            .iter()
            .map(|record| {
                (
                    record.event.kind,
                    record.event.previous_status.clone(),
                    record.event.status.clone(),
                    record.event.handle.as_ref().map(|handle| handle.display.clone()),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            seen[..2],
            [
                (
                    SessionCreated,
                    None,
                    SessionStatus::Running,
                    running.handle.as_ref().map(|h| h.display.clone())
                ),
                (
                    SessionStatusChanged,
                    Some(SessionStatus::Running),
                    SessionStatus::Running,
                    Some("build-07:fix-lexer@mgr".to_string())
                ),
            ],
            "one rename record, with the status unchanged"
        );
        assert_eq!(
            records.len(),
            3,
            "the rename, then the completion: {seen:?}"
        );
        assert_eq!(records[2].event.kind, SessionCompleted);
        assert!(
            records[1].org_id == running.org_id && records[1].team == Some(None),
            "the rename record carries the session's scope"
        );
    }

    /// A restored journal publishes the executor change of a session it
    /// last published as active, from that session's last record.
    #[test]
    fn a_restored_journal_publishes_an_active_sessions_executor_change() {
        let before = SessionLifecycleJournal::new();
        let mut running = session("s-1", SessionStatus::Queued);
        before.session_created(&running, Some(None));
        running.status = SessionStatus::Running;
        before.session_updated(&running, Some(&SessionStatus::Queued), Some(None));
        let after = SessionLifecycleJournal::new();
        assert!(after.restore(before.snapshot()));
        let head = after.head();
        after.executor_placed("s-1", "exec-a");
        let records = after.replay_after(head).expect("the new record");
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].event.status, SessionStatus::Running);
        assert_eq!(
            records[0].event.previous_status,
            Some(SessionStatus::Running)
        );
        assert_eq!(records[0].event.executor.as_deref(), Some("exec-a"));
    }

    /// A record whose writer could not state the team carries the team the
    /// roster read with the session's row, so no reader of the feed looks
    /// it up.
    #[test]
    fn a_record_without_a_team_takes_the_rosters() {
        let journal = SessionLifecycleJournal::new();
        let topics = Arc::new(crate::active_session::ActiveSessions::default());
        journal.feed_roster(Arc::clone(&topics));
        let queued = session("s-1", SessionStatus::Queued);
        journal.session_created(&queued, Some(Some("team-a".to_string())));
        let mut running = queued.clone();
        running.status = SessionStatus::Running;
        journal.session_updated(&running, Some(&SessionStatus::Queued), None);
        let records = all(&journal);
        assert_eq!(records[1].team, Some(Some("team-a".to_string())));
    }
}
