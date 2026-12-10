// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's call records (`voice_call_records`, migration
//! `20261209180000_voice_call_records`; `specs/Voice-Channel.md` § The
//! Prepared Call; `specs/REST-Service/API.md`
//! `GET /api/v1/voice/call-records`).
//!
//! One row per call request or urgent call, keyed by its organization and its
//! ring id. The hub keeps the ring and the call in memory and writes the whole
//! record here on every change ([`CallRecordStore::upsert`]), so the record
//! outlives a restart; the call history reads it back
//! ([`CallRecordStore::list_since`]). The decisions, verdicts and origin are
//! JSON documents the REST server owns; this store keeps them opaque.
//!
//! On hosted PostgreSQL the table is under forced row-level security keyed by
//! `org_id`, so a store built with [`CallRecordStore::for_database`] runs every
//! statement in the owning organization's signed tenant transaction
//! ([`crate::Database::begin_tenant_tx`]); on SQLite that is an ordinary
//! transaction.

use sqlx::{Any, AnyPool, Row};

use crate::Result;
use crate::dialect::portable_conn;

/// The most records one read returns.
pub const MAX_CALL_RECORDS_PER_READ: i64 = 500;

/// One call record, as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredCallRecord {
    /// The owning organization.
    pub org_id: String,
    /// The call request's or urgent call's id (its ring id).
    pub record_id: String,
    /// `call_request` or `urgent_call`.
    pub kind: String,
    /// The call the answer opened.
    pub call_id: Option<String>,
    pub title: String,
    /// How the ring ended; `None` while it rings.
    pub outcome: Option<String>,
    /// The label of the surface that gave the winning response.
    pub answered_on: Option<String>,
    /// Why the answered call ended.
    pub end_reason: Option<String>,
    /// The origin, as JSON.
    pub origin_json: Option<String>,
    /// The decisions, a JSON array.
    pub decisions_json: String,
    /// The verdicts, a JSON array.
    pub verdicts_json: String,
    /// The ring's details, a JSON object: `situation`, and for an urgent call
    /// `reason`, `urgency` and `whyNow` (migration
    /// `20261210070000_voice_call_record_details`).
    pub details_json: String,
    /// The user's "was this urgent?" mark of an urgent call (`yes` or `no`).
    /// Written only by [`CallRecordStore::set_urgent_mark`]: a whole-record
    /// write inserts it but never changes it, so a later write keeps the mark.
    pub urgent_mark: Option<String>,
    /// The call's spoken turns, a JSON array of `role`, `turn` and `text`
    /// (migration `20261210110000_voice_call_record_transcript`).
    pub transcript_json: String,
    /// Unix milliseconds.
    pub rang_at_ms: i64,
    pub answered_at_ms: Option<i64>,
    pub ended_at_ms: Option<i64>,
    pub updated_at_ms: i64,
}

/// Access to `voice_call_records`.
#[derive(Clone, Copy)]
pub struct CallRecordStore<'a> {
    pool: &'a AnyPool,
    database: Option<&'a crate::Database>,
}

impl std::fmt::Debug for CallRecordStore<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallRecordStore")
            .field("signed", &self.database.is_some())
            .finish()
    }
}

const COLUMNS: &str = "org_id, record_id, kind, call_id, title, outcome, answered_on, \
     end_reason, origin_json, decisions_json, verdicts_json, rang_at_ms, answered_at_ms, \
     ended_at_ms, updated_at_ms, details_json, urgent_mark, transcript_json";

impl<'a> CallRecordStore<'a> {
    /// A store over `pool`, unsigned: for the local SQLite database only (a
    /// hosted PostgreSQL pool sees no row through it).
    pub fn new(pool: &'a AnyPool) -> Self {
        Self {
            pool,
            database: None,
        }
    }

    /// A store over `database` that runs each statement in the owning
    /// organization's signed tenant transaction, which hosted PostgreSQL's
    /// forced row-level security requires.
    pub fn for_database(database: &'a crate::Database) -> Self {
        Self {
            pool: database.pool(),
            database: Some(database),
        }
    }

    async fn begin_operation(&self, org_id: &str) -> Result<sqlx::Transaction<'a, Any>> {
        match self.database {
            Some(database) => database.begin_tenant_tx(org_id).await,
            None => Ok(self.pool.begin().await?),
        }
    }

    /// Writes `record` whole: inserts it, or replaces every column but its key
    /// and `rang_at_ms` (when it started ringing does not change). A write
    /// older than the stored one (`updated_at_ms`) is ignored, so two writers
    /// of the same record keep the newer.
    pub async fn upsert(&self, record: &StoredCallRecord) -> Result<()> {
        let mut tx = self.begin_operation(&record.org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "INSERT INTO voice_call_records ({COLUMNS}) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (org_id, record_id) DO UPDATE SET \
                   kind = excluded.kind, call_id = excluded.call_id, title = excluded.title, \
                   outcome = excluded.outcome, answered_on = excluded.answered_on, \
                   end_reason = excluded.end_reason, origin_json = excluded.origin_json, \
                   decisions_json = excluded.decisions_json, \
                   verdicts_json = excluded.verdicts_json, \
                   details_json = excluded.details_json, \
                   transcript_json = excluded.transcript_json, \
                   answered_at_ms = excluded.answered_at_ms, \
                   ended_at_ms = excluded.ended_at_ms, updated_at_ms = excluded.updated_at_ms \
                 WHERE voice_call_records.updated_at_ms <= excluded.updated_at_ms"
            ),
        );
        sqlx::query(&sql)
            .bind(&record.org_id)
            .bind(&record.record_id)
            .bind(&record.kind)
            .bind(&record.call_id)
            .bind(&record.title)
            .bind(&record.outcome)
            .bind(&record.answered_on)
            .bind(&record.end_reason)
            .bind(&record.origin_json)
            .bind(&record.decisions_json)
            .bind(&record.verdicts_json)
            .bind(record.rang_at_ms)
            .bind(record.answered_at_ms)
            .bind(record.ended_at_ms)
            .bind(record.updated_at_ms)
            .bind(&record.details_json)
            .bind(&record.urgent_mark)
            .bind(&record.transcript_json)
            .execute(tx.as_mut())
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The organization's records that started ringing at or after
    /// `since_ms`, newest first, at most `limit` (capped at
    /// [`MAX_CALL_RECORDS_PER_READ`]).
    pub async fn list_since(
        &self,
        org_id: &str,
        since_ms: i64,
        limit: i64,
    ) -> Result<Vec<StoredCallRecord>> {
        let limit = limit.clamp(1, MAX_CALL_RECORDS_PER_READ);
        let mut tx = self.begin_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!(
                "SELECT {COLUMNS} FROM voice_call_records \
                 WHERE org_id = ? AND rang_at_ms >= ? \
                 ORDER BY rang_at_ms DESC, record_id DESC LIMIT ?"
            ),
        );
        let rows = sqlx::query(&sql)
            .bind(org_id)
            .bind(since_ms)
            .bind(limit)
            .fetch_all(tx.as_mut())
            .await?;
        tx.commit().await?;
        rows.iter().map(from_row).collect()
    }

    /// Sets the "was this urgent?" mark of `org_id`'s urgent call `record_id`;
    /// `false` when it has no such urgent call. The caller checks the value.
    pub async fn set_urgent_mark(&self, org_id: &str, record_id: &str, mark: &str) -> Result<bool> {
        let mut tx = self.begin_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            "UPDATE voice_call_records SET urgent_mark = ? \
             WHERE org_id = ? AND record_id = ? AND kind = 'urgent_call'",
        );
        let changed = sqlx::query(&sql)
            .bind(mark)
            .bind(org_id)
            .bind(record_id)
            .execute(tx.as_mut())
            .await?
            .rows_affected();
        tx.commit().await?;
        Ok(changed > 0)
    }

    /// The record `record_id` of `org_id`, if any.
    pub async fn get(&self, org_id: &str, record_id: &str) -> Result<Option<StoredCallRecord>> {
        let mut tx = self.begin_operation(org_id).await?;
        let sql = portable_conn(
            tx.as_mut(),
            &format!("SELECT {COLUMNS} FROM voice_call_records WHERE org_id = ? AND record_id = ?"),
        );
        let row = sqlx::query(&sql)
            .bind(org_id)
            .bind(record_id)
            .fetch_optional(tx.as_mut())
            .await?;
        tx.commit().await?;
        row.as_ref().map(from_row).transpose()
    }
}

fn from_row(row: &sqlx::any::AnyRow) -> Result<StoredCallRecord> {
    Ok(StoredCallRecord {
        org_id: row.try_get("org_id")?,
        record_id: row.try_get("record_id")?,
        kind: row.try_get("kind")?,
        call_id: row.try_get("call_id")?,
        title: row.try_get("title")?,
        outcome: row.try_get("outcome")?,
        answered_on: row.try_get("answered_on")?,
        end_reason: row.try_get("end_reason")?,
        origin_json: row.try_get("origin_json")?,
        decisions_json: row.try_get("decisions_json")?,
        verdicts_json: row.try_get("verdicts_json")?,
        rang_at_ms: row.try_get("rang_at_ms")?,
        answered_at_ms: row.try_get("answered_at_ms")?,
        ended_at_ms: row.try_get("ended_at_ms")?,
        updated_at_ms: row.try_get("updated_at_ms")?,
        details_json: row.try_get("details_json")?,
        urgent_mark: row.try_get("urgent_mark")?,
        transcript_json: row.try_get("transcript_json")?,
    })
}
