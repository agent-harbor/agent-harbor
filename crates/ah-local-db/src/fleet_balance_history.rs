// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fleet balance history of an organization
//! (`specs/Fleet-Balance/Balance-Model.md`, Balance history; milestone
//! FBAL-M4; migration `20261211160000_fleet_balance_history`): the raw
//! samples of each pool, their hourly rollups, and the waste events.
//!
//! A sample and a rollup are opaque JSON documents here, the shape
//! `GET /api/v1/fleet/balance/history` serves
//! (`specs/Schemas/fleet-balance-history.v1.schema.json`); the server builds
//! and reads them. A waste event is a row: its kind, time, subject, amount
//! and optional tag, made idempotent by a dedupe key, so detecting the same
//! event twice stores it once.
//!
//! Every function runs on a caller-owned connection, normally the caller's
//! org-scoped transaction ([`crate::Database::begin_tenant_tx`]), so on
//! PostgreSQL the forced tenant floor on `org_id` applies to every statement
//! (`REQUEST_SIGNED_TENANT_TABLES` in `ah-migrate`).

use sqlx::Row;

use crate::dialect::portable_conn;

/// One stored sample of one pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BalanceSampleRow {
    /// The pool.
    pub pool: String,
    /// When it was taken (RFC 3339, microseconds).
    pub at: String,
    /// The sample, as JSON.
    pub document: String,
}

/// One hour of one pool's samples, rolled up after 7 days.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BalanceRollupRow {
    /// The pool.
    pub pool: String,
    /// The start of the UTC hour (RFC 3339, microseconds).
    pub hour: String,
    /// How many raw samples it aggregates.
    pub samples: i64,
    /// The aggregate, as a sample's JSON.
    pub document: String,
}

/// One waste event (Balance-Model.md, Balance history).
#[derive(Debug, Clone, PartialEq)]
pub struct WasteRow {
    /// `quota_expired`, `backlog_starved` or `operator_bound`.
    pub kind: String,
    /// What makes the event unique within its kind: re-recording an event
    /// with the same key changes nothing.
    pub dedupe_key: String,
    /// When it happened (RFC 3339, microseconds).
    pub at: String,
    /// What it is about: an account or a pool.
    pub subject: String,
    /// Session-hours for `quota_expired`, hours for the hour kinds.
    pub amount: f64,
    /// `present` or `away` for `operator_bound`.
    pub tag: Option<String>,
}

/// The balance history of an organization.
pub struct FleetBalanceHistory;

impl FleetBalanceHistory {
    /// Stores a sample of `org_id`; `false` when the pool already has one
    /// at the same time, which is left as it is.
    pub async fn insert_sample(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        sample: &BalanceSampleRow,
    ) -> crate::Result<bool> {
        if sample.pool.is_empty() || sample.at.is_empty() || sample.document.is_empty() {
            return Err(crate::Error::generic(
                "a balance sample needs its pool, its time and its document",
            ));
        }
        let sql = portable_conn(
            conn,
            "INSERT INTO fleet_balance_samples (org_id, pool, at, document) \
             VALUES (?, ?, ?, ?) ON CONFLICT (org_id, pool, at) DO NOTHING",
        );
        let done = sqlx::query(&sql)
            .bind(org_id)
            .bind(&sample.pool)
            .bind(&sample.at)
            .bind(&sample.document)
            .execute(&mut *conn)
            .await?;
        Ok(done.rows_affected() == 1)
    }

    /// The samples of `pool` of `org_id` taken in `[from, to)` (RFC 3339
    /// text with microseconds, which sorts as time), oldest first.
    pub async fn samples(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        pool: &str,
        from: &str,
        to: &str,
    ) -> crate::Result<Vec<BalanceSampleRow>> {
        let sql = portable_conn(
            conn,
            "SELECT pool, at, document FROM fleet_balance_samples \
             WHERE org_id = ? AND pool = ? AND at >= ? AND at < ? ORDER BY at",
        );
        let rows = sqlx::query(&sql)
            .bind(org_id)
            .bind(pool)
            .bind(from)
            .bind(to)
            .fetch_all(&mut *conn)
            .await?;
        rows.iter()
            .map(|row| {
                Ok(BalanceSampleRow {
                    pool: row.try_get("pool")?,
                    at: row.try_get("at")?,
                    document: row.try_get("document")?,
                })
            })
            .collect()
    }

    /// The time of `pool`'s newest sample of `org_id`, when it has one.
    pub async fn latest_sample_at(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        pool: &str,
    ) -> crate::Result<Option<String>> {
        let sql = portable_conn(
            conn,
            "SELECT MAX(at) AS latest FROM fleet_balance_samples WHERE org_id = ? AND pool = ?",
        );
        let row = sqlx::query(&sql).bind(org_id).bind(pool).fetch_one(&mut *conn).await?;
        Ok(row.try_get("latest")?)
    }

    /// The samples of every pool of `org_id` taken in `[from, to)`, by pool
    /// and time.
    pub async fn samples_of_all_pools(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        from: &str,
        to: &str,
    ) -> crate::Result<Vec<BalanceSampleRow>> {
        let sql = portable_conn(
            conn,
            "SELECT pool, at, document FROM fleet_balance_samples \
             WHERE org_id = ? AND at >= ? AND at < ? ORDER BY pool, at",
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(from).bind(to).fetch_all(&mut *conn).await?;
        rows.iter()
            .map(|row| {
                Ok(BalanceSampleRow {
                    pool: row.try_get("pool")?,
                    at: row.try_get("at")?,
                    document: row.try_get("document")?,
                })
            })
            .collect()
    }

    /// Removes the samples of `org_id` taken before `before`; how many.
    pub async fn delete_samples_before(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        before: &str,
    ) -> crate::Result<u64> {
        let sql = portable_conn(
            conn,
            "DELETE FROM fleet_balance_samples WHERE org_id = ? AND at < ?",
        );
        let done = sqlx::query(&sql).bind(org_id).bind(before).execute(&mut *conn).await?;
        Ok(done.rows_affected())
    }

    /// Stores, or replaces, one hour of one pool's samples.
    pub async fn upsert_rollup(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        rollup: &BalanceRollupRow,
    ) -> crate::Result<()> {
        if rollup.pool.is_empty() || rollup.hour.is_empty() || rollup.samples < 1 {
            return Err(crate::Error::generic(
                "a balance rollup needs its pool, its hour and at least one sample",
            ));
        }
        let sql = portable_conn(
            conn,
            "INSERT INTO fleet_balance_rollups (org_id, pool, hour, samples, document) \
             VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, pool, hour) DO UPDATE \
             SET samples = excluded.samples, document = excluded.document",
        );
        sqlx::query(&sql)
            .bind(org_id)
            .bind(&rollup.pool)
            .bind(&rollup.hour)
            .bind(rollup.samples)
            .bind(&rollup.document)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// The rollups of `pool` of `org_id` whose hour starts in `[from, to)`,
    /// oldest first.
    pub async fn rollups(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        pool: &str,
        from: &str,
        to: &str,
    ) -> crate::Result<Vec<BalanceRollupRow>> {
        let sql = portable_conn(
            conn,
            "SELECT pool, hour, samples, document FROM fleet_balance_rollups \
             WHERE org_id = ? AND pool = ? AND hour >= ? AND hour < ? ORDER BY hour",
        );
        let rows = sqlx::query(&sql)
            .bind(org_id)
            .bind(pool)
            .bind(from)
            .bind(to)
            .fetch_all(&mut *conn)
            .await?;
        rows.iter()
            .map(|row| {
                Ok(BalanceRollupRow {
                    pool: row.try_get("pool")?,
                    hour: row.try_get("hour")?,
                    samples: row.try_get("samples")?,
                    document: row.try_get("document")?,
                })
            })
            .collect()
    }

    /// Removes the rollups whose hour starts before `before` and the waste
    /// events before it: the retention. Returns (rollups, events) removed.
    pub async fn prune_before(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        before: &str,
    ) -> crate::Result<(u64, u64)> {
        let sql = portable_conn(
            conn,
            "DELETE FROM fleet_balance_rollups WHERE org_id = ? AND hour < ?",
        );
        let rollups = sqlx::query(&sql).bind(org_id).bind(before).execute(&mut *conn).await?;
        let sql = portable_conn(
            conn,
            "DELETE FROM fleet_balance_waste WHERE org_id = ? AND at < ?",
        );
        let waste = sqlx::query(&sql).bind(org_id).bind(before).execute(&mut *conn).await?;
        Ok((rollups.rows_affected(), waste.rows_affected()))
    }

    /// Records a waste event of `org_id`; `false` when an event of the same
    /// kind and dedupe key is already recorded, which is left as it is.
    pub async fn record_waste(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        waste: &WasteRow,
    ) -> crate::Result<bool> {
        let empty = [
            ("kind", &waste.kind),
            ("dedupe_key", &waste.dedupe_key),
            ("at", &waste.at),
            ("subject", &waste.subject),
        ]
        .into_iter()
        .find(|(_, value)| value.is_empty());
        if let Some((column, _)) = empty {
            return Err(crate::Error::generic(format!(
                "a waste event needs a non-empty {column}"
            )));
        }
        if !(waste.amount.is_finite() && waste.amount >= 0.0) {
            return Err(crate::Error::generic(format!(
                "a waste event's amount must be a non-negative number, not {}",
                waste.amount
            )));
        }
        let sql = portable_conn(
            conn,
            "INSERT INTO fleet_balance_waste \
             (org_id, kind, dedupe_key, at, subject, amount, tag) \
             VALUES (?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, kind, dedupe_key) DO NOTHING",
        );
        let done = sqlx::query(&sql)
            .bind(org_id)
            .bind(&waste.kind)
            .bind(&waste.dedupe_key)
            .bind(&waste.at)
            .bind(&waste.subject)
            .bind(waste.amount)
            .bind(waste.tag.as_deref())
            .execute(&mut *conn)
            .await?;
        Ok(done.rows_affected() == 1)
    }

    /// The waste events of `org_id` in `[from, to)`, oldest first, then by
    /// kind and dedupe key.
    pub async fn waste(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        from: &str,
        to: &str,
    ) -> crate::Result<Vec<WasteRow>> {
        let sql = portable_conn(
            conn,
            "SELECT kind, dedupe_key, at, subject, amount, tag FROM fleet_balance_waste \
             WHERE org_id = ? AND at >= ? AND at < ? ORDER BY at, kind, dedupe_key",
        );
        let rows = sqlx::query(&sql).bind(org_id).bind(from).bind(to).fetch_all(&mut *conn).await?;
        rows.iter()
            .map(|row| {
                Ok(WasteRow {
                    kind: row.try_get("kind")?,
                    dedupe_key: row.try_get("dedupe_key")?,
                    at: row.try_get("at")?,
                    subject: row.try_get("subject")?,
                    amount: row.try_get("amount")?,
                    tag: row.try_get("tag")?,
                })
            })
            .collect()
    }
}
