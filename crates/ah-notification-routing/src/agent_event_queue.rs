// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **per-session event queue** — the substrate primitive every reader
//! of the agent notification channel shares
//! (`specs/Agent-Notification-Channel.md` § "The primitive: a
//! session-scoped queue").
//!
//! ## Why a queue and not a stream
//!
//! The source survey established that the agents with native support
//! consume external content through hooks that drain on each tool call or
//! model step, not by tailing a pipe.  `ah agent notifications` (M2) is
//! therefore *one reader* of this queue, not the primitive; the hook
//! drainers, the typed steer call and the proxy note are other readers of
//! the same rows.
//!
//! ## Persistence
//!
//! Rows live in `agent_session_events` in the same SQLite file as the rest
//! of the notification subsystem, so a reader that attaches after an event
//! was produced still sees it — which is the whole point of `--since`
//! replay, and the difference between "quiet" and "I missed it".
//!
//! ## Monotonic ids, and what coalescing does to them
//!
//! Ids are assigned per session, strictly increasing, starting at 1.
//! [`NO_EVENT_SEEN`] (`0`) is the sentinel for "I have seen nothing".
//!
//! Coalescing reuses the router's existing `correlation_id` and its
//! level-triggered semantics rather than introducing a second mechanism:
//! appending a kind already present for the same correlation **updates the
//! existing entry in place** instead of adding a second one, so a
//! condition that persists costs one line, not one per pass.  Only an entry
//! that still stands is updated so; a withdrawn one is not revived (below,
//! "A condition that returns is a new entry").
//!
//! The update **keeps the entry's id**.  An earlier revision re-keyed it to
//! the tail of the id sequence, reasoning that a reader which had already
//! consumed that id would otherwise never observe the refresh.  That
//! reasoning does not survive contact with a live reader, and a real
//! session proved it: a 32-minute review delivered **seventeen**
//! `session.slow` lines, one per detector pass, for a single unchanged
//! condition — while the table held exactly one row.  Re-keying pushes the
//! row past an attached reader's cursor, so `read_from` hands it back every
//! time.  That is the spam § "Keeping the bar high" exists to forbid.
//!
//! The premise was also too strong.  The only reader that misses an
//! in-place refresh is one whose cursor is already *past* the entry — that
//! is, one that has already been told.  What it misses is a cosmetic
//! counter (`has been running 16m` rather than `15m`); the condition it was
//! told about has not changed.  A reader that has *not* reached the entry
//! reads the row as it currently stands and therefore sees the latest text
//! at the entry's original id.
//!
//! So the queue distinguishes two kinds of change:
//!
//!   * a **cosmetic refresh** of a still-true condition updates the row in
//!     place and keeps its id, costing an attached reader nothing;
//!   * a **material change** — the condition ceasing to hold — is a
//!     retraction, which *is* a new event with a new id, and so does reach
//!     a reader that already acted (next section).
//!
//! ## A condition that returns is a new entry
//!
//! The in-place refresh applies to a **standing** entry only.  Once an entry
//! has been withdrawn ([`AgentEventQueue::retract`]) its condition is over,
//! and a later append of the same kind and correlation is the condition
//! **returning**: a fresh entry at the tail, with a new id.  The withdrawn
//! entry gives up its correlation to it (as a replaced entry does) and
//! otherwise stays as it was — withdrawn, with its one retraction event.
//!
//! Refreshing the withdrawn row instead — clearing its `retracted` flag where
//! it sits — was the earlier behaviour, and a real session showed what it
//! costs: a `thinking.stall` withdrawn at 12:24 came back and was re-armed
//! at id 1, behind the attached reader's cursor, so the reader was never told
//! it held again; when it cleared at 13:22 the reader was told, a second
//! time, that event 1 no longer held
//! (`specs/Agent-Notification-Channel.md` § "The sink", HMSG4).
//!
//! ## A deletion notice is final
//!
//! One source is exempt from the in-place refresh: an entry published under
//! [`SESSION_DELETION_SOURCE`] — a deleted sub-session's `session.finished` —
//! is kept against a later append of the same kind and correlation from any
//! other source, which then changes nothing and returns the kept entry. The
//! deletion ended the sub-session; whatever its own launch reports as it
//! settles afterwards is older news than the deletion, and would otherwise
//! overwrite the reason the parent was given
//! (`specs/Session-Activity-States.md` § "Abandoning a session is deleting
//! it").
//!
//! ## Retraction reaches a reader that already acted
//!
//! Flipping `retracted` on the original row only helps a reader that has
//! not reached that id yet.  A reader that already drained the event and
//! advanced its cursor asks for "everything after K" and is told nothing —
//! so it keeps acting on an instruction that no longer holds.  The spec's
//! § "The sink" settles this: *"`supports_retraction: true` — a retraction
//! is itself an event, carrying the superseded event's id"*.
//!
//! [`AgentEventQueue::retract`] therefore does both halves, in **one
//! transaction** (a half-applied retraction is worse than none):
//!
//!   1. it marks the original row `retracted = 1`, so a reader that has not
//!      reached it is handed the entry marked rather than actionable; and
//!   2. it appends a **new** event at the tail of the id sequence whose
//!      `supersedes` names the original id, so a reader past that cursor
//!      learns of the retraction on its next read.
//!
//! The appended event is composed entirely by Agent Harbor — the superseded
//! row's id and (validated, allowlisted) kind, never its prose — so it is
//! honestly [`Trust::Substrate`].  Copying the superseded `summary` or
//! `source` into it would inherit that row's trust, and a retraction that
//! quoted attacker text would be a `Trust::External` payload wearing a
//! substrate label.
//!
//! ## Replacement: a fresh line that stands in for the last one
//!
//! Some conditions must reach an attached reader **again** while they hold —
//! a stalled command's periodic reminder (`specs/Agent-Anti-Halting.md`
//! § "Process Timeout Delivery and Periodic Backoff") exists precisely because
//! a stream reader's cursor has moved past the first line. An in-place refresh
//! cannot do that (it keeps the id), and appending an unrelated second entry
//! would leave a late reader two standing lines for one condition.
//!
//! [`AgentEventQueue::supersede`] is the third kind of change. In one
//! transaction it appends the new entry at the tail — carrying `supersedes`
//! for the one it stands in for, so a reader that already acted on the old
//! one is told that line is stale, by the same line that restates the
//! condition — and marks the old entry **replaced**. A replaced entry is never
//! handed to a reader that has not reached it yet: its replacement, later in
//! the id order, says everything it said, updated. So an attached reader sees
//! one line per replacement, and a reader attaching late sees only the latest
//! standing entry. (A replacement's `supersedes` may then name an id that
//! reader was never shown; unlike a retraction, a replacement carries the
//! condition itself, so nothing is left dangling.)
//!
//! ## Retraction or replacement: `supersession`
//!
//! Both a retraction and a replacement carry `supersedes`, and they tell a
//! reader that acted on the superseded line opposite things: that its
//! condition is over, or that it still holds. So every event carrying
//! `supersedes` also carries `supersession` (`retraction` or `replacement`),
//! and every reader — the stream's JSON, the hook's and the proxy note's
//! rendering — says which.
//!
//! It is derived from the row, not stored (`supersession_of`): a retraction
//! is the one row the queue writes under [`RETRACTION_SOURCE`], which no
//! publisher may claim ([`QueueError::ReservedSource`]), so any other row
//! carrying `supersedes` is a replacement. Every row a binary that predates
//! replacements wrote with `supersedes` is a retraction under that source, so
//! existing queues read correctly without a migration.
//!
//! "Replaced" is the `retracted` column's third value ([`RETRACTED_REPLACED`]):
//! a replaced entry no longer applies, so wherever a row is read by id it reads
//! as retracted, and it releases its `correlation_id` to its replacement, which
//! is the condition's live entry from then on.
//!
//! ## Tenancy
//!
//! Every method takes the caller's `org_id` and filters on it.  The queue
//! never learns its target from the content it is asked to store — the
//! same failure this campaign found in nine chat-install endpoints, where
//! the target organization was read from the request instead of the
//! authenticated context.
//!
//! Isolation is structural rather than a guard: rows are keyed by
//! `(org_id, session_id, id)` (migration 0003) and ids are assigned per
//! `(org_id, session_id)`, so **a session id is only ever interpreted
//! within its own organization**.  0002 keyed the table by
//! `(session_id, id)` alone and made the append path refuse a session id
//! another organization had already used; that made the id space
//! first-writer-wins, i.e. it let one organization squat a session id
//! belonging to another and deny that session's queue outright.  Two
//! organizations may now hold the same session id, and neither can read,
//! retract or perturb the other's rows — including the ids a reader
//! resumes from.

use crate::agent_admission::AdmissionAllowlist;
use crate::agent_event::{
    EventId, EventKind, EventKindError, EventSeverity, NO_EVENT_SEEN, NewEvent, NotificationEvent,
    SupersessionKind,
};
use crate::model::Trust;
use crate::queue_forward::{QueueWrite, QueueWriteForwarder, QueueWriteReply, RefusalKind};
use crate::queue_pool::{LockMode, QueuePool, SessionLock, queue_dispatch};
use chrono::{DateTime, Utc};
use sqlx::Row;
use std::sync::Arc;

/// Errors returned by [`AgentEventQueue`].
#[derive(Debug, thiserror::Error)]
pub enum QueueError {
    /// [`AgentEventQueue::supersede`] refused to replace an entry.
    #[error("agent session queue {session_id}: event {id} cannot be replaced: {reason}")]
    CannotSupersede {
        session_id: String,
        id: EventId,
        reason: &'static str,
    },
    /// A publisher named [`RETRACTION_SOURCE`], which marks the queue's own
    /// retraction events and is what tells a reader a superseding line is a
    /// retraction rather than a replacement.
    #[error(
        "an agent session event may not claim the source {:?}: it is reserved for the queue's \
         own retractions",
        RETRACTION_SOURCE
    )]
    ReservedSource,
    /// The kind is not in the default-deny allowlist.
    #[error(transparent)]
    Admission(#[from] crate::agent_admission::AdmissionError),
    /// No such event in that session's queue (for this organization).
    #[error("agent session queue {session_id} has no event {id}")]
    UnknownEvent { session_id: String, id: EventId },
    /// A column held a value no current enum variant matches.
    #[error("agent session event column {column} holds an unknown value: {value}")]
    UnknownEnum { column: &'static str, value: String },
    /// A stored `kind` no longer validates — a row written by an
    /// incompatible binary, or hand-edited.
    #[error("agent session event has an invalid kind: {0}")]
    Kind(#[from] EventKindError),
    /// Bubbled up from sqlx.
    #[error(transparent)]
    Db(#[from] sqlx::Error),
    /// The daemon that owns the database was asked to perform the write
    /// ([`crate::queue_forward`]) and refused or failed it. Writing directly
    /// instead would add the caller to the contention forwarding avoids, so the
    /// error is the caller's, with the daemon's reason.
    #[error("the daemon did not perform the write ({kind:?}): {message}")]
    Daemon { kind: RefusalKind, message: String },
}

/// `retracted` of an entry that still stands.
const RETRACTED_NO: i64 = 0;

/// `retracted` of an entry withdrawn by [`AgentEventQueue::retract`]: the
/// condition no longer holds. Still handed to a reader that had not reached
/// it, marked, so it skips acting rather than discovering the condition is
/// gone by acting on it.
const RETRACTED_WITHDRAWN: i64 = 1;

/// `retracted` of an entry **replaced** by a newer one
/// ([`AgentEventQueue::supersede`]): never handed to a reader that had not
/// reached it, because its replacement restates it, updated (module docs,
/// "Replacement"). Reads as retracted wherever a row is read by id.
pub const RETRACTED_REPLACED: i64 = 2;

/// `source` of every retraction event.  Substrate-composed, and distinct
/// from any observation point, so a reader can tell at a glance that the
/// line was written by Agent Harbor itself rather than observed somewhere.
///
/// Reserved: [`AgentEventQueue::append`] and [`AgentEventQueue::supersede`]
/// refuse an event claiming it ([`QueueError::ReservedSource`]), because it is
/// what makes a row carrying `supersedes` a retraction rather than a
/// replacement (`supersession_of`).
pub const RETRACTION_SOURCE: &str = "agent_harbor:notification_channel";

/// `source` of the `session.finished` the server publishes for a deleted
/// sub-session (`specs/Session-Activity-States.md` § "Abandoning a session is
/// deleting it"; re-exported as
/// `agent_session_producers::OPERATOR_DELETION_SOURCE`).
///
/// An entry from this source is the last word on its correlation: an
/// [`AgentEventQueue::append`] from any other source under the same kind and
/// correlation leaves it as it is (module docs, "A deletion notice is final").
/// A deletion cancels the sub-session, whose own launch settles afterwards and
/// publishes its `session.finished` under the same correlation; without this,
/// that in-place refresh would overwrite the deletion and its reason.
pub const SESSION_DELETION_SOURCE: &str = "agent_harbor:session_deletion";

/// How a row that supersedes another does it (module docs, "Retraction or
/// replacement"): a row under [`RETRACTION_SOURCE`] is a retraction, any other
/// row carrying `supersedes` a replacement; a row superseding nothing, neither.
fn supersession_of(supersedes: Option<EventId>, source: &str) -> Option<SupersessionKind> {
    supersedes.map(|_| {
        if source == RETRACTION_SOURCE {
            SupersessionKind::Retraction
        } else {
            SupersessionKind::Replacement
        }
    })
}

/// Hand `write` to `forwarder`: `Ok(Some(reply))` when the daemon performed it,
/// `Ok(None)` when it was unavailable or declined for a reason that means "write
/// it yourself" ([`RefusalKind::falls_back_to_direct_write`]), and `Err` when the
/// daemon tried and failed.
///
/// `target` is the `(session, event)` an [`RefusalKind::UnknownEvent`] refusal
/// is about, so the caller gets the same [`QueueError::UnknownEvent`] a direct
/// write would have returned; `None` for a write that names no existing event.
pub(crate) async fn forwarded(
    forwarder: &dyn QueueWriteForwarder,
    write: QueueWrite,
    target: Option<(&str, EventId)>,
) -> Result<Option<QueueWriteReply>, QueueError> {
    match forwarder.forward(write).await {
        Err(unavailable) => {
            tracing::debug!(
                component = "ah-notification-routing",
                operation = "queue_forward",
                "the daemon is unavailable for this write; writing the queue directly: \
                 {unavailable}"
            );
            Ok(None)
        }
        Ok(QueueWriteReply::Refused { kind, message, .. }) if kind.falls_back_to_direct_write() => {
            tracing::debug!(
                component = "ah-notification-routing",
                operation = "queue_forward",
                ?kind,
                "the daemon declined this write; writing the queue directly: {message}"
            );
            Ok(None)
        }
        Ok(QueueWriteReply::Refused {
            kind: RefusalKind::ReservedSource,
            ..
        }) => Err(QueueError::ReservedSource),
        Ok(QueueWriteReply::Refused {
            kind: RefusalKind::UnknownEvent,
            ..
        }) if target.is_some() => {
            let (session_id, id) = target.unwrap_or_default();
            Err(QueueError::UnknownEvent {
                session_id: session_id.to_string(),
                id,
            })
        }
        Ok(QueueWriteReply::Refused { kind, message, .. }) => {
            Err(QueueError::Daemon { kind, message })
        }
        Ok(reply) => Ok(Some(reply)),
    }
}

/// A reply of the wrong shape for the operation: a daemon that answers an
/// append with a retraction is not one to trust with the write.
pub(crate) fn unexpected_reply(operation: &str, reply: &QueueWriteReply) -> QueueError {
    QueueError::Daemon {
        kind: RefusalKind::Failed,
        message: format!("the daemon answered {operation} with {reply:?}"),
    }
}

/// Refuse a publisher's event that claims [`RETRACTION_SOURCE`].
fn refuse_reserved_source(event: &NewEvent) -> Result<(), QueueError> {
    if event.source == RETRACTION_SOURCE {
        return Err(QueueError::ReservedSource);
    }
    Ok(())
}

/// What [`AgentEventQueue::retract`] did: the entry it marked, and the
/// retraction event it appended so a reader past that entry is told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Retraction {
    /// The original entry, now carrying `retracted: true` and its original
    /// id.
    pub superseded: NotificationEvent,
    /// The appended event, at the tail of the id sequence, whose
    /// `supersedes` names [`Self::superseded`]'s id.  Always
    /// [`Trust::Substrate`].
    pub retraction: NotificationEvent,
}

/// What [`AgentEventQueue::supersede`] did: the entry it replaced, and the
/// entry that now stands in for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Supersession {
    /// The replaced entry, at its original id, now retracted (replaced) and
    /// without its `correlation_id`.
    pub replaced: NotificationEvent,
    /// The new entry at the tail of the id sequence, carrying `supersedes`
    /// for [`Self::replaced`] and the condition's `correlation_id`.
    pub replacement: NotificationEvent,
}

/// Append-and-read surface over `agent_session_events`: the daemon's SQLite
/// file, or the hub's PostgreSQL ([`QueuePool`]).
///
/// Cheap to clone (holds a [`QueuePool`] and the allowlist).
#[derive(Clone, Debug)]
pub struct AgentEventQueue {
    pool: QueuePool,
    allowlist: AdmissionAllowlist,
    /// When set, the three mutating calls go to the daemon that owns the file
    /// instead of opening a write transaction here
    /// ([`crate::queue_forward`]).
    forwarder: Option<Arc<dyn QueueWriteForwarder>>,
    /// Whether a forwarded call the daemon could not take is made here
    /// instead (the default), or refused ([`Self::forward_only`]).
    direct_fallback: bool,
}

/// The refusal of a forward-only queue or presence ([`AgentEventQueue::forward_only`])
/// when the daemon did not take a call.
pub(crate) fn no_direct_route() -> QueueError {
    QueueError::Daemon {
        kind: RefusalKind::Unavailable,
        message: "the daemon did not take the call, and this reader keeps no direct route \
                  to the queue: the hub keeps it in PostgreSQL"
            .to_string(),
    }
}

impl AgentEventQueue {
    /// Wrap a pool whose schema has already been migrated (see
    /// [`NotificationStore::run_migrations`](crate::store::NotificationStore::run_migrations)).
    ///
    /// The allowlist is supplied rather than constructed here because
    /// admission is a policy the *deployment* declares once at boot: a
    /// queue built with [`AdmissionAllowlist::new`] admits nothing, which
    /// is the correct behaviour for a process that has registered no
    /// producers.
    ///
    /// `pool` is the daemon's [`sqlx::SqlitePool`] or a [`QueuePool`]
    /// ([`crate::NotificationStore::queue_pool`] names the one a store's queue
    /// is in).
    pub fn new(pool: impl Into<QueuePool>, allowlist: AdmissionAllowlist) -> Self {
        Self {
            pool: pool.into(),
            allowlist,
            forwarder: None,
            direct_fallback: true,
        }
    }

    /// A queue that reaches the database only through `forwarder`, for a
    /// reader on a hub whose queue is in PostgreSQL that holds no connection
    /// to it (`specs/Agent-Notification-Channel.md` § "Readers use the
    /// PostgreSQL queue too"). A call the daemon cannot take is refused
    /// ([`RefusalKind::Unavailable`]), never made on the daemon database.
    /// Its own pool is a private in-memory database that is never connected
    /// to: the reads that do not forward are not to be called on it, and one
    /// that is fails ("no such table") rather than reading a file.
    pub fn forward_only(forwarder: Arc<dyn QueueWriteForwarder>) -> Self {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .min_connections(0)
            .max_connections(1)
            .connect_lazy("sqlite::memory:")
            .expect("an in-memory SQLite URL parses");
        Self {
            pool: QueuePool::Sqlite(pool),
            allowlist: AdmissionAllowlist::new(),
            forwarder: Some(forwarder),
            direct_fallback: false,
        }
    }

    /// The forwarder of a forward-only queue ([`Self::forward_only`]), whose
    /// reads go to the daemon as well.
    fn forward_only_route(&self) -> Option<&dyn QueueWriteForwarder> {
        if self.direct_fallback {
            None
        } else {
            self.forwarder.as_deref()
        }
    }

    /// Refuse the direct fallback of a forward-only queue.
    fn direct_allowed(&self) -> Result<(), QueueError> {
        if self.direct_fallback {
            Ok(())
        } else {
            Err(no_direct_route())
        }
    }

    /// Hand [`Self::append`], [`Self::supersede`] and [`Self::retract`] to the
    /// daemon that owns the database through `forwarder`, writing directly only
    /// when the forwarder reports the daemon unavailable
    /// ([`crate::queue_forward`]).
    ///
    /// Reads, and the readers' cursor writes, are not forwarded: a read takes no
    /// write lock, and the cursor protocol is the reader's own.
    #[must_use]
    pub fn with_forwarder(mut self, forwarder: Arc<dyn QueueWriteForwarder>) -> Self {
        self.forwarder = Some(forwarder);
        self
    }

    /// The pool this queue reads and writes, for the daemon's executor of the
    /// presence writes that share the file ([`crate::queue_forward`]).
    pub(crate) fn pool(&self) -> &QueuePool {
        &self.pool
    }

    /// Whether this queue hands its writes to the daemon
    /// ([`Self::with_forwarder`]). A viewer's call site that drops the
    /// forwarder silently goes back to writing the file itself, so the sites
    /// assert this in a test.
    pub fn has_forwarder(&self) -> bool {
        self.forwarder.is_some()
    }

    /// The allowlist this queue admits against.
    pub fn allowlist(&self) -> &AdmissionAllowlist {
        &self.allowlist
    }

    /// Append `event` to `session_id`'s queue, or update the existing
    /// entry when `event.correlation_id` already has a **standing** one for
    /// this kind. An entry for the correlation that was withdrawn is not
    /// revived: `event` is a new entry at the tail, and the withdrawn one
    /// releases the correlation to it (module docs, "A condition that
    /// returns is a new entry").
    ///
    /// Returns the stored event, including the id the queue assigned.
    pub async fn append(
        &self,
        org_id: &str,
        session_id: &str,
        event: NewEvent,
    ) -> Result<NotificationEvent, QueueError> {
        // The same two refusals the daemon makes, made here first so that an
        // event nobody may publish costs no round trip.
        self.allowlist.admit(&event.kind)?;
        refuse_reserved_source(&event)?;
        if let Some(forwarder) = &self.forwarder {
            let write = QueueWrite::Append {
                org_id: org_id.to_string(),
                session_id: session_id.to_string(),
                event: event.clone(),
            };
            if let Some(reply) = forwarded(forwarder.as_ref(), write, None).await? {
                return match reply {
                    QueueWriteReply::Appended { event } => Ok(event),
                    other => Err(unexpected_reply("append", &other)),
                };
            }
        }
        self.direct_allowed()?;
        self.append_directly(org_id, session_id, event).await
    }

    /// [`Self::append`] in this process, whatever the queue's forwarder: the
    /// write the daemon performs on a viewer's behalf, and the one a viewer
    /// performs when the daemon is unavailable.
    pub async fn append_directly(
        &self,
        org_id: &str,
        session_id: &str,
        event: NewEvent,
    ) -> Result<NotificationEvent, QueueError> {
        queue_dispatch!(&self.pool, |p, d| {
            // Default-deny first: an unadmitted kind must not reach storage at
            // all, so that "what is in the queue" is never a weaker statement
            // than "what the policy allows".
            self.allowlist.admit(&event.kind)?;
            refuse_reserved_source(&event)?;

            let ts = Utc::now();
            let mut tx = p.begin().await?;
            SessionLock::lock_session(&mut *tx, org_id, session_id, LockMode::Exclusive).await?;

            // No cross-tenant guard is needed, and one would be harmful: ids
            // live in the `(org_id, session_id)` namespace, so another
            // organization's use of the same session id is invisible here.  The
            // guard 0002 had — refuse a session id another organization touched
            // first — is what made a session id squattable; see the module docs.
            // The id, and what the entry supersedes: a refresh keeps both.
            let mut assigned: Option<(i64, Option<i64>)> = None;
            if let Some(correlation_id) = event.correlation_id.as_deref() {
                // One statement does the existence check and the update, so a
                // concurrent producer cannot slip a second entry for the same
                // correlation in between.  The entry keeps its id (module docs,
                // "Monotonic ids").  `supersedes` is kept too: on an entry that
                // replaced another (`supersede`) it is what tells a reader of the
                // replaced line that it no longer stands.
                //
                // Only a **standing** entry is refreshed.  A withdrawn one is
                // over: re-arming it where it sits would put the returning
                // condition behind every cursor that already passed it, so a live
                // reader would never be told it holds again, and the next
                // withdrawal would be a second retraction of the same id (module
                // docs, "A condition that returns is a new entry").
                assigned = sqlx::query_as(&d.sql(
                    "UPDATE agent_session_events \
                 SET ts = ?, severity = ?, source = ?, summary = ?, follow_up = ?, \
                     trust = ? \
                 WHERE org_id = ? AND session_id = ? AND kind = ? AND correlation_id = ? \
                   AND retracted = ? \
                   AND (source <> ? OR ? = ?) \
                 RETURNING id, supersedes",
                ))
                .bind(ts.to_rfc3339())
                .bind(event.severity.as_str())
                .bind(&event.source)
                .bind(&event.summary)
                .bind(event.follow_up.as_deref())
                .bind(event.trust.as_str())
                .bind(org_id)
                .bind(session_id)
                .bind(event.kind.as_str())
                .bind(correlation_id)
                .bind(RETRACTED_NO)
                // A deletion notice is final (module docs): only another one
                // refreshes it.
                .bind(SESSION_DELETION_SOURCE)
                .bind(&event.source)
                .bind(SESSION_DELETION_SOURCE)
                // `fetch_all`, not `fetch_optional`: a `RETURNING` statement
                // only applies its writes as it is stepped, so abandoning it
                // after the first row can leave the update half-done.  There is
                // at most one row by construction (the unique index on
                // `(org_id, session_id, kind, correlation_id)`).
                .fetch_all(&mut *tx)
                .await?
                .into_iter()
                .next();
                // Nothing refreshed: either no entry holds the correlation, or a
                // deletion notice does, which this append leaves as it is and
                // hands back. The update above already took the write lock, so no
                // deletion notice can land between it and this read.
                if assigned.is_none() && event.source != SESSION_DELETION_SOURCE {
                    let kept = sqlx::query(&d.sql(
                        "SELECT id, ts, kind, severity, source, summary, follow_up, trust, \
                            correlation_id, retracted, supersedes \
                     FROM agent_session_events \
                     WHERE org_id = ? AND session_id = ? AND kind = ? AND correlation_id = ? \
                       AND source = ?",
                    ))
                    .bind(org_id)
                    .bind(session_id)
                    .bind(event.kind.as_str())
                    .bind(correlation_id)
                    .bind(SESSION_DELETION_SOURCE)
                    .fetch_optional(&mut *tx)
                    .await?;
                    if let Some(kept) = kept {
                        tx.commit().await?;
                        return row_to_event(&kept);
                    }
                }
                // Nothing standing was refreshed, but a withdrawn entry may still
                // hold the correlation (a replaced one has already released it,
                // `supersede`).  It releases it now, as a replaced entry does, so
                // the unique `(org_id, session_id, kind, correlation_id)` index
                // admits the returning condition as a fresh row at the tail.  The
                // withdrawn entry keeps its id, its `retracted` flag and its one
                // retraction event, so retracting it again still adds nothing.
                if assigned.is_none() {
                    sqlx::query(&d.sql(
                        "UPDATE agent_session_events SET correlation_id = NULL \
                     WHERE org_id = ? AND session_id = ? AND kind = ? AND correlation_id = ? \
                       AND retracted <> ?",
                    ))
                    .bind(org_id)
                    .bind(session_id)
                    .bind(event.kind.as_str())
                    .bind(correlation_id)
                    .bind(RETRACTED_NO)
                    .execute(&mut *tx)
                    .await?;
                }
            }

            let (id, supersedes) = match assigned {
                Some((id, supersedes)) => (id, supersedes.map(|id| id as EventId)),
                None => {
                    // `COALESCE(MAX(id), 0) + 1` inside the INSERT keeps id
                    // assignment a single statement, so two appends racing on
                    // the same session cannot compute the same next id.
                    sqlx::query_scalar(&d.sql(
                        "INSERT INTO agent_session_events \
                     (org_id, session_id, id, ts, kind, severity, source, summary, \
                      follow_up, trust, correlation_id, retracted, supersedes) \
                     SELECT ?, ?, COALESCE(MAX(id), 0) + 1, ?, ?, ?, ?, ?, ?, ?, ?, 0, NULL \
                     FROM agent_session_events WHERE org_id = ? AND session_id = ? \
                     RETURNING id",
                    ))
                    .bind(org_id)
                    .bind(session_id)
                    .bind(ts.to_rfc3339())
                    .bind(event.kind.as_str())
                    .bind(event.severity.as_str())
                    .bind(&event.source)
                    .bind(&event.summary)
                    .bind(event.follow_up.as_deref())
                    .bind(event.trust.as_str())
                    .bind(event.correlation_id.as_deref())
                    .bind(org_id)
                    .bind(session_id)
                    .fetch_one(&mut *tx)
                    .await
                    .map(|id: i64| (id, None))?
                }
            };

            tx.commit().await?;
            // Readers waiting on this session's queue learn of the write only
            // once it is committed (`crate::queue_signal`, RA-M7a).
            crate::queue_signal::signal(org_id, session_id);

            Ok(NotificationEvent {
                id: id as EventId,
                ts,
                kind: event.kind,
                severity: event.severity,
                supersession: supersession_of(supersedes, &event.source),
                status: None,
                resumable: None,
                source: event.source,
                summary: event.summary,
                follow_up: event.follow_up,
                trust: event.trust,
                correlation_id: event.correlation_id,
                retracted: false,
                supersedes,
            }
            .with_session_end())
        })
    }

    /// Replace the standing entry `prior` with `event`: append `event` at the
    /// tail carrying `supersedes = prior`, and mark `prior` replaced, in one
    /// transaction (module docs, "Replacement").
    ///
    /// For a condition that must reach an attached reader again while it
    /// holds. A reader that already read `prior` gets one line — this one,
    /// which both withdraws `prior` and restates the condition; a reader that
    /// has not reached `prior` is never handed it and reads only this one.
    ///
    /// Refused ([`QueueError::CannotSupersede`]), changing nothing, unless:
    ///
    /// * `event` is Agent Harbor's own (`trust: substrate`): a replacement
    ///   hides the entry it replaces from every later reader, which no
    ///   external content may do to another entry;
    /// * `prior` still stands (not withdrawn, not already replaced) — a
    ///   condition that was withdrawn is not restated;
    /// * `event` carries `prior`'s `correlation_id`: a replacement restates
    ///   **the same** condition (its kind may differ — a stalled command's
    ///   reminder replaces its conclusion). The correlation moves to the
    ///   replacement, which is the condition's live entry from then on.
    ///
    /// `event.kind` must be admitted, and its source must not be the reserved
    /// [`RETRACTION_SOURCE`], as for [`Self::append`]. The replacement reads
    /// as `supersession: replacement` to every reader.
    pub async fn supersede(
        &self,
        org_id: &str,
        session_id: &str,
        prior: EventId,
        event: NewEvent,
    ) -> Result<Supersession, QueueError> {
        if let Some(forwarder) = &self.forwarder {
            self.allowlist.admit(&event.kind)?;
            refuse_reserved_source(&event)?;
            let write = QueueWrite::Supersede {
                org_id: org_id.to_string(),
                session_id: session_id.to_string(),
                prior,
                event: event.clone(),
            };
            if let Some(reply) =
                forwarded(forwarder.as_ref(), write, Some((session_id, prior))).await?
            {
                return match reply {
                    QueueWriteReply::Superseded {
                        replaced,
                        replacement,
                    } => Ok(Supersession {
                        replaced,
                        replacement,
                    }),
                    other => Err(unexpected_reply("supersede", &other)),
                };
            }
        }
        self.direct_allowed()?;
        self.supersede_directly(org_id, session_id, prior, event).await
    }

    /// [`Self::supersede`] in this process (see [`Self::append_directly`]).
    pub async fn supersede_directly(
        &self,
        org_id: &str,
        session_id: &str,
        prior: EventId,
        event: NewEvent,
    ) -> Result<Supersession, QueueError> {
        queue_dispatch!(&self.pool, |p, d| {
            self.allowlist.admit(&event.kind)?;
            refuse_reserved_source(&event)?;
            let refuse = |reason: &'static str| QueueError::CannotSupersede {
                session_id: session_id.to_string(),
                id: prior,
                reason,
            };
            if event.trust != Trust::Substrate {
                return Err(refuse(
                    "only Agent Harbor's own (trust: substrate) events replace an entry",
                ));
            }
            let db_prior = i64::try_from(prior).unwrap_or(i64::MAX);
            let mut tx = p.begin().await?;
            SessionLock::lock_session(&mut *tx, org_id, session_id, LockMode::Exclusive).await?;
            // Writer lock first, before anything is read (see `retract`).
            sqlx::query(&d.sql(
                "UPDATE agent_session_events SET retracted = retracted \
             WHERE org_id = ? AND session_id = ? AND id = ?",
            ))
            .bind(org_id)
            .bind(session_id)
            .bind(db_prior)
            .execute(&mut *tx)
            .await?;
            let standing: Option<(i64, Option<String>)> = sqlx::query_as(&d.sql(
                "SELECT retracted, correlation_id FROM agent_session_events \
             WHERE org_id = ? AND session_id = ? AND id = ?",
            ))
            .bind(org_id)
            .bind(session_id)
            .bind(db_prior)
            .fetch_optional(&mut *tx)
            .await?;
            let Some((retracted, correlation_id)) = standing else {
                return Err(QueueError::UnknownEvent {
                    session_id: session_id.to_string(),
                    id: prior,
                });
            };
            if retracted != RETRACTED_NO {
                return Err(refuse(
                    "it no longer stands (it was withdrawn or already replaced)",
                ));
            }
            if correlation_id.is_none() || correlation_id != event.correlation_id {
                return Err(refuse(
                    "a replacement restates the same condition and must carry its correlation id",
                ));
            }

            // The replaced entry releases its correlation first: the unique
            // `(org_id, session_id, kind, correlation_id)` index would otherwise
            // refuse a same-kind replacement.
            let replaced = sqlx::query(&d.sql(
                "UPDATE agent_session_events SET retracted = ?, correlation_id = NULL \
             WHERE org_id = ? AND session_id = ? AND id = ? \
             RETURNING id, ts, kind, severity, source, summary, follow_up, trust, \
                       correlation_id, retracted, supersedes",
            ))
            .bind(RETRACTED_REPLACED)
            .bind(org_id)
            .bind(session_id)
            .bind(db_prior)
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .next()
            .ok_or_else(|| QueueError::UnknownEvent {
                session_id: session_id.to_string(),
                id: prior,
            })
            .and_then(|row| row_to_event(&row))?;

            let ts = Utc::now();
            let id: i64 = sqlx::query_scalar(&d.sql(
                "INSERT INTO agent_session_events \
             (org_id, session_id, id, ts, kind, severity, source, summary, \
              follow_up, trust, correlation_id, retracted, supersedes) \
             SELECT ?, ?, COALESCE(MAX(id), 0) + 1, ?, ?, ?, ?, ?, ?, ?, ?, 0, ? \
             FROM agent_session_events WHERE org_id = ? AND session_id = ? \
             RETURNING id",
            ))
            .bind(org_id)
            .bind(session_id)
            .bind(ts.to_rfc3339())
            .bind(event.kind.as_str())
            .bind(event.severity.as_str())
            .bind(&event.source)
            .bind(&event.summary)
            .bind(event.follow_up.as_deref())
            .bind(event.trust.as_str())
            .bind(event.correlation_id.as_deref())
            .bind(db_prior)
            .bind(org_id)
            .bind(session_id)
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            // Readers waiting on this session's queue learn of the write only
            // once it is committed (`crate::queue_signal`, RA-M7a).
            crate::queue_signal::signal(org_id, session_id);

            Ok(Supersession {
                replaced,
                replacement: NotificationEvent {
                    id: id as EventId,
                    ts,
                    kind: event.kind,
                    severity: event.severity,
                    source: event.source,
                    summary: event.summary,
                    follow_up: event.follow_up,
                    trust: event.trust,
                    correlation_id: event.correlation_id,
                    retracted: false,
                    supersedes: Some(prior),
                    supersession: Some(SupersessionKind::Replacement),
                    status: None,
                    resumable: None,
                }
                .with_session_end(),
            })
        })
    }

    /// Every event in `session_id`'s queue with an id **strictly greater
    /// than** `after`, in id order.
    ///
    /// Pass [`NO_EVENT_SEEN`] to read from the beginning.
    ///
    /// **Retracted entries are included**, carrying `retracted: true`: a
    /// reader that had not seen the entry is told the condition existed and
    /// resolved, rather than left to discover it by acting.  Filtering them
    /// out here was considered and rejected — it would leave the retraction
    /// event (which names an id by number) dangling for a fresh reader that
    /// had never been shown the id it supersedes.
    ///
    /// A retraction event appended by [`Self::retract`] is an ordinary row
    /// and is returned like any other, with `supersedes: Some(k)`,
    /// `supersession: retraction` and `retracted: false` (it is news, not a
    /// retracted instruction).
    ///
    /// An entry **replaced** by a newer one ([`Self::supersede`]) is not
    /// returned: its replacement, later in the id order, restates it.
    pub async fn read_from(
        &self,
        org_id: &str,
        session_id: &str,
        after: EventId,
    ) -> Result<Vec<NotificationEvent>, QueueError> {
        if let Some(forwarder) = self.forward_only_route() {
            // Page through the daemon's forwarded read until nothing more.
            let mut events = Vec::new();
            let mut position = after;
            loop {
                let Some(answer) = crate::queue_forward::forward_read(
                    forwarder,
                    org_id,
                    session_id,
                    position,
                    None,
                    std::time::Duration::ZERO,
                )
                .await?
                else {
                    return Err(no_direct_route());
                };
                position = answer.events.last().map_or(position, |event| event.id);
                let more = answer.more && !answer.events.is_empty();
                events.extend(answer.events);
                if !more {
                    return Ok(events);
                }
            }
        }
        queue_dispatch!(&self.pool, |p, d| {
            let after = i64::try_from(after).unwrap_or(i64::MAX);
            let rows = sqlx::query(&d.sql(
                "SELECT id, ts, kind, severity, source, summary, follow_up, trust, \
                    correlation_id, retracted, supersedes \
             FROM agent_session_events \
             WHERE org_id = ? AND session_id = ? AND id > ? AND retracted <> ? \
             ORDER BY id ASC",
            ))
            .bind(org_id)
            .bind(session_id)
            .bind(after)
            .bind(RETRACTED_REPLACED)
            .fetch_all(p)
            .await?;
            rows.iter().map(row_to_event).collect()
        })
    }

    /// [`Self::read_from`], at most `limit` events: the page a forwarded read
    /// answers with (`crate::queue_forward::execute_queue_read`), so one
    /// request never reads a whole long queue into memory.
    pub async fn read_from_limited(
        &self,
        org_id: &str,
        session_id: &str,
        after: EventId,
        limit: usize,
    ) -> Result<Vec<NotificationEvent>, QueueError> {
        let after = i64::try_from(after).unwrap_or(i64::MAX);
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        queue_dispatch!(&self.pool, |p, d| {
            let rows = sqlx::query(&d.sql(
                "SELECT id, ts, kind, severity, source, summary, follow_up, trust, \
                        correlation_id, retracted, supersedes \
                 FROM agent_session_events \
                 WHERE org_id = ? AND session_id = ? AND id > ? AND retracted <> ? \
                 ORDER BY id ASC LIMIT ?",
            ))
            .bind(org_id)
            .bind(session_id)
            .bind(after)
            .bind(RETRACTED_REPLACED)
            .bind(limit)
            .fetch_all(p)
            .await?;
            rows.iter().map(row_to_event).collect()
        })
    }

    /// The one **live** entry for `(kind, correlation_id)` in `session_id`'s
    /// queue, or `None`.
    ///
    /// "Live" means: not retracted (nor replaced), and not itself a retraction
    /// event — which carries no `correlation_id`, so the correlation alone
    /// excludes it; an entry that replaced another ([`Self::supersede`])
    /// carries both `supersedes` and the condition's correlation, and is the
    /// condition's live entry. This is
    /// the lookup a level-triggered producer needs to answer "is the condition
    /// I published still standing?" — the question
    /// [`AgentSessionProgress::publish_finished`] asks before it retracts a
    /// `session.slow` on finish.
    ///
    /// There is at most one by construction: the unique index on
    /// `(org_id, session_id, kind, correlation_id)` is what makes
    /// [`Self::append`]'s coalescing an update rather than a second row, and a
    /// retraction event deliberately carries a NULL `correlation_id` so it
    /// cannot collide with the row it supersedes.
    ///
    /// `org_id` filters, as everywhere here: a producer cannot discover — let
    /// alone retract — another organization's entry by guessing a session id.
    ///
    /// [`AgentSessionProgress::publish_finished`]: crate::agent_session_producers::AgentSessionProgress::publish_finished
    pub async fn find_live_correlated(
        &self,
        org_id: &str,
        session_id: &str,
        kind: &EventKind,
        correlation_id: &str,
    ) -> Result<Option<NotificationEvent>, QueueError> {
        queue_dispatch!(&self.pool, |p, d| {
            let row = sqlx::query(&d.sql(
                "SELECT id, ts, kind, severity, source, summary, follow_up, trust, \
                    correlation_id, retracted, supersedes \
             FROM agent_session_events \
             WHERE org_id = ? AND session_id = ? AND kind = ? AND correlation_id = ? \
               AND retracted = 0 \
             ORDER BY id DESC LIMIT 1",
            ))
            .bind(org_id)
            .bind(session_id)
            .bind(kind.as_str())
            .bind(correlation_id)
            .fetch_optional(p)
            .await?;
            row.as_ref().map(row_to_event).transpose()
        })
    }

    /// The highest id currently in `session_id`'s queue, or
    /// [`NO_EVENT_SEEN`] when it is empty.
    pub async fn latest_id(&self, org_id: &str, session_id: &str) -> Result<EventId, QueueError> {
        if let Some(forwarder) = self.forward_only_route() {
            // Nothing past the end: only the lifecycle and the newest id.
            return match crate::queue_forward::forward_read(
                forwarder,
                org_id,
                session_id,
                EventId::MAX,
                None,
                std::time::Duration::ZERO,
            )
            .await?
            {
                Some(answer) => Ok(answer.latest),
                None => Err(no_direct_route()),
            };
        }
        queue_dispatch!(&self.pool, |p, d| {
            let max: Option<i64> = sqlx::query_scalar(&d.sql(
                "SELECT MAX(id) FROM agent_session_events WHERE org_id = ? AND session_id = ?",
            ))
            .bind(org_id)
            .bind(session_id)
            .fetch_one(p)
            .await?;
            Ok(max.map(|id| id as EventId).unwrap_or(NO_EVENT_SEEN))
        })
    }

    /// Retract one entry: mark it, **and** append the retraction as its own
    /// event so a reader that already drained it is told.
    ///
    /// Both halves happen in one transaction, because a retraction that
    /// half-applies — the flag set but no event appended, or an event
    /// appended for a row that is still live — is worse than one that does
    /// not apply at all.
    ///
    /// The original row keeps its id: the entry a reader has not reached yet
    /// must stay where that reader will find it, marked rather than
    /// re-ordered.  The retraction event is assigned the next id in the
    /// `(org_id, session_id)` sequence, which is what carries the news past a
    /// cursor that is already beyond the original.
    ///
    /// **Idempotent.** Retracting an entry that is already retracted does
    /// not append a second retraction event; it returns the one that is
    /// already there.  Otherwise a caller that retracts twice would spend a
    /// line of the reader's context per call, which is the amplification this
    /// channel's whole policy exists to prevent.  (An entry retracted by a
    /// binary that predates the retraction event gets one appended on the
    /// next call, so those queues heal rather than staying silent.)
    ///
    /// An entry already **replaced** ([`Self::supersede`]) is not withdrawn
    /// again either: it stays replaced (never handed to a new reader), and the
    /// entry that superseded it is returned as the event that told readers —
    /// a replacement (`supersession: replacement`), since that is what it is.
    ///
    /// Returns both rows, so a caller can log or forward either.
    pub async fn retract(
        &self,
        org_id: &str,
        session_id: &str,
        id: EventId,
    ) -> Result<Retraction, QueueError> {
        if let Some(forwarder) = &self.forwarder {
            let write = QueueWrite::Retract {
                org_id: org_id.to_string(),
                session_id: session_id.to_string(),
                id,
            };
            if let Some(reply) =
                forwarded(forwarder.as_ref(), write, Some((session_id, id))).await?
            {
                return match reply {
                    QueueWriteReply::Retracted {
                        superseded,
                        retraction,
                    } => Ok(Retraction {
                        superseded,
                        retraction,
                    }),
                    other => Err(unexpected_reply("retract", &other)),
                };
            }
        }
        self.direct_allowed()?;
        self.retract_directly(org_id, session_id, id).await
    }

    /// [`Self::retract`] in this process (see [`Self::append_directly`]).
    pub async fn retract_directly(
        &self,
        org_id: &str,
        session_id: &str,
        id: EventId,
    ) -> Result<Retraction, QueueError> {
        queue_dispatch!(&self.pool, |p, d| {
            let db_id = i64::try_from(id).unwrap_or(i64::MAX);
            // An explicit transaction, and `fetch_all` rather than
            // `fetch_optional`: in autocommit mode a `RETURNING` statement that
            // is abandoned after its first row can leave the write uncommitted,
            // which would make a retraction silently not happen — the one
            // failure this method exists to prevent.
            let mut tx = p.begin().await?;
            SessionLock::lock_session(&mut *tx, org_id, session_id, LockMode::Exclusive).await?;

            // Writer lock first. The SELECT below would otherwise open this
            // deferred transaction with a read snapshot that the UPDATE then has to
            // promote — which SQLite refuses at once, without the busy handler,
            // when another connection holds the writer lock or has committed since
            // (<https://www.sqlite.org/isolation.html>). The queue lives in the
            // daemon's own ledger, which the daemon writes to constantly, so that
            // is the ordinary case rather than a race. A no-op write takes the
            // lock through the busy timeout before anything is read; it matches no
            // row's content, so it changes nothing.
            sqlx::query(&d.sql(
                "UPDATE agent_session_events SET retracted = retracted \
             WHERE org_id = ? AND session_id = ? AND id = ?",
            ))
            .bind(org_id)
            .bind(session_id)
            .bind(db_id)
            .execute(&mut *tx)
            .await?;

            // The pre-state, because `RETURNING` reports the row *after* the
            // update and so cannot say whether this retraction is the first one.
            let already_retracted: Option<bool> = sqlx::query_scalar::<_, i64>(&d.sql(
                "SELECT retracted FROM agent_session_events \
             WHERE org_id = ? AND session_id = ? AND id = ?",
            ))
            .bind(org_id)
            .bind(session_id)
            .bind(db_id)
            .fetch_optional(&mut *tx)
            .await?
            .map(|flag| flag != 0);

            // The greater of the two (a `CASE`, which both backends accept, for
            // SQLite's two-argument `MAX`): a replaced entry stays replaced rather
            // than becoming visible to new readers again as a withdrawn one.
            let row = sqlx::query(
            &d.sql("UPDATE agent_session_events SET retracted = CASE WHEN retracted > ? THEN retracted ELSE ? END \
             WHERE org_id = ? AND session_id = ? AND id = ? \
             RETURNING id, ts, kind, severity, source, summary, follow_up, trust, \
                       correlation_id, retracted, supersedes"),
        )
        .bind(RETRACTED_WITHDRAWN)
        .bind(RETRACTED_WITHDRAWN)
        .bind(org_id)
        .bind(session_id)
        .bind(db_id)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .next();
            let superseded = match row {
                Some(row) => row_to_event(&row)?,
                None => {
                    return Err(QueueError::UnknownEvent {
                        session_id: session_id.to_string(),
                        id,
                    });
                }
            };

            // The retraction event.  Every byte of it is Agent Harbor's: the
            // superseded id and its kind (validated `[a-z0-9_.]`, and admitted
            // by the allowlist before the original was stored).  The superseded
            // `summary`, `source` and `follow_up` are deliberately *not* carried
            // over — they may be `Trust::External` prose, and inheriting them
            // would put attacker-controlled text behind a `substrate` label.
            //
            // `correlation_id` stays NULL as well: reusing the superseded row's
            // would collide with it on the unique
            // `(org_id, session_id, kind, correlation_id)` index, and a
            // retraction is not a second instance of the condition.
            //
            // `severity` is `Info`: "you can stop acting on that" never asks the
            // agent to look harder than the original did.
            //
            // A repeat retraction reuses the event that is already there rather
            // than appending another line.
            if already_retracted == Some(true) {
                let existing = sqlx::query(&d.sql(
                    "SELECT id, ts, kind, severity, source, summary, follow_up, trust, \
                        correlation_id, retracted, supersedes \
                 FROM agent_session_events \
                 WHERE org_id = ? AND session_id = ? AND supersedes = ? \
                 ORDER BY id ASC LIMIT 1",
                ))
                .bind(org_id)
                .bind(session_id)
                .bind(db_id)
                .fetch_optional(&mut *tx)
                .await?;
                if let Some(existing) = existing {
                    let retraction = row_to_event(&existing)?;
                    tx.commit().await?;
                    return Ok(Retraction {
                        superseded,
                        retraction,
                    });
                }
            }

            let ts = Utc::now();
            let summary = format!(
                "retraction: event {id} ({}) no longer applies",
                superseded.kind
            );
            let retraction_id: i64 = sqlx::query_scalar(&d.sql(
                "INSERT INTO agent_session_events \
             (org_id, session_id, id, ts, kind, severity, source, summary, \
              follow_up, trust, correlation_id, retracted, supersedes) \
             SELECT ?, ?, COALESCE(MAX(id), 0) + 1, ?, ?, ?, ?, ?, NULL, ?, NULL, 0, ? \
             FROM agent_session_events WHERE org_id = ? AND session_id = ? \
             RETURNING id",
            ))
            .bind(org_id)
            .bind(session_id)
            .bind(ts.to_rfc3339())
            .bind(superseded.kind.as_str())
            .bind(EventSeverity::Info.as_str())
            .bind(RETRACTION_SOURCE)
            .bind(&summary)
            .bind(Trust::Substrate.as_str())
            .bind(db_id)
            .bind(org_id)
            .bind(session_id)
            .fetch_one(&mut *tx)
            .await?;
            tx.commit().await?;
            // Readers waiting on this session's queue learn of the write only
            // once it is committed (`crate::queue_signal`, RA-M7a).
            crate::queue_signal::signal(org_id, session_id);

            Ok(Retraction {
                retraction: NotificationEvent {
                    id: retraction_id as EventId,
                    ts,
                    kind: superseded.kind.clone(),
                    severity: EventSeverity::Info,
                    source: RETRACTION_SOURCE.to_string(),
                    summary,
                    follow_up: None,
                    trust: Trust::Substrate,
                    correlation_id: None,
                    retracted: false,
                    supersedes: Some(superseded.id),
                    supersession: Some(SupersessionKind::Retraction),
                    status: None,
                    resumable: None,
                },
                superseded,
            })
        })
    }

    /// Hand `reader` the events in `session_id`'s queue it has not been
    /// handed before — at most `max_events` of them, oldest first — and
    /// record that it now has them.
    ///
    /// This is the read a **hook-mediated** reader needs
    /// (`specs/Agent-Notification-Channel.md` § "The primitive: a
    /// session-scoped queue", milestone M4). `ah agent notifications` keeps its
    /// position in its own memory because it is one long-lived process; a
    /// hook is a fresh process on every tool call or model step, so its
    /// position lives in `agent_session_reader_cursors` (migration 0004)
    /// instead, keyed by `(org_id, session_id, reader)`.
    ///
    /// ## Never twice
    ///
    /// The cursor is read, the events after it are selected and the cursor is
    /// advanced past them **in one transaction whose first statement is a
    /// write**. SQLite admits one writer at a time, so two concurrent drains
    /// of the same reader — an agent running tool calls in parallel, each
    /// running the hook — are serialized: the second sees the cursor the
    /// first left and is handed only what arrived after. (A deferred
    /// transaction that read first would open a snapshot both drains share,
    /// and both would deliver the same events; see the same reasoning on
    /// [`Self::retract`].)
    ///
    /// The cost of that guarantee is at-most-once: an event is considered
    /// delivered once the transaction commits, so a hook process killed
    /// between the commit and writing its output loses that batch rather than
    /// delivering it twice. The milestone's contract is "drained events are
    /// not delivered twice", and a duplicate is worse here than a miss — it
    /// would make the agent act twice on one event — so the order is
    /// deliberate.
    ///
    /// ## What a batch contains
    ///
    /// Exactly what [`Self::read_from`] would return from the reader's
    /// position, so the hook reader and the stream reader agree about the
    /// queue: retracted entries are included and marked, and a retraction
    /// event is an ordinary row. `max_events` bounds how much one tool call
    /// adds to the agent's context; [`Drained::remaining`] says how many more
    /// are waiting, and the next drain hands them over. `max_events == 0`
    /// returns nothing and advances nothing.
    ///
    /// `org_id` scopes the cursor exactly as it scopes the queue: a reader of
    /// one organization's session cannot read, or advance the position of, a
    /// reader of another organization's session of the same id.
    pub async fn drain_for_reader(
        &self,
        org_id: &str,
        session_id: &str,
        reader: &str,
        max_events: usize,
    ) -> Result<Drained, QueueError> {
        self.drain_for_reader_above(org_id, session_id, reader, &[], max_events).await
    }

    /// [`Self::drain_for_reader`], skipping as well every event a reader in
    /// `floors` has already delivered: the batch starts after the furthest of
    /// `reader`'s own position and theirs, read in the same write
    /// transaction.
    ///
    /// The `native-hook` reader passes the readers that write events into the
    /// same agent on the substrate's behalf (the Active Proxy note and TUI
    /// injection, `ah_domain_types::notification_readers::HOOK_FLOORS`). The
    /// tier record gives a session either the hook or one of them, so within
    /// one launch this skips nothing; across two launches of one session
    /// whose tier changed (a resumed Codex that gained its verified hook) it
    /// keeps the hook from handing the agent what the earlier tier delivered.
    pub async fn drain_for_reader_above(
        &self,
        org_id: &str,
        session_id: &str,
        reader: &str,
        floors: &[&str],
        max_events: usize,
    ) -> Result<Drained, QueueError> {
        if let Some(forwarder) = &self.forwarder {
            let write = QueueWrite::Drain {
                org_id: org_id.to_string(),
                session_id: session_id.to_string(),
                reader: reader.to_string(),
                floors: floors.iter().map(|floor| (*floor).to_string()).collect(),
                max_events,
            };
            if let Some(reply) = forwarded(forwarder.as_ref(), write, None).await? {
                return match reply {
                    QueueWriteReply::Drained { drained } => Ok(drained),
                    other => Err(unexpected_reply("drain", &other)),
                };
            }
        }
        self.direct_allowed()?;
        self.drain_for_reader_above_directly(org_id, session_id, reader, floors, max_events)
            .await
    }

    /// [`Self::drain_for_reader_above`] in this process, whatever the queue's
    /// forwarder (see [`Self::append_directly`]).
    pub async fn drain_for_reader_above_directly(
        &self,
        org_id: &str,
        session_id: &str,
        reader: &str,
        floors: &[&str],
        max_events: usize,
    ) -> Result<Drained, QueueError> {
        queue_dispatch!(&self.pool, |p, d| {
            let mut tx = p.begin().await?;
            SessionLock::lock_session(&mut *tx, org_id, session_id, LockMode::Exclusive).await?;
            let now = Utc::now().to_rfc3339();

            // Writer lock first, and the cursor row created if this reader has
            // never drained. A no-op on an existing row, so it changes nothing
            // but the lock it takes through the busy handler.
            sqlx::query(
            &d.sql("INSERT INTO agent_session_reader_cursors \
             (org_id, session_id, reader, last_id, updated_at) VALUES (?, ?, ?, 0, ?) \
             ON CONFLICT (org_id, session_id, reader) DO UPDATE SET last_id = agent_session_reader_cursors.last_id"),
        )
        .bind(org_id)
        .bind(session_id)
        .bind(reader)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

            let mut cursor: i64 = sqlx::query_scalar(&d.sql(
                "SELECT last_id FROM agent_session_reader_cursors \
             WHERE org_id = ? AND session_id = ? AND reader = ?",
            ))
            .bind(org_id)
            .bind(session_id)
            .bind(reader)
            .fetch_one(&mut *tx)
            .await?;
            for floor in floors.iter().filter(|floor| **floor != reader) {
                let delivered: Option<i64> = sqlx::query_scalar(&d.sql(
                    "SELECT last_id FROM agent_session_reader_cursors \
                 WHERE org_id = ? AND session_id = ? AND reader = ?",
                ))
                .bind(org_id)
                .bind(session_id)
                .bind(*floor)
                .fetch_optional(&mut *tx)
                .await?;
                cursor = cursor.max(delivered.unwrap_or(0));
            }

            let pending: i64 = sqlx::query_scalar(&d.sql(
                "SELECT COUNT(*) FROM agent_session_events \
             WHERE org_id = ? AND session_id = ? AND id > ? AND retracted <> ?",
            ))
            .bind(org_id)
            .bind(session_id)
            .bind(cursor)
            .bind(RETRACTED_REPLACED)
            .fetch_one(&mut *tx)
            .await?;

            let limit = i64::try_from(max_events).unwrap_or(i64::MAX);
            let rows = sqlx::query(&d.sql(
                "SELECT id, ts, kind, severity, source, summary, follow_up, trust, \
                    correlation_id, retracted, supersedes \
             FROM agent_session_events \
             WHERE org_id = ? AND session_id = ? AND id > ? AND retracted <> ? \
             ORDER BY id ASC LIMIT ?",
            ))
            .bind(org_id)
            .bind(session_id)
            .bind(cursor)
            .bind(RETRACTED_REPLACED)
            .bind(limit)
            .fetch_all(&mut *tx)
            .await?;
            let events = rows.iter().map(row_to_event).collect::<Result<Vec<_>, _>>()?;

            if let Some(last) = events.last() {
                sqlx::query(&d.sql(
                    "UPDATE agent_session_reader_cursors SET last_id = ?, updated_at = ? \
                 WHERE org_id = ? AND session_id = ? AND reader = ?",
                ))
                .bind(last.id as i64)
                .bind(&now)
                .bind(org_id)
                .bind(session_id)
                .bind(reader)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;

            let remaining = usize::try_from(pending).unwrap_or(0).saturating_sub(events.len());
            Ok(Drained { events, remaining })
        })
    }

    /// The events `reader` would be handed next — at most `max_events`, oldest
    /// first — **without** recording that it has them, together with the
    /// reader's position they were read from.
    ///
    /// This is the first half of a **claim** for a reader that must decide
    /// whether it can deliver before it consumes anything: the Active Proxy's
    /// response note (`specs/Agent-Notification-Channel.md` § "Active Proxy
    /// delivery", milestone M5) only knows it has a place to put events once
    /// the response reaches a structured-item boundary, and an event it could
    /// not place must stay queued. The second half is
    /// [`Self::advance_reader_cursor`] from [`ReaderPeek::cursor`] to the last
    /// event's id, which succeeds for exactly one claimant, so two peeks of
    /// the same position cannot both deliver.
    ///
    /// A batch contains exactly what [`Self::drain_for_reader`] would hand
    /// over from the same position. A reader that has never drained stands at
    /// [`NO_EVENT_SEEN`]. Nothing is written.
    pub async fn peek_for_reader(
        &self,
        org_id: &str,
        session_id: &str,
        reader: &str,
        max_events: usize,
    ) -> Result<ReaderPeek, QueueError> {
        self.peek_for_reader_above(org_id, session_id, reader, &[], max_events).await
    }

    /// [`Self::peek_for_reader`], skipping as well every event another reader
    /// in `floors` has already delivered: the batch starts after the furthest
    /// of `reader`'s own position and theirs. [`ReaderPeek::cursor`] is still
    /// `reader`'s own position, the `expected` value of the claim.
    ///
    /// Two readers that deliver into the **same agent** use this to never hand
    /// it one event twice: the Active Proxy note (`proxy-inject`) skips what
    /// the session's own `ah agent notifications` has written out
    /// ([`crate::agent_session_presence::MONITOR_DELIVERED_READER`]).
    pub async fn peek_for_reader_above(
        &self,
        org_id: &str,
        session_id: &str,
        reader: &str,
        floors: &[&str],
        max_events: usize,
    ) -> Result<ReaderPeek, QueueError> {
        if let Some(forwarder) = self.forward_only_route() {
            return match crate::queue_forward::forward_peek(
                forwarder, org_id, session_id, reader, floors, max_events,
            )
            .await?
            {
                Some(peek) => Ok(peek),
                None => Err(no_direct_route()),
            };
        }
        queue_dispatch!(&self.pool, |p, d| {
            // One snapshot for the cursors, the count and the rows, so they agree
            // with each other.
            let mut tx = p.begin().await?;
            SessionLock::lock_session(&mut *tx, org_id, session_id, LockMode::Shared).await?;
            // Rewritten once, outside the closure: each query the closure builds
            // borrows the statement text, which must outlive it.
            let position_sql = d.sql(
                "SELECT last_id FROM agent_session_reader_cursors \
             WHERE org_id = ? AND session_id = ? AND reader = ?",
            );
            let position = |name: &str| {
                sqlx::query_scalar::<_, i64>(&position_sql)
                    .bind(org_id.to_string())
                    .bind(session_id.to_string())
                    .bind(name.to_string())
            };
            let cursor: i64 =
                position(reader).fetch_optional(&mut *tx).await?.unwrap_or(NO_EVENT_SEEN as i64);
            let mut start = cursor;
            for floor in floors {
                if let Some(floor) = position(floor).fetch_optional(&mut *tx).await? {
                    start = start.max(floor);
                }
            }
            let cursor_value = cursor;
            let start_value = start;
            let cursor = start;

            let pending: i64 = sqlx::query_scalar(&d.sql(
                "SELECT COUNT(*) FROM agent_session_events \
             WHERE org_id = ? AND session_id = ? AND id > ? AND retracted <> ?",
            ))
            .bind(org_id)
            .bind(session_id)
            .bind(cursor)
            .bind(RETRACTED_REPLACED)
            .fetch_one(&mut *tx)
            .await?;

            let limit = i64::try_from(max_events).unwrap_or(i64::MAX);
            let rows = sqlx::query(&d.sql(
                "SELECT id, ts, kind, severity, source, summary, follow_up, trust, \
                    correlation_id, retracted, supersedes \
             FROM agent_session_events \
             WHERE org_id = ? AND session_id = ? AND id > ? AND retracted <> ? \
             ORDER BY id ASC LIMIT ?",
            ))
            .bind(org_id)
            .bind(session_id)
            .bind(cursor)
            .bind(RETRACTED_REPLACED)
            .bind(limit)
            .fetch_all(&mut *tx)
            .await?;
            tx.commit().await?;
            let events = rows.iter().map(row_to_event).collect::<Result<Vec<_>, _>>()?;
            let remaining = usize::try_from(pending).unwrap_or(0).saturating_sub(events.len());
            Ok(ReaderPeek {
                cursor: u64::try_from(cursor_value).unwrap_or(NO_EVENT_SEEN),
                start: u64::try_from(start_value).unwrap_or(NO_EVENT_SEEN),
                events,
                remaining,
            })
        })
    }

    /// `reader`'s position: the last event id it has been handed
    /// ([`NO_EVENT_SEEN`] when it never has).
    pub async fn reader_position(
        &self,
        org_id: &str,
        session_id: &str,
        reader: &str,
    ) -> Result<EventId, QueueError> {
        queue_dispatch!(&self.pool, |p, d| {
            let last: Option<i64> = sqlx::query_scalar(&d.sql(
                "SELECT last_id FROM agent_session_reader_cursors \
             WHERE org_id = ? AND session_id = ? AND reader = ?",
            ))
            .bind(org_id)
            .bind(session_id)
            .bind(reader)
            .fetch_optional(p)
            .await?;
            Ok(last.map_or(NO_EVENT_SEEN, |last| {
                u64::try_from(last).unwrap_or(NO_EVENT_SEEN)
            }))
        })
    }

    /// The furthest position of any reader in `readers` ([`NO_EVENT_SEEN`]
    /// when none has one): how far the readers that deliver into one agent on
    /// the substrate's behalf have delivered between them, read in one
    /// snapshot.
    pub async fn furthest_position(
        &self,
        org_id: &str,
        session_id: &str,
        readers: &[&str],
    ) -> Result<EventId, QueueError> {
        queue_dispatch!(&self.pool, |p, d| {
            let mut tx = p.begin().await?;
            SessionLock::lock_session(&mut *tx, org_id, session_id, LockMode::Shared).await?;
            let mut furthest = NO_EVENT_SEEN;
            for reader in readers {
                let last: Option<i64> = sqlx::query_scalar(&d.sql(
                    "SELECT last_id FROM agent_session_reader_cursors \
                 WHERE org_id = ? AND session_id = ? AND reader = ?",
                ))
                .bind(org_id)
                .bind(session_id)
                .bind(*reader)
                .fetch_optional(&mut *tx)
                .await?;
                if let Some(last) = last.and_then(|last| EventId::try_from(last).ok()) {
                    furthest = furthest.max(last);
                }
            }
            tx.commit().await?;
            Ok(furthest)
        })
    }

    /// [`Self::advance_reader_cursor`] for a batch [`Self::peek_for_reader_above`]
    /// showed, refused whenever the session's own `ah agent notifications` may be
    /// delivering the same events into the same agent.
    ///
    /// Every check runs in **one write transaction**, after the writer lock is
    /// taken, so it sees every write committed before it and none after:
    ///
    /// - the monitor is attached at `now` (a presence heartbeat younger than
    ///   [`crate::agent_session_presence::MONITOR_PRESENCE_TTL`]):
    ///   [`ClaimOutcome::MonitorAttached`];
    /// - a monitor has written out events past where the peeked batch starts
    ///   ([`BatchClaim::start`]) since the peek: part of the batch is already
    ///   in the agent — [`ClaimOutcome::Lost`], and a fresh peek starts after
    ///   what the monitor delivered;
    /// - the reader's own position moved since the peek: [`ClaimOutcome::Lost`].
    ///
    /// A monitor records how far it is about to write, and reads this reader's
    /// position, in one write transaction of its own before every write
    /// ([`crate::agent_session_presence::MonitorPresence::record_delivery`]),
    /// so the two serialize: a claim that commits first is skipped by the
    /// monitor, and a monitor record that commits first refuses the claim. No
    /// event is both claimed and streamed, however long either side stalls.
    ///
    /// That holds only for a monitor that **can** record: one in a sandbox
    /// that denies it the database write records through its session's
    /// monitor drain endpoint, bound outside the sandbox by the launcher
    /// (`ah_cli::notification_drain`, `DrainReader::Monitor`), which runs the
    /// same [`crate::agent_session_presence::MonitorPresence::record_delivery`]
    /// on the trusted side.
    pub async fn claim_unless_monitor_attached(
        &self,
        org_id: &str,
        session_id: &str,
        reader: &str,
        claim: BatchClaim,
        now: DateTime<Utc>,
    ) -> Result<ClaimOutcome, QueueError> {
        self.claim_unless_delivered_elsewhere(org_id, session_id, reader, claim, &[], now)
            .await
    }

    /// [`Self::claim_unless_monitor_attached`], refused as well once any
    /// reader in `competing` has moved past where the peeked batch starts.
    ///
    /// The readers in `competing` are the other readers that deliver into the
    /// **same agent** on the substrate's behalf — for TUI injection
    /// (`tui-inject`), the Active Proxy note and the hook; for the note, TUI
    /// injection — which the batch's peek also skipped (its `floors`). The
    /// tier record gives a session one of them, so in a single launch the
    /// check never fires; across two launches of one session whose tier
    /// changed it is what keeps a batch that the other reader took meanwhile
    /// from being delivered a second time. Checked in the same write
    /// transaction as the monitor's rows, so it is exact against any claimant
    /// that writes its position in a transaction of its own.
    pub async fn claim_unless_delivered_elsewhere(
        &self,
        org_id: &str,
        session_id: &str,
        reader: &str,
        claim: BatchClaim,
        competing: &[&str],
        now: DateTime<Utc>,
    ) -> Result<ClaimOutcome, QueueError> {
        if let Some(forwarder) = &self.forwarder {
            let write = QueueWrite::Claim {
                org_id: org_id.to_string(),
                session_id: session_id.to_string(),
                reader: reader.to_string(),
                claim,
                competing: competing.iter().map(|other| (*other).to_string()).collect(),
                now,
            };
            if let Some(reply) = forwarded(forwarder.as_ref(), write, None).await? {
                return match reply {
                    QueueWriteReply::Claimed { claim_outcome } => Ok(claim_outcome),
                    other => Err(unexpected_reply("claim", &other)),
                };
            }
        }
        self.direct_allowed()?;
        self.claim_unless_delivered_elsewhere_directly(
            org_id, session_id, reader, claim, competing, now,
        )
        .await
    }

    /// [`Self::claim_unless_delivered_elsewhere`] in this process, whatever the
    /// queue's forwarder (see [`Self::append_directly`]).
    pub async fn claim_unless_delivered_elsewhere_directly(
        &self,
        org_id: &str,
        session_id: &str,
        reader: &str,
        claim: BatchClaim,
        competing: &[&str],
        now: DateTime<Utc>,
    ) -> Result<ClaimOutcome, QueueError> {
        queue_dispatch!(&self.pool, |p, d| {
            let position = |value: EventId| i64::try_from(value).unwrap_or(i64::MAX);
            let (expected, start, to) = (
                position(claim.expected),
                position(claim.start),
                position(claim.to),
            );
            if to <= start || start < expected {
                // Not a batch a peek can show: nothing to take.
                return Ok(ClaimOutcome::Lost);
            }
            let stamp = now.to_rfc3339();
            let mut tx = p.begin().await?;
            SessionLock::lock_session(&mut *tx, org_id, session_id, LockMode::Exclusive).await?;
            // Writer lock first (see `drain_for_reader`).
            sqlx::query(
            &d.sql("INSERT INTO agent_session_reader_cursors \
             (org_id, session_id, reader, last_id, updated_at) VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, session_id, reader) DO UPDATE SET last_id = agent_session_reader_cursors.last_id"),
        )
        .bind(org_id)
        .bind(session_id)
        .bind(reader)
        .bind(NO_EVENT_SEEN as i64)
        .bind(&stamp)
        .execute(&mut *tx)
        .await?;
            // Rewritten once, outside the closure (see `peek_for_reader_above`).
            let row_sql = d.sql(
                "SELECT last_id, updated_at FROM agent_session_reader_cursors \
             WHERE org_id = ? AND session_id = ? AND reader = ?",
            );
            let row = |name: &'static str| {
                sqlx::query_as::<_, (i64, String)>(&row_sql)
                    .bind(org_id.to_string())
                    .bind(session_id.to_string())
                    .bind(name)
            };
            let presence = row(crate::agent_session_presence::MONITOR_READER)
                .fetch_optional(&mut *tx)
                .await?;
            let delivered = row(crate::agent_session_presence::MONITOR_DELIVERED_READER)
                .fetch_optional(&mut *tx)
                .await?;
            let attached = presence.as_ref().is_some_and(|(_, heartbeat)| {
                crate::agent_session_presence::heartbeat_is_fresh(heartbeat, now)
            });
            if attached && !claim.backstop {
                tx.commit().await?;
                return Ok(ClaimOutcome::MonitorAttached);
            }
            if !claim.backstop && delivered.is_some_and(|(last, _)| last > start) {
                tx.commit().await?;
                return Ok(ClaimOutcome::Lost);
            }
            for other in competing.iter().filter(|other| **other != reader) {
                let position: Option<i64> = sqlx::query_scalar(&d.sql(
                    "SELECT last_id FROM agent_session_reader_cursors \
                 WHERE org_id = ? AND session_id = ? AND reader = ?",
                ))
                .bind(org_id)
                .bind(session_id)
                .bind(*other)
                .fetch_optional(&mut *tx)
                .await?;
                if position.is_some_and(|last| last > start) {
                    tx.commit().await?;
                    return Ok(ClaimOutcome::Lost);
                }
            }
            let moved = sqlx::query(&d.sql(
                "UPDATE agent_session_reader_cursors SET last_id = ?, updated_at = ? \
             WHERE org_id = ? AND session_id = ? AND reader = ? AND last_id = ?",
            ))
            .bind(to)
            .bind(&stamp)
            .bind(org_id)
            .bind(session_id)
            .bind(reader)
            .bind(expected)
            .execute(&mut *tx)
            .await?
            .rows_affected()
                == 1;
            tx.commit().await?;
            Ok(if moved {
                ClaimOutcome::Claimed
            } else {
                ClaimOutcome::Lost
            })
        })
    }

    /// Move `reader`'s position from `expected` to `to`, only if it still
    /// stands at `expected`; `true` when it moved.
    ///
    /// The compare-and-set half of a claim ([`Self::peek_for_reader`]): of two
    /// claimants that peeked the same position, the first to advance wins and
    /// the second is told `false` and must not deliver. Moving a position
    /// **back** — `to < expected` — returns events to the queue; the proxy
    /// does that only to undo its own claim when the note it claimed them for
    /// could not be recorded, and the same compare-and-set keeps it from
    /// undoing anyone else's progress.
    ///
    /// A reader with no position row stands at [`NO_EVENT_SEEN`]; advancing
    /// it from there creates the row.
    pub async fn advance_reader_cursor(
        &self,
        org_id: &str,
        session_id: &str,
        reader: &str,
        expected: EventId,
        to: EventId,
    ) -> Result<bool, QueueError> {
        if let Some(forwarder) = &self.forwarder {
            let write = QueueWrite::AdvanceCursor {
                org_id: org_id.to_string(),
                session_id: session_id.to_string(),
                reader: reader.to_string(),
                expected,
                to,
            };
            if let Some(reply) = forwarded(forwarder.as_ref(), write, None).await? {
                return match reply {
                    QueueWriteReply::Advanced { moved } => Ok(moved),
                    other => Err(unexpected_reply("advance", &other)),
                };
            }
        }
        self.direct_allowed()?;
        self.advance_reader_cursor_directly(org_id, session_id, reader, expected, to)
            .await
    }

    /// [`Self::advance_reader_cursor`] in this process, whatever the queue's
    /// forwarder (see [`Self::append_directly`]).
    pub async fn advance_reader_cursor_directly(
        &self,
        org_id: &str,
        session_id: &str,
        reader: &str,
        expected: EventId,
        to: EventId,
    ) -> Result<bool, QueueError> {
        queue_dispatch!(&self.pool, |p, d| {
            let expected = i64::try_from(expected).unwrap_or(i64::MAX);
            let to = i64::try_from(to).unwrap_or(i64::MAX);
            let now = Utc::now().to_rfc3339();
            let mut tx = p.begin().await?;
            SessionLock::lock_session(&mut *tx, org_id, session_id, LockMode::Exclusive).await?;
            // Writer lock first (module docs on `drain_for_reader`): the row is
            // created at the "never drained" position when it is missing, a no-op
            // otherwise.
            sqlx::query(
            &d.sql("INSERT INTO agent_session_reader_cursors \
             (org_id, session_id, reader, last_id, updated_at) VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, session_id, reader) DO UPDATE SET last_id = agent_session_reader_cursors.last_id"),
        )
        .bind(org_id)
        .bind(session_id)
        .bind(reader)
        .bind(NO_EVENT_SEEN as i64)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
            let moved = sqlx::query(&d.sql(
                "UPDATE agent_session_reader_cursors SET last_id = ?, updated_at = ? \
             WHERE org_id = ? AND session_id = ? AND reader = ? AND last_id = ?",
            ))
            .bind(to)
            .bind(&now)
            .bind(org_id)
            .bind(session_id)
            .bind(reader)
            .bind(expected)
            .execute(&mut *tx)
            .await?
            .rows_affected()
                == 1;
            tx.commit().await?;
            Ok(moved)
        })
    }
}

/// The claim of a batch [`AgentEventQueue::peek_for_reader_above`] showed, for
/// [`AgentEventQueue::claim_unless_monitor_attached`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BatchClaim {
    /// The reader's own position the batch was read from
    /// ([`ReaderPeek::cursor`]): the compare of the compare-and-set.
    pub expected: EventId,
    /// Where the batch starts ([`ReaderPeek::start`]): the claim is refused
    /// once a monitor of the session has delivered past it.
    pub start: EventId,
    /// The last event of the batch the claim takes.
    pub to: EventId,
    /// The idle backstop's claim (`specs/Agent-Notification-Channel.md`
    /// ANC-AREQ7, "Every channel has an idle backstop"): the session's own
    /// monitor neither refuses it while attached nor wins it by having
    /// written the events, since a monitor whose harness cannot wake the agent
    /// writes them where the idle agent does not read; the agent tells the two
    /// copies apart by the event's id. The competing readers still win it.
    #[serde(default)]
    pub backstop: bool,
}

impl BatchClaim {
    /// The claim of `peek`'s batch through event `to`.
    #[must_use]
    pub fn of(peek: &ReaderPeek, to: EventId) -> Self {
        Self {
            expected: peek.cursor,
            start: peek.start,
            to,
            backstop: false,
        }
    }
}

/// What [`AgentEventQueue::claim_unless_monitor_attached`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ClaimOutcome {
    /// The position moved: the claimant owns the batch.
    Claimed,
    /// Another claimant moved the position first; nothing was claimed.
    Lost,
    /// The session's own monitor is attached and delivers the events; nothing
    /// was claimed.
    MonitorAttached,
}

/// What [`AgentEventQueue::peek_for_reader`] found: the next batch for a
/// reader, not yet claimed. Serialized for the forwarded peek
/// (`crate::queue_forward`, [`crate::QueueWrite::Peek`]).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReaderPeek {
    /// The reader's position the batch was read from: the `expected` value of
    /// the [`AgentEventQueue::advance_reader_cursor`] that claims it.
    pub cursor: EventId,
    /// Where the batch starts: the furthest of [`Self::cursor`] and the
    /// positions of the readers it skips (`floors`). The claim that takes it
    /// is refused once one of those moves past this.
    pub start: EventId,
    /// The events, oldest first.
    pub events: Vec<NotificationEvent>,
    /// How many further events were already waiting beyond this batch.
    pub remaining: usize,
}

/// What [`AgentEventQueue::drain_for_reader`] handed a reader.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Drained {
    /// The events, oldest first. The reader's position now stands at the
    /// last one's id.
    pub events: Vec<NotificationEvent>,
    /// How many further events were already waiting beyond this batch's
    /// bound; the next drain hands them over.
    pub remaining: usize,
}

/// One `agent_session_events` row as the event it stores, from either backend
/// ([`QueuePool`]): the columns have the same names and, as read here, the same
/// types on both (`pg-migrations/0005_agent_session_queue.sql`).
fn row_to_event<R>(row: &R) -> Result<NotificationEvent, QueueError>
where
    R: Row,
    for<'c> &'c str: sqlx::ColumnIndex<R>,
    i64: sqlx::Type<R::Database> + for<'r> sqlx::Decode<'r, R::Database>,
    String: sqlx::Type<R::Database> + for<'r> sqlx::Decode<'r, R::Database>,
{
    let id: i64 = row.get("id");
    let ts: String = row.get("ts");
    let kind: String = row.get("kind");
    let severity: String = row.get("severity");
    let trust: String = row.get("trust");
    let retracted: i64 = row.get("retracted");
    let source: String = row.get("source");
    let supersedes = row.get::<Option<i64>, _>("supersedes").map(|id| id as EventId);
    Ok(NotificationEvent {
        id: id as EventId,
        ts: parse_ts(&ts)?,
        kind: EventKind::new(kind)?,
        severity: EventSeverity::from_str_db(&severity).ok_or(QueueError::UnknownEnum {
            column: "severity",
            value: severity,
        })?,
        supersession: supersession_of(supersedes, &source),
        status: None,
        resumable: None,
        source,
        summary: row.get("summary"),
        follow_up: row.get("follow_up"),
        trust: Trust::from_str_db(&trust).ok_or(QueueError::UnknownEnum {
            column: "trust",
            value: trust,
        })?,
        correlation_id: row.get("correlation_id"),
        retracted: retracted != 0,
        supersedes,
    }
    .with_session_end())
}

fn parse_ts(raw: &str) -> Result<DateTime<Utc>, QueueError> {
    DateTime::parse_from_rfc3339(raw).map(|ts| ts.with_timezone(&Utc)).map_err(|_| {
        QueueError::UnknownEnum {
            column: "ts",
            value: raw.to_string(),
        }
    })
}
