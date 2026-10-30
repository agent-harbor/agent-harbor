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
//! - numbers each change (`seq`, from 1) within an **epoch** minted when the
//!   journal is created, so a cursor from before a restart is recognized as
//!   foreign instead of being misread as a position in the new numbering;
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
//! The journal is process-local and in memory: a server restart starts a new
//! epoch, and the first reconnect after it resyncs from the session list.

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
    epoch: String,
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
}

impl Default for SessionLifecycleJournal {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for SessionLifecycleJournal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionLifecycleJournal")
            .field("epoch", &self.inner.epoch)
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
        // An opaque, alphanumeric token unique to this journal instance.
        let epoch = uuid::Uuid::new_v4().simple().to_string()[..16].to_string();
        Self {
            inner: Arc::new(JournalInner {
                observers: Mutex::new(Vec::new()),
                epoch,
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

    /// This journal's epoch.
    pub fn epoch(&self) -> &str {
        &self.inner.epoch
    }

    /// The sequence number of the last change recorded.
    pub fn head(&self) -> u64 {
        self.lock().head
    }

    /// The cursor naming position `seq` of this journal.
    pub fn cursor(&self, seq: u64) -> String {
        SessionLifecycleCursor {
            epoch: self.inner.epoch.clone(),
            seq,
        }
        .to_string()
    }

    /// A session became known to the store (created or inserted).
    pub fn session_created(&self, session: &Session, team: TeamScope) {
        self.record(session, None, team, true);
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
        self.record(session, previous, team, false);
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
        let published = state.published.remove(session_id);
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
    ) {
        let mut state = self.lock();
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
            return;
        }
        state.published.insert(session.id.clone(), session.status.clone());
        let event = SessionLifecycleEvent::of_session(kind, session, previous, Utc::now());
        self.append(&mut state, session.org_id.clone(), team, event);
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
                Ok(cursor) if cursor.epoch != self.inner.epoch || cursor.seq > head => {
                    SubscriptionStart::Resync(SessionLifecycleResyncReason::UnknownEpoch)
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
}
