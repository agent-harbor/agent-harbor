// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's copy of each account's **standing record**
//! (`specs/Account-Onboarding.md` § "`ah accounts disable` and
//! `ah accounts enable`", the standing record and § Synchronised;
//! `MAS-AREQ8` of `specs/Credentials-Management.md`). Migration
//! `20261115000100_account_standings`.
//!
//! One row per `(org_id, account_id)`. Devices send their records with
//! `POST /api/v1/account-limits/standings` and receive every row back
//! ([`AccountStandingStore::exchange`]). A row is written only through the
//! one merge rule of the record ([`merge_standing`]: the later `since`, on
//! an equal `since` the non-`active` state), applied inside the transaction
//! that holds the row, so two devices writing at once converge, and the hub
//! keeps no standing that is not a row (`MAS-INV29`: a restarted hub reads
//! the same records). No column holds secret material: the detail is
//! validated as secret-free before the hub stores it.

use ah_domain_types::account_standing::{
    AccountStanding, AccountStandingRecord, StandingSource, StandingState, merge_standing,
};
use sqlx::{AnyPool, Row};

use crate::Result;
use crate::dialect::{portable, portable_conn};

/// How often a write that lost a race (a concurrent first insert of the same
/// account) is retried.
const WRITE_ATTEMPTS: usize = 5;

const COLUMNS: &str = "account_id, state, detail, since_ms, source, actor";

/// The hub's standing records.
pub struct AccountStandingStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> AccountStandingStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Every record of `org_id`, ordered by account.
    pub async fn list(&self, org_id: &str) -> Result<Vec<AccountStandingRecord>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {COLUMNS} FROM account_standings WHERE org_id = ? ORDER BY account_id"
            ),
        )
        .await?;
        let rows = sqlx::query(&sql).bind(org_id).fetch_all(self.pool).await?;
        rows.iter().map(record_of_row).collect()
    }

    /// The record of `account_id` (`<agent>:<name>`), if the hub stores one.
    pub async fn get(&self, org_id: &str, account_id: &str) -> Result<Option<AccountStanding>> {
        let sql = portable(
            self.pool,
            &format!("SELECT {COLUMNS} FROM account_standings WHERE org_id = ? AND account_id = ?"),
        )
        .await?;
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(account_id)
            .fetch_optional(self.pool)
            .await?;
        row.as_ref()
            .map(record_of_row)
            .transpose()
            .map(|record| record.map(|r| r.standing))
    }

    /// Merge `record` into the stored one of its account
    /// ([`merge_standing`]), at `now_ms`. Returns whether the stored record
    /// changed (a replay, or a record that loses the merge, changes
    /// nothing).
    pub async fn merge(
        &self,
        org_id: &str,
        record: &AccountStandingRecord,
        now_ms: i64,
    ) -> Result<bool> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let mut tx = self.pool.begin().await?;
            match merge_on(tx.as_mut(), org_id, record, now_ms).await {
                Ok(changed) => {
                    tx.commit().await?;
                    return Ok(changed);
                }
                Err(crate::Error::Conflict(reason)) if attempt < WRITE_ATTEMPTS => {
                    tracing::debug!(attempt, %reason, "account standing write lost a race; retrying");
                }
                Err(crate::Error::Database(sqlx::Error::Database(database)))
                    if attempt < WRITE_ATTEMPTS && database.is_unique_violation() =>
                {
                    tracing::debug!(attempt, "account standing write lost a race; retrying");
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// One exchange with a device: merge each of `incoming` into the stored
    /// records, then answer every record of `org_id`.
    pub async fn exchange(
        &self,
        org_id: &str,
        incoming: &[AccountStandingRecord],
        now_ms: i64,
    ) -> Result<Vec<AccountStandingRecord>> {
        for record in incoming {
            self.merge(org_id, record, now_ms).await?;
        }
        self.list(org_id).await
    }
}

/// The merge of `record` on `conn`, inside the caller's transaction. The
/// first statement is a write, so on SQLite the transaction takes the writer
/// lock before it reads, and on PostgreSQL the row stays locked until the
/// commit.
async fn merge_on(
    conn: &mut sqlx::AnyConnection,
    org_id: &str,
    record: &AccountStandingRecord,
    now_ms: i64,
) -> Result<bool> {
    let lock = portable_conn(
        &mut *conn,
        "UPDATE account_standings SET updated_at_ms = updated_at_ms \
         WHERE org_id = ? AND account_id = ?",
    );
    sqlx::query(&lock)
        .bind(org_id)
        .bind(record.account_id.as_str())
        .execute(&mut *conn)
        .await?;
    let select = portable_conn(
        &mut *conn,
        &format!("SELECT {COLUMNS} FROM account_standings WHERE org_id = ? AND account_id = ?"),
    );
    let current = sqlx::query(&select)
        .bind(org_id)
        .bind(record.account_id.as_str())
        .fetch_optional(&mut *conn)
        .await?
        .as_ref()
        .map(record_of_row)
        .transpose()?
        .map(|stored| stored.standing);
    let merged = merge_standing(current.as_ref(), Some(&record.standing));
    let Some(merged) = merged.filter(|merged| Some(merged) != current.as_ref()) else {
        return Ok(false);
    };
    let upsert = portable_conn(
        &mut *conn,
        &format!(
            "INSERT INTO account_standings (org_id, {COLUMNS}, updated_at_ms) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (org_id, account_id) DO {}",
            if current.is_some() {
                "UPDATE SET state = excluded.state, detail = excluded.detail, \
                 since_ms = excluded.since_ms, source = excluded.source, \
                 actor = excluded.actor, updated_at_ms = excluded.updated_at_ms"
            } else {
                // The row was absent when read; a concurrent first insert
                // makes this one a no-op, retried as a lost race.
                "NOTHING"
            }
        ),
    );
    let written = sqlx::query(&upsert)
        .bind(org_id)
        .bind(record.account_id.as_str())
        .bind(merged.state.as_str())
        .bind(merged.detail.as_str())
        .bind(merged.since_ms)
        .bind(merged.source.map(StandingSource::as_str))
        .bind(merged.actor.as_str())
        .bind(now_ms)
        .execute(&mut *conn)
        .await?
        .rows_affected();
    if written != 1 {
        return Err(crate::Error::Conflict(
            "concurrent first write of an account standing".to_string(),
        ));
    }
    Ok(true)
}

fn record_of_row(row: &sqlx::any::AnyRow) -> Result<AccountStandingRecord> {
    let state: String = row.try_get("state")?;
    let source: Option<String> = row.try_get("source")?;
    let account_id: String = row.try_get("account_id")?;
    let bad = |what: &str, value: &str| {
        crate::Error::Generic(format!(
            "account standing row {account_id}: {what} {value:?}"
        ))
    };
    let state = StandingState::parse(&state).ok_or_else(|| bad("state", &state))?;
    let source = match source {
        None => None,
        Some(source) => Some(StandingSource::parse(&source).ok_or_else(|| bad("source", &source))?),
    };
    Ok(AccountStandingRecord {
        standing: AccountStanding {
            state,
            detail: row.try_get("detail")?,
            since_ms: row.try_get("since_ms")?,
            source,
            actor: row.try_get("actor")?,
        },
        account_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_log::TestLog;
    use crate::{Database, PoolConfig};

    fn record(account_id: &str, state: StandingState, since_ms: i64) -> AccountStandingRecord {
        AccountStandingRecord {
            account_id: account_id.to_string(),
            standing: AccountStanding {
                state,
                detail: if state.is_active() {
                    String::new()
                } else {
                    "card expired".to_string()
                },
                since_ms,
                source: Some(StandingSource::Operator),
                actor: "dev-a/alice".to_string(),
            },
        }
    }

    /// The hub's rows merge by the record's rule and survive a restart on
    /// the same database (`MAS-INV29`). Real SQLite file, no mock.
    #[tokio::test]
    async fn rows_merge_by_the_record_rule_and_outlive_the_process() {
        let mut log = TestLog::new("account-standings-merge-and-restart");
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("hub.sqlite");
        {
            let db = Database::open_sqlite_path(&path, &PoolConfig::default()).await.expect("open");
            let store = AccountStandingStore::new(db.pool());
            let suspended = record("claude:work", StandingState::Suspended, 1_000);
            assert!(store.merge("0", &suspended, 5).await.unwrap());
            assert!(
                !store.merge("0", &suspended, 6).await.unwrap(),
                "a replay changes nothing"
            );
            // An earlier record loses; an equal-since active loses too.
            assert!(
                !store
                    .merge("0", &record("claude:work", StandingState::Active, 999), 7)
                    .await
                    .unwrap()
            );
            assert!(
                !store
                    .merge("0", &record("claude:work", StandingState::Active, 1_000), 7)
                    .await
                    .unwrap()
            );
            assert_eq!(
                store.get("0", "claude:work").await.unwrap(),
                Some(suspended.standing.clone())
            );
            // Another organization is another set of rows.
            assert!(store.list("1").await.unwrap().is_empty());
        }
        let db = Database::open_sqlite_path(&path, &PoolConfig::default()).await.expect("reopen");
        let store = AccountStandingStore::new(db.pool());
        let later = record("claude:work", StandingState::Active, 2_000);
        let listed = store
            .exchange(
                "0",
                &[
                    later.clone(),
                    record("codex:other", StandingState::Disabled, 3),
                ],
                9,
            )
            .await
            .unwrap();
        log.record(format!("after the restart the hub lists {listed:?}"));
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0], later, "the later since wins");
        assert_eq!(listed[1].standing.state, StandingState::Disabled);
    }
}
