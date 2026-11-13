// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The durable record of write-gated connector proposals and of the effects
//! their approvals perform (`specs/Department-SaaS-Connectors.md` § Approval
//! Proposals, "The proposal store is what runs"; migration
//! `20261112000200_connector_proposals`).
//!
//! The REST server owns what a proposal means (the `ah.connector-proposal.v1`
//! document, the decision and claim state machine in
//! `ah_extensions::proposal`); this store owns the guarantees only the
//! database can give, on SQLite and on PostgreSQL alike:
//!
//! - **One row per proposal.** [`ConnectorProposalStore::insert`] refuses an id
//!   that exists.
//! - **No lost update.** [`ConnectorProposalStore::compare_and_swap`] writes
//!   only when the row still has the revision the writer read, so of two
//!   concurrent decisions of one proposal exactly one is written and the other
//!   re-reads the winner's. A write that takes an execution claim inserts the
//!   claim's effect-log row in the same transaction.
//! - **Only the live claim records an outcome.**
//!   [`ConnectorProposalStore::record_outcome`] is conditioned on the revision
//!   read **and** on the claim token still being the row's (`execution_state =
//!   'executing' AND claim_token = ?`), so an executor whose claim was taken
//!   over can never overwrite what the newer claim records.
//!   [`ConnectorProposalStore::record_superseded`] keeps such a late outcome in
//!   its own effect-log row and changes nothing else.
//!
//! Every statement is scoped to one organization's rows (`org_id = ?`).
//! Proposals are a single-operator feature, so no hosted serving path reads or
//! writes these tables (`Hosted-Tenant-Isolation.md`, class U): the store runs
//! on the pool, outside any tenant transaction, like the other single-operator
//! stores, and `ah-migrate` gives the tables the forced tenant floor with no
//! serving authority on hosted PostgreSQL.
//!
//! A transaction here always writes first: a deferred SQLite transaction that
//! reads and then promotes itself to a writer fails with `SQLITE_BUSY_SNAPSHOT`
//! under a concurrent writer, which `busy_timeout` cannot wait out (see
//! `TaskStore::update`).

use sqlx::{AnyPool, Row};

use crate::dialect::{portable, portable_conn};

/// The columns every proposal read selects, in the order
/// [`ConnectorProposalStore::map_row`] reads them.
const PROPOSAL_COLUMNS: &str = "id, org_id, session_id, extension, department, tool, status, \
     execution_state, claim_token, revision, document, created_at, updated_at";

/// The columns every effect-log read selects.
const EFFECT_COLUMNS: &str = "proposal_id, claim_token, org_id, claimed_at, lease_seconds, \
     outcome, result, recorded_at, superseded";

/// One stored proposal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectorProposalRow {
    /// `prop_<ULID>`: the proposal id and its effect's idempotency key.
    pub id: String,
    /// The organization the proposal belongs to.
    pub org_id: String,
    /// The session that made it.
    pub session_id: Option<String>,
    /// The connector Extension.
    pub extension: String,
    /// The connector's department.
    pub department: String,
    /// The write-gated tool.
    pub tool: String,
    /// `pending`, `approved` or `rejected`.
    pub status: String,
    /// `not_started`, `executing`, `executed`, `failed` or `ambiguous`.
    pub execution_state: String,
    /// The live execution claim's token: present exactly while
    /// `execution_state` is `executing`.
    pub claim_token: Option<String>,
    /// Advanced by every write.
    pub revision: i64,
    /// The proposal document (`ah.connector-proposal.v1` JSON).
    pub document: String,
    /// RFC 3339 creation time.
    pub created_at: String,
    /// RFC 3339 time of the last write.
    pub updated_at: String,
}

/// An execution claim a write takes, recorded in the effect log in the same
/// transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEffectClaim {
    /// The claim's random token (also on the proposal row).
    pub claim_token: String,
    /// RFC 3339 time of the claim.
    pub claimed_at: String,
    /// How long the claim is held before another approval may take it over.
    pub lease_seconds: i64,
}

/// How an execution claim ended, for the effect log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectOutcome {
    /// `executed`, `failed` or `ambiguous`.
    pub outcome: String,
    /// The outcome as JSON (the receipt, or why the effect is ambiguous).
    pub result: String,
    /// RFC 3339 time it was recorded.
    pub recorded_at: String,
}

/// One row of the effect log: one execution claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectorProposalEffect {
    /// The proposal.
    pub proposal_id: String,
    /// The claim's token.
    pub claim_token: String,
    /// The proposal's organization.
    pub org_id: String,
    /// RFC 3339 time of the claim.
    pub claimed_at: String,
    /// The claim's lease, in seconds.
    pub lease_seconds: i64,
    /// How it ended; `None` while no outcome was recorded (the claim is live,
    /// or its executor stopped before recording one).
    pub outcome: Option<EffectOutcome>,
    /// The outcome arrived after a later approval had taken the claim over,
    /// so it changed nothing but this row.
    pub superseded: bool,
}

/// Filters of [`ConnectorProposalStore::list`].
#[derive(Debug, Clone, Default)]
pub struct ConnectorProposalFilter {
    /// Only proposals with this `status`.
    pub status: Option<String>,
    /// Only proposals of this department.
    pub department: Option<String>,
}

/// What [`ConnectorProposalStore::record_outcome`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProposalOutcomeWrite {
    /// The outcome is the proposal's, and its effect-log row is complete.
    Recorded,
    /// Nothing was written: the row no longer has the revision read, or its
    /// live claim is not this token. The caller re-reads and decides again.
    Conflict,
}

/// One organization's connector proposals.
pub struct ConnectorProposalStore<'a> {
    pool: &'a AnyPool,
    org_id: &'a str,
}

impl<'a> ConnectorProposalStore<'a> {
    /// The proposals of `org_id` in `pool`.
    pub fn new(pool: &'a AnyPool, org_id: &'a str) -> Self {
        Self { pool, org_id }
    }

    fn map_row(row: &sqlx::any::AnyRow) -> crate::Result<ConnectorProposalRow> {
        Ok(ConnectorProposalRow {
            id: row.try_get("id")?,
            org_id: row.try_get("org_id")?,
            session_id: row.try_get("session_id")?,
            extension: row.try_get("extension")?,
            department: row.try_get("department")?,
            tool: row.try_get("tool")?,
            status: row.try_get("status")?,
            execution_state: row.try_get("execution_state")?,
            claim_token: row.try_get("claim_token")?,
            revision: row.try_get("revision")?,
            document: row.try_get("document")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }

    fn map_effect(row: &sqlx::any::AnyRow) -> crate::Result<ConnectorProposalEffect> {
        let outcome: Option<String> = row.try_get("outcome")?;
        let result: Option<String> = row.try_get("result")?;
        let recorded_at: Option<String> = row.try_get("recorded_at")?;
        Ok(ConnectorProposalEffect {
            proposal_id: row.try_get("proposal_id")?,
            claim_token: row.try_get("claim_token")?,
            org_id: row.try_get("org_id")?,
            claimed_at: row.try_get("claimed_at")?,
            lease_seconds: row.try_get("lease_seconds")?,
            outcome: outcome.map(|outcome| EffectOutcome {
                outcome,
                result: result.unwrap_or_default(),
                recorded_at: recorded_at.unwrap_or_default(),
            }),
            superseded: row.try_get::<i64, _>("superseded")? != 0,
        })
    }

    /// Refuse a row that names another organization: every write is this
    /// store's organization's.
    fn check_org(&self, row: &ConnectorProposalRow) -> crate::Result<()> {
        if row.org_id != self.org_id {
            return Err(crate::Error::generic(format!(
                "connector proposal {} belongs to organization {}, not {}",
                row.id, row.org_id, self.org_id
            )));
        }
        Ok(())
    }

    /// Record a new proposal. Returns `false`, and writes nothing, when a
    /// proposal with its id exists (in any organization).
    pub async fn insert(&self, row: &ConnectorProposalRow) -> crate::Result<bool> {
        self.check_org(row)?;
        let sql = portable(
            self.pool,
            &format!(
                "INSERT INTO connector_proposals ({PROPOSAL_COLUMNS}) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (id) DO NOTHING"
            ),
        )
        .await?;
        let inserted = sqlx::query(&sql)
            .bind(&row.id)
            .bind(&row.org_id)
            .bind(row.session_id.as_deref())
            .bind(&row.extension)
            .bind(&row.department)
            .bind(&row.tool)
            .bind(&row.status)
            .bind(&row.execution_state)
            .bind(row.claim_token.as_deref())
            .bind(row.revision)
            .bind(&row.document)
            .bind(&row.created_at)
            .bind(&row.updated_at)
            .execute(self.pool)
            .await?
            .rows_affected();
        Ok(inserted == 1)
    }

    /// One proposal of this organization.
    pub async fn get(&self, id: &str) -> crate::Result<Option<ConnectorProposalRow>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {PROPOSAL_COLUMNS} FROM connector_proposals WHERE org_id = ? AND id = ?"
            ),
        )
        .await?;
        let row = sqlx::query(&sql).bind(self.org_id).bind(id).fetch_optional(self.pool).await?;
        row.as_ref().map(Self::map_row).transpose()
    }

    /// This organization's proposals, oldest first (ids sort by creation).
    pub async fn list(
        &self,
        filter: &ConnectorProposalFilter,
    ) -> crate::Result<Vec<ConnectorProposalRow>> {
        let mut sql =
            format!("SELECT {PROPOSAL_COLUMNS} FROM connector_proposals WHERE org_id = ?");
        if filter.status.is_some() {
            sql.push_str(" AND status = ?");
        }
        if filter.department.is_some() {
            sql.push_str(" AND department = ?");
        }
        sql.push_str(" ORDER BY id");
        let sql = portable(self.pool, &sql).await?;
        let mut query = sqlx::query(&sql).bind(self.org_id);
        if let Some(status) = filter.status.as_deref() {
            query = query.bind(status);
        }
        if let Some(department) = filter.department.as_deref() {
            query = query.bind(department);
        }
        let rows = query.fetch_all(self.pool).await?;
        rows.iter().map(Self::map_row).collect()
    }

    /// The effect log of one proposal: one row per execution claim, oldest
    /// first.
    pub async fn effects(&self, id: &str) -> crate::Result<Vec<ConnectorProposalEffect>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {EFFECT_COLUMNS} FROM connector_proposal_effects \
                 WHERE org_id = ? AND proposal_id = ? ORDER BY claimed_at, claim_token"
            ),
        )
        .await?;
        let rows = sqlx::query(&sql).bind(self.org_id).bind(id).fetch_all(self.pool).await?;
        rows.iter().map(Self::map_effect).collect()
    }

    /// Replace a stored proposal, but only if it still has
    /// `expected_revision`, and, when the write takes an execution claim,
    /// record the claim in the effect log in the same transaction.
    ///
    /// Returns `false`, and writes nothing, when another writer got there
    /// first; the caller re-reads and decides again from what that writer did.
    /// The new row must advance the revision, so a successful swap is always
    /// visible to the next compare.
    pub async fn compare_and_swap(
        &self,
        row: &ConnectorProposalRow,
        expected_revision: i64,
        claim: Option<&NewEffectClaim>,
    ) -> crate::Result<bool> {
        self.check_org(row)?;
        if row.revision <= expected_revision {
            return Err(crate::Error::generic(format!(
                "connector proposal {} must advance its revision past {expected_revision} (got {})",
                row.id, row.revision
            )));
        }
        if let Some(claim) = claim {
            if row.claim_token.as_deref() != Some(claim.claim_token.as_str()) {
                return Err(crate::Error::generic(format!(
                    "connector proposal {}: the claim logged is not the row's live claim",
                    row.id
                )));
            }
        }
        let mut tx = self.pool.begin().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE connector_proposals \
             SET status = ?, execution_state = ?, claim_token = ?, revision = ?, document = ?, \
                 updated_at = ? \
             WHERE org_id = ? AND id = ? AND revision = ?",
        );
        let updated = sqlx::query(&sql)
            .bind(&row.status)
            .bind(&row.execution_state)
            .bind(row.claim_token.as_deref())
            .bind(row.revision)
            .bind(&row.document)
            .bind(&row.updated_at)
            .bind(self.org_id)
            .bind(&row.id)
            .bind(expected_revision)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        if updated != 1 {
            tx.rollback().await?;
            return Ok(false);
        }
        if let Some(claim) = claim {
            let sql = portable_conn(
                tx.as_mut(),
                "INSERT INTO connector_proposal_effects \
                 (proposal_id, claim_token, org_id, claimed_at, lease_seconds) \
                 VALUES (?, ?, ?, ?, ?)",
            );
            sqlx::query(&sql)
                .bind(&row.id)
                .bind(&claim.claim_token)
                .bind(self.org_id)
                .bind(&claim.claimed_at)
                .bind(claim.lease_seconds)
                .execute(tx.as_mut())
                .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Record how the execution claimed under `claim_token` ended: replace the
    /// proposal (which must still have `expected_revision` **and** still be
    /// claimed under `claim_token`) and complete the claim's effect-log row, in
    /// one transaction.
    ///
    /// [`ProposalOutcomeWrite::Conflict`] writes nothing: the caller re-reads, and
    /// if the claim is no longer the row's, the outcome is stale
    /// ([`Self::record_superseded`]).
    pub async fn record_outcome(
        &self,
        row: &ConnectorProposalRow,
        expected_revision: i64,
        claim_token: &str,
        outcome: &EffectOutcome,
    ) -> crate::Result<ProposalOutcomeWrite> {
        self.check_org(row)?;
        if row.revision <= expected_revision {
            return Err(crate::Error::generic(format!(
                "connector proposal {} must advance its revision past {expected_revision} (got {})",
                row.id, row.revision
            )));
        }
        let mut tx = self.pool.begin().await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE connector_proposals \
             SET status = ?, execution_state = ?, claim_token = ?, revision = ?, document = ?, \
                 updated_at = ? \
             WHERE org_id = ? AND id = ? AND revision = ? \
               AND execution_state = 'executing' AND claim_token = ?",
        );
        let updated = sqlx::query(&sql)
            .bind(&row.status)
            .bind(&row.execution_state)
            .bind(row.claim_token.as_deref())
            .bind(row.revision)
            .bind(&row.document)
            .bind(&row.updated_at)
            .bind(self.org_id)
            .bind(&row.id)
            .bind(expected_revision)
            .bind(claim_token)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        if updated != 1 {
            tx.rollback().await?;
            return Ok(ProposalOutcomeWrite::Conflict);
        }
        Self::complete_effect(
            tx.as_mut(),
            self.org_id,
            &row.id,
            claim_token,
            outcome,
            false,
        )
        .await?;
        tx.commit().await?;
        Ok(ProposalOutcomeWrite::Recorded)
    }

    /// Keep the outcome of an execution whose claim a later approval took
    /// over: its effect-log row is completed with `superseded = 1`, and the
    /// proposal is not touched. Returns whether the claim's row was still
    /// open (an outcome is recorded once).
    pub async fn record_superseded(
        &self,
        id: &str,
        claim_token: &str,
        outcome: &EffectOutcome,
    ) -> crate::Result<bool> {
        let mut conn = self.pool.acquire().await?;
        Self::complete_effect(&mut conn, self.org_id, id, claim_token, outcome, true).await
    }

    async fn complete_effect(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        id: &str,
        claim_token: &str,
        outcome: &EffectOutcome,
        superseded: bool,
    ) -> crate::Result<bool> {
        let sql = portable_conn(
            conn,
            "UPDATE connector_proposal_effects \
             SET outcome = ?, result = ?, recorded_at = ?, superseded = ? \
             WHERE org_id = ? AND proposal_id = ? AND claim_token = ? AND outcome IS NULL",
        );
        let updated = sqlx::query(&sql)
            .bind(&outcome.outcome)
            .bind(&outcome.result)
            .bind(&outcome.recorded_at)
            .bind(i64::from(superseded))
            .bind(org_id)
            .bind(id)
            .bind(claim_token)
            .execute(&mut *conn)
            .await?
            .rows_affected();
        Ok(updated == 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    const ORG: &str = crate::tenant::DEFAULT_TENANT_ID;

    fn pending(id: &str) -> ConnectorProposalRow {
        ConnectorProposalRow {
            id: id.to_string(),
            org_id: ORG.to_string(),
            session_id: Some("s-1".to_string()),
            extension: "stripe-finance".to_string(),
            department: "finance".to_string(),
            tool: "stripe.refunds.create".to_string(),
            status: "pending".to_string(),
            execution_state: "not_started".to_string(),
            claim_token: None,
            revision: 1,
            document: "{}".to_string(),
            created_at: "2026-11-12T00:00:00Z".to_string(),
            updated_at: "2026-11-12T00:00:00Z".to_string(),
        }
    }

    /// A row of another organization is refused before anything is sent, and
    /// a write that does not advance the revision, or logs a claim that is not
    /// the row's, is an error rather than a silent no-op.
    #[tokio::test]
    async fn malformed_writes_are_refused_before_they_reach_the_database() {
        let db = Database::open_in_memory().await.expect("database");
        let store = ConnectorProposalStore::new(db.pool(), ORG);
        let mut foreign = pending("prop_1");
        foreign.org_id = "another-org".to_string();
        assert!(store.insert(&foreign).await.is_err());
        assert!(store.insert(&pending("prop_1")).await.expect("insert"));
        assert!(store.compare_and_swap(&pending("prop_1"), 1, None).await.is_err());
        let mut claimed = pending("prop_1");
        claimed.revision = 2;
        claimed.status = "approved".to_string();
        claimed.execution_state = "executing".to_string();
        claimed.claim_token = Some("token-a".to_string());
        let other_claim = NewEffectClaim {
            claim_token: "token-b".to_string(),
            claimed_at: "2026-11-12T00:00:01Z".to_string(),
            lease_seconds: 120,
        };
        assert!(store.compare_and_swap(&claimed, 1, Some(&other_claim)).await.is_err());
        assert_eq!(
            store.get("prop_1").await.expect("get").expect("row").revision,
            1
        );
    }
}
