// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The claim authority's stored **reserve-to-consume claims of pool members**
//! (`specs/Credentials-Management.md` VAR-AREQ3 and `MAS-INV24`, gap G1;
//! `specs/Vault-Account-Credentials.md` decision Q122; milestone M27.3).
//! Migration `20261119000100_credential_pool_claims`.
//!
//! A claim assigns one member of an account's pool (one of its non-reusable
//! credentials, named by its credential id, never by a token) to one
//! computer. `MAS-INV24`: **one owner, one open claim, one id**. The rules
//! live in the schema, so every claimant, in any process and on either
//! backend, is held to them by the database rather than by a check it made
//! first:
//!
//! - a partial unique index admits at most one `open` or `unknown` claim per
//!   account, so of any number of concurrent claimants exactly one reserves
//!   and every other is told [`ReserveOutcome::ClaimAlreadyOpen`] (or
//!   [`ReserveOutcome::OutcomeUnknown`] while an unknown outcome blocks the
//!   account): the double-claim race of gap G1 has one winner;
//! - a second partial unique index admits at most one live (`open`,
//!   `unknown`, `assigned`) claim per member, so a member names one computer
//!   at a time (Q122).
//!
//! [`CredentialPoolClaimStore::reserve`] is one autocommit `INSERT … ON
//! CONFLICT DO NOTHING` per candidate member: when it returns
//! [`ReserveOutcome::Reserved`] the row, with its `redeem_request_id`, is
//! committed, so the request the claim then sends can always be found again
//! by a reconcile, also after the claimant crashed. The protocol around it
//! (send, retry with the same id, record the assignment, present, reconcile)
//! is `ah_credentials::pool_claim`.
//!
//! Times are database time ([`crate::db_time`]), never a host clock.

use sqlx::AnyPool;
use sqlx::Row;

use crate::Result;
use crate::db_time::db_now_conn;
use crate::dialect::portable_conn;

/// The state of a stored claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PoolClaimState {
    /// Reserved; its request is not answered yet.
    Open,
    /// Its request's outcome is unknown; it blocks a new claim of the account
    /// until reconciled or cleared (`MAS-INV24`).
    Unknown,
    /// The member is assigned to the claim's computer.
    Assigned,
    /// Closed; [`PoolClaim::release_reason`] says why.
    Released,
}

impl PoolClaimState {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Unknown => "unknown",
            Self::Assigned => "assigned",
            Self::Released => "released",
        }
    }

    fn parse(text: &str) -> Result<Self> {
        Ok(match text {
            "open" => Self::Open,
            "unknown" => Self::Unknown,
            "assigned" => Self::Assigned,
            "released" => Self::Released,
            other => {
                return Err(crate::Error::Generic(format!(
                    "credential_pool_claims: unknown state {other:?}"
                )));
            }
        })
    }
}

/// Why a claim was released (the stored `release_reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PoolClaimRelease {
    /// The request that used the member ended.
    RequestEnded,
    /// The claim's request was answered with a refusal.
    Rejected,
    /// A reconcile found the request was never delivered.
    ReconciledNotSent,
    /// The operator cleared a claim whose outcome was unknown.
    Cleared,
}

impl PoolClaimRelease {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RequestEnded => "request_ended",
            Self::Rejected => "rejected",
            Self::ReconciledNotSent => "reconciled_not_sent",
            Self::Cleared => "cleared",
        }
    }
}

/// One stored claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolClaim {
    pub org_id: String,
    /// The claim's one id, sent on every retry of its request.
    pub redeem_request_id: String,
    /// `<agent>:<name>`.
    pub account_id: String,
    /// The member's credential id.
    pub member_id: String,
    /// The device the member is (to be) assigned to.
    pub computer: String,
    /// The claim authority that made the claim.
    pub claim_owner: String,
    pub state: PoolClaimState,
    /// How many times its request was sent.
    pub send_attempts: i64,
    /// Set when released (the [`PoolClaimRelease`] spelling).
    pub release_reason: Option<String>,
    /// Database time, ISO-8601 UTC with milliseconds.
    pub created_at: String,
    pub updated_at: String,
}

/// A claim to reserve.
#[derive(Debug, Clone, Copy)]
pub struct NewPoolClaim<'a> {
    pub org_id: &'a str,
    /// A fresh id; the caller generates it once per logical claim.
    pub redeem_request_id: &'a str,
    pub account_id: &'a str,
    /// The usable members the claim may take, in the caller's order (members
    /// are interchangeable, Q125, so the order is the caller's wear policy,
    /// never a configured preference). The first not live in another claim
    /// is taken.
    pub candidates: &'a [&'a str],
    pub computer: &'a str,
    pub claim_owner: &'a str,
}

/// The result of [`CredentialPoolClaimStore::reserve`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReserveOutcome {
    /// The claim is stored, and committed, with this member.
    Reserved { member_id: String },
    /// Another claim of the account is open (`MAS-INV24`).
    ClaimAlreadyOpen { redeem_request_id: String },
    /// A claim of the account has an unknown outcome; no new id until it is
    /// reconciled or cleared (`MAS-INV24`).
    OutcomeUnknown { redeem_request_id: String },
    /// Every candidate is live in another claim (assigned to another
    /// computer); the ids, in candidate order.
    NoFreeMember { assigned: Vec<String> },
}

const COLUMNS: &str = "org_id, redeem_request_id, account_id, member_id, computer, claim_owner, \
                       state, send_attempts, release_reason, created_at, updated_at";

/// The stored claims.
pub struct CredentialPoolClaimStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> CredentialPoolClaimStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Reserve a claim of one of `claim.candidates`: one autocommit insert
    /// per candidate, in order, each refused by the database when the account
    /// has an open or unknown claim or the member is live in another claim.
    /// On [`ReserveOutcome::Reserved`] the row is committed with state `open`.
    pub async fn reserve(&self, claim: &NewPoolClaim<'_>) -> Result<ReserveOutcome> {
        let mut conn = self.pool.acquire().await?;
        let insert = portable_conn(
            &mut conn,
            &format!(
                "INSERT INTO credential_pool_claims ({COLUMNS}) \
                 VALUES (?, ?, ?, ?, ?, ?, 'open', 0, NULL, ?, ?) ON CONFLICT DO NOTHING"
            ),
        );
        let mut assigned = Vec::new();
        for member in claim.candidates {
            let now = db_now_conn(&mut conn).await?;
            let done = sqlx::query(&insert)
                .bind(claim.org_id)
                .bind(claim.redeem_request_id)
                .bind(claim.account_id)
                .bind(*member)
                .bind(claim.computer)
                .bind(claim.claim_owner)
                .bind(now.as_str())
                .bind(now.as_str())
                .execute(&mut *conn)
                .await?;
            if done.rows_affected() == 1 {
                return Ok(ReserveOutcome::Reserved {
                    member_id: (*member).to_string(),
                });
            }
            // Refused: an open claim of the account decides for every
            // candidate; otherwise this member is live in another claim.
            if let Some(blocking) =
                Self::blocking_claim(&mut conn, claim.org_id, claim.account_id).await?
            {
                return Ok(blocking);
            }
            assigned.push((*member).to_string());
        }
        // The last refusal may have been an open claim that closed since;
        // look once more so a caller is told what blocks it.
        if let Some(blocking) =
            Self::blocking_claim(&mut conn, claim.org_id, claim.account_id).await?
        {
            return Ok(blocking);
        }
        Ok(ReserveOutcome::NoFreeMember { assigned })
    }

    /// The account's open or unknown claim, as a refusal.
    async fn blocking_claim(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        account_id: &str,
    ) -> Result<Option<ReserveOutcome>> {
        let sql = portable_conn(
            conn,
            "SELECT redeem_request_id, state FROM credential_pool_claims \
             WHERE org_id = ? AND account_id = ? AND state IN ('open', 'unknown')",
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(account_id)
            .fetch_optional(&mut *conn)
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let redeem_request_id: String = row.try_get("redeem_request_id")?;
        let state: String = row.try_get("state")?;
        Ok(Some(if state == "unknown" {
            ReserveOutcome::OutcomeUnknown { redeem_request_id }
        } else {
            ReserveOutcome::ClaimAlreadyOpen { redeem_request_id }
        }))
    }

    /// Count one send of the claim's request; `false` when the claim is no
    /// longer `open` or `unknown` (nothing may be sent for it).
    pub async fn record_send_attempt(&self, org_id: &str, redeem_request_id: &str) -> Result<bool> {
        self.transition(
            org_id,
            redeem_request_id,
            &["open", "unknown"],
            "send_attempts = send_attempts + 1",
            None,
        )
        .await
    }

    /// The claim's request was accepted: record the assignment. `false` when
    /// the claim is not `open` or `unknown` (already assigned or released).
    pub async fn record_assignment(&self, org_id: &str, redeem_request_id: &str) -> Result<bool> {
        self.transition(
            org_id,
            redeem_request_id,
            &["open", "unknown"],
            "state = 'assigned'",
            None,
        )
        .await
    }

    /// Every attempt of the claim's request ended without an answer: mark
    /// its outcome unknown, which blocks the account (`MAS-INV24`).
    pub async fn mark_unknown(&self, org_id: &str, redeem_request_id: &str) -> Result<bool> {
        self.transition(
            org_id,
            redeem_request_id,
            &["open"],
            "state = 'unknown'",
            None,
        )
        .await
    }

    /// Release the claim for `reason`. A request that ended releases an
    /// assigned claim; every other reason releases an unanswered one (`open`
    /// or `unknown`). `false` when the claim is not in such a state.
    pub async fn release(
        &self,
        org_id: &str,
        redeem_request_id: &str,
        reason: PoolClaimRelease,
    ) -> Result<bool> {
        let from: &[&str] = match reason {
            PoolClaimRelease::RequestEnded => &["assigned"],
            PoolClaimRelease::Rejected | PoolClaimRelease::ReconciledNotSent => {
                &["open", "unknown"]
            }
            PoolClaimRelease::Cleared => &["unknown"],
        };
        self.transition(
            org_id,
            redeem_request_id,
            from,
            "state = 'released', release_reason = ?",
            Some(reason.as_str()),
        )
        .await
    }

    /// One guarded update: applies `set` only when the claim is in one of
    /// `from`, stamping `updated_at` with database time.
    async fn transition(
        &self,
        org_id: &str,
        redeem_request_id: &str,
        from: &[&str],
        set: &str,
        value: Option<&str>,
    ) -> Result<bool> {
        let mut conn = self.pool.acquire().await?;
        let now = db_now_conn(&mut conn).await?;
        let states = from.iter().map(|state| format!("'{state}'")).collect::<Vec<_>>().join(", ");
        let sql = portable_conn(
            &mut conn,
            &format!(
                "UPDATE credential_pool_claims SET {set}, updated_at = ? \
                 WHERE org_id = ? AND redeem_request_id = ? AND state IN ({states})"
            ),
        );
        let mut query = sqlx::query(&sql);
        if let Some(value) = value {
            query = query.bind(value);
        }
        let done = query
            .bind(now.as_str())
            .bind(org_id)
            .bind(redeem_request_id)
            .execute(&mut *conn)
            .await?;
        Ok(done.rows_affected() == 1)
    }

    /// The claim `redeem_request_id`, if stored.
    pub async fn get(&self, org_id: &str, redeem_request_id: &str) -> Result<Option<PoolClaim>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            &format!(
                "SELECT {COLUMNS} FROM credential_pool_claims \
                 WHERE org_id = ? AND redeem_request_id = ?"
            ),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(redeem_request_id)
            .fetch_optional(&mut *conn)
            .await?;
        row.as_ref().map(claim_of).transpose()
    }

    /// Every claim of `account_id`, oldest first.
    pub async fn claims_of_account(
        &self,
        org_id: &str,
        account_id: &str,
    ) -> Result<Vec<PoolClaim>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            &format!(
                "SELECT {COLUMNS} FROM credential_pool_claims \
                 WHERE org_id = ? AND account_id = ? ORDER BY created_at, redeem_request_id"
            ),
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(account_id).fetch_all(&mut *conn).await?;
        rows.iter().map(claim_of).collect()
    }

    /// Every claim of `org_id` that is `open` or `unknown` and was last
    /// written at least `idle_secs` ago in database time: what a reconcile
    /// settles. A claim written more recently may still have a live claimant
    /// sending its request, so it is left alone. Oldest first.
    pub async fn unsettled(&self, org_id: &str, idle_secs: i64) -> Result<Vec<PoolClaim>> {
        let mut conn = self.pool.acquire().await?;
        let cutoff = crate::db_time::db_now_plus_conn(&mut conn, -idle_secs.max(0)).await?;
        let sql = portable_conn(
            &mut conn,
            &format!(
                "SELECT {COLUMNS} FROM credential_pool_claims \
                 WHERE org_id = ? AND state IN ('open', 'unknown') AND updated_at <= ? \
                 ORDER BY created_at, redeem_request_id"
            ),
        );
        let rows = sqlx::query(&sql)
            .bind(org_id)
            .bind(cutoff.as_str())
            .fetch_all(&mut *conn)
            .await?;
        rows.iter().map(claim_of).collect()
    }
}

fn claim_of(row: &sqlx::any::AnyRow) -> Result<PoolClaim> {
    let state: String = row.try_get("state")?;
    Ok(PoolClaim {
        org_id: row.try_get("org_id")?,
        redeem_request_id: row.try_get("redeem_request_id")?,
        account_id: row.try_get("account_id")?,
        member_id: row.try_get("member_id")?,
        computer: row.try_get("computer")?,
        claim_owner: row.try_get("claim_owner")?,
        state: PoolClaimState::parse(&state)?,
        send_attempts: row.try_get("send_attempts")?,
        release_reason: row.try_get("release_reason")?,
        created_at: row.try_get("created_at")?,
        updated_at: row.try_get("updated_at")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ORG: &str = crate::DEFAULT_TENANT_ID;

    fn new<'a>(id: &'a str, candidates: &'a [&'a str], computer: &'a str) -> NewPoolClaim<'a> {
        NewPoolClaim {
            org_id: ORG,
            redeem_request_id: id,
            account_id: "codex:work",
            candidates,
            computer,
            claim_owner: "hub",
        }
    }

    /// The schema's two invariants on SQLite: a second claim while one is
    /// open is refused naming the open one; once the first is assigned, a
    /// new claim takes another member; with every member live, the claim is
    /// told which are assigned; an unknown outcome blocks until cleared.
    #[tokio::test]
    async fn one_open_claim_per_account_and_one_live_claim_per_member() {
        let db = crate::Database::open_in_memory().await.expect("db");
        let store = CredentialPoolClaimStore::new(db.pool());
        let members = ["c-000000000001", "c-000000000002"];

        assert_eq!(
            store.reserve(&new("r1", &members, "pc-1")).await.unwrap(),
            ReserveOutcome::Reserved {
                member_id: members[0].into()
            }
        );
        assert_eq!(
            store.reserve(&new("r2", &members, "pc-2")).await.unwrap(),
            ReserveOutcome::ClaimAlreadyOpen {
                redeem_request_id: "r1".into()
            }
        );
        assert!(
            store.get(ORG, "r2").await.unwrap().is_none(),
            "nothing stored"
        );

        assert!(store.record_assignment(ORG, "r1").await.unwrap());
        assert_eq!(
            store.reserve(&new("r2", &members, "pc-2")).await.unwrap(),
            ReserveOutcome::Reserved {
                member_id: members[1].into()
            },
            "the assigned member is skipped"
        );
        assert!(store.record_assignment(ORG, "r2").await.unwrap());
        assert_eq!(
            store.reserve(&new("r3", &members, "pc-3")).await.unwrap(),
            ReserveOutcome::NoFreeMember {
                assigned: members.map(String::from).to_vec()
            }
        );

        assert!(store.release(ORG, "r1", PoolClaimRelease::RequestEnded).await.unwrap());
        assert_eq!(
            store.reserve(&new("r3", &members, "pc-3")).await.unwrap(),
            ReserveOutcome::Reserved {
                member_id: members[0].into()
            },
            "a released member is free again"
        );
        assert!(store.mark_unknown(ORG, "r3").await.unwrap());
        assert_eq!(
            store.reserve(&new("r4", &members, "pc-4")).await.unwrap(),
            ReserveOutcome::OutcomeUnknown {
                redeem_request_id: "r3".into()
            }
        );
        assert!(
            !store.release(ORG, "r3", PoolClaimRelease::RequestEnded).await.unwrap(),
            "an unanswered claim is not ended as a request"
        );
        assert!(store.release(ORG, "r3", PoolClaimRelease::Cleared).await.unwrap());
        let cleared = store.get(ORG, "r3").await.unwrap().unwrap();
        assert_eq!(cleared.state, PoolClaimState::Released);
        assert_eq!(cleared.release_reason.as_deref(), Some("cleared"));
        assert!(matches!(
            store.reserve(&new("r4", &members, "pc-4")).await.unwrap(),
            ReserveOutcome::Reserved { .. }
        ));
    }
}
