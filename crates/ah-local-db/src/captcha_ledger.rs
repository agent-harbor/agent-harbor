// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The captcha spend ledger on the server (migration
//! `20261212180000_captcha_ledger`; `specs/Browser-Automation/Browser-Command.md`
//! § "Solving a captcha", step 5; milestone AQ12).
//!
//! Every daemon of an organization reserves and settles a solve through the
//! server's ledger, so a cap holds however many machines spend under it:
//!
//! - [`CaptchaLedgerStore::reserve`] checks the provider's suspension and
//!   each cap that is set, the organization's and the requesting user's,
//!   against the month's spend plus the reservation, and records the
//!   reservation, in **one transaction**. The transaction's first statement
//!   is the reservation's insert, so on SQLite it holds the write lock before
//!   it reads; on PostgreSQL an advisory lock per organization, provider,
//!   currency and month serializes the check. Concurrent reservations cannot
//!   overshoot either cap.
//! - [`CaptchaLedgerStore::settle`] replaces a reservation with the cost the
//!   provider reported, once: the reservation's row moves from `open` to
//!   `settled` in the same transaction, so a settlement sent again changes
//!   nothing. A cost above the reservation (which is the provider's
//!   `max-cost-per-solve-minor`) is counted as charged and suspends the
//!   provider for the organization for the month
//!   ([`CaptchaLedgerStore::reenable`] lifts it).
//!
//! Nothing here holds a solution, a secret or a page.

use sqlx::{AnyConnection, AnyPool, Row};

use crate::dialect::portable_conn;
use crate::{Error, Result};

/// The `user_id` of an organization's own spend row.
const ORGANIZATION_ROW: &str = "";

/// Which cap a reservation would pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptchaCapKind {
    /// The organization's monthly cap.
    Organization,
    /// The requesting user's cap: the lower of their own and the
    /// organization's per-member cap.
    User,
}

impl CaptchaCapKind {
    /// The name the refusal and its audit carry.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Organization => "organization",
            Self::User => "user",
        }
    }
}

/// One reservation to make ([`CaptchaLedgerStore::reserve`]).
#[derive(Debug, Clone)]
pub struct CaptchaReservationRequest<'a> {
    pub org_id: &'a str,
    /// The requesting user, as the server knows the session's owner.
    pub user_id: &'a str,
    pub provider: &'a str,
    /// ISO 4217, upper case.
    pub currency: &'a str,
    /// The calendar month (UTC), `YYYY-MM`.
    pub month: &'a str,
    /// The organization's cap, if it set one.
    pub organization_cap_minor: Option<u64>,
    /// The user's cap (the lower of their own and the per-member cap), if
    /// either is set.
    pub user_cap_minor: Option<u64>,
    /// What is reserved: the provider's `max-cost-per-solve-minor`.
    pub amount_minor: u64,
    pub session_id: &'a str,
    pub attempt_id: &'a str,
    pub now_ms: i64,
}

/// What [`CaptchaLedgerStore::reserve`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptchaReserveOutcome {
    /// Reserved; settle it with this id.
    Reserved { reservation_id: String },
    /// The month's spend plus the reservation would pass `cap`.
    CapReached {
        cap: CaptchaCapKind,
        spent_minor: u64,
        cap_minor: u64,
    },
    /// The provider is suspended for the organization this month (an
    /// overcharge), until an administrator re-enables it.
    Suspended { since_ms: i64 },
}

/// What [`CaptchaLedgerStore::settle`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptchaSettleOutcome {
    /// Applied. `overcharged`: the cost passed the reservation, and the
    /// provider is now suspended for the organization for the month.
    Settled { overcharged: bool },
    /// The reservation was settled before: nothing changed.
    AlreadySettled,
    /// No such reservation.
    Unknown,
}

/// The spend and attempts of one row of the month.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaptchaSpend {
    pub spent_minor: u64,
    pub attempts: u64,
}

/// A provider's suspension for an organization in a month.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptchaSuspension {
    pub reservation_id: String,
    pub cost_minor: u64,
    pub max_cost_minor: u64,
    pub suspended_at_ms: i64,
    /// Set once an administrator re-enabled the provider.
    pub reenabled_at_ms: Option<i64>,
    pub reenabled_by: Option<String>,
}

/// The captcha ledger of a server's database.
pub struct CaptchaLedgerStore<'a> {
    pool: &'a AnyPool,
}

fn column(value: u64, what: &str) -> Result<i64> {
    i64::try_from(value).map_err(|_| Error::generic(format!("{what} is out of range")))
}

fn unsigned(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

impl<'a> CaptchaLedgerStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Reserve `request.amount_minor` under every cap that is set (module
    /// docs). A refusal leaves nothing behind.
    pub async fn reserve(
        &self,
        request: &CaptchaReservationRequest<'_>,
    ) -> Result<CaptchaReserveOutcome> {
        if request.user_id.is_empty() {
            return Err(Error::generic("a captcha reservation needs its user"));
        }
        if request.amount_minor == 0 {
            return Err(Error::generic("a captcha reservation must be positive"));
        }
        let amount = column(request.amount_minor, "the reservation")?;
        let reservation_id = uuid::Uuid::now_v7().to_string();
        let mut tx = self.pool.begin().await?;
        if crate::db_time::conn_is_postgres(&mut tx) {
            sqlx::query(
                "SELECT pg_catalog.pg_advisory_xact_lock(pg_catalog.hashtextextended($1, 0))",
            )
            .bind(format!(
                "captcha-ledger|{}|{}|{}|{}",
                request.org_id, request.provider, request.currency, request.month
            ))
            .execute(&mut *tx)
            .await?;
        }
        // The first statement writes: on SQLite it takes the write lock, so
        // no other reservation reads the spend until this one commits.
        let insert = portable_conn(
            &mut tx,
            "INSERT INTO captcha_ledger_reservations (org_id, reservation_id, provider, \
             currency, month, user_id, session_id, attempt_id, reserved_minor, state, \
             cost_minor, overcharged, created_at_ms, settled_at_ms) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'open', NULL, 0, ?, NULL)",
        );
        sqlx::query(&insert)
            .bind(request.org_id)
            .bind(reservation_id.as_str())
            .bind(request.provider)
            .bind(request.currency)
            .bind(request.month)
            .bind(request.user_id)
            .bind(request.session_id)
            .bind(request.attempt_id)
            .bind(amount)
            .bind(request.now_ms)
            .execute(&mut *tx)
            .await?;

        if let Some(suspension) =
            active_suspension(&mut tx, request.org_id, request.provider, request.month).await?
        {
            tx.rollback().await?;
            return Ok(CaptchaReserveOutcome::Suspended {
                since_ms: suspension.suspended_at_ms,
            });
        }
        for (cap, cap_minor, user_id) in [
            (
                CaptchaCapKind::Organization,
                request.organization_cap_minor,
                ORGANIZATION_ROW,
            ),
            (
                CaptchaCapKind::User,
                request.user_cap_minor,
                request.user_id,
            ),
        ] {
            let Some(cap_minor) = cap_minor else {
                continue;
            };
            let spent = spend_row(&mut tx, request, user_id).await?.spent_minor;
            if spent.saturating_add(request.amount_minor) > cap_minor {
                tx.rollback().await?;
                return Ok(CaptchaReserveOutcome::CapReached {
                    cap,
                    spent_minor: spent,
                    cap_minor,
                });
            }
        }
        for user_id in [ORGANIZATION_ROW, request.user_id] {
            let upsert = portable_conn(
                &mut tx,
                "INSERT INTO captcha_ledger_spend (org_id, provider, currency, month, user_id, \
                 spent_minor, attempts, updated_at_ms) VALUES (?, ?, ?, ?, ?, ?, 1, ?) \
                 ON CONFLICT (org_id, provider, currency, month, user_id) DO UPDATE SET \
                 spent_minor = captcha_ledger_spend.spent_minor + excluded.spent_minor, \
                 attempts = captcha_ledger_spend.attempts + 1, \
                 updated_at_ms = excluded.updated_at_ms",
            );
            sqlx::query(&upsert)
                .bind(request.org_id)
                .bind(request.provider)
                .bind(request.currency)
                .bind(request.month)
                .bind(user_id)
                .bind(amount)
                .bind(request.now_ms)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(CaptchaReserveOutcome::Reserved { reservation_id })
    }

    /// Replace reservation `reservation_id` with `cost_minor`, what the
    /// provider reported (`None`: no report, the reservation stays counted),
    /// once (module docs).
    pub async fn settle(
        &self,
        org_id: &str,
        reservation_id: &str,
        cost_minor: Option<u64>,
        now_ms: i64,
    ) -> Result<CaptchaSettleOutcome> {
        let cost = cost_minor.map(|cost| column(cost, "the cost")).transpose()?;
        let mut tx = self.pool.begin().await?;
        let select = portable_conn(
            &mut tx,
            "SELECT provider, currency, month, user_id, reserved_minor, state \
             FROM captcha_ledger_reservations WHERE org_id = ? AND reservation_id = ?",
        );
        let Some(row) = sqlx::query(&select)
            .bind(org_id)
            .bind(reservation_id)
            .fetch_optional(&mut *tx)
            .await?
        else {
            tx.rollback().await?;
            return Ok(CaptchaSettleOutcome::Unknown);
        };
        let provider: String = row.try_get("provider")?;
        let currency: String = row.try_get("currency")?;
        let month: String = row.try_get("month")?;
        let user_id: String = row.try_get("user_id")?;
        let reserved: i64 = row.try_get("reserved_minor")?;
        let overcharged = cost.is_some_and(|cost| cost > reserved);
        // The guard makes a second settlement a no-op, whoever sends it.
        let update = portable_conn(
            &mut tx,
            "UPDATE captcha_ledger_reservations SET state = 'settled', cost_minor = ?, \
             overcharged = ?, settled_at_ms = ? \
             WHERE org_id = ? AND reservation_id = ? AND state = 'open'",
        );
        let done = sqlx::query(&update)
            .bind(cost)
            .bind(i64::from(overcharged))
            .bind(now_ms)
            .bind(org_id)
            .bind(reservation_id)
            .execute(&mut *tx)
            .await?;
        if done.rows_affected() != 1 {
            tx.rollback().await?;
            return Ok(CaptchaSettleOutcome::AlreadySettled);
        }
        if let Some(cost) = cost {
            for row_user in [ORGANIZATION_ROW, user_id.as_str()] {
                let adjust = portable_conn(
                    &mut tx,
                    "UPDATE captcha_ledger_spend SET spent_minor = spent_minor - ? + ?, \
                     updated_at_ms = ? WHERE org_id = ? AND provider = ? AND currency = ? \
                     AND month = ? AND user_id = ?",
                );
                sqlx::query(&adjust)
                    .bind(reserved)
                    .bind(cost)
                    .bind(now_ms)
                    .bind(org_id)
                    .bind(provider.as_str())
                    .bind(currency.as_str())
                    .bind(month.as_str())
                    .bind(row_user)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        if overcharged {
            let suspend = portable_conn(
                &mut tx,
                "INSERT INTO captcha_ledger_suspensions (org_id, provider, month, \
                 reservation_id, cost_minor, max_cost_minor, suspended_at_ms, reenabled_at_ms, \
                 reenabled_by) VALUES (?, ?, ?, ?, ?, ?, ?, NULL, NULL) \
                 ON CONFLICT (org_id, provider, month) DO UPDATE SET \
                 reservation_id = excluded.reservation_id, cost_minor = excluded.cost_minor, \
                 max_cost_minor = excluded.max_cost_minor, \
                 suspended_at_ms = excluded.suspended_at_ms, reenabled_at_ms = NULL, \
                 reenabled_by = NULL",
            );
            sqlx::query(&suspend)
                .bind(org_id)
                .bind(provider.as_str())
                .bind(month.as_str())
                .bind(reservation_id)
                .bind(cost.unwrap_or_default())
                .bind(reserved)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(CaptchaSettleOutcome::Settled { overcharged })
    }

    /// The session reservation `reservation_id` of `org_id` was made for;
    /// `None`: no such reservation.
    pub async fn reservation_session(
        &self,
        org_id: &str,
        reservation_id: &str,
    ) -> Result<Option<String>> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "SELECT session_id FROM captcha_ledger_reservations \
             WHERE org_id = ? AND reservation_id = ?",
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(reservation_id)
            .fetch_optional(&mut *conn)
            .await?;
        Ok(match row {
            Some(row) => Some(row.try_get("session_id")?),
            None => None,
        })
    }

    /// The month's spend of the organization (`user_id = None`) or of one of
    /// its users.
    pub async fn spend(
        &self,
        org_id: &str,
        provider: &str,
        currency: &str,
        month: &str,
        user_id: Option<&str>,
    ) -> Result<CaptchaSpend> {
        let mut conn = self.pool.acquire().await?;
        read_spend(
            &mut conn,
            org_id,
            provider,
            currency,
            month,
            user_id.unwrap_or(ORGANIZATION_ROW),
        )
        .await
    }

    /// The provider's suspension for the organization in `month`, active or
    /// lifted.
    pub async fn suspension(
        &self,
        org_id: &str,
        provider: &str,
        month: &str,
    ) -> Result<Option<CaptchaSuspension>> {
        let mut conn = self.pool.acquire().await?;
        read_suspension(&mut conn, org_id, provider, month).await
    }

    /// Lift the provider's active suspension for the organization in `month`
    /// (an administrator's decision; `by` names them). `false`: none was
    /// active.
    pub async fn reenable(
        &self,
        org_id: &str,
        provider: &str,
        month: &str,
        by: &str,
        now_ms: i64,
    ) -> Result<bool> {
        let mut conn = self.pool.acquire().await?;
        let sql = portable_conn(
            &mut conn,
            "UPDATE captcha_ledger_suspensions SET reenabled_at_ms = ?, reenabled_by = ? \
             WHERE org_id = ? AND provider = ? AND month = ? AND reenabled_at_ms IS NULL",
        );
        let done = sqlx::query(&sql)
            .bind(now_ms)
            .bind(by)
            .bind(org_id)
            .bind(provider)
            .bind(month)
            .execute(&mut *conn)
            .await?;
        Ok(done.rows_affected() == 1)
    }
}

async fn spend_row(
    conn: &mut AnyConnection,
    request: &CaptchaReservationRequest<'_>,
    user_id: &str,
) -> Result<CaptchaSpend> {
    read_spend(
        conn,
        request.org_id,
        request.provider,
        request.currency,
        request.month,
        user_id,
    )
    .await
}

async fn read_spend(
    conn: &mut AnyConnection,
    org_id: &str,
    provider: &str,
    currency: &str,
    month: &str,
    user_id: &str,
) -> Result<CaptchaSpend> {
    let sql = portable_conn(
        conn,
        "SELECT spent_minor, attempts FROM captcha_ledger_spend WHERE org_id = ? \
         AND provider = ? AND currency = ? AND month = ? AND user_id = ?",
    );
    let row = sqlx::query(&sql)
        .bind(org_id)
        .bind(provider)
        .bind(currency)
        .bind(month)
        .bind(user_id)
        .fetch_optional(&mut *conn)
        .await?;
    Ok(match row {
        None => CaptchaSpend::default(),
        Some(row) => CaptchaSpend {
            spent_minor: unsigned(row.try_get("spent_minor")?),
            attempts: unsigned(row.try_get("attempts")?),
        },
    })
}

async fn read_suspension(
    conn: &mut AnyConnection,
    org_id: &str,
    provider: &str,
    month: &str,
) -> Result<Option<CaptchaSuspension>> {
    let sql = portable_conn(
        conn,
        "SELECT reservation_id, cost_minor, max_cost_minor, suspended_at_ms, reenabled_at_ms, \
         reenabled_by FROM captcha_ledger_suspensions \
         WHERE org_id = ? AND provider = ? AND month = ?",
    );
    let row = sqlx::query(&sql)
        .bind(org_id)
        .bind(provider)
        .bind(month)
        .fetch_optional(&mut *conn)
        .await?;
    row.map(|row| {
        Ok(CaptchaSuspension {
            reservation_id: row.try_get("reservation_id")?,
            cost_minor: unsigned(row.try_get("cost_minor")?),
            max_cost_minor: unsigned(row.try_get("max_cost_minor")?),
            suspended_at_ms: row.try_get("suspended_at_ms")?,
            reenabled_at_ms: row.try_get("reenabled_at_ms")?,
            reenabled_by: row.try_get("reenabled_by")?,
        })
    })
    .transpose()
}

async fn active_suspension(
    conn: &mut AnyConnection,
    org_id: &str,
    provider: &str,
    month: &str,
) -> Result<Option<CaptchaSuspension>> {
    Ok(read_suspension(conn, org_id, provider, month)
        .await?
        .filter(|suspension| suspension.reenabled_at_ms.is_none()))
}
