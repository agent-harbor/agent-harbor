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
//! The update moves the entry to the **tail of the id sequence** (it is
//! assigned a fresh id).  This is deliberate and is the one place where
//! the queue's semantics are not a naive append log:
//!
//!   * Keeping the original id would satisfy "one entry", but a reader
//!     that had already consumed that id would never observe the update.
//!     That is exactly the level-triggered failure the `retracted` flag
//!     exists to prevent, reintroduced one layer down.
//!   * Re-keying costs a gap in the id sequence (the old id is now
//!     unused), which no reader can observe: a reader asks for
//!     "everything after K" and receives a contiguous suffix of what the
//!     queue currently holds.
//!
//! ## Tenancy
//!
//! Every method takes the caller's `org_id` and filters on it.  The queue
//! never learns its target from the content it is asked to store — the
//! same failure this campaign found in nine chat-install endpoints, where
//! the target organization was read from the request instead of the
//! authenticated context.  An append against a session that already holds
//! another organization's events is refused loudly rather than
//! interleaved.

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
    /// The session's queue already holds another organization's events.
    #[error(
        "agent session queue {session_id} already holds events for organization {owner}; \
         refusing an append for {requested}"
    )]
    TenantMismatch {
        session_id: String,
        owner: String,
        requested: String,
    },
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

        // Tenancy guard.  A session id is globally unique, so a second
        // organization appending under the same id is either a bug or an
        // attempt to write into another tenant's reader; either way it is
        // refused rather than interleaved.
        let owner: Option<String> = sqlx::query_scalar(
            "SELECT org_id FROM agent_session_events WHERE session_id = ? LIMIT 1",
        )
        .bind(session_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(owner) = owner {
            if owner != org_id {
                return Err(QueueError::TenantMismatch {
                    session_id: session_id.to_string(),
                    owner,
                    requested: org_id.to_string(),
                });
            }
        }

        let mut assigned: Option<i64> = None;
        if let Some(correlation_id) = event.correlation_id.as_deref() {
            // One statement does the existence check and the update, so a
            // concurrent producer cannot slip a second entry for the same
            // correlation in between.  `id` is re-assigned to the tail so
            // a reader past the old id still observes the update; see the
            // module docs.
            assigned = sqlx::query_scalar(
                "UPDATE agent_session_events \
                 SET id = (SELECT COALESCE(MAX(id), 0) + 1 FROM agent_session_events \
                           WHERE session_id = ?), \
                     ts = ?, severity = ?, source = ?, summary = ?, follow_up = ?, \
                     trust = ?, retracted = 0 \
                 WHERE org_id = ? AND session_id = ? AND kind = ? AND correlation_id = ? \
                 RETURNING id",
            )
            .bind(session_id)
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
                      follow_up, trust, correlation_id, retracted) \
                     SELECT ?, ?, COALESCE(MAX(id), 0) + 1, ?, ?, ?, ?, ?, ?, ?, ?, 0 \
                     FROM agent_session_events WHERE session_id = ? \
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
        })
    }

    /// Every event in `session_id`'s queue with an id **strictly greater
    /// than** `after`, in id order.
    ///
    /// Pass [`NO_EVENT_SEEN`] to read from the beginning.  Retracted
    /// entries are included and carry `retracted: true` — a reader that
    /// had not seen the entry needs to be told the condition resolved, not
    /// left to discover it by acting.
    pub async fn read_from(
        &self,
        org_id: &str,
        session_id: &str,
        after: EventId,
    ) -> Result<Vec<NotificationEvent>, QueueError> {
        let after = i64::try_from(after).unwrap_or(i64::MAX);
        let rows = sqlx::query(
            "SELECT id, ts, kind, severity, source, summary, follow_up, trust, \
                    correlation_id, retracted \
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

    /// Mark one entry retracted, keeping its id.
    ///
    /// The id is deliberately **not** re-assigned here, unlike a coalescing
    /// update: the point of a retraction is to reach a reader that has not
    /// yet acted on the entry, and moving it to the tail would show the
    /// retraction to a reader that already skipped past it while telling a
    /// fresh reader nothing new.
    pub async fn retract(
        &self,
        org_id: &str,
        session_id: &str,
        id: EventId,
    ) -> Result<NotificationEvent, QueueError> {
        let db_id = i64::try_from(id).unwrap_or(i64::MAX);
        // An explicit transaction, and `fetch_all` rather than
        // `fetch_optional`: in autocommit mode a `RETURNING` statement that
        // is abandoned after its first row can leave the write uncommitted,
        // which would make a retraction silently not happen — the one
        // failure this method exists to prevent.
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "UPDATE agent_session_events SET retracted = 1 \
             WHERE org_id = ? AND session_id = ? AND id = ? \
             RETURNING id, ts, kind, severity, source, summary, follow_up, trust, \
                       correlation_id, retracted",
        )
        .bind(org_id)
        .bind(session_id)
        .bind(db_id)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .next();
        let event = match row {
            Some(row) => row_to_event(&row)?,
            None => {
                return Err(QueueError::UnknownEvent {
                    session_id: session_id.to_string(),
                    id,
                });
            }
        };
        tx.commit().await?;
        Ok(event)
    }

    /// Retract the entry for `(kind, correlation_id)`, when one exists.
    ///
    /// The counterpart of coalescing: the producer that published a
    /// standing condition under a correlation clears it the same way it
    /// updated it.  Idempotent — retracting a condition that was never
    /// published, or was already retracted, returns `Ok(None)` /
    /// the already-retracted entry.
    pub async fn retract_by_correlation(
        &self,
        org_id: &str,
        session_id: &str,
        kind: &EventKind,
        correlation_id: &str,
    ) -> Result<Option<NotificationEvent>, QueueError> {
        let mut tx = self.pool.begin().await?;
        let row = sqlx::query(
            "UPDATE agent_session_events SET retracted = 1 \
             WHERE org_id = ? AND session_id = ? AND kind = ? AND correlation_id = ? \
             RETURNING id, ts, kind, severity, source, summary, follow_up, trust, \
                       correlation_id, retracted",
        )
        .bind(org_id)
        .bind(session_id)
        .bind(kind.as_str())
        .bind(correlation_id)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .next();
        let event = row.as_ref().map(row_to_event).transpose()?;
        tx.commit().await?;
        Ok(event)
    }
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
