// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The claim log of Claude's banked resets (migration
//! `20261210000100_claude_reset_claims`; `specs/3rd-Party-Agents/Claude-Code-Web.md`
//! CLD-AREQ17 and § "Design: banked resets (CLD-M10, CLD-M11)"; milestone
//! CLD-M11).
//!
//! One row per claim attempt, keyed by its `request_id`. The row is
//! committed **before** the request is sent ([`ResetClaimStore::reserve`]),
//! so a claimant that dies after sending leaves a row that names the id. The
//! partial unique index admits one `open` or `unknown` claim per account:
//! a second claimant is refused, and an `unknown` outcome freezes the
//! account until the operator clears it ([`ResetClaimStore::clear`]).
//!
//! The state machine that uses this store is
//! `ah_credentials::claude_reset_claim`. Nothing here holds a token.

use sqlx::AnyPool;
use sqlx::Row;

use crate::Result;
use crate::dialect::portable_conn;

/// A claim's state (the `state` column).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetClaimState {
    /// Reserved; the request not yet answered.
    Open,
    /// No answer says whether a reset was spent; the account is frozen.
    Unknown,
    /// Answered (`result` holds the answer).
    Settled,
    /// An open or unknown claim the operator cleared.
    Cleared,
}

impl ResetClaimState {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Unknown => "unknown",
            Self::Settled => "settled",
            Self::Cleared => "cleared",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        [Self::Open, Self::Unknown, Self::Settled, Self::Cleared]
            .into_iter()
            .find(|state| state.as_str() == value)
    }
}

/// What decided a claim (the `trigger` column).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetClaimTrigger {
    /// `ah cloud launch --account auto` found no usable account.
    Launcher,
    /// The cloud supervisor (`ah cloud resets claim-due`).
    Supervisor,
    /// The operator by name (`ah cloud resets claim --account A`).
    Operator,
}

impl ResetClaimTrigger {
    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Launcher => "launcher",
            Self::Supervisor => "supervisor",
            Self::Operator => "operator",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        [Self::Launcher, Self::Supervisor, Self::Operator]
            .into_iter()
            .find(|trigger| trigger.as_str() == value)
    }
}

/// A claim to reserve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewResetClaim<'a> {
    /// The organization.
    pub org_id: &'a str,
    /// The claim's one id.
    pub request_id: &'a str,
    /// The account label.
    pub account: &'a str,
    /// The grant claimed.
    pub grant_id: &'a str,
    /// Its kind (`session`, `weekly`, `full`).
    pub grant_kind: Option<&'a str>,
    /// When its unused resets expire.
    pub grant_ends_at_ms: Option<i64>,
    /// What decided it.
    pub trigger: ResetClaimTrigger,
    /// The cloud work queued when it was decided.
    pub queue_depth: u32,
    /// The window at its limit.
    pub limited_window: Option<&'a str>,
    /// When that window would reset by itself.
    pub natural_reset_at_ms: Option<i64>,
    /// The host that sends it.
    pub host: &'a str,
    /// Now, Unix milliseconds.
    pub now_ms: i64,
}

/// One stored claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetClaimRow {
    /// The claim's one id.
    pub request_id: String,
    /// The account label.
    pub account: String,
    /// The grant claimed.
    pub grant_id: String,
    /// Its kind.
    pub grant_kind: Option<String>,
    /// When its unused resets expire.
    pub grant_ends_at_ms: Option<i64>,
    /// What decided it.
    pub trigger: ResetClaimTrigger,
    /// The cloud work queued when it was decided.
    pub queue_depth: u32,
    /// The window at its limit.
    pub limited_window: Option<String>,
    /// When that window would reset by itself.
    pub natural_reset_at_ms: Option<i64>,
    /// The host that sent it.
    pub host: String,
    /// Its state.
    pub state: ResetClaimState,
    /// How many times its request was sent.
    pub send_attempts: u32,
    /// The answer's `result`, or `refused`.
    pub result: Option<String>,
    /// The answer's `reason`.
    pub reason: Option<String>,
    /// The answer's `resets_left`.
    pub resets_left: Option<u32>,
    /// The windows the answer says it cleared, comma-separated.
    pub cleared: Option<String>,
    /// One line on what happened.
    pub detail: Option<String>,
    /// When it was reserved.
    pub created_at_ms: i64,
    /// When it last changed.
    pub updated_at_ms: i64,
}

/// An answer to record ([`ResetClaimStore::settle`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResetClaimAnswer<'a> {
    /// `reset`, `already_used`, …, or `refused`.
    pub result: &'a str,
    /// The answer's `reason`.
    pub reason: Option<&'a str>,
    /// The answer's `resets_left`.
    pub resets_left: Option<u32>,
    /// The windows cleared, comma-separated.
    pub cleared: Option<&'a str>,
    /// One line on what happened.
    pub detail: Option<&'a str>,
}

/// What [`ResetClaimStore::reserve`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResetReserveOutcome {
    /// The row is committed as `open`.
    Reserved,
    /// Another claim of the account is open.
    ClaimAlreadyOpen {
        /// Its id.
        request_id: String,
    },
    /// A claim of the account has an unknown outcome: it is frozen.
    Frozen {
        /// Its id.
        request_id: String,
    },
}

const COLUMNS: &str = "request_id, account, grant_id, grant_kind, grant_ends_at_ms, trigger, \
                       queue_depth, limited_window, natural_reset_at_ms, host, state, \
                       send_attempts, result, reason, resets_left, cleared, detail, \
                       created_at_ms, updated_at_ms";

/// The stored claims.
pub struct ResetClaimStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> ResetClaimStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Reserve `claim`: one autocommit insert, refused by the database when
    /// the account has an `open` or `unknown` claim. On
    /// [`ResetReserveOutcome::Reserved`] the row is committed as `open`
    /// before this returns, so the request id is durable before any send.
    pub async fn reserve(&self, claim: &NewResetClaim<'_>) -> Result<ResetReserveOutcome> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            &format!(
                "INSERT INTO claude_reset_claims (org_id, {COLUMNS}) VALUES \
                 (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'open', 0, NULL, NULL, NULL, NULL, NULL, ?, ?) \
                 ON CONFLICT DO NOTHING"
            ),
        );
        let done = sqlx::query(&sql)
            .bind(claim.org_id)
            .bind(claim.request_id)
            .bind(claim.account)
            .bind(claim.grant_id)
            .bind(claim.grant_kind)
            .bind(claim.grant_ends_at_ms)
            .bind(claim.trigger.as_str())
            .bind(i64::from(claim.queue_depth))
            .bind(claim.limited_window)
            .bind(claim.natural_reset_at_ms)
            .bind(claim.host)
            .bind(claim.now_ms)
            .bind(claim.now_ms)
            .execute(&mut *conn)
            .await?;
        drop(conn);
        if done.rows_affected() == 1 {
            return Ok(ResetReserveOutcome::Reserved);
        }
        Ok(match self.blocking(claim.org_id, claim.account).await? {
            Some(row) if row.state == ResetClaimState::Unknown => ResetReserveOutcome::Frozen {
                request_id: row.request_id,
            },
            Some(row) => ResetReserveOutcome::ClaimAlreadyOpen {
                request_id: row.request_id,
            },
            // The insert lost on the primary key alone: this request id was
            // reserved before, and an id is never reused for a second claim.
            None => ResetReserveOutcome::ClaimAlreadyOpen {
                request_id: claim.request_id.to_owned(),
            },
        })
    }

    /// The account's `open` or `unknown` claim.
    pub async fn blocking(&self, org_id: &str, account: &str) -> Result<Option<ResetClaimRow>> {
        self.select_one(
            "WHERE org_id = ? AND account = ? AND state IN ('open', 'unknown')",
            org_id,
            account,
        )
        .await
    }

    /// The claim `request_id`.
    pub async fn get(&self, org_id: &str, request_id: &str) -> Result<Option<ResetClaimRow>> {
        self.select_one("WHERE org_id = ? AND request_id = ?", org_id, request_id).await
    }

    /// Count one more send of an `open` claim. `false` when the claim is no
    /// longer `open` (cleared or settled meanwhile): the caller must not send.
    pub async fn record_send_attempt(
        &self,
        org_id: &str,
        request_id: &str,
        now_ms: i64,
    ) -> Result<bool> {
        self.transition(
            org_id,
            request_id,
            "send_attempts = send_attempts + 1",
            None,
            now_ms,
        )
        .await
    }

    /// Record the answer of an `open` claim and settle it. `false` when the
    /// claim is not `open`.
    pub async fn settle(
        &self,
        org_id: &str,
        request_id: &str,
        answer: &ResetClaimAnswer<'_>,
        now_ms: i64,
    ) -> Result<bool> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "UPDATE claude_reset_claims SET state = 'settled', result = ?, reason = ?, \
             resets_left = ?, cleared = ?, detail = ?, updated_at_ms = ? \
             WHERE org_id = ? AND request_id = ? AND state = 'open'",
        );
        let done = sqlx::query(&sql)
            .bind(answer.result)
            .bind(answer.reason)
            .bind(answer.resets_left.map(i64::from))
            .bind(answer.cleared)
            .bind(answer.detail)
            .bind(now_ms)
            .bind(org_id)
            .bind(request_id)
            .execute(&mut *conn)
            .await?;
        Ok(done.rows_affected() == 1)
    }

    /// No answer says whether a reset was spent: mark the `open` claim
    /// `unknown`, which freezes the account.
    pub async fn mark_unknown(
        &self,
        org_id: &str,
        request_id: &str,
        detail: &str,
        now_ms: i64,
    ) -> Result<bool> {
        self.transition(
            org_id,
            request_id,
            "state = 'unknown', detail = ?",
            Some(detail),
            now_ms,
        )
        .await
    }

    /// The operator clears the account's `unknown` (or stuck `open`) claim,
    /// saying how (`detail`). Answers its id; `None` when nothing blocked.
    pub async fn clear(
        &self,
        org_id: &str,
        account: &str,
        detail: &str,
        now_ms: i64,
    ) -> Result<Option<String>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "UPDATE claude_reset_claims SET state = 'cleared', detail = ?, updated_at_ms = ? \
             WHERE org_id = ? AND account = ? AND state IN ('open', 'unknown')",
        );
        let Some(row) = self.blocking(org_id, account).await? else {
            return Ok(None);
        };
        let done = sqlx::query(&sql)
            .bind(detail)
            .bind(now_ms)
            .bind(org_id)
            .bind(account)
            .execute(&mut *conn)
            .await?;
        Ok((done.rows_affected() == 1).then_some(row.request_id))
    }

    /// The claims, newest first: of `account` when given, at most `limit`.
    pub async fn list(
        &self,
        org_id: &str,
        account: Option<&str>,
        limit: u32,
    ) -> Result<Vec<ResetClaimRow>> {
        let mut conn = self.pool.acquire().await?;
        let filter = if account.is_some() {
            "WHERE org_id = ? AND account = ?"
        } else {
            "WHERE org_id = ?"
        };
        let sql = portable_conn(
            &mut conn,
            &format!(
                "SELECT {COLUMNS} FROM claude_reset_claims {filter} \
                 ORDER BY created_at_ms DESC, request_id LIMIT ?"
            ),
        );
        let mut query = sqlx::query(&sql).bind(org_id);
        if let Some(account) = account {
            query = query.bind(account);
        }
        let rows = query.bind(i64::from(limit)).fetch_all(&mut *conn).await?;
        rows.iter().map(row_of).collect()
    }

    async fn select_one(
        &self,
        filter: &str,
        org_id: &str,
        key: &str,
    ) -> Result<Option<ResetClaimRow>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            &format!("SELECT {COLUMNS} FROM claude_reset_claims {filter}"),
        );
        let row = sqlx::query(&sql).bind(org_id).bind(key).fetch_optional(&mut *conn).await?;
        row.as_ref().map(row_of).transpose()
    }

    /// Change an `open` claim: `set` with at most one text `value`.
    async fn transition(
        &self,
        org_id: &str,
        request_id: &str,
        set: &str,
        value: Option<&str>,
        now_ms: i64,
    ) -> Result<bool> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            &format!(
                "UPDATE claude_reset_claims SET {set}, updated_at_ms = ? \
                 WHERE org_id = ? AND request_id = ? AND state = 'open'"
            ),
        );
        let mut query = sqlx::query(&sql);
        if let Some(value) = value {
            query = query.bind(value);
        }
        let done = query.bind(now_ms).bind(org_id).bind(request_id).execute(&mut *conn).await?;
        Ok(done.rows_affected() == 1)
    }
}

fn row_of(row: &sqlx::any::AnyRow) -> Result<ResetClaimRow> {
    let state: String = row.try_get("state")?;
    let trigger: String = row.try_get("trigger")?;
    let unknown = |column: &str, value: &str| {
        crate::Error::Database(sqlx::Error::Decode(
            format!("claude_reset_claims.{column}: unknown value {value:?}").into(),
        ))
    };
    let queue_depth: i64 = row.try_get("queue_depth")?;
    let send_attempts: i64 = row.try_get("send_attempts")?;
    let resets_left: Option<i64> = row.try_get("resets_left")?;
    Ok(ResetClaimRow {
        request_id: row.try_get("request_id")?,
        account: row.try_get("account")?,
        grant_id: row.try_get("grant_id")?,
        grant_kind: row.try_get("grant_kind")?,
        grant_ends_at_ms: row.try_get("grant_ends_at_ms")?,
        trigger: ResetClaimTrigger::parse(&trigger).ok_or_else(|| unknown("trigger", &trigger))?,
        queue_depth: u32::try_from(queue_depth).unwrap_or(u32::MAX),
        limited_window: row.try_get("limited_window")?,
        natural_reset_at_ms: row.try_get("natural_reset_at_ms")?,
        host: row.try_get("host")?,
        state: ResetClaimState::parse(&state).ok_or_else(|| unknown("state", &state))?,
        send_attempts: u32::try_from(send_attempts).unwrap_or(u32::MAX),
        result: row.try_get("result")?,
        reason: row.try_get("reason")?,
        resets_left: resets_left.and_then(|left| u32::try_from(left).ok()),
        cleared: row.try_get("cleared")?,
        detail: row.try_get("detail")?,
        created_at_ms: row.try_get("created_at_ms")?,
        updated_at_ms: row.try_get("updated_at_ms")?,
    })
}
