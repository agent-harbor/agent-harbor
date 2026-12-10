// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Recording summaries (`specs/Session-Activity-States.md` § "Recording
//! summaries are kept as recordings are written"; migration
//! `20261111000100_recording_summaries`; agent-harbor#673).
//!
//! One row per session that has an `events.ahr`: the fold the session list
//! and the inbox project from the recording, and where in the recording the
//! fold stopped. The REST server's maintainer
//! (`ah_rest_server::recording_summaries`) writes them as recordings are
//! written and decides what the fold holds; this module only stores it.
//!
//! Only a single-user server keeps these rows, so every function runs on the
//! pool of the local database, outside any tenant transaction, except
//! [`RecordingSummaries::delete_on`], which a re-import runs in the
//! transaction that truncates the recording.

use sqlx::Row;

use crate::dialect::{portable, portable_conn};

/// One stored summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingSummaryRecord {
    pub session_id: String,
    /// The version of the fold's rules that wrote the row.
    pub fold_version: i64,
    /// The identity of the recording file folded (device and inode, or
    /// volume and file id), as the maintainer encodes it.
    pub file_identity: String,
    /// The recording's first bytes when it was folded.
    pub head_bytes: Vec<u8>,
    /// The bytes just before [`Self::folded_offset`].
    pub boundary_bytes: Vec<u8>,
    /// The end of the last complete block folded.
    pub folded_offset: i64,
    /// Whether the block at [`Self::folded_offset`] could not be decoded.
    pub stalled: bool,
    /// The recording's length when it was folded.
    pub recording_len: i64,
    /// The recording's modification time when it was folded, in
    /// milliseconds since the epoch.
    pub recording_modified_ms: i64,
    /// The agent events of every kind folded.
    pub agent_event_count: i64,
    pub status: Option<String>,
    pub status_at: Option<String>,
    pub started_at: Option<String>,
    pub latest_event_at: Option<String>,
    pub task_prompt: Option<String>,
    pub first_prompt_title: Option<String>,
    /// The JSON of the rest of the fold.
    pub fold_state: String,
    /// The JSON of the session's usage fold (its list cost, and the file
    /// identity and offset it was folded to), as the maintainer encodes it;
    /// `None` until the maintainer folds the recording's usage. Not part of
    /// [`Self::fold_state`], whose shape is pinned to the fold version.
    pub usage_fold: Option<String>,
    /// The JSON of the session's recent usage request ids, at the position of
    /// [`Self::usage_fold`]. Write-only here: an upsert with `Some` writes it
    /// and one with `None` keeps the stored one (it changes only when a fold
    /// counts a usage record). [`RecordingSummaries::get`] never reads it
    /// (`None`); [`RecordingSummaries::usage_window`] does.
    pub usage_window: Option<String>,
    /// When the recording last grew: the newest AHR record header time the
    /// fold has read, RFC 3339 (the session's `updatedAt`). A fold resumed
    /// from the row carries it on; one that starts the file again starts it
    /// again. `None` for a row folded before this column, which the backfill
    /// fills with the row's `recording_modified_ms`
    /// ([`RecordingSummaries::missing_latest_record_at`]).
    pub latest_record_at: Option<String>,
}

impl RecordingSummaryRecord {
    /// Whether the row summarizes its recording: it is not stopped at an
    /// undecodable block, and it folded at least one agent event.
    pub fn is_listable(&self) -> bool {
        !self.stalled && self.agent_event_count > 0
    }
}

/// What the backfill compares a recording with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingSummaryPosition {
    pub session_id: String,
    pub fold_version: i64,
    pub file_identity: String,
    pub recording_len: i64,
    pub recording_modified_ms: i64,
}

/// The `recording_summaries` table.
pub struct RecordingSummaries;

/// A row's usage fold beside the position of the row's own fold
/// ([`RecordingSummaries::usage_folds`]): the usage fold is current when it
/// names the same file identity and offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingUsageFold {
    pub session_id: String,
    pub file_identity: String,
    pub folded_offset: i64,
    pub usage_fold: Option<String>,
}

const COLUMNS: &str = "session_id, fold_version, file_identity, head_bytes, boundary_bytes, \
     folded_offset, stalled, recording_len, recording_modified_ms, agent_event_count, status, \
     status_at, started_at, latest_event_at, task_prompt, first_prompt_title, fold_state, \
     usage_fold, latest_record_at";

/// The columns [`RecordingSummaries::listed`] reads: [`COLUMNS`] without the
/// usage fold, which a session list never reads (its cost comes from
/// `usage_folds`, for the page only).
const LISTED_COLUMNS: &str = "session_id, fold_version, file_identity, head_bytes, \
     boundary_bytes, folded_offset, stalled, recording_len, recording_modified_ms, \
     agent_event_count, status, status_at, started_at, latest_event_at, task_prompt, \
     first_prompt_title, fold_state, latest_record_at";

/// The listable rows: [`RecordingSummaryRecord::is_listable`].
const LISTABLE: &str = "stalled = 0 AND agent_event_count > 0";

/// Ids per `IN (...)` statement, under SQLite's oldest bound-parameter limit.
const IDS_PER_STATEMENT: usize = 500;

impl RecordingSummaries {
    fn map(row: &sqlx::any::AnyRow) -> crate::Result<RecordingSummaryRecord> {
        Self::map_columns(row, true)
    }

    /// [`Self::map`] of a row read with or without its `usage_fold` column.
    fn map_columns(
        row: &sqlx::any::AnyRow,
        with_usage_fold: bool,
    ) -> crate::Result<RecordingSummaryRecord> {
        Ok(RecordingSummaryRecord {
            session_id: row.try_get("session_id")?,
            fold_version: row.try_get("fold_version")?,
            file_identity: row.try_get("file_identity")?,
            head_bytes: row.try_get("head_bytes")?,
            boundary_bytes: row.try_get("boundary_bytes")?,
            folded_offset: row.try_get("folded_offset")?,
            stalled: row.try_get::<i64, _>("stalled")? != 0,
            recording_len: row.try_get("recording_len")?,
            recording_modified_ms: row.try_get("recording_modified_ms")?,
            agent_event_count: row.try_get("agent_event_count")?,
            status: row.try_get("status")?,
            status_at: row.try_get("status_at")?,
            started_at: row.try_get("started_at")?,
            latest_event_at: row.try_get("latest_event_at")?,
            task_prompt: row.try_get("task_prompt")?,
            first_prompt_title: row.try_get("first_prompt_title")?,
            fold_state: row.try_get("fold_state")?,
            usage_fold: if with_usage_fold {
                row.try_get("usage_fold")?
            } else {
                None
            },
            usage_window: None,
            latest_record_at: row.try_get("latest_record_at")?,
        })
    }

    /// The row of `session_id`, listable or not.
    pub async fn get(
        pool: &sqlx::AnyPool,
        session_id: &str,
    ) -> crate::Result<Option<RecordingSummaryRecord>> {
        let sql = portable(
            pool,
            &format!("SELECT {COLUMNS} FROM recording_summaries WHERE session_id = ?"),
        )
        .await?;
        let row = sqlx::query(&sql).bind(session_id).fetch_optional(pool).await?;
        row.as_ref().map(Self::map).transpose()
    }

    /// Up to `limit` rows without a `latest_record_at` yet (folded before
    /// the column), each with its `recording_modified_ms`: when its file was
    /// last written, which the backfill fills it with
    /// ([`Self::fill_latest_record_at`]). Newest recordings first.
    pub async fn missing_latest_record_at(
        pool: &sqlx::AnyPool,
        limit: i64,
    ) -> crate::Result<Vec<(String, i64)>> {
        let sql = portable(
            pool,
            "SELECT session_id, recording_modified_ms FROM recording_summaries \
             WHERE latest_record_at IS NULL ORDER BY recording_modified_ms DESC LIMIT ?",
        )
        .await?;
        let rows = sqlx::query(&sql).bind(limit).fetch_all(pool).await?;
        rows.iter()
            .map(|row| {
                Ok((
                    row.try_get::<String, _>("session_id")?,
                    row.try_get::<i64, _>("recording_modified_ms")?,
                ))
            })
            .collect()
    }

    /// The row's `latest_record_at` alone (a show reads only it), `None`
    /// without a row or a value.
    pub async fn latest_record_at_of(
        pool: &sqlx::AnyPool,
        session_id: &str,
    ) -> crate::Result<Option<String>> {
        let sql = portable(
            pool,
            "SELECT latest_record_at FROM recording_summaries WHERE session_id = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(session_id).fetch_optional(pool).await?;
        Ok(match row {
            Some(row) => row.try_get::<Option<String>, _>("latest_record_at")?,
            None => None,
        })
    }

    /// Set the row's `latest_record_at` to `at` (RFC 3339) while it has none:
    /// a fold that wrote one since is newer and is kept. Returns whether it
    /// was set.
    pub async fn fill_latest_record_at(
        pool: &sqlx::AnyPool,
        session_id: &str,
        at: &str,
    ) -> crate::Result<bool> {
        let sql = portable(
            pool,
            "UPDATE recording_summaries SET latest_record_at = ? \
             WHERE session_id = ? AND latest_record_at IS NULL",
        )
        .await?;
        let done = sqlx::query(&sql).bind(at).bind(session_id).execute(pool).await?;
        Ok(done.rows_affected() > 0)
    }

    /// The recording's modification time (`recording_modified_ms`) of
    /// `session_id`'s row, without the rest of it (its fold state can be
    /// large): the cache-warmth tracker's last activity of an open session
    /// (production 0.6.18 HF-cold-open).
    pub async fn modified_ms_of(
        pool: &sqlx::AnyPool,
        session_id: &str,
    ) -> crate::Result<Option<i64>> {
        let sql = portable(
            pool,
            "SELECT recording_modified_ms FROM recording_summaries WHERE session_id = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(session_id).fetch_optional(pool).await?;
        Ok(row.map(|row| row.try_get::<i64, _>("recording_modified_ms")).transpose()?)
    }

    /// The recording's length in bytes (`recording_len`) of `session_id`'s
    /// row, without the rest of it: how large a whole-history read of the
    /// session will be, read before it (production 0.6.18 HF-hydrate-bound).
    pub async fn recording_len_of(
        pool: &sqlx::AnyPool,
        session_id: &str,
    ) -> crate::Result<Option<i64>> {
        let sql = portable(
            pool,
            "SELECT recording_len FROM recording_summaries WHERE session_id = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(session_id).fetch_optional(pool).await?;
        Ok(row.map(|row| row.try_get::<i64, _>("recording_len")).transpose()?)
    }

    /// The listable rows of `session_ids`, in no particular order.
    pub async fn listable(
        pool: &sqlx::AnyPool,
        session_ids: &[String],
    ) -> crate::Result<Vec<RecordingSummaryRecord>> {
        Self::listable_columns(pool, session_ids, COLUMNS, true).await
    }

    /// [`Self::listable`] for a session list: the same rows, without their
    /// usage folds (`usage_fold` is `None`), which a list never reads and which
    /// it would otherwise copy for every row (25.3 / 0.6.18, 2026-11-30).
    pub async fn listed(
        pool: &sqlx::AnyPool,
        session_ids: &[String],
    ) -> crate::Result<Vec<RecordingSummaryRecord>> {
        Self::listable_columns(pool, session_ids, LISTED_COLUMNS, false).await
    }

    async fn listable_columns(
        pool: &sqlx::AnyPool,
        session_ids: &[String],
        columns: &str,
        with_usage_fold: bool,
    ) -> crate::Result<Vec<RecordingSummaryRecord>> {
        let mut records = Vec::new();
        for chunk in session_ids.chunks(IDS_PER_STATEMENT) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = portable(
                pool,
                &format!(
                    "SELECT {columns} FROM recording_summaries \
                     WHERE {LISTABLE} AND session_id IN ({placeholders})"
                ),
            )
            .await?;
            let mut query = sqlx::query(&sql);
            for session_id in chunk {
                query = query.bind(session_id);
            }
            for row in query.fetch_all(pool).await? {
                records.push(Self::map_columns(&row, with_usage_fold)?);
            }
        }
        Ok(records)
    }

    /// The ids of the listable rows, newest recording first (by the
    /// modification time at the fold, then by id): those whose recording
    /// was modified at or after `modified_since_ms` when it is given, at most
    /// `limit` when it is given.
    pub async fn listable_ids(
        pool: &sqlx::AnyPool,
        modified_since_ms: Option<i64>,
        limit: Option<usize>,
    ) -> crate::Result<Vec<String>> {
        let since = if modified_since_ms.is_some() {
            " AND recording_modified_ms >= ?"
        } else {
            ""
        };
        let limit = limit
            .map(|limit| format!(" LIMIT {}", i64::try_from(limit).unwrap_or(i64::MAX)))
            .unwrap_or_default();
        let sql = portable(
            pool,
            &format!(
                "SELECT session_id FROM recording_summaries WHERE {LISTABLE}{since} \
                 ORDER BY recording_modified_ms DESC, session_id{limit}"
            ),
        )
        .await?;
        let mut query = sqlx::query(&sql);
        if let Some(since) = modified_since_ms {
            query = query.bind(since);
        }
        query
            .fetch_all(pool)
            .await?
            .iter()
            .map(|row| row.try_get::<String, _>("session_id").map_err(Into::into))
            .collect()
    }

    /// The position of every row, for the backfill.
    pub async fn positions(pool: &sqlx::AnyPool) -> crate::Result<Vec<RecordingSummaryPosition>> {
        let rows = sqlx::query(
            "SELECT session_id, fold_version, file_identity, recording_len, \
             recording_modified_ms FROM recording_summaries",
        )
        .fetch_all(pool)
        .await?;
        rows.iter()
            .map(|row| {
                Ok(RecordingSummaryPosition {
                    session_id: row.try_get("session_id")?,
                    fold_version: row.try_get("fold_version")?,
                    file_identity: row.try_get("file_identity")?,
                    recording_len: row.try_get("recording_len")?,
                    recording_modified_ms: row.try_get("recording_modified_ms")?,
                })
            })
            .collect()
    }

    /// Write `record` as `org_id`'s, replacing the session's row, in one
    /// statement.
    pub async fn upsert(
        pool: &sqlx::AnyPool,
        org_id: &str,
        record: &RecordingSummaryRecord,
    ) -> crate::Result<()> {
        let mut conn = pool.acquire().await?;
        Self::upsert_in_tx(&mut conn, org_id, record).await
    }

    /// [`Self::upsert`] on the caller's connection, inside its transaction:
    /// the REST server's maintainer writes a recording's summary and the
    /// session's wait-state row, both advanced from the same blocks, in one
    /// transaction, so neither can be ahead of the other.
    pub async fn upsert_in_tx(
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        record: &RecordingSummaryRecord,
    ) -> crate::Result<()> {
        let now = crate::db_time::db_now_conn(conn).await?;
        let sql = portable_conn(
            conn,
            &format!(
                "INSERT INTO recording_summaries ({COLUMNS}, usage_window, org_id, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (session_id) DO UPDATE SET \
                 fold_version = excluded.fold_version, \
                 file_identity = excluded.file_identity, \
                 head_bytes = excluded.head_bytes, \
                 boundary_bytes = excluded.boundary_bytes, \
                 folded_offset = excluded.folded_offset, \
                 stalled = excluded.stalled, \
                 recording_len = excluded.recording_len, \
                 recording_modified_ms = excluded.recording_modified_ms, \
                 agent_event_count = excluded.agent_event_count, \
                 status = excluded.status, \
                 status_at = excluded.status_at, \
                 started_at = excluded.started_at, \
                 latest_event_at = excluded.latest_event_at, \
                 task_prompt = excluded.task_prompt, \
                 first_prompt_title = excluded.first_prompt_title, \
                 fold_state = excluded.fold_state, \
                 usage_fold = excluded.usage_fold, \
                 latest_record_at = excluded.latest_record_at, \
                 usage_window = COALESCE(excluded.usage_window, recording_summaries.usage_window), \
                 org_id = excluded.org_id, \
                 updated_at = excluded.updated_at"
            ),
        );
        sqlx::query(&sql)
            .bind(&record.session_id)
            .bind(record.fold_version)
            .bind(&record.file_identity)
            .bind(&record.head_bytes)
            .bind(&record.boundary_bytes)
            .bind(record.folded_offset)
            .bind(i64::from(record.stalled))
            .bind(record.recording_len)
            .bind(record.recording_modified_ms)
            .bind(record.agent_event_count)
            .bind(&record.status)
            .bind(&record.status_at)
            .bind(&record.started_at)
            .bind(&record.latest_event_at)
            .bind(&record.task_prompt)
            .bind(&record.first_prompt_title)
            .bind(&record.fold_state)
            .bind(&record.usage_fold)
            .bind(&record.latest_record_at)
            .bind(&record.usage_window)
            .bind(org_id)
            .bind(&now)
            .execute(&mut *conn)
            .await?;
        Ok(())
    }

    /// Remove the row of `session_id`, if any.
    /// `session_id`'s usage window ([`RecordingSummaryRecord::usage_window`]):
    /// read by a fold that resumes a session's usage without it in memory.
    pub async fn usage_window(
        pool: &sqlx::AnyPool,
        session_id: &str,
    ) -> crate::Result<Option<String>> {
        let sql = portable(
            pool,
            "SELECT usage_window FROM recording_summaries WHERE session_id = ?",
        )
        .await?;
        let row = sqlx::query(&sql).bind(session_id).fetch_optional(pool).await?;
        Ok(match row {
            Some(row) => row.try_get("usage_window")?,
            None => None,
        })
    }

    /// The usage folds of `session_ids`' rows, with each row's own position,
    /// in one statement per 500 ids: what a list page reads for its costs.
    /// A session with no row is absent.
    pub async fn usage_folds(
        pool: &sqlx::AnyPool,
        session_ids: &[String],
    ) -> crate::Result<Vec<RecordingUsageFold>> {
        let mut folds = Vec::new();
        for chunk in session_ids.chunks(IDS_PER_STATEMENT) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = portable(
                pool,
                &format!(
                    "SELECT session_id, file_identity, folded_offset, usage_fold \
                     FROM recording_summaries WHERE session_id IN ({placeholders})"
                ),
            )
            .await?;
            let mut query = sqlx::query(&sql);
            for session_id in chunk {
                query = query.bind(session_id);
            }
            for row in query.fetch_all(pool).await? {
                folds.push(RecordingUsageFold {
                    session_id: row.try_get("session_id")?,
                    file_identity: row.try_get("file_identity")?,
                    folded_offset: row.try_get("folded_offset")?,
                    usage_fold: row.try_get("usage_fold")?,
                });
            }
        }
        Ok(folds)
    }

    pub async fn delete(pool: &sqlx::AnyPool, session_id: &str) -> crate::Result<()> {
        let sql = portable(pool, "DELETE FROM recording_summaries WHERE session_id = ?").await?;
        sqlx::query(&sql).bind(session_id).execute(pool).await?;
        Ok(())
    }

    /// [`Self::delete`] on a caller's connection, in its transaction.
    pub async fn delete_on(conn: &mut sqlx::AnyConnection, session_id: &str) -> crate::Result<()> {
        let sql = portable_conn(conn, "DELETE FROM recording_summaries WHERE session_id = ?");
        sqlx::query(&sql).bind(session_id).execute(&mut *conn).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    const ORG: &str = crate::tenant::DEFAULT_TENANT_ID;

    fn record(session_id: &str, modified_ms: i64) -> RecordingSummaryRecord {
        RecordingSummaryRecord {
            session_id: session_id.to_string(),
            fold_version: 1,
            file_identity: "1:2".to_string(),
            head_bytes: vec![0xAA; 16],
            boundary_bytes: vec![0xBB; 16],
            folded_offset: 120,
            stalled: false,
            recording_len: 120,
            recording_modified_ms: modified_ms,
            agent_event_count: 3,
            status: Some("running".to_string()),
            status_at: Some("2026-11-11T10:00:00Z".to_string()),
            started_at: Some("2026-11-11T09:00:00Z".to_string()),
            latest_event_at: Some("2026-11-11T10:00:00Z".to_string()),
            task_prompt: Some("fix the list".to_string()),
            first_prompt_title: Some("fix the list".to_string()),
            fold_state: "{}".to_string(),
            usage_fold: None,
            usage_window: None,
            latest_record_at: None,
        }
    }

    /// A row reads back as written, a second write replaces it, the list
    /// order is newest recording first, and stalled or empty rows are not
    /// listable.
    #[tokio::test]
    async fn rows_round_trip_replace_and_list_newest_first() {
        let db = Database::open_in_memory().await.expect("database");
        let pool = db.pool();
        let first = record("s-1", 1_000);
        RecordingSummaries::upsert(pool, ORG, &first).await.expect("insert");
        assert_eq!(
            RecordingSummaries::get(pool, "s-1").await.expect("get"),
            Some(first.clone())
        );

        let grown = RecordingSummaryRecord {
            folded_offset: 240,
            recording_len: 240,
            status: Some("completed".to_string()),
            ..first
        };
        RecordingSummaries::upsert(pool, ORG, &grown).await.expect("replace");
        assert_eq!(
            RecordingSummaries::get(pool, "s-1").await.expect("get"),
            Some(grown)
        );

        RecordingSummaries::upsert(pool, ORG, &record("s-2", 3_000)).await.expect("s-2");
        RecordingSummaries::upsert(pool, ORG, &record("s-3", 2_000)).await.expect("s-3");
        let stalled = RecordingSummaryRecord {
            stalled: true,
            ..record("s-stalled", 4_000)
        };
        RecordingSummaries::upsert(pool, ORG, &stalled).await.expect("stalled");
        let empty = RecordingSummaryRecord {
            agent_event_count: 0,
            ..record("s-empty", 5_000)
        };
        RecordingSummaries::upsert(pool, ORG, &empty).await.expect("empty");

        assert_eq!(
            RecordingSummaries::listable_ids(pool, None, None).await.expect("ids"),
            ["s-2", "s-3", "s-1"]
        );
        assert_eq!(
            RecordingSummaries::listable_ids(pool, Some(2_000), Some(1)).await.expect("ids"),
            ["s-2"]
        );
        let ids = ["s-1", "s-stalled", "s-empty", "s-missing"].map(str::to_string);
        let listable = RecordingSummaries::listable(pool, &ids).await.expect("listable");
        assert_eq!(
            listable.iter().map(|row| row.session_id.as_str()).collect::<Vec<_>>(),
            ["s-1"]
        );
        // A list's read: the same rows, without the usage fold it never reads.
        let with_usage = RecordingSummaryRecord {
            usage_fold: Some(r#"{"offset":1}"#.to_string()),
            ..RecordingSummaries::get(pool, "s-1").await.expect("get").expect("s-1")
        };
        RecordingSummaries::upsert(pool, ORG, &with_usage).await.expect("usage fold");
        let listable = RecordingSummaries::listable(pool, &ids).await.expect("listable");
        assert!(
            listable[0].usage_fold.is_some(),
            "listable reads the usage fold"
        );
        let listed = RecordingSummaries::listed(pool, &ids).await.expect("listed");
        assert_eq!(
            listed,
            listable
                .iter()
                .map(|row| RecordingSummaryRecord {
                    usage_fold: None,
                    ..row.clone()
                })
                .collect::<Vec<_>>()
        );
        assert_eq!(
            RecordingSummaries::positions(pool).await.expect("positions").len(),
            5
        );

        // The usage window is written with `Some` and kept by an upsert
        // with `None`; `get` never reads it.
        let windowed = RecordingSummaryRecord {
            usage_window: Some(r#"[["req-1"]]"#.to_string()),
            ..record("s-3", 2_000)
        };
        RecordingSummaries::upsert(pool, ORG, &windowed).await.expect("window");
        RecordingSummaries::upsert(pool, ORG, &record("s-3", 2_500))
            .await
            .expect("keep");
        assert_eq!(
            RecordingSummaries::usage_window(pool, "s-3").await.expect("window"),
            windowed.usage_window
        );
        assert_eq!(
            RecordingSummaries::get(pool, "s-3")
                .await
                .expect("get")
                .map(|row| row.usage_window),
            Some(None)
        );
        RecordingSummaries::upsert(pool, ORG, &record("s-3", 2_000))
            .await
            .expect("restore");

        // The usage fold round-trips, and the list's batched read pairs it
        // with the row's own position.
        let with_usage = RecordingSummaryRecord {
            usage_fold: Some(r#"{"offset":120}"#.to_string()),
            ..record("s-2", 3_000)
        };
        RecordingSummaries::upsert(pool, ORG, &with_usage).await.expect("usage");
        assert_eq!(
            RecordingSummaries::get(pool, "s-2").await.expect("get"),
            Some(with_usage.clone())
        );
        let mut folds =
            RecordingSummaries::usage_folds(pool, &["s-2", "s-3", "s-missing"].map(str::to_string))
                .await
                .expect("usage folds");
        folds.sort_by(|left, right| left.session_id.cmp(&right.session_id));
        assert_eq!(
            folds,
            [
                RecordingUsageFold {
                    session_id: "s-2".to_string(),
                    file_identity: "1:2".to_string(),
                    folded_offset: 120,
                    usage_fold: with_usage.usage_fold.clone(),
                },
                RecordingUsageFold {
                    session_id: "s-3".to_string(),
                    file_identity: "1:2".to_string(),
                    folded_offset: 120,
                    usage_fold: None,
                },
            ]
        );

        RecordingSummaries::delete(pool, "s-1").await.expect("delete");
        assert_eq!(
            RecordingSummaries::get(pool, "s-1").await.expect("get"),
            None
        );
    }
}
