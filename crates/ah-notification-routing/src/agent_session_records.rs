// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resolving a **session id to its own session record**, within the
//! authenticated organization (`specs/Agent-Notification-Channel.md`
//! § Security, and the M2 acceptance criterion carried over from M1's
//! review).
//!
//! ## The rule this module exists to enforce
//!
//! > Delivery is scoped to the session's own tenant. The sink resolves its
//! > target from the session record rather than from anything in the
//! > notification.
//!
//! Two halves, and both are load-bearing:
//!
//!   1. **The lookup is scoped to the authenticated organization.** A
//!      session id is only ever *interpreted* inside the organization the
//!      caller was authenticated as, so a session id belonging to
//!      organization B is not resolvable from organization A — it comes
//!      back indistinguishable from "no such session", because telling A
//!      that the id exists elsewhere is itself a cross-tenant disclosure.
//!   2. **The organization is read off the row, never echoed back.** A
//!      resolver that returned the *requested* organization would make
//!      every downstream tenancy check vacuous: the
//!      [`AgentSessionSink`](crate::sinks::agent_session::AgentSessionSink)
//!      compares `monitor.org_id` against the notification's `org_id`, and
//!      two copies of the same claim always agree.  The
//!      [`AgentEventQueue`](crate::agent_event_queue::AgentEventQueue)'s
//!      `(org_id, session_id, id)` key *contains* the damage of a bad
//!      resolver (the events land in a namespace nobody reads), but the
//!      resolver must refuse rather than rely on that.
//!
//! ## Which table, and why it is read directly
//!
//! The session record is the `sessions` row written by `ah-local-db`'s
//! genesis schema, which lives in the **same SQLite file** as the
//! notification subsystem's own tables — the rest-server opens this crate's
//! store against its main database path (see
//! `crates/ah-rest-server/src/dependencies.rs`), and the queue's rows sit
//! beside the session's.  Reading the two columns this resolver needs with
//! sqlx keeps the dependency edge pointing the way the workspace already
//! runs (`ah-local-db` does not depend on this crate, and this crate does
//! not depend on `ah-local-db`); the higher-layer `ah agent notifications` tests
//! exercise the resolver against a database migrated by the real
//! `ah-local-db` schema, so a column rename cannot pass unnoticed.
//!
//! ## What this module deliberately does *not* claim
//!
//! Resolving a session is **not** evidence that a monitor is draining its
//! queue.  [`ProductionAgentSessionDispatch::attached_monitor`] therefore
//! still answers `None` for every pair: the presence of a monitor is a fact
//! only the session bootstrap can report, and M2 ships no source for it, so
//! the sink continues to fail closed to the human sinks.  This resolver is
//! the tenancy half of that answer, available and pinned by tests, so the
//! milestone that adds a presence source does not also have to get tenancy
//! right at the same time.
//!
//! [`ProductionAgentSessionDispatch::attached_monitor`]: crate::sinks::agent_session_dispatch::ProductionAgentSessionDispatch::attached_monitor

use crate::queue_pool::{QueuePool, queue_dispatch};
use async_trait::async_trait;

/// Whether a session can still produce events.
///
/// This is what tells `ah agent notifications` that end-of-stream means
/// *termination* rather than silence, so a supervising reader can
/// distinguish "finished" from "quiet".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionLifecycle {
    /// The session may still produce events; a reader keeps streaming.
    Live,
    /// The session reached a terminal state; a reader drains and exits.
    Ended,
}

impl SessionLifecycle {
    /// Whether the session has ended.
    #[must_use]
    pub fn has_ended(&self) -> bool {
        matches!(self, Self::Ended)
    }
}

/// The session record, as the notification channel needs to see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAgentSession {
    /// The session id, as stored.
    pub session_id: String,
    /// The organization **from the session record's own row** — never the
    /// organization the caller asked about.
    pub org_id: String,
    /// The raw `status` column, kept so a diagnostic can name it.
    pub status: String,
    /// Whether the session has reached a terminal state.
    pub lifecycle: SessionLifecycle,
}

/// Why a session record could not be read.
///
/// Note what is *not* here: "belongs to another organization".  That case is
/// `Ok(None)`, identical to "no such session", because distinguishing them
/// would disclose the existence of another tenant's session.
#[derive(Debug, thiserror::Error)]
pub enum SessionRecordError {
    /// Bubbled up from sqlx.  A missing `sessions` table lands here, which
    /// is the honest answer for a database that no session has ever been
    /// recorded in.
    #[error("could not read the session record: {0}")]
    Db(#[from] sqlx::Error),
}

/// Resolve a session id to its record, within one organization.
///
/// A trait so a caller can substitute a double, and so the eventual sink
/// wiring does not have to care whether the record came from SQLite or from
/// a remote control plane.
#[async_trait]
pub trait AgentSessionRecords: Send + Sync {
    /// Resolve `session_id` **within `authenticated_org`**.
    ///
    /// `Ok(None)` means: this organization has no such session.  It is
    /// returned both when the id does not exist anywhere and when it
    /// belongs to a different organization; a caller cannot tell the two
    /// apart, which is the point.
    async fn resolve_within_org(
        &self,
        authenticated_org: &str,
        session_id: &str,
    ) -> Result<Option<ResolvedAgentSession>, SessionRecordError>;
}

/// `sessions.status` for "the work ended and this session's resources have not
/// been released".
///
/// The string spelling of [`ah_rest_api_contract::SessionStatus::Finished`],
/// kept here because this crate reads the raw column and must not depend on
/// the REST contract to classify it.
pub const STATUS_FINISHED: &str = "finished";

/// `sessions.status` for "this session's resources have been released".
///
/// The string spelling of [`ah_rest_api_contract::SessionStatus::Reclaimed`].
pub const STATUS_RECLAIMED: &str = "reclaimed";

/// The statuses that mean a session will produce no further events.
///
/// The same set `ah-rest-server`'s spend accounting treats as finished
/// (`crates/ah-rest-server/src/budget.rs::is_terminal`, which now delegates to
/// [`ah_rest_api_contract::SessionStatus::is_terminal`]): a session is over
/// when it completed, failed, was cancelled, was stopped — or when its work
/// ended on the resource axis, as [`STATUS_FINISHED`] or [`STATUS_RECLAIMED`].
/// Everything else — including a status this binary does not recognize — is
/// treated as [`SessionLifecycle::Live`], because a reader that exits on an
/// unknown status reports a termination that did not happen, and "the stream
/// ended" is the one thing this channel must never say falsely.
///
/// ## Why "work ended, resources held" ends the stream
///
/// [`STATUS_FINISHED`] is terminal here even though the session is still
/// holding a workspace, and that is a decision rather than an oversight.
/// Holding a resource produces no session events: the teardown that releases
/// it is the *parent's* work and publishes in the parent's stream. Treating
/// `finished` as [`SessionLifecycle::Live`] would strand `ah agent notifications` on
/// a child that has already exited — which is the defect
/// issue `2026-09-30-a-session-status-cannot-say-the-work-ended-but-the-resources-live`, fixed in `d576f3b4e2`
/// recorded in its other direction, where the child lied about `running`
/// instead.
///
/// Keep this in step with [`ah_rest_api_contract::SessionStatus::is_terminal`].
/// `the_two_terminal_vocabularies_agree` is what fails when they drift.
const TERMINAL_STATUSES: [&str; 7] = [
    "completed",
    "failed",
    "cancelled",
    "stopped",
    STATUS_FINISHED,
    STATUS_RECLAIMED,
    // A lost execution reads as a stop did while it was written `stopped`
    // (`specs/Session-Activity-States.md`, NI-OD5).
    "interrupted",
];

/// Classify a raw `sessions.status` value.
#[must_use]
pub fn lifecycle_of_status(status: &str) -> SessionLifecycle {
    let normalized = status.trim().to_ascii_lowercase();
    if TERMINAL_STATUSES.contains(&normalized.as_str()) {
        SessionLifecycle::Ended
    } else {
        SessionLifecycle::Live
    }
}

/// [`AgentSessionRecords`] over the database the queue lives in: the daemon's
/// SQLite file, or the hub's PostgreSQL in the single-owner PostgreSQL mode,
/// whose `sessions` table is the hub's own ([`QueuePool`]).
#[derive(Clone)]
pub struct DatabaseAgentSessionRecords {
    pool: QueuePool,
}

impl DatabaseAgentSessionRecords {
    /// Read session records from `pool` (a [`sqlx::SqlitePool`] or a
    /// [`QueuePool`]).
    pub fn new(pool: impl Into<QueuePool>) -> Self {
        Self { pool: pool.into() }
    }
}

#[async_trait]
impl AgentSessionRecords for DatabaseAgentSessionRecords {
    async fn resolve_within_org(
        &self,
        authenticated_org: &str,
        session_id: &str,
    ) -> Result<Option<ResolvedAgentSession>, SessionRecordError> {
        // Both predicates are the security control:
        //
        //   * `id = ?`               — which session,
        //   * `org_id = ?`           — inside which organization the id is
        //                              allowed to mean anything at all.
        //
        // `org_id` is then read back *out of the row*, not copied from the
        // bind parameter, so the value that travels onward is the session
        // record's own.  With the predicate present the two are necessarily
        // equal; taking it from the row is what keeps every downstream
        // comparison against it honest if this query ever changes.
        //
        // `CAST(org_id AS TEXT)` mirrors `ah-local-db`'s own session queries,
        // where the column is a native UUID on PostgreSQL and text on
        // SQLite.
        let row: Option<(String, String)> = queue_dispatch!(&self.pool, |p, d| {
            sqlx::query_as(&d.sql(
                "SELECT CAST(org_id AS TEXT) AS org_id, status \
                 FROM sessions \
                 WHERE id = ? AND CAST(org_id AS TEXT) = ?",
            ))
            .bind(session_id)
            .bind(authenticated_org)
            .fetch_optional(p)
            .await?
        });

        Ok(row.map(|(org_id, status)| ResolvedAgentSession {
            session_id: session_id.to_string(),
            org_id,
            lifecycle: lifecycle_of_status(&status),
            status,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::SqlitePool;

    /// The columns of `ah-local-db`'s `sessions` table this resolver reads,
    /// plus the two it is keyed and ordered by.  The real schema is
    /// exercised by the higher-layer `ah agent notifications` tests
    /// (`crates/ah-cli/tests/agent_monitor.rs`), which migrate a database
    /// with `ah-local-db` itself; this fixture keeps the unit tests in this
    /// crate free of that dependency edge.
    async fn sessions_fixture() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite");
        sqlx::query(
            "CREATE TABLE sessions ( \
                 id TEXT NOT NULL, \
                 status TEXT NOT NULL, \
                 started_at TEXT NOT NULL, \
                 ended_at TEXT, \
                 org_id TEXT NOT NULL, \
                 PRIMARY KEY (org_id, id) \
             )",
        )
        .execute(&pool)
        .await
        .expect("create sessions");
        pool
    }

    async fn record(pool: &SqlitePool, org_id: &str, session_id: &str, status: &str) {
        sqlx::query("INSERT INTO sessions (id, status, started_at, org_id) VALUES (?, ?, ?, ?)")
            .bind(session_id)
            .bind(status)
            .bind("2026-09-27T00:00:00Z")
            .bind(org_id)
            .execute(pool)
            .await
            .expect("insert session");
    }

    /// The tenancy core: a session id belonging to organization B is not
    /// resolvable from organization A, and the organization that travels
    /// onward is the session record's own.
    #[tokio::test]
    async fn a_session_id_is_only_resolvable_within_its_own_organization() {
        let pool = sessions_fixture().await;
        // The *same* session id in two organizations — the case a shared id
        // space would have confused.
        record(&pool, "org-a", "ses_shared", "running").await;
        record(&pool, "org-b", "ses_shared", "running").await;
        // And one that exists only in B.
        record(&pool, "org-b", "ses_b_only", "running").await;
        let records = DatabaseAgentSessionRecords::new(pool);

        let from_a = records
            .resolve_within_org("org-a", "ses_shared")
            .await
            .expect("resolve")
            .expect("org-a's own session resolves");
        assert_eq!(from_a.org_id, "org-a");
        let from_b = records
            .resolve_within_org("org-b", "ses_shared")
            .await
            .expect("resolve")
            .expect("org-b's own session resolves");
        assert_eq!(from_b.org_id, "org-b");

        assert_eq!(
            records.resolve_within_org("org-a", "ses_b_only").await.expect("resolve"),
            None,
            "a session id belonging to organization B must not be resolvable from \
             organization A",
        );
        assert_eq!(
            records.resolve_within_org("org-c", "ses_shared").await.expect("resolve"),
            None,
            "a third organization resolves neither",
        );
    }

    /// The notification layer's terminal set admits both resource-axis
    /// states, and agrees with the REST contract's predicate on every status
    /// there is.
    ///
    /// ## The failure this exists to catch
    ///
    /// There are two terminal vocabularies in the workspace and they are
    /// reached by different code: [`TERMINAL_STATUSES`] here classifies the
    /// raw `sessions.status` column for the notification channel, and
    /// [`ah_rest_api_contract::SessionStatus::is_terminal`] classifies the
    /// parsed enum for every REST-side waiter. Adding a status to one and not
    /// the other does not fail to compile and does not fail any test that
    /// looks at one side.
    ///
    /// What it does is strand a reader. If `finished` were terminal for the
    /// contract and `Live` here, `ah agent notifications` would poll a child that
    /// exited twenty minutes ago until the process was killed; if it were
    /// terminal here and non-terminal for the contract, a fan-out parent's
    /// completion derivation would never count the child, and the run would
    /// never reach its own terminal state — the parent half of the same
    /// defect.
    ///
    /// Asserted as a partition of `SessionStatus::all()` rather than as two
    /// spot checks, so a fourteenth variant cannot be added on one side only.
    ///
    /// @tag session-lifecycle
    /// @tag session-supervision
    /// @spec specs/Agent-Session-Supervision.md
    #[test]
    fn test_the_notification_terminal_set_accepts_both_states() {
        use ah_rest_api_contract::SessionStatus;

        // The two states this milestone adds, named explicitly so the failure
        // message says which one is missing rather than printing a diff of
        // thirteen.
        for status in [STATUS_FINISHED, STATUS_RECLAIMED] {
            assert_eq!(
                lifecycle_of_status(status),
                SessionLifecycle::Ended,
                "{status} must end the stream; a reader that stays open on it \
                 waits forever on a session that will never change again",
            );
        }

        // And the whole taxonomy, both ways. `Display` is the spelling that
        // reaches the column, so it is the right side of the join.
        for status in SessionStatus::all() {
            let column = status.to_string();
            let ended = lifecycle_of_status(&column) == SessionLifecycle::Ended;
            assert_eq!(
                ended,
                status.is_terminal(),
                "the notification channel says ended={ended} for {column:?} and \
                 the REST contract says is_terminal={}; the two terminal \
                 vocabularies have drifted, which strands either a monitor or a \
                 fan-out parent depending on which way",
                status.is_terminal(),
            );
        }

        // The unknown stays Live. Stated here as well as below because it is
        // what makes a missing entry a HANG rather than a loud error, and
        // therefore why this test has to exist at all.
        assert_eq!(
            lifecycle_of_status("a-status-from-a-newer-binary"),
            SessionLifecycle::Live,
        );
    }

    /// Terminal statuses end the stream; everything else, including a
    /// status this binary does not know, keeps it open.
    #[tokio::test]
    async fn lifecycle_reports_terminal_statuses_and_nothing_else() {
        for status in [
            "completed",
            "failed",
            "cancelled",
            "stopped",
            "interrupted",
            "CANCELLED",
            STATUS_FINISHED,
            STATUS_RECLAIMED,
            " Finished ",
        ] {
            assert_eq!(
                lifecycle_of_status(status),
                SessionLifecycle::Ended,
                "{status} is terminal"
            );
        }
        for status in [
            "queued",
            "provisioning",
            "running",
            "pausing",
            "paused",
            "resuming",
            "stopping",
            "a-status-from-a-newer-binary",
        ] {
            assert_eq!(
                lifecycle_of_status(status),
                SessionLifecycle::Live,
                "{status} must not be read as termination",
            );
        }

        let pool = sessions_fixture().await;
        record(&pool, "org-a", "ses_done", "completed").await;
        let records = DatabaseAgentSessionRecords::new(pool);
        let resolved = records
            .resolve_within_org("org-a", "ses_done")
            .await
            .expect("resolve")
            .expect("session resolves");
        assert_eq!(resolved.lifecycle, SessionLifecycle::Ended);
        assert_eq!(resolved.status, "completed");
    }

    /// A database with no `sessions` table is an error, not a silent "no
    /// such session" — a reader pointed at the wrong file must say so
    /// rather than look like a session that never existed.
    #[tokio::test]
    async fn a_missing_sessions_table_is_an_error() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("in-memory sqlite");
        let records = DatabaseAgentSessionRecords::new(pool);
        assert!(records.resolve_within_org("org-a", "ses_1").await.is_err());
    }
}
