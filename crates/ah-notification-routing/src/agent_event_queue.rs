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
//! model step, not by tailing a pipe.  `ah agent monitor` (M2) is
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
//! condition that persists costs one line, not one per pass.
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
};
use crate::model::Trust;
use chrono::{DateTime, Utc};
use sqlx::{Row, SqlitePool};

/// Errors returned by [`AgentEventQueue`].
#[derive(Debug, thiserror::Error)]
pub enum QueueError {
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
}

/// `source` of every retraction event.  Substrate-composed, and distinct
/// from any observation point, so a reader can tell at a glance that the
/// line was written by Agent Harbor itself rather than observed somewhere.
pub const RETRACTION_SOURCE: &str = "agent_harbor:notification_channel";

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

/// Append-and-read surface over one SQLite file's `agent_session_events`.
///
/// Cheap to clone (holds a [`SqlitePool`] and the allowlist).
#[derive(Clone)]
pub struct AgentEventQueue {
    pool: SqlitePool,
    allowlist: AdmissionAllowlist,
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
    pub fn new(pool: SqlitePool, allowlist: AdmissionAllowlist) -> Self {
        Self { pool, allowlist }
    }

    /// The allowlist this queue admits against.
    pub fn allowlist(&self) -> &AdmissionAllowlist {
        &self.allowlist
    }

    /// Append `event` to `session_id`'s queue, or update the existing
    /// entry when `event.correlation_id` already has one for this kind.
    ///
    /// Returns the stored event, including the id the queue assigned.
    pub async fn append(
        &self,
        org_id: &str,
        session_id: &str,
        event: NewEvent,
    ) -> Result<NotificationEvent, QueueError> {
        // Default-deny first: an unadmitted kind must not reach storage at
        // all, so that "what is in the queue" is never a weaker statement
        // than "what the policy allows".
        self.allowlist.admit(&event.kind)?;

        let ts = Utc::now();
        let mut tx = self.pool.begin().await?;

        // No cross-tenant guard is needed, and one would be harmful: ids
        // live in the `(org_id, session_id)` namespace, so another
        // organization's use of the same session id is invisible here.  The
        // guard 0002 had — refuse a session id another organization touched
        // first — is what made a session id squattable; see the module docs.
        let mut assigned: Option<i64> = None;
        if let Some(correlation_id) = event.correlation_id.as_deref() {
            // One statement does the existence check and the update, so a
            // concurrent producer cannot slip a second entry for the same
            // correlation in between.  `id` is re-assigned to the tail so
            // a reader past the old id still observes the update; see the
            // module docs.
            assigned = sqlx::query_scalar(
                "UPDATE agent_session_events \
                 SET ts = ?, severity = ?, source = ?, summary = ?, follow_up = ?, \
                     trust = ?, retracted = 0, supersedes = NULL \
                 WHERE org_id = ? AND session_id = ? AND kind = ? AND correlation_id = ? \
                 RETURNING id",
            )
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
            // `fetch_all`, not `fetch_optional`: a `RETURNING` statement
            // only applies its writes as it is stepped, so abandoning it
            // after the first row can leave the update half-done.  There is
            // at most one row by construction (the unique index on
            // `(org_id, session_id, kind, correlation_id)`).
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .next();
        }

        let id = match assigned {
            Some(id) => id,
            None => {
                // `COALESCE(MAX(id), 0) + 1` inside the INSERT keeps id
                // assignment a single statement, so two appends racing on
                // the same session cannot compute the same next id.
                sqlx::query_scalar(
                    "INSERT INTO agent_session_events \
                     (org_id, session_id, id, ts, kind, severity, source, summary, \
                      follow_up, trust, correlation_id, retracted, supersedes) \
                     SELECT ?, ?, COALESCE(MAX(id), 0) + 1, ?, ?, ?, ?, ?, ?, ?, ?, 0, NULL \
                     FROM agent_session_events WHERE org_id = ? AND session_id = ? \
                     RETURNING id",
                )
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
                .await?
            }
        };

        tx.commit().await?;

        Ok(NotificationEvent {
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
            supersedes: None,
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
    /// and is returned like any other, with `supersedes: Some(k)` and
    /// `retracted: false` (it is news, not a retracted instruction).
    pub async fn read_from(
        &self,
        org_id: &str,
        session_id: &str,
        after: EventId,
    ) -> Result<Vec<NotificationEvent>, QueueError> {
        let after = i64::try_from(after).unwrap_or(i64::MAX);
        let rows = sqlx::query(
            "SELECT id, ts, kind, severity, source, summary, follow_up, trust, \
                    correlation_id, retracted, supersedes \
             FROM agent_session_events \
             WHERE org_id = ? AND session_id = ? AND id > ? \
             ORDER BY id ASC",
        )
        .bind(org_id)
        .bind(session_id)
        .bind(after)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(row_to_event).collect()
    }

    /// The one **live** entry for `(kind, correlation_id)` in `session_id`'s
    /// queue, or `None`.
    ///
    /// "Live" means: not retracted, and not itself a retraction event. This is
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
        let row = sqlx::query(
            "SELECT id, ts, kind, severity, source, summary, follow_up, trust, \
                    correlation_id, retracted, supersedes \
             FROM agent_session_events \
             WHERE org_id = ? AND session_id = ? AND kind = ? AND correlation_id = ? \
               AND retracted = 0 AND supersedes IS NULL \
             ORDER BY id DESC LIMIT 1",
        )
        .bind(org_id)
        .bind(session_id)
        .bind(kind.as_str())
        .bind(correlation_id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(row_to_event).transpose()
    }

    /// The highest id currently in `session_id`'s queue, or
    /// [`NO_EVENT_SEEN`] when it is empty.
    pub async fn latest_id(&self, org_id: &str, session_id: &str) -> Result<EventId, QueueError> {
        let max: Option<i64> = sqlx::query_scalar(
            "SELECT MAX(id) FROM agent_session_events WHERE org_id = ? AND session_id = ?",
        )
        .bind(org_id)
        .bind(session_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(max.map(|id| id as EventId).unwrap_or(NO_EVENT_SEEN))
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
    /// Returns both rows, so a caller can log or forward either.
    pub async fn retract(
        &self,
        org_id: &str,
        session_id: &str,
        id: EventId,
    ) -> Result<Retraction, QueueError> {
        let db_id = i64::try_from(id).unwrap_or(i64::MAX);
        // An explicit transaction, and `fetch_all` rather than
        // `fetch_optional`: in autocommit mode a `RETURNING` statement that
        // is abandoned after its first row can leave the write uncommitted,
        // which would make a retraction silently not happen — the one
        // failure this method exists to prevent.
        let mut tx = self.pool.begin().await?;

        // Writer lock first. The SELECT below would otherwise open this
        // deferred transaction with a read snapshot that the UPDATE then has to
        // promote — which SQLite refuses at once, without the busy handler,
        // when another connection holds the writer lock or has committed since
        // (<https://www.sqlite.org/isolation.html>). The queue lives in the
        // daemon's own ledger, which the daemon writes to constantly, so that
        // is the ordinary case rather than a race. A no-op write takes the
        // lock through the busy timeout before anything is read; it matches no
        // row's content, so it changes nothing.
        sqlx::query(
            "UPDATE agent_session_events SET retracted = retracted \
             WHERE org_id = ? AND session_id = ? AND id = ?",
        )
        .bind(org_id)
        .bind(session_id)
        .bind(db_id)
        .execute(&mut *tx)
        .await?;

        // The pre-state, because `RETURNING` reports the row *after* the
        // update and so cannot say whether this retraction is the first one.
        let already_retracted: Option<bool> = sqlx::query_scalar::<_, i64>(
            "SELECT retracted FROM agent_session_events \
             WHERE org_id = ? AND session_id = ? AND id = ?",
        )
        .bind(org_id)
        .bind(session_id)
        .bind(db_id)
        .fetch_optional(&mut *tx)
        .await?
        .map(|flag| flag != 0);

        let row = sqlx::query(
            "UPDATE agent_session_events SET retracted = 1 \
             WHERE org_id = ? AND session_id = ? AND id = ? \
             RETURNING id, ts, kind, severity, source, summary, follow_up, trust, \
                       correlation_id, retracted, supersedes",
        )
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
            let existing = sqlx::query(
                "SELECT id, ts, kind, severity, source, summary, follow_up, trust, \
                        correlation_id, retracted, supersedes \
                 FROM agent_session_events \
                 WHERE org_id = ? AND session_id = ? AND supersedes = ? \
                 ORDER BY id ASC LIMIT 1",
            )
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
        let retraction_id: i64 = sqlx::query_scalar(
            "INSERT INTO agent_session_events \
             (org_id, session_id, id, ts, kind, severity, source, summary, \
              follow_up, trust, correlation_id, retracted, supersedes) \
             SELECT ?, ?, COALESCE(MAX(id), 0) + 1, ?, ?, ?, ?, ?, NULL, ?, NULL, 0, ? \
             FROM agent_session_events WHERE org_id = ? AND session_id = ? \
             RETURNING id",
        )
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
            },
            superseded,
        })
    }

    /// Hand `reader` the events in `session_id`'s queue it has not been
    /// handed before — at most `max_events` of them, oldest first — and
    /// record that it now has them.
    ///
    /// This is the read a **hook-mediated** reader needs
    /// (`specs/Agent-Notification-Channel.md` § "The primitive: a
    /// session-scoped queue", milestone M4). `ah agent monitor` keeps its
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
        let mut tx = self.pool.begin().await?;
        let now = Utc::now().to_rfc3339();

        // Writer lock first, and the cursor row created if this reader has
        // never drained. A no-op on an existing row, so it changes nothing
        // but the lock it takes through the busy handler.
        sqlx::query(
            "INSERT INTO agent_session_reader_cursors \
             (org_id, session_id, reader, last_id, updated_at) VALUES (?, ?, ?, 0, ?) \
             ON CONFLICT (org_id, session_id, reader) DO UPDATE SET last_id = last_id",
        )
        .bind(org_id)
        .bind(session_id)
        .bind(reader)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        let cursor: i64 = sqlx::query_scalar(
            "SELECT last_id FROM agent_session_reader_cursors \
             WHERE org_id = ? AND session_id = ? AND reader = ?",
        )
        .bind(org_id)
        .bind(session_id)
        .bind(reader)
        .fetch_one(&mut *tx)
        .await?;

        let pending: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM agent_session_events \
             WHERE org_id = ? AND session_id = ? AND id > ?",
        )
        .bind(org_id)
        .bind(session_id)
        .bind(cursor)
        .fetch_one(&mut *tx)
        .await?;

        let limit = i64::try_from(max_events).unwrap_or(i64::MAX);
        let rows = sqlx::query(
            "SELECT id, ts, kind, severity, source, summary, follow_up, trust, \
                    correlation_id, retracted, supersedes \
             FROM agent_session_events \
             WHERE org_id = ? AND session_id = ? AND id > ? \
             ORDER BY id ASC LIMIT ?",
        )
        .bind(org_id)
        .bind(session_id)
        .bind(cursor)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;
        let events = rows.iter().map(row_to_event).collect::<Result<Vec<_>, _>>()?;

        if let Some(last) = events.last() {
            sqlx::query(
                "UPDATE agent_session_reader_cursors SET last_id = ?, updated_at = ? \
                 WHERE org_id = ? AND session_id = ? AND reader = ?",
            )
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
    /// the session's own `ah agent monitor` has written out
    /// ([`crate::agent_session_presence::MONITOR_DELIVERED_READER`]).
    pub async fn peek_for_reader_above(
        &self,
        org_id: &str,
        session_id: &str,
        reader: &str,
        floors: &[&str],
        max_events: usize,
    ) -> Result<ReaderPeek, QueueError> {
        // One snapshot for the cursors, the count and the rows, so they agree
        // with each other.
        let mut tx = self.pool.begin().await?;
        let position = |name: &str| {
            sqlx::query_scalar::<_, i64>(
                "SELECT last_id FROM agent_session_reader_cursors \
                 WHERE org_id = ? AND session_id = ? AND reader = ?",
            )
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

        let pending: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM agent_session_events \
             WHERE org_id = ? AND session_id = ? AND id > ?",
        )
        .bind(org_id)
        .bind(session_id)
        .bind(cursor)
        .fetch_one(&mut *tx)
        .await?;

        let limit = i64::try_from(max_events).unwrap_or(i64::MAX);
        let rows = sqlx::query(
            "SELECT id, ts, kind, severity, source, summary, follow_up, trust, \
                    correlation_id, retracted, supersedes \
             FROM agent_session_events \
             WHERE org_id = ? AND session_id = ? AND id > ? \
             ORDER BY id ASC LIMIT ?",
        )
        .bind(org_id)
        .bind(session_id)
        .bind(cursor)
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
    }

    /// `reader`'s position: the last event id it has been handed
    /// ([`NO_EVENT_SEEN`] when it never has).
    pub async fn reader_position(
        &self,
        org_id: &str,
        session_id: &str,
        reader: &str,
    ) -> Result<EventId, QueueError> {
        let last: Option<i64> = sqlx::query_scalar(
            "SELECT last_id FROM agent_session_reader_cursors \
             WHERE org_id = ? AND session_id = ? AND reader = ?",
        )
        .bind(org_id)
        .bind(session_id)
        .bind(reader)
        .fetch_optional(&self.pool)
        .await?;
        Ok(last.map_or(NO_EVENT_SEEN, |last| {
            u64::try_from(last).unwrap_or(NO_EVENT_SEEN)
        }))
    }

    /// [`Self::advance_reader_cursor`] for a batch [`Self::peek_for_reader_above`]
    /// showed, refused whenever the session's own `ah agent monitor` may be
    /// delivering the same events into the same agent.
    ///
    /// Every check runs in **one write transaction**, after the writer lock is
    /// taken, so it sees every write committed before it and none after:
    ///
    /// - the monitor is attached at `now` (a presence heartbeat younger than
    ///   [`crate::agent_session_presence::MONITOR_PRESENCE_TTL`]):
    ///   [`ClaimOutcome::MonitorAttached`];
    /// - the claim follows the session's monitor bootstrap
    ///   ([`BatchClaim::after_monitor_bootstrap`]) and no monitor of the
    ///   session has ever recorded a delivery
    ///   ([`crate::agent_session_presence::MONITOR_DELIVERED_READER`]): a
    ///   monitor was started that may be streaming without being able to
    ///   record it (a sandbox that denies it the database write), so nothing
    ///   proves it is gone — [`ClaimOutcome::MonitorAttached`];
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
    pub async fn claim_unless_monitor_attached(
        &self,
        org_id: &str,
        session_id: &str,
        reader: &str,
        claim: BatchClaim,
        now: DateTime<Utc>,
    ) -> Result<ClaimOutcome, QueueError> {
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
        let mut tx = self.pool.begin().await?;
        // Writer lock first (see `drain_for_reader`).
        sqlx::query(
            "INSERT INTO agent_session_reader_cursors \
             (org_id, session_id, reader, last_id, updated_at) VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, session_id, reader) DO UPDATE SET last_id = last_id",
        )
        .bind(org_id)
        .bind(session_id)
        .bind(reader)
        .bind(NO_EVENT_SEEN as i64)
        .bind(&stamp)
        .execute(&mut *tx)
        .await?;
        let row = |name: &'static str| {
            sqlx::query_as::<_, (i64, String)>(
                "SELECT last_id, updated_at FROM agent_session_reader_cursors \
                 WHERE org_id = ? AND session_id = ? AND reader = ?",
            )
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
        let bootstrapped_unseen = claim.after_monitor_bootstrap && delivered.is_none();
        if attached || bootstrapped_unseen {
            tx.commit().await?;
            return Ok(ClaimOutcome::MonitorAttached);
        }
        if delivered.is_some_and(|(last, _)| last > start) {
            tx.commit().await?;
            return Ok(ClaimOutcome::Lost);
        }
        let moved = sqlx::query(
            "UPDATE agent_session_reader_cursors SET last_id = ?, updated_at = ? \
             WHERE org_id = ? AND session_id = ? AND reader = ? AND last_id = ?",
        )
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
        let expected = i64::try_from(expected).unwrap_or(i64::MAX);
        let to = i64::try_from(to).unwrap_or(i64::MAX);
        let now = Utc::now().to_rfc3339();
        let mut tx = self.pool.begin().await?;
        // Writer lock first (module docs on `drain_for_reader`): the row is
        // created at the "never drained" position when it is missing, a no-op
        // otherwise.
        sqlx::query(
            "INSERT INTO agent_session_reader_cursors \
             (org_id, session_id, reader, last_id, updated_at) VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, session_id, reader) DO UPDATE SET last_id = last_id",
        )
        .bind(org_id)
        .bind(session_id)
        .bind(reader)
        .bind(NO_EVENT_SEEN as i64)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        let moved = sqlx::query(
            "UPDATE agent_session_reader_cursors SET last_id = ?, updated_at = ? \
             WHERE org_id = ? AND session_id = ? AND reader = ? AND last_id = ?",
        )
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
    }
}

/// The claim of a batch [`AgentEventQueue::peek_for_reader_above`] showed, for
/// [`AgentEventQueue::claim_unless_monitor_attached`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchClaim {
    /// The reader's own position the batch was read from
    /// ([`ReaderPeek::cursor`]): the compare of the compare-and-set.
    pub expected: EventId,
    /// Where the batch starts ([`ReaderPeek::start`]): the claim is refused
    /// once a monitor of the session has delivered past it.
    pub start: EventId,
    /// The last event of the batch the claim takes.
    pub to: EventId,
    /// The session's monitor bootstrap has started a monitor, so the claim is
    /// refused until a monitor of the session has recorded a delivery (one
    /// that cannot record it may still be streaming).
    pub after_monitor_bootstrap: bool,
}

impl BatchClaim {
    /// The claim of `peek`'s batch through event `to`.
    #[must_use]
    pub fn of(peek: &ReaderPeek, to: EventId) -> Self {
        Self {
            expected: peek.cursor,
            start: peek.start,
            to,
            after_monitor_bootstrap: false,
        }
    }
}

/// What [`AgentEventQueue::claim_unless_monitor_attached`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
/// reader, not yet claimed.
#[derive(Debug, Clone, PartialEq, Eq)]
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drained {
    /// The events, oldest first. The reader's position now stands at the
    /// last one's id.
    pub events: Vec<NotificationEvent>,
    /// How many further events were already waiting beyond this batch's
    /// bound; the next drain hands them over.
    pub remaining: usize,
}

fn row_to_event(row: &sqlx::sqlite::SqliteRow) -> Result<NotificationEvent, QueueError> {
    let id: i64 = row.get("id");
    let ts: String = row.get("ts");
    let kind: String = row.get("kind");
    let severity: String = row.get("severity");
    let trust: String = row.get("trust");
    let retracted: i64 = row.get("retracted");
    Ok(NotificationEvent {
        id: id as EventId,
        ts: parse_ts(&ts)?,
        kind: EventKind::new(kind)?,
        severity: EventSeverity::from_str_db(&severity).ok_or(QueueError::UnknownEnum {
            column: "severity",
            value: severity,
        })?,
        source: row.get("source"),
        summary: row.get("summary"),
        follow_up: row.get("follow_up"),
        trust: Trust::from_str_db(&trust).ok_or(QueueError::UnknownEnum {
            column: "trust",
            value: trust,
        })?,
        correlation_id: row.get("correlation_id"),
        retracted: retracted != 0,
        supersedes: row.get::<Option<i64>, _>("supersedes").map(|id| id as EventId),
    })
}

fn parse_ts(raw: &str) -> Result<DateTime<Utc>, QueueError> {
    DateTime::parse_from_rfc3339(raw).map(|ts| ts.with_timezone(&Utc)).map_err(|_| {
        QueueError::UnknownEnum {
            column: "ts",
            value: raw.to_string(),
        }
    })
}
