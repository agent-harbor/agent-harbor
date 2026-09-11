// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Persisted moderated-driving **proposal queue** (Session-Sharing **M9**,
//! `Session-Sharing.md` §"Moderated Driving (Suggest-and-Approve)").
//!
//! A `session_suggestions` row is a proposal a suggester submitted for approval.
//! It is **not** delivered to the agent while `status = 'pending'`; only an
//! approver's approve / edit-and-approve delivers it, flipping the row to
//! `approved` and recording the approver (and editor). A dismiss flips it to
//! `dismissed` with an optional reason. This reuses the Delegated-Agent
//! draft-approval **pattern** ([`crate::pending_drafts`]) — a pending → decided
//! lifecycle with a status guard on the resolve, an `edited_body`, a reason, and
//! a correlated notification id — but self-contained (no FK to
//! `delegated_agents` / AMPA installs), keyed on the session.
//!
//! # Tenancy
//!
//! List / get / resolve are tenant-scoped and never cross tenants. Submit
//! records the owning tenant explicitly.

use sqlx::{Any, AnyPool, Row, Transaction};

use crate::dialect::portable_conn;
use crate::session_delivery_operations::SessionDeliveryStore;
use crate::{Error, Result};

/// A persisted proposal row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSuggestionRecord {
    /// Unique proposal id.
    pub id: String,
    /// The session the proposal targets.
    pub session_id: String,
    /// The owning tenant.
    pub org_id: String,
    /// The share grant the suggester came through, when via a share token.
    pub grant_id: Option<String>,
    /// The suggester's roster participant id.
    pub suggester_id: String,
    /// The suggester's participant kind wire tag.
    pub suggester_kind: String,
    /// The suggester's display name.
    pub suggester_display: String,
    /// The suggester's trust at submit time (`trusted` | `untrusted`).
    pub suggester_trust: String,
    /// The org-context request category, if named.
    pub category: Option<String>,
    /// The proposed message body.
    pub body: String,
    /// Lifecycle status: `pending` | `approved` | `dismissed` | `expired`.
    /// Delivery progress is represented by the durable operation referenced by
    /// `delivery_operation_id`; it never overloads this decision field.
    pub status: String,
    /// Durable approval-delivery operation, while one exists.
    pub delivery_operation_id: Option<String>,
    /// Current durable delivery state (`pending`, `in_flight`, `uncertain`, etc.).
    pub delivery_operation_state: Option<String>,
    /// Why the proposal was held (advisory / under_granted / …).
    pub hold_reason: Option<String>,
    /// The edited body an edit-and-approve delivered instead of `body`.
    pub edited_body: Option<String>,
    /// Who resolved the proposal.
    pub decided_by: Option<String>,
    /// Decision time, unix epoch seconds.
    pub decided_at: Option<i64>,
    /// Dismiss reason returned to the suggester.
    pub reason: Option<String>,
    /// Correlated notification id.
    pub correlated_notification_id: Option<String>,
    /// Creation time, unix epoch seconds.
    pub created_at: i64,
}

impl SessionSuggestionRecord {
    /// The body that would be delivered on approval: the edited body when set,
    /// else the original proposal.
    pub fn delivered_body(&self) -> &str {
        self.edited_body.as_deref().unwrap_or(&self.body)
    }
}

/// Insert parameters for a new proposal. Server-managed fields (`status`,
/// decision columns) are not in this struct — a fresh row is always `pending`.
#[derive(Debug, Clone)]
pub struct NewSessionSuggestion {
    /// Unique proposal id.
    pub id: String,
    /// Target session.
    pub session_id: String,
    /// Owning tenant.
    pub org_id: String,
    /// The share grant the suggester came through, when via a share token.
    pub grant_id: Option<String>,
    /// The suggester's roster participant id.
    pub suggester_id: String,
    /// The suggester's participant kind wire tag.
    pub suggester_kind: String,
    /// The suggester's display name.
    pub suggester_display: String,
    /// The suggester's trust at submit time.
    pub suggester_trust: String,
    /// The org-context request category, if named.
    pub category: Option<String>,
    /// The proposed message body.
    pub body: String,
    /// Why the proposal was held, when known at submit.
    pub hold_reason: Option<String>,
    /// Correlated notification id.
    pub correlated_notification_id: Option<String>,
    /// Creation time, unix epoch seconds.
    pub created_at: i64,
}

/// Store for `session_suggestions` rows over a borrowed pool.
#[derive(Clone)]
pub struct SessionSuggestionStore<'a> {
    pool: &'a AnyPool,
    database: Option<&'a crate::Database>,
    org_id: Option<String>,
}

const SELECT_COLS: &str = "id, session_id, org_id, grant_id, suggester_id, suggester_kind, \
     suggester_display, suggester_trust, category, body, status, hold_reason, edited_body, \
     decided_by, decided_at, reason, correlated_notification_id, created_at, \
     delivery_operation_id, \
     (SELECT state FROM session_delivery_operations delivery \
       WHERE delivery.operation_id = session_suggestions.delivery_operation_id) \
       AS delivery_operation_state";

impl<'a> SessionSuggestionStore<'a> {
    /// Create a new store over the given pool.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self {
            pool,
            database: None,
            org_id: None,
        }
    }

    /// Construct a request-scoped store which installs the signed
    /// transaction-local organization context required by PostgreSQL FORCE
    /// RLS. Background workers use [`Self::new`] with their validated worker
    /// connection instead.
    pub fn for_database(database: &'a crate::Database, org_id: &str) -> Self {
        Self {
            pool: database.pool(),
            database: Some(database),
            org_id: Some(org_id.to_string()),
        }
    }

    fn require_org_scope(&self, org_id: &str) -> Result<()> {
        if self.org_id.as_deref().is_some_and(|scope| scope != org_id) {
            return Err(Error::generic(
                "session suggestion store organization scope mismatch",
            ));
        }
        Ok(())
    }

    async fn begin_operation(&self) -> Result<Transaction<'a, Any>> {
        match (self.database, self.org_id.as_deref()) {
            (Some(database), Some(org_id)) => database.begin_tenant_tx(org_id).await,
            (None, None) => Ok(self.pool.begin().await?),
            _ => Err(Error::generic(
                "incomplete session suggestion store organization scope",
            )),
        }
    }

    /// Project delivery state only after applying expired lease transitions.
    ///
    /// Recovery cannot depend solely on a delivery worker running: after a
    /// server crash, API polling may be the first interaction with the durable
    /// state.  In that case a pre-send claim is retryable and an in-flight
    /// claim is quarantined as uncertain rather than appearing permanently
    /// stuck in a transient state.
    async fn recover_expired_delivery_leases(&self) -> Result<()> {
        let store = match (self.database, self.org_id.as_deref()) {
            (Some(database), Some(org_id)) => SessionDeliveryStore::for_database(database, org_id),
            (None, None) => SessionDeliveryStore::new(self.pool),
            _ => {
                return Err(Error::generic(
                    "incomplete session suggestion delivery recovery scope",
                ));
            }
        };
        store.recover_stale_claims().await.map(|_| ()).map_err(|error| {
            Error::generic(format!(
                "failed to recover expired suggestion delivery leases: {error}"
            ))
        })
    }

    fn row_to_record(row: &sqlx::any::AnyRow) -> Result<SessionSuggestionRecord> {
        Ok(SessionSuggestionRecord {
            id: row.try_get("id")?,
            session_id: row.try_get("session_id")?,
            org_id: row.try_get("org_id")?,
            grant_id: row.try_get("grant_id")?,
            suggester_id: row.try_get("suggester_id")?,
            suggester_kind: row.try_get("suggester_kind")?,
            suggester_display: row.try_get("suggester_display")?,
            suggester_trust: row.try_get("suggester_trust")?,
            category: row.try_get("category")?,
            body: row.try_get("body")?,
            status: row.try_get("status")?,
            delivery_operation_id: row.try_get("delivery_operation_id")?,
            delivery_operation_state: row.try_get("delivery_operation_state")?,
            hold_reason: row.try_get("hold_reason")?,
            edited_body: row.try_get("edited_body")?,
            decided_by: row.try_get("decided_by")?,
            decided_at: row.try_get("decided_at")?,
            reason: row.try_get("reason")?,
            correlated_notification_id: row.try_get("correlated_notification_id")?,
            created_at: row.try_get("created_at")?,
        })
    }

    /// Submit a new proposal (always persisted as `pending`).
    pub async fn create(&self, s: &NewSessionSuggestion) -> Result<SessionSuggestionRecord> {
        self.require_org_scope(&s.org_id)?;
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "INSERT INTO session_suggestions \
                (id, session_id, org_id, grant_id, suggester_id, suggester_kind, \
                 suggester_display, suggester_trust, category, body, status, hold_reason, \
                 edited_body, decided_by, decided_at, reason, correlated_notification_id, \
                 created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'pending', ?, NULL, NULL, NULL, NULL, ?, ?)",
        );
        sqlx::query(&sql)
            .bind(&s.id)
            .bind(&s.session_id)
            .bind(&s.org_id)
            .bind(&s.grant_id)
            .bind(&s.suggester_id)
            .bind(&s.suggester_kind)
            .bind(&s.suggester_display)
            .bind(&s.suggester_trust)
            .bind(&s.category)
            .bind(&s.body)
            .bind(&s.hold_reason)
            .bind(&s.correlated_notification_id)
            .bind(s.created_at)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        self.get(&s.id, &s.org_id)
            .await?
            .ok_or_else(|| Error::generic("session suggestion missing right after insert"))
    }

    /// Fetch a proposal by id, scoped to a tenant. Returns `None` when the row
    /// does not exist or belongs to a different tenant.
    pub async fn get(&self, id: &str, org_id: &str) -> Result<Option<SessionSuggestionRecord>> {
        self.require_org_scope(org_id)?;
        self.recover_expired_delivery_leases().await?;
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {SELECT_COLS} FROM session_suggestions \
                 WHERE id = ? AND org_id = ? LIMIT 1"
            ),
        );
        let row = sqlx::query(&sql).bind(id).bind(org_id).fetch_optional(tx.as_mut()).await?;
        let record = row.map(|row| Self::row_to_record(&row)).transpose()?;
        tx.commit().await?;
        Ok(record)
    }

    /// List a session's proposals within a tenant, most recent first. When
    /// `status` is `Some`, only rows with that status are returned.
    pub async fn list_for_session(
        &self,
        session_id: &str,
        org_id: &str,
        status: Option<&str>,
    ) -> Result<Vec<SessionSuggestionRecord>> {
        self.require_org_scope(org_id)?;
        self.recover_expired_delivery_leases().await?;
        let mut tx = self.begin_operation().await?;
        let base = match status {
            Some(_) => format!(
                "SELECT {SELECT_COLS} FROM session_suggestions \
                 WHERE session_id = ? AND org_id = ? AND status = ? \
                 ORDER BY created_at ASC, id ASC"
            ),
            None => format!(
                "SELECT {SELECT_COLS} FROM session_suggestions \
                 WHERE session_id = ? AND org_id = ? \
                 ORDER BY created_at ASC, id ASC"
            ),
        };
        let sql = portable_conn(tx.as_mut(), &base);
        let mut q = sqlx::query(&sql).bind(session_id).bind(org_id);
        if let Some(st) = status {
            q = q.bind(st);
        }
        let rows = q.fetch_all(tx.as_mut()).await?;
        let records = rows.iter().map(Self::row_to_record).collect::<Result<Vec<_>>>()?;
        tx.commit().await?;
        Ok(records)
    }

    /// Resolve a **pending** proposal to a terminal decision. `status` must be
    /// one of `approved` | `dismissed` | `expired`. Guarded by a
    /// `status = 'pending'` predicate so a concurrent decision loses the race
    /// (idempotency + no double-delivery). Returns the updated row.
    #[allow(clippy::too_many_arguments)]
    pub async fn resolve(
        &self,
        id: &str,
        org_id: &str,
        status: &str,
        decided_by: &str,
        edited_body: Option<&str>,
        reason: Option<&str>,
        decided_at: i64,
    ) -> Result<SessionSuggestionRecord> {
        self.require_org_scope(org_id)?;
        // Tenant + existence + pending guard.
        let existing = self.get(id, org_id).await?.ok_or_else(|| {
            Error::generic(format!("session suggestion {id} not found in tenant"))
        })?;
        if existing.status != "pending" {
            return Err(Error::generic(format!(
                "session suggestion {id} is not pending; current status = {}",
                existing.status
            )));
        }

        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE session_suggestions \
             SET status = ?, decided_by = ?, edited_body = ?, reason = ?, decided_at = ? \
             WHERE id = ? AND org_id = ? AND status = 'pending' \
               AND delivery_operation_id IS NULL",
        );
        let result = sqlx::query(&sql)
            .bind(status)
            .bind(decided_by)
            .bind(edited_body)
            .bind(reason)
            .bind(decided_at)
            .bind(id)
            .bind(org_id)
            .execute(tx.as_mut())
            .await?;
        if result.rows_affected() == 0 {
            let _ = tx.rollback().await;
            return Err(Error::generic(format!(
                "session suggestion {id} concurrent decision lost the race"
            )));
        }
        tx.commit().await?;
        self.get(id, org_id)
            .await?
            .ok_or_else(|| Error::generic("session suggestion disappeared mid-decision"))
    }

    /// List **pending** proposals held under the `auto_after_delay` approval
    /// policy whose delay has elapsed — the ones a background reaper auto-approves
    /// (Session-Sharing **M9**, item A11). A proposal held under this policy is
    /// recorded at submit with `hold_reason = 'auto_after_delay'`; it becomes due
    /// once `created_at <= cutoff` (the caller passes `cutoff = now - delay`).
    ///
    /// This is a server-internal sweep and is deliberately **cross-tenant** (the
    /// reaper runs above any one tenant); each returned row carries its own
    /// `org_id` / `session_id`, and the approval that follows is re-scoped to
    /// that tenant. Rows are returned oldest-first so the longest-waiting
    /// proposals are approved first.
    pub async fn list_pending_due_auto_after_delay(
        &self,
        cutoff: i64,
    ) -> Result<Vec<SessionSuggestionRecord>> {
        self.recover_expired_delivery_leases().await?;
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {SELECT_COLS} FROM session_suggestions \
                 WHERE status = 'pending' AND hold_reason = 'auto_after_delay' \
                 AND created_at <= ? \
                 ORDER BY created_at ASC, id ASC"
            ),
        );
        let rows = sqlx::query(&sql).bind(cutoff).fetch_all(tx.as_mut()).await?;
        let records = rows.iter().map(Self::row_to_record).collect::<Result<Vec<_>>>()?;
        tx.commit().await?;
        Ok(records)
    }

    /// Count a session's pending proposals (the approver presence-strip badge).
    pub async fn count_pending(&self, session_id: &str, org_id: &str) -> Result<i64> {
        self.require_org_scope(org_id)?;
        let mut tx = self.begin_operation().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "SELECT COUNT(*) AS n FROM session_suggestions \
             WHERE session_id = ? AND org_id = ? AND status = 'pending'",
        );
        let row = sqlx::query(&sql).bind(session_id).bind(org_id).fetch_one(tx.as_mut()).await?;
        let count = row.try_get::<i64, _>("n")?;
        tx.commit().await?;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]
    use super::*;
    use crate::connection::Database;

    fn sample(id: &str, session: &str, tenant: &str) -> NewSessionSuggestion {
        NewSessionSuggestion {
            id: id.to_string(),
            session_id: session.to_string(),
            org_id: tenant.to_string(),
            grant_id: Some("g1".to_string()),
            suggester_id: "carol".to_string(),
            suggester_kind: "collaborator".to_string(),
            suggester_display: "Carol".to_string(),
            suggester_trust: "untrusted".to_string(),
            category: None,
            body: "please add a test".to_string(),
            hold_reason: Some("always_human".to_string()),
            correlated_notification_id: Some("notif-1".to_string()),
            created_at: 1000,
        }
    }

    #[tokio::test]
    async fn create_and_get_round_trip() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = SessionSuggestionStore::new(db.pool());
        let created = store.create(&sample("s1", "S1", "t1")).await.unwrap();
        assert_eq!(created.status, "pending");
        assert_eq!(created.suggester_display, "Carol");
        assert!(created.decided_by.is_none());

        let got = store.get("s1", "t1").await.unwrap().expect("present");
        assert_eq!(got, created);
        // Cross-tenant get returns nothing.
        assert!(store.get("s1", "t2").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn resolve_is_pending_guarded_and_records_decision() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = SessionSuggestionStore::new(db.pool());
        store.create(&sample("s1", "S1", "t1")).await.unwrap();

        let approved = store
            .resolve(
                "s1",
                "t1",
                "approved",
                "alice",
                Some("edited text"),
                None,
                2000,
            )
            .await
            .unwrap();
        assert_eq!(approved.status, "approved");
        assert_eq!(approved.decided_by.as_deref(), Some("alice"));
        assert_eq!(approved.edited_body.as_deref(), Some("edited text"));
        assert_eq!(approved.delivered_body(), "edited text");

        // A second resolve on the now-decided row fails (no double-deliver).
        let err = store
            .resolve("s1", "t1", "dismissed", "bob", None, Some("late"), 3000)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not pending"));
    }

    #[tokio::test]
    async fn list_and_count_filter_by_status() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = SessionSuggestionStore::new(db.pool());
        store.create(&sample("s1", "S1", "t1")).await.unwrap();
        store.create(&sample("s2", "S1", "t1")).await.unwrap();
        store.create(&sample("s3", "S2", "t1")).await.unwrap();

        store
            .resolve("s2", "t1", "dismissed", "alice", None, Some("no"), 2000)
            .await
            .unwrap();

        let pending = store.list_for_session("S1", "t1", Some("pending")).await.unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "s1");
        assert_eq!(store.count_pending("S1", "t1").await.unwrap(), 1);

        let all = store.list_for_session("S1", "t1", None).await.unwrap();
        assert_eq!(all.len(), 2);
    }

    #[tokio::test]
    async fn list_pending_due_auto_after_delay_filters_by_marker_and_cutoff() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = SessionSuggestionStore::new(db.pool());

        // Delayed policy, submitted at t=1000 → due at any cutoff >= 1000.
        let mut delayed = sample("delayed", "S1", "t1");
        delayed.hold_reason = Some("auto_after_delay".to_string());
        delayed.created_at = 1000;
        store.create(&delayed).await.unwrap();

        // Delayed policy but submitted later (t=5000) → NOT due before its delay.
        let mut recent = sample("recent", "S1", "t1");
        recent.hold_reason = Some("auto_after_delay".to_string());
        recent.created_at = 5000;
        store.create(&recent).await.unwrap();

        // Held-for-human (AlwaysHuman) proposal → never selected by the reaper.
        let mut human = sample("human", "S1", "t2");
        human.hold_reason = Some("await_human".to_string());
        human.created_at = 1000;
        store.create(&human).await.unwrap();

        // Cutoff 2000 (= now - delay): only the old delayed row is due.
        let due = store.list_pending_due_auto_after_delay(2000).await.unwrap();
        assert_eq!(
            due.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["delayed"]
        );

        // A larger cutoff pulls in the recent delayed row too — cross-tenant, but
        // never the await_human one.
        let due = store.list_pending_due_auto_after_delay(9000).await.unwrap();
        assert_eq!(
            due.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["delayed", "recent"]
        );

        // Once approved, a due row is no longer selected (idempotency).
        store
            .resolve("delayed", "t1", "approved", "auto", None, None, 3000)
            .await
            .unwrap();
        let due = store.list_pending_due_auto_after_delay(9000).await.unwrap();
        assert_eq!(
            due.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            ["recent"]
        );
    }

    #[tokio::test]
    async fn resolve_respects_tenant_scope() {
        let db = Database::open_in_memory().await.expect("open db");
        let store = SessionSuggestionStore::new(db.pool());
        store.create(&sample("s1", "S1", "t1")).await.unwrap();
        let err = store
            .resolve("s1", "t2", "approved", "evil", None, None, 2000)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not found"));
        // Untouched.
        assert_eq!(
            store.get("s1", "t1").await.unwrap().unwrap().status,
            "pending"
        );
    }
}
