// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's stored **remote-proxy usage records**, kept when its
//! `llm-proxy.persist-usage` is on (`specs/LLM-Request-Capture.md` LRC-AREQ7;
//! `specs/REST-Service/API.md` `POST /api/v1/llm-proxy/usage`, "Stored
//! records"). Migration `20261204001000_llm_proxy_usage_records`.
//!
//! One row per request, unique on `(org_id, ah_session_id, request_id)`. The
//! hub writes the records of one post with one batched
//! `INSERT … ON CONFLICT DO NOTHING` in one transaction
//! ([`ProxyUsageRecordStore::insert_new`]) and answers the post only after
//! the transaction commits; the request ids the statement returns are the
//! rows it added, so a re-posted record (its row already there) is taken
//! without being stored or forwarded again. After a restart, a session's
//! rows are read back in the order a resuming reader receives them
//! ([`ProxyUsageRecordStore::session_records`]), and the retention sweep
//! deletes rows by write time ([`ProxyUsageRecordStore::delete_written_before`]).
//!
//! No column holds secret material: a usage record carries token counts,
//! model, timing and the request id, never a prompt or a credential.

use sqlx::{Any, AnyPool, Row, Transaction};

use crate::Result;
use crate::dialect::{portable, portable_conn};

/// The most rows [`ProxyUsageRecordStore::insert_new`] writes in one
/// statement: nine bound values a row stays far below SQLite's limit of
/// 32,766 (<https://www.sqlite.org/limits.html#max_variable_number>), and a
/// usage post holds at most `LLM_PROXY_USAGE_BATCH_MAX` items.
pub const INSERT_BATCH_MAX: usize = 1000;

/// One stored usage record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredUsageRecord {
    /// The organization of the proxy's service token.
    pub org_id: String,
    /// The Agent Harbor session the record belongs to.
    pub ah_session_id: String,
    /// The request the record is for: one row per request.
    pub request_id: String,
    /// The proxy's number of the record within its capture session
    /// (LRC-AREQ1, "Record numbers"); `None` from a proxy that numbers none.
    pub seq: Option<i64>,
    /// The capture session that served the request.
    pub capture_session_id: String,
    /// The user the item was bound to; `None` for the open server's
    /// anonymous owner.
    pub user_id: Option<String>,
    /// The device the item was bound to.
    pub device_id: String,
    /// The record as the hub forwards it, in the contract's JSON form.
    pub record_json: String,
    /// Unix milliseconds of the write.
    pub written_at_ms: i64,
}

const COLUMNS: &str = "org_id, ah_session_id, request_id, seq, capture_session_id, user_id, \
                       device_id, record_json, written_at_ms";

/// The stored usage records.
pub struct ProxyUsageRecordStore<'a> {
    pool: &'a AnyPool,
}

impl<'a> ProxyUsageRecordStore<'a> {
    /// A store over `pool`.
    pub fn new(pool: &'a AnyPool) -> Self {
        Self { pool }
    }

    /// Insert `records` in `tx` with one batched
    /// `INSERT … ON CONFLICT DO NOTHING … RETURNING`; the
    /// `(ah_session_id, request_id)` of each row it added. A record whose row
    /// exists adds nothing: it is a re-post. The caller commits `tx`, and
    /// answers only after it has. `records` must fit one statement: at most
    /// [`INSERT_BATCH_MAX`] rows.
    pub async fn insert_new(
        tx: &mut Transaction<'_, Any>,
        records: &[StoredUsageRecord],
    ) -> Result<Vec<(String, String)>> {
        if records.is_empty() {
            return Ok(Vec::new());
        }
        if records.len() > INSERT_BATCH_MAX {
            return Err(crate::Error::Generic(format!(
                "a usage record batch holds at most {INSERT_BATCH_MAX} rows, not {}",
                records.len()
            )));
        }
        let row = "(?, ?, ?, ?, ?, ?, ?, ?, ?)";
        let values = vec![row; records.len()].join(", ");
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "INSERT INTO llm_proxy_usage_records ({COLUMNS}) VALUES {values} \
                 ON CONFLICT (org_id, ah_session_id, request_id) DO NOTHING \
                 RETURNING ah_session_id, request_id"
            ),
        );
        let mut query = sqlx::query(&sql);
        for record in records {
            query = query
                .bind(record.org_id.as_str())
                .bind(record.ah_session_id.as_str())
                .bind(record.request_id.as_str())
                .bind(record.seq)
                .bind(record.capture_session_id.as_str())
                .bind(record.user_id.as_deref())
                .bind(record.device_id.as_str())
                .bind(record.record_json.as_str())
                .bind(record.written_at_ms);
        }
        let rows = query.fetch_all(&mut **tx).await?;
        rows.iter()
            .map(|row| Ok((row.try_get("ah_session_id")?, row.try_get("request_id")?)))
            .collect()
    }

    /// The stored records of `ah_session_id` in `org_id`, in the order a
    /// resuming reader receives them: by capture session, then `seq`, then
    /// write time (a record without a number after the numbered ones of its
    /// capture session).
    pub async fn session_records(
        &self,
        org_id: &str,
        ah_session_id: &str,
    ) -> Result<Vec<StoredUsageRecord>> {
        let sql = portable(
            self.pool,
            &format!(
                "SELECT {COLUMNS} FROM llm_proxy_usage_records \
                 WHERE org_id = ? AND ah_session_id = ? \
                 ORDER BY capture_session_id, CASE WHEN seq IS NULL THEN 1 ELSE 0 END, seq, \
                          written_at_ms, request_id"
            ),
        )
        .await?;
        let rows = sqlx::query(&sql).bind(org_id).bind(ah_session_id).fetch_all(self.pool).await?;
        rows.iter()
            .map(|row| {
                Ok(StoredUsageRecord {
                    org_id: row.try_get("org_id")?,
                    ah_session_id: row.try_get("ah_session_id")?,
                    request_id: row.try_get("request_id")?,
                    seq: row.try_get("seq")?,
                    capture_session_id: row.try_get("capture_session_id")?,
                    user_id: row.try_get("user_id")?,
                    device_id: row.try_get("device_id")?,
                    record_json: row.try_get("record_json")?,
                    written_at_ms: row.try_get("written_at_ms")?,
                })
            })
            .collect()
    }

    /// Delete every record written before `before_ms` (the retention sweep);
    /// the number deleted.
    pub async fn delete_written_before(&self, before_ms: i64) -> Result<u64> {
        let sql = portable(
            self.pool,
            "DELETE FROM llm_proxy_usage_records WHERE written_at_ms < ?",
        )
        .await?;
        let done = sqlx::query(&sql).bind(before_ms).execute(self.pool).await?;
        Ok(done.rows_affected())
    }

    /// Delete every record of `ah_session_id` in `org_id` (the session was
    /// deleted); the number deleted.
    pub async fn delete_session(&self, org_id: &str, ah_session_id: &str) -> Result<u64> {
        let sql = portable(
            self.pool,
            "DELETE FROM llm_proxy_usage_records WHERE org_id = ? AND ah_session_id = ?",
        )
        .await?;
        let done = sqlx::query(&sql).bind(org_id).bind(ah_session_id).execute(self.pool).await?;
        Ok(done.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    //! Real SQLite through the migrated schema; no stand-ins.

    use super::*;

    fn record(session: &str, request: &str, capture: &str, seq: Option<i64>) -> StoredUsageRecord {
        StoredUsageRecord {
            org_id: crate::DEFAULT_TENANT_ID.to_string(),
            ah_session_id: session.to_string(),
            request_id: request.to_string(),
            seq,
            capture_session_id: capture.to_string(),
            user_id: Some("alice".to_string()),
            device_id: "d1".to_string(),
            record_json: format!("{{\"requestId\":\"{request}\"}}"),
            written_at_ms: 1_000,
        }
    }

    async fn insert(pool: &AnyPool, records: &[StoredUsageRecord]) -> Vec<(String, String)> {
        let mut tx = pool.begin().await.expect("begin");
        let added = ProxyUsageRecordStore::insert_new(&mut tx, records).await.expect("insert");
        tx.commit().await.expect("commit");
        added
    }

    fn requests(rows: &[StoredUsageRecord]) -> Vec<&str> {
        rows.iter().map(|row| row.request_id.as_str()).collect()
    }

    /// One batched statement adds the new rows and names them; a re-post
    /// of rows that exist adds none and names none, and a batch mixing both
    /// names only the new one.
    #[tokio::test]
    async fn an_insert_names_only_the_rows_it_added() {
        let db = crate::Database::open_in_memory().await.expect("db");
        let three: Vec<_> =
            (1..=3).map(|n| record("s1", &format!("r{n}"), "cs1", Some(n))).collect();
        let added = insert(db.pool(), &three).await;
        assert_eq!(added.len(), 3);
        assert!(
            insert(db.pool(), &three).await.is_empty(),
            "a re-post adds nothing"
        );
        let mixed = vec![three[0].clone(), record("s1", "r4", "cs1", Some(4))];
        assert_eq!(
            insert(db.pool(), &mixed).await,
            vec![("s1".to_string(), "r4".to_string())]
        );
        let store = ProxyUsageRecordStore::new(db.pool());
        assert_eq!(
            store.session_records(crate::DEFAULT_TENANT_ID, "s1").await.unwrap().len(),
            4
        );
    }

    /// A transaction that is not committed leaves no row.
    #[tokio::test]
    async fn an_uncommitted_insert_leaves_no_row() {
        let db = crate::Database::open_in_memory().await.expect("db");
        let mut tx = db.pool().begin().await.expect("begin");
        let added =
            ProxyUsageRecordStore::insert_new(&mut tx, &[record("s1", "r1", "cs1", Some(1))])
                .await
                .expect("insert");
        assert_eq!(
            added.len(),
            1,
            "vacuity guard: the row was written in the transaction"
        );
        drop(tx);
        let store = ProxyUsageRecordStore::new(db.pool());
        assert!(store.session_records(crate::DEFAULT_TENANT_ID, "s1").await.unwrap().is_empty());
    }

    /// A session's rows come back by capture session, then `seq`, an
    /// unnumbered record after the numbered ones; other sessions' rows do not.
    #[tokio::test]
    async fn a_sessions_rows_come_back_in_reading_order() {
        let db = crate::Database::open_in_memory().await.expect("db");
        insert(
            db.pool(),
            &[
                record("s1", "b2", "csB", Some(2)),
                record("s1", "a-none", "csA", None),
                record("s1", "a2", "csA", Some(2)),
                record("s2", "other", "csA", Some(1)),
                record("s1", "a1", "csA", Some(1)),
                record("s1", "b1", "csB", Some(1)),
            ],
        )
        .await;
        let store = ProxyUsageRecordStore::new(db.pool());
        let rows = store.session_records(crate::DEFAULT_TENANT_ID, "s1").await.unwrap();
        assert_eq!(requests(&rows), ["a1", "a2", "a-none", "b1", "b2"]);
        assert_eq!(
            rows[0],
            record("s1", "a1", "csA", Some(1)),
            "a row round-trips"
        );
    }

    /// The retention sweep deletes by write time, and a session's delete
    /// removes its rows alone.
    #[tokio::test]
    async fn the_sweep_and_a_session_delete_remove_their_rows() {
        let db = crate::Database::open_in_memory().await.expect("db");
        let mut old = record("s1", "old", "cs1", Some(1));
        old.written_at_ms = 100;
        let mut new = record("s1", "new", "cs1", Some(2));
        new.written_at_ms = 300;
        insert(db.pool(), &[old, new, record("s2", "x", "cs2", Some(1))]).await;
        let store = ProxyUsageRecordStore::new(db.pool());
        assert_eq!(store.delete_written_before(200).await.unwrap(), 1);
        let rows = store.session_records(crate::DEFAULT_TENANT_ID, "s1").await.unwrap();
        assert_eq!(requests(&rows), ["new"]);
        assert_eq!(
            store.delete_session(crate::DEFAULT_TENANT_ID, "s1").await.unwrap(),
            1
        );
        assert!(store.session_records(crate::DEFAULT_TENANT_ID, "s1").await.unwrap().is_empty());
        assert_eq!(
            store.session_records(crate::DEFAULT_TENANT_ID, "s2").await.unwrap().len(),
            1,
            "another session's rows stay"
        );
    }
}
