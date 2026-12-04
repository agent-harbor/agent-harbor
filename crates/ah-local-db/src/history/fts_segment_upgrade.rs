// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The upgrade of `history.sqlite`'s segment index from the previous segment
//! format to the current one while search stays available
//! (`specs/Encrypted-Chat-History-Database.md`, "Opening the store at
//! start", "A segment-format upgrade keeps search available"; operator
//! decision 2026-11-26).
//!
//! # The two formats
//!
//! Format 2 ([`PREVIOUS_FORMAT`]) and format 3
//! ([`super::segments::SEGMENT_FORMAT`]) differ in the word table only.
//! Format 2 kept one `history_words` row per segment, rowid `seg`, of the
//! segment's whole text ([`super::segments::render_segment`]); format 3 keeps
//! one row per text class of a segment, rowid `seg * 4 + class`
//! ([`super::segments::render_segment_words`]). `history_segments`, the
//! full-trigram table and the vocabulary are the same in both, so the upgrade
//! keeps them and rebuilds the word rows alone.
//!
//! # How a store is upgraded
//!
//! 1. **On open** ([`begin_upgrade`], one transaction): the format-2 word
//!    table is renamed [`PREVIOUS_WORDS`], an empty format-3 word table is
//!    created, `history_segments` gains its per-segment `format` column (2 for
//!    every row it holds), the store records format 3 and the marker
//!    [`META_UPGRADE`]. The open then returns: nothing is rebuilt before the
//!    store serves.
//! 2. **In the background** ([`upgrade_batch`], bounded transactions): the
//!    records (and adapter conversations) that still have format-2 segments
//!    are rebuilt one at a time: their format-3 word rows are written from
//!    their payload and their segments' `format` becomes 3. The work left is
//!    the set of format-2 segments itself, so a rebuild that stops (a crash,
//!    a short-lived process) resumes with the next batch, in this process or
//!    another. Once no format-2 segment is left, the previous word table and
//!    the marker are dropped in one transaction.
//! 3. **Every write** to a record that is still in format 2 rebuilds it first
//!    ([`super::fts_segments::delete_segments`], [`super::fts_segments::insert_segments`]),
//!    unless it removes every segment of the record, so no record is ever
//!    split across the two formats. New records are written in format 3.
//!
//! The format-2 rows of a record that has been rebuilt (or removed) are left
//! in [`PREVIOUS_WORDS`] until it is dropped: deleting them would render and
//! write a contentless `delete` per row and grow the table further, for rows
//! every read ignores. A read takes format-2 evidence only from segments
//! whose `format` is 2 ([`super::fts_lookup`]), so a stale row, or a segment
//! id reused by a format-3 segment, never counts.
//!
//! # Search during the window
//!
//! A search reads, in one read transaction (one snapshot, so a batch that
//! commits meanwhile cannot hide a record from both reads), the format-3 word
//! table for the format-3 segments and [`PREVIOUS_WORDS`] for the format-2
//! ones. The format-2 rows carry no text class, so a word they hold is
//! ranked as [`NEUTRAL_CLASSES`]. A record is in one format at a time, so it
//! is counted once, with its current evidence once it is rebuilt.
//!
//! This module is removed with the next format change: it reads format 2
//! only (the spec's "lifetime of the previous format's path").

use sqlx::{AnyConnection, Row as _};

use super::fts_segments::{self, meta_get, meta_set};
use super::segments::{
    ClassMask, HistoryIndexFeatures, SegmentRange, TextClass, render_segment, render_segment_words,
    render_text,
};
use crate::chat_history::session_index::IndexedTurnKind;
use crate::chat_history::{ChatHistoryResult, ChatTurn};

/// The segment format this build still serves beside the current one.
pub(crate) const PREVIOUS_FORMAT: u32 = 2;

/// The word table of the previous format, renamed when the upgrade begins.
pub(crate) const PREVIOUS_WORDS: &str = "history_words_v2";

/// The `history_meta` key present while the previous format's tables are
/// (`from=2`): the store-level marker of an upgrade in progress.
pub(crate) const META_UPGRADE: &str = "segment-index-upgrade";

/// The value [`META_UPGRADE`] holds.
fn upgrade_marker() -> String {
    format!("from={PREVIOUS_FORMAT}")
}

/// The index of the segments still in the previous format: what the
/// background rebuild reads its next records from, and what tells it that
/// none is left. Dropped with the previous word table.
const PREVIOUS_SEGMENTS_INDEX: &str = "CREATE INDEX IF NOT EXISTS idx_history_segments_previous \
     ON history_segments (session_id) WHERE format = 2";

/// The classes a word found in a format-2 row is ranked as: the row says the
/// segment holds the word but not in which kind of text, so it takes the
/// middle of the ranking's inputs (`chat_history::session_index::index_rank`):
/// below authored and created text, above the URL list. The same holds for
/// the whole query's phrase.
pub(crate) const NEUTRAL_CLASSES: ClassMask = TextClass::Observed.bit();

/// The most records one background rebuild transaction rebuilds.
pub(crate) const UPGRADE_BATCH_RECORDS: usize = 64;

/// The largest record the upgrade rebuilds (0.6.18 HF-history-wal), measured
/// by its stored payload frame, compressed (`length(payload_frame)`: SQLite
/// reads a blob's size from the row header, nothing is decoded). A record is
/// rebuilt in ONE transaction to keep it in one format at a time (module
/// docs, rule 3), so a giant record (production's 3-4 M-event sessions)
/// made one multi-gigabyte write transaction. It never committed before the
/// hub restarted, held `history.sqlite`'s write lock for the process's life,
/// and grew the WAL ~8.6 GiB/h. Records over this size are DEFERRED: the
/// background pass leaves them in the previous format (served by its word
/// table, kept while any is left), and a write to one keeps it there.
/// Bounded, resumable rebuilds of such records are a spec change for later.
pub(crate) const UPGRADE_RECORD_MAX_FRAME_BYTES: i64 = 8 << 20;

/// The limit in force ([`UPGRADE_RECORD_MAX_FRAME_BYTES`]; a test lowers it,
/// [`set_upgrade_record_max_frame_bytes_for_tests`], so a small fixture
/// counts as a giant).
static UPGRADE_RECORD_MAX: std::sync::atomic::AtomicI64 =
    std::sync::atomic::AtomicI64::new(UPGRADE_RECORD_MAX_FRAME_BYTES);

/// Whole-record rebuilds ([`upgrade_record`], one transaction each) this
/// process ran: the tests count them on the paths that must not run one.
static UPGRADE_RECORD_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Tests only: how many whole-record rebuilds ran (process-wide).
#[doc(hidden)]
pub fn whole_record_rebuilds_for_tests() -> u64 {
    UPGRADE_RECORD_CALLS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Tests only: the size above which a record is deferred (process-wide).
#[doc(hidden)]
pub fn set_upgrade_record_max_frame_bytes_for_tests(bytes: i64) {
    UPGRADE_RECORD_MAX.store(bytes, std::sync::atomic::Ordering::Relaxed);
}

/// The size above which a record is too large to index in one
/// transaction, by its stored payload frame: the upgrade defers it
/// ([`deferred_for_size`]) and so does a rebuild of the segment tables
/// (`fts_segments::reindex_record_batch`, 0.6.18 HF-reindex).
pub(crate) fn record_frame_limit() -> i64 {
    UPGRADE_RECORD_MAX.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether the record `key` is too large for the upgrade's one-transaction
/// rebuild ([`UPGRADE_RECORD_MAX_FRAME_BYTES`]). An adapter conversation (one
/// segment) never is.
pub(crate) async fn deferred_for_size(
    conn: &mut AnyConnection,
    key: &str,
) -> ChatHistoryResult<bool> {
    if fts_segments::conversation_id_of_key(key).is_some() {
        return Ok(false);
    }
    let size: Option<i64> =
        sqlx::query_scalar("SELECT length(payload_frame) FROM chat_sessions WHERE session_id = ?")
            .bind(key)
            .fetch_optional(&mut *conn)
            .await?
            .flatten();
    let limit = UPGRADE_RECORD_MAX.load(std::sync::atomic::Ordering::Relaxed);
    Ok(size.is_some_and(|size| size > limit))
}

/// Index the segment `seg` of a record kept in the previous format: its
/// format-2 word row (rowid `seg`, the segment's whole text), as the previous
/// format wrote it. The full-trigram row is written by the caller
/// (`fts_segments::index_text`, the same in both formats).
pub(crate) async fn insert_previous_word_row(
    conn: &mut AnyConnection,
    seg: i64,
    text: &super::segments::SegmentText,
) -> ChatHistoryResult<()> {
    sqlx::query(&format!(
        "INSERT INTO {PREVIOUS_WORDS} (rowid, title, body, parts) VALUES (?, ?, ?, ?)"
    ))
    .bind(seg)
    .bind(&text.title)
    .bind(&text.body)
    .bind(&text.parts)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// About the most payload bytes one background rebuild transaction renders.
const UPGRADE_BATCH_BYTES: usize = 4 * 1024 * 1024;

/// Whether an upgrade from the previous format is in progress on the store of
/// `conn` (its previous tables are present).
pub(crate) async fn upgrade_open(conn: &mut AnyConnection) -> ChatHistoryResult<bool> {
    Ok(meta_get(conn, META_UPGRADE).await?.is_some())
}

/// Give `history_segments` its per-segment `format` column when it has none
/// (a store written before segments carried their format): every row it
/// holds was written in `format`, the store's recorded format.
pub(crate) async fn ensure_format_column(
    conn: &mut AnyConnection,
    format: u32,
) -> ChatHistoryResult<()> {
    let has: i64 = sqlx::query(
        "SELECT COUNT(*) AS n FROM pragma_table_info('history_segments') WHERE name = 'format'",
    )
    .fetch_one(&mut *conn)
    .await?
    .try_get("n")?;
    if has == 0 {
        // A constant default: SQLite adds the column without rewriting a row
        // (<https://sqlite.org/lang_altertable.html#altertabaddcol>).
        sqlx::query(&format!(
            "ALTER TABLE history_segments ADD COLUMN format INTEGER NOT NULL DEFAULT {format}"
        ))
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Begin the upgrade of a store whose segment tables are in the previous
/// format with `features` (see the module documentation, step 1). Runs in
/// the caller's transaction.
pub(crate) async fn begin_upgrade(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
) -> ChatHistoryResult<()> {
    ensure_format_column(conn, PREVIOUS_FORMAT).await?;
    sqlx::query(&format!("DROP TABLE IF EXISTS {PREVIOUS_WORDS}"))
        .execute(&mut *conn)
        .await?;
    // FTS5 renames its shadow tables with it
    // (<https://sqlite.org/fts5.html>, the `xRename` method).
    sqlx::query(&format!(
        "ALTER TABLE history_words RENAME TO {PREVIOUS_WORDS}"
    ))
    .execute(&mut *conn)
    .await?;
    sqlx::query(PREVIOUS_SEGMENTS_INDEX).execute(&mut *conn).await?;
    for statement in fts_segments::schema_for(features) {
        sqlx::query(statement).execute(&mut *conn).await?;
    }
    meta_set(
        conn,
        fts_segments::META_SEGMENT_INDEX,
        &fts_segments::meta_value(features),
    )
    .await?;
    meta_set(conn, META_UPGRADE, &upgrade_marker()).await?;
    Ok(())
}

/// Drop what the previous format left (a full rebuild replaces every
/// table). Runs in the caller's transaction.
pub(crate) async fn drop_previous_tables(conn: &mut AnyConnection) -> ChatHistoryResult<()> {
    sqlx::query(&format!("DROP TABLE IF EXISTS {PREVIOUS_WORDS}"))
        .execute(&mut *conn)
        .await?;
    sqlx::query("DROP INDEX IF EXISTS idx_history_segments_previous")
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM history_meta WHERE key = ?")
        .bind(META_UPGRADE)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// The segments of `key` (a record id or an adapter conversation's segment
/// key) still in the previous format, with their turn ranges.
async fn previous_segments(
    conn: &mut AnyConnection,
    key: &str,
) -> ChatHistoryResult<Vec<(i64, SegmentRange)>> {
    let rows = sqlx::query(
        "SELECT seg, turn_start, turn_end FROM history_segments \
         WHERE session_id = ? AND format = 2 ORDER BY turn_start",
    )
    .bind(key)
    .fetch_all(&mut *conn)
    .await?;
    rows.iter()
        .map(|row| {
            let start: i64 = row.try_get("turn_start")?;
            let end: i64 = row.try_get("turn_end")?;
            Ok((
                row.try_get("seg")?,
                SegmentRange {
                    start: u32::try_from(start).unwrap_or(0),
                    end: u32::try_from(end).unwrap_or(0),
                },
            ))
        })
        .collect()
}

/// Whether `key` has a segment in the previous format.
pub(crate) async fn is_previous(conn: &mut AnyConnection, key: &str) -> ChatHistoryResult<bool> {
    Ok(sqlx::query(
        "SELECT 1 AS one FROM history_segments WHERE session_id = ? AND format = 2 LIMIT 1",
    )
    .bind(key)
    .fetch_optional(&mut *conn)
    .await?
    .is_some())
}

/// Rebuild the previous-format segments of the record `key` in the current
/// format, from `title`, `turns` and their `kinds`, the payload they were
/// indexed with: its current word rows written, its segments' format set.
/// The full-trigram rows and the vocabulary are the same in both formats and
/// stay. Returns how many segments were rebuilt.
pub(crate) async fn upgrade_record(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    key: &str,
    title: &str,
    turns: &[ChatTurn],
    kinds: &[IndexedTurnKind],
) -> ChatHistoryResult<usize> {
    UPGRADE_RECORD_CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let segments = previous_segments(conn, key).await?;
    for (seg, range) in &segments {
        let words = render_segment_words(title, turns, kinds, *range, features);
        fts_segments::insert_word_rows(conn, *seg, &words).await?;
        mark_current(conn, *seg).await?;
    }
    Ok(segments.len())
}

/// [`upgrade_record`] for an adapter conversation's segment (its title and
/// searchable body, one authored row).
pub(crate) async fn upgrade_conversation(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    key: &str,
    title: &str,
    body: &str,
) -> ChatHistoryResult<usize> {
    let segments = previous_segments(conn, key).await?;
    for (seg, _) in &segments {
        let words = [(TextClass::Authored, render_text(title, body, features))];
        fts_segments::insert_word_rows(conn, *seg, &words).await?;
        mark_current(conn, *seg).await?;
    }
    Ok(segments.len())
}

async fn mark_current(conn: &mut AnyConnection, seg: i64) -> ChatHistoryResult<()> {
    sqlx::query("UPDATE history_segments SET format = ? WHERE seg = ?")
        .bind(i64::from(super::segments::SEGMENT_FORMAT))
        .bind(seg)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// What one background rebuild transaction did ([`upgrade_batch`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SegmentUpgradeStep {
    /// Records and adapter conversations rebuilt.
    pub records: u64,
    /// Segments rebuilt.
    pub segments: u64,
    /// Records left in the previous format because they are too large to
    /// rebuild in one transaction ([`UPGRADE_RECORD_MAX_FRAME_BYTES`]).
    pub deferred: u64,
    /// Whether the pass is over: every record but the deferred ones is
    /// rebuilt. The previous format's tables are dropped only when no
    /// record is left in it (none deferred), or there was no upgrade.
    pub finished: bool,
}

/// One bounded transaction of the background rebuild, on the caller's
/// transaction: at most `max_records` of the records still in the previous
/// format, in id order, or, when none is left, the end of the upgrade.
pub(crate) async fn upgrade_batch(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    max_records: usize,
    after: Option<&str>,
) -> ChatHistoryResult<(SegmentUpgradeStep, Option<String>)> {
    let mut step = SegmentUpgradeStep::default();
    if !upgrade_open(conn).await? {
        step.finished = true;
        return Ok((step, None));
    }
    // From the key after the last one this pass took: a deferred record stays
    // in the previous format, so the pass must move past it, not find it again.
    let keys: Vec<String> = sqlx::query(
        "SELECT DISTINCT session_id FROM history_segments WHERE format = 2 AND session_id > ? \
         ORDER BY session_id LIMIT ?",
    )
    .bind(after.unwrap_or(""))
    .bind(i64::try_from(max_records.max(1)).unwrap_or(i64::MAX))
    .fetch_all(&mut *conn)
    .await?
    .iter()
    .map(|row| row.try_get::<String, _>("session_id"))
    .collect::<Result<_, _>>()?;
    if keys.is_empty() {
        // The tables go only when no record is left in the previous format.
        let left = sqlx::query("SELECT 1 AS one FROM history_segments WHERE format = 2 LIMIT 1")
            .fetch_optional(&mut *conn)
            .await?
            .is_some();
        if !left {
            drop_previous_tables(conn).await?;
        }
        step.finished = true;
        return Ok((step, None));
    }
    let mut last = None;
    let mut bytes = 0usize;
    for key in keys {
        last = Some(key.clone());
        if deferred_for_size(conn, &key).await? {
            step.deferred += 1;
            continue;
        }
        let rebuilt = if let Some(id) = fts_segments::conversation_id_of_key(&key) {
            let row = sqlx::query("SELECT title, body FROM conversations WHERE id = ?")
                .bind(id)
                .fetch_optional(&mut *conn)
                .await?;
            match row {
                Some(row) => {
                    let title: String = row.try_get("title")?;
                    let body: String = row.try_get("body")?;
                    bytes += body.len();
                    upgrade_conversation(conn, features, &key, &title, &body).await?
                }
                None => mark_orphans_current(conn, &key).await?,
            }
        } else {
            let row = sqlx::query("SELECT payload_frame FROM chat_sessions WHERE session_id = ?")
                .bind(&key)
                .fetch_optional(&mut *conn)
                .await?;
            match row {
                Some(row) => {
                    let frame: Vec<u8> = row.try_get("payload_frame")?;
                    let json = crate::chat_history::decompress_framed(&frame)?;
                    bytes += json.len();
                    let payload: crate::chat_history::ChatConversationPayload =
                        serde_json::from_slice(&json)?;
                    upgrade_record(
                        conn,
                        features,
                        &key,
                        &payload.title,
                        &payload.turns,
                        &crate::chat_history::session_index::payload_turn_kinds(&payload),
                    )
                    .await?
                }
                None => mark_orphans_current(conn, &key).await?,
            }
        };
        step.records += 1;
        step.segments += rebuilt as u64;
        if bytes >= UPGRADE_BATCH_BYTES {
            break;
        }
    }
    Ok((step, last))
}

/// Segments whose record is gone have nothing to render their rows from and
/// no record a search could return: they are marked current, without word
/// rows, so the rebuild can end. A write always removes a record's segments
/// with it, so this is a defect's leftovers, not a case the rebuild expects.
async fn mark_orphans_current(conn: &mut AnyConnection, key: &str) -> ChatHistoryResult<usize> {
    let done =
        sqlx::query("UPDATE history_segments SET format = ? WHERE session_id = ? AND format = 2")
            .bind(i64::from(super::segments::SEGMENT_FORMAT))
            .bind(key)
            .execute(&mut *conn)
            .await?;
    tracing::warn!(
        segments = done.rows_affected(),
        "history.sqlite: segments without their record were left in the previous format"
    );
    Ok(0)
}

/// Rewrite the store of `conn`, written in the current format with
/// `features`, as the previous format wrote it: one word row per segment,
/// rowid `seg`, of the segment's whole text, no `format` column, and the
/// previous format on record. The previous format's writer, kept for the
/// upgrade's tests only (a store of the previous format is built from
/// invented records this way); removed with this module.
pub(crate) async fn rewrite_in_previous_format(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
) -> ChatHistoryResult<()> {
    drop_previous_tables(conn).await?;
    sqlx::query("DROP TABLE IF EXISTS history_words").execute(&mut *conn).await?;
    sqlx::query(fts_segments::WORDS_TABLE).execute(&mut *conn).await?;
    let segments =
        sqlx::query("SELECT seg, session_id, turn_start, turn_end FROM history_segments")
            .fetch_all(&mut *conn)
            .await?;
    for row in &segments {
        let seg: i64 = row.try_get("seg")?;
        let key: String = row.try_get("session_id")?;
        let start: i64 = row.try_get("turn_start")?;
        let end: i64 = row.try_get("turn_end")?;
        let range = SegmentRange {
            start: u32::try_from(start).unwrap_or(0),
            end: u32::try_from(end).unwrap_or(0),
        };
        let text = if let Some(id) = fts_segments::conversation_id_of_key(&key) {
            let row = sqlx::query("SELECT title, body FROM conversations WHERE id = ?")
                .bind(id)
                .fetch_one(&mut *conn)
                .await?;
            render_text(
                &row.try_get::<String, _>("title")?,
                &row.try_get::<String, _>("body")?,
                features,
            )
        } else {
            let row = sqlx::query("SELECT payload_frame FROM chat_sessions WHERE session_id = ?")
                .bind(&key)
                .fetch_one(&mut *conn)
                .await?;
            let frame: Vec<u8> = row.try_get("payload_frame")?;
            let payload: crate::chat_history::ChatConversationPayload =
                serde_json::from_slice(&crate::chat_history::decompress_framed(&frame)?)?;
            render_segment(&payload.title, &payload.turns, range, features)
        };
        // Format 2's `index_text`: one row, rowid `seg`.
        sqlx::query("INSERT INTO history_words (rowid, title, body, parts) VALUES (?, ?, ?, ?)")
            .bind(seg)
            .bind(&text.title)
            .bind(&text.body)
            .bind(&text.parts)
            .execute(&mut *conn)
            .await?;
    }
    sqlx::query("ALTER TABLE history_segments DROP COLUMN format")
        .execute(&mut *conn)
        .await?;
    meta_set(
        conn,
        fts_segments::META_SEGMENT_INDEX,
        &format!(
            "format={PREVIOUS_FORMAT};features={}",
            features.to_canonical()
        ),
    )
    .await?;
    Ok(())
}

impl super::Fts5HistoryStore {
    /// Whether the store is being upgraded from the previous segment format
    /// (see the module documentation): its records are served from both
    /// formats until [`Self::finish_segment_upgrade`] has rebuilt them all.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn segment_upgrade_pending(&self) -> ChatHistoryResult<bool> {
        let mut conn = self.pool.acquire().await?;
        upgrade_open(&mut conn).await
    }

    /// One bounded transaction of the background rebuild: at most
    /// `max_records` records rebuilt in the current format, or the end of
    /// the upgrade when none is left.
    ///
    /// # Errors
    ///
    /// A database error, or a record whose payload does not decode.
    pub async fn upgrade_segments_step(
        &self,
        max_records: usize,
    ) -> ChatHistoryResult<SegmentUpgradeStep> {
        let features = self.index_features();
        let after = self
            .upgrade_after
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut tx = crate::chat_history::ImmediateTx::begin(&self.pool).await?;
        let result = Box::pin(upgrade_batch(
            tx.conn(),
            features,
            max_records,
            after.as_deref(),
        ))
        .await;
        let (step, last) = tx.finish(result).await?;
        // The pass's cursor: past the keys this step took, deferred ones
        // included; a finished pass starts the next from the first key.
        *self.upgrade_after.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            if step.finished { None } else { last };
        Ok(step)
    }

    /// How many records are still in the previous segment format (deferred
    /// ones included): one count on the upgrade's partial index
    /// (`idx_history_segments_previous`); 0 when no upgrade is open.
    ///
    /// # Errors
    ///
    /// A database error.
    pub async fn segment_upgrade_records_left(&self) -> ChatHistoryResult<u64> {
        let mut conn = self.pool.acquire().await?;
        if !upgrade_open(&mut conn).await? {
            return Ok(0);
        }
        let left: i64 = sqlx::query_scalar(
            "SELECT COUNT(DISTINCT session_id) FROM history_segments WHERE format = 2",
        )
        .fetch_one(&mut *conn)
        .await?;
        Ok(u64::try_from(left).unwrap_or(0))
    }

    /// Rebuild every record still in the previous segment format, a bounded
    /// transaction at a time with SQLite's writer left free between them
    /// (`super::fts_session_index::SQLITE_WRITER_YIELD`), then drop the
    /// previous format's tables. What a server runs in the background after
    /// it opens a store being upgraded; nothing when there is no upgrade.
    ///
    /// # Errors
    ///
    /// A database error, or a record whose payload does not decode. What was
    /// rebuilt stays rebuilt: the next run goes on from there.
    pub async fn finish_segment_upgrade(&self) -> ChatHistoryResult<SegmentUpgradeStep> {
        self.finish_segment_upgrade_with(|_| {}).await
    }

    /// [`Self::finish_segment_upgrade`], calling `progress` with the running
    /// totals after each committed step (the server's upgrade gauge).
    ///
    /// # Errors
    ///
    /// As [`Self::finish_segment_upgrade`].
    pub async fn finish_segment_upgrade_with(
        &self,
        progress: impl FnMut(&SegmentUpgradeStep),
    ) -> ChatHistoryResult<SegmentUpgradeStep> {
        self.finish_segment_upgrade_in_turns(|| std::future::ready(()), progress).await
    }

    /// [`Self::finish_segment_upgrade_with`], each step run while holding
    /// what `turn` resolves to, dropped when the step has committed (0.6.18
    /// HF-history-wal, hub-perf-lead's option A): a server passes its
    /// one-rebuild-at-a-time turn, so the upgrade and the session index's
    /// rebuilds alternate instead of running at once.
    ///
    /// # Errors
    ///
    /// As [`Self::finish_segment_upgrade`].
    pub async fn finish_segment_upgrade_in_turns<Turn, Held>(
        &self,
        mut turn: impl FnMut() -> Turn,
        mut progress: impl FnMut(&SegmentUpgradeStep),
    ) -> ChatHistoryResult<SegmentUpgradeStep>
    where
        Turn: std::future::Future<Output = Held>,
    {
        let mut total = SegmentUpgradeStep::default();
        loop {
            super::fts_segments::wait_for_reindex_window().await;
            let held = turn().await;
            let started = std::time::Instant::now();
            let step = self.upgrade_segments_step(UPGRADE_BATCH_RECORDS).await;
            let elapsed = started.elapsed();
            drop(held);
            let step = step?;
            total.records += step.records;
            total.segments += step.segments;
            total.deferred += step.deferred;
            progress(&total);
            if step.finished {
                total.finished = true;
                return Ok(total);
            }
            // Paced (0.6.18 HF-pacing), as the reindex.
            let pause = super::fts_segments::reindex_pacing()
                .pause_after(elapsed, step.records + step.deferred);
            tokio::time::sleep(pause).await;
        }
    }

    /// Rewrite the store in the previous segment format (see
    /// [`rewrite_in_previous_format`]); for the upgrade's tests, which build
    /// a store of the previous format from invented records.
    ///
    /// # Errors
    ///
    /// A database error.
    #[doc(hidden)]
    pub async fn rewrite_in_previous_segment_format_for_tests(&self) -> ChatHistoryResult<()> {
        let features = self.index_features();
        let mut tx = crate::chat_history::ImmediateTx::begin(&self.pool).await?;
        let result = Box::pin(rewrite_in_previous_format(tx.conn(), features)).await;
        tx.finish(result).await
    }
}
