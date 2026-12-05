// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The coding-session index over `history.sqlite` (SDS3 cutover step 2;
//! `specs/Fleet-Session-Archive.md` §4 "Index", and
//! `specs/Encrypted-Chat-History-Database.md` § "Page-level encryption of the
//! history database (SDS2, SDS3)", "The coding-session index" and "The
//! coding-session index moves onto FTS5").
//!
//! An entry is a `chat_sessions` record of kind `coding` in `history.sqlite`,
//! with its tenant (`org_id`): its payload, an `AHZ1` frame, is the one copy
//! of its text, and the text is indexed as segments in the FTS5 tables of
//! [`super::fts_segments`] (operator decision 2026-11-25; the entry's
//! `chat_session_tokens` rows are retired). The rendering, the ranking, the
//! excerpts and the append's merge are the SDS8 functions; the candidates
//! come from the segment tables by the lookup rule both backends share
//! ([`super::segments`]).
//!
//! **The backlog spans two files** (manager decision, 2026-11-18): the
//! sessions and recordings are in `daemon.sqlite`, the entries here. The
//! candidates are read from `daemon.sqlite` in pages ordered as the SDS8
//! statement orders them (a keyset cursor, about the requested limit per
//! page), each page is checked against the entries here, and the read stops
//! as soon as the result is full; so a large store is never scanned whole in
//! one pass.
//!
//! The caller's connection (its signed tenant transaction) still serves the
//! backlog's reads of `daemon.sqlite`; an entry's writes run in transactions
//! of `history.sqlite`, so they no longer commit or roll back with the
//! caller's transaction. A rolled-back caller can therefore leave an entry
//! written or deleted; the backlog finds a missing or stale entry and the
//! next catch-up rebuilds it.

use std::collections::BTreeMap;

use sha2::{Digest as _, Sha256};
use sqlx::any::AnyRow;
use sqlx::{AnyConnection, Row as _};

use super::fts_lookup;
use super::fts_segments;
use super::fts_store::Fts5HistoryStore;
use super::segments::{self, HistoryIndexFeatures, SegmentRange};
use super::sessions::SESSION_COLUMNS;
use crate::chat_history::session_index::{
    PENDING_SOURCE_SEQ, PreparedSessionIndex, QueryPlan, SESSION_SEARCH_MAX_CANDIDATES,
    SESSION_SEARCH_SCAN_WITHOUT_TOKENS, SessionIndexAppend, SessionIndexAppendOutcome,
    SessionIndexBacklogItem, SessionIndexBacklogScope, SessionIndexDocument, SessionIndexExcerpt,
    SessionIndexHit, SessionIndexQuery, SessionIndexSearch, append_payload, appended_agent,
    capped_candidates, entry_payload, entry_summary, entry_times, excerpt_for_features,
    has_details, index_hit, map_in_parallel, payload_turn_kinds, rank_index_candidates,
    rank_of_hit, rank_session_hits, ranked_hit,
};
use crate::chat_history::{
    ChatHistoryError, ChatHistoryResult, ChatSessionSummary, DecryptedChatSession, ImmediateTx,
    SessionColumns, compress_framed, decompress_framed, format_chat_timestamp,
};

/// Ids or tokens per `IN (…)` list.
const ID_CHUNK: usize = 400;
/// The fewest candidates one page of the backlog reads from `daemon.sqlite`.
const MIN_BACKLOG_PAGE: usize = 32;

/// The columns of an entry a decode needs, with its guard.
fn entry_select() -> String {
    format!("{SESSION_COLUMNS}, summary_frame, payload_frame, content_hash")
}

/// An entry row decoded.
fn decode_entry(row: &AnyRow) -> ChatHistoryResult<DecryptedChatSession> {
    let columns = SessionColumns::from_row(row)?;
    columns.cipher()?;
    let summary_frame: Vec<u8> = row.try_get("summary_frame")?;
    let payload_frame: Vec<u8> = row.try_get("payload_frame")?;
    let summary: ChatSessionSummary = serde_json::from_slice(&decompress_framed(&summary_frame)?)?;
    let payload = serde_json::from_slice(&decompress_framed(&payload_frame)?)?;
    Ok(columns.into_session(summary, payload))
}

/// An entry as read: decoded, with its content hash and its recording
/// sequence (`NULL` as 0).
struct StoredEntry {
    session: DecryptedChatSession,
    content_hash: Vec<u8>,
    source_seq: i64,
}

async fn read_entry(
    conn: &mut AnyConnection,
    org_id: &str,
    session_id: &str,
) -> ChatHistoryResult<Option<StoredEntry>> {
    let row = sqlx::query(&format!(
        "SELECT {}, index_source_seq FROM chat_sessions \
         WHERE session_id = ? AND org_id = ? AND session_kind = 'coding'",
        entry_select()
    ))
    .bind(session_id)
    .bind(org_id)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(StoredEntry {
        session: decode_entry(&row)?,
        content_hash: row.try_get("content_hash")?,
        source_seq: row.try_get::<Option<i64>, _>("index_source_seq")?.unwrap_or(0),
    }))
}

/// Write an entry's row (see `EncryptedChatHistoryStore::write_entry_row`):
/// with `expected`, only the row holding that content hash and sequence is
/// replaced; without it, a row of another tenant under the same id is
/// refused. Returns the content hash written.
#[allow(clippy::too_many_arguments)]
async fn write_entry_row(
    conn: &mut AnyConnection,
    org_id: &str,
    session_id: &str,
    provider: &str,
    payload: &crate::chat_history::ChatConversationPayload,
    source_seq: i64,
    expected: Option<(&[u8], i64)>,
) -> ChatHistoryResult<Vec<u8>> {
    let payload_json = serde_json::to_vec(payload)?;
    let content_hash = Sha256::digest(&payload_json).to_vec();
    let (payload_frame, compressed) = compress_framed(&payload_json)?;
    let (summary_frame, _) = compress_framed(&serde_json::to_vec(&entry_summary(payload))?)?;
    let task_id = payload.extra_metadata.get("task_id").cloned();
    let ahr_path = payload.extra_metadata.get("ahr_path").cloned();
    let (created_at, updated_at) = entry_times(payload);
    let now = format_chat_timestamp(chrono::Utc::now());
    let turn_count = i64::try_from(payload.turns.len()).unwrap_or(i64::MAX);
    let uncompressed = i64::try_from(payload_json.len()).unwrap_or(i64::MAX);
    let compressed = i64::try_from(compressed).unwrap_or(i64::MAX);
    let affected = if let Some((expected_hash, expected_seq)) = expected {
        sqlx::query(
            "UPDATE chat_sessions SET provider = ?, task_id = ?, ahr_path = ?, \
                 turn_count = ?, uncompressed_bytes = ?, compressed_bytes = ?, \
                 created_at = ?, updated_at = ?, last_synced_at = ?, content_hash = ?, \
                 summary_frame = ?, payload_frame = ?, index_source_seq = ? \
             WHERE session_id = ? AND org_id = ? AND content_hash = ? \
               AND COALESCE(index_source_seq, 0) = ?",
        )
        .bind(provider)
        .bind(&task_id)
        .bind(&ahr_path)
        .bind(turn_count)
        .bind(uncompressed)
        .bind(compressed)
        .bind(&created_at)
        .bind(&updated_at)
        .bind(&now)
        .bind(&content_hash)
        .bind(&summary_frame)
        .bind(&payload_frame)
        .bind(source_seq)
        .bind(session_id)
        .bind(org_id)
        .bind(expected_hash)
        .bind(expected_seq)
        .execute(&mut *conn)
        .await?
        .rows_affected()
    } else {
        sqlx::query(
            "INSERT INTO chat_sessions (\
                 session_id, session_kind, provider, profile_name, account_email, task_id, \
                 provider_conversation_id, origin_kind, surface, in_agent_shell, incognito, \
                 ahr_session_id, ahr_path, turn_count, uncompressed_bytes, compressed_bytes, \
                 aead_alg, schema_version, created_at, updated_at, last_synced_at, \
                 content_hash, summary_frame, payload_frame, org_id, index_source_seq) \
             VALUES (?, 'coding', ?, ?, NULL, ?, ?, 'human', 'cli', 0, 0, NULL, ?, ?, ?, ?, \
                     'aes-256-gcm', 1, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (session_id) DO UPDATE SET \
                 session_kind = excluded.session_kind, provider = excluded.provider, \
                 profile_name = excluded.profile_name, account_email = NULL, \
                 account_key = NULL, task_id = excluded.task_id, \
                 provider_conversation_id = excluded.provider_conversation_id, \
                 origin_kind = excluded.origin_kind, surface = excluded.surface, \
                 in_agent_shell = 0, incognito = 0, ahr_session_id = NULL, \
                 ahr_path = excluded.ahr_path, turn_count = excluded.turn_count, \
                 uncompressed_bytes = excluded.uncompressed_bytes, \
                 compressed_bytes = excluded.compressed_bytes, aead_alg = excluded.aead_alg, \
                 schema_version = excluded.schema_version, created_at = excluded.created_at, \
                 updated_at = excluded.updated_at, last_synced_at = excluded.last_synced_at, \
                 content_hash = excluded.content_hash, \
                 summary_frame = excluded.summary_frame, \
                 payload_frame = excluded.payload_frame, \
                 source_frame = NULL, source_uncompressed_bytes = NULL, \
                 source_compressed_bytes = NULL, \
                 index_source_seq = excluded.index_source_seq \
             WHERE chat_sessions.org_id = excluded.org_id",
        )
        .bind(session_id)
        .bind(provider)
        .bind(crate::chat_history::session_index::SESSION_INDEX_PROFILE)
        .bind(&task_id)
        .bind(format!("coding:{session_id}"))
        .bind(&ahr_path)
        .bind(turn_count)
        .bind(uncompressed)
        .bind(compressed)
        .bind(&created_at)
        .bind(&updated_at)
        .bind(&now)
        .bind(&content_hash)
        .bind(&summary_frame)
        .bind(&payload_frame)
        .bind(org_id)
        .bind(source_seq)
        .execute(&mut *conn)
        .await?
        .rows_affected()
    };
    if affected == 0 {
        return Err(ChatHistoryError::InvalidArgument(format!(
            "the index entry of session {session_id} changed concurrently or belongs to \
             another tenant"
        )));
    }
    Ok(content_hash)
}

/// Remove at most `limit` segments of the entry of `session_id` in
/// `org_id` ([`super::fts_segments::delete_segments`]), their values rendered
/// from the payload stored now; with `header_only`, its header segment
/// alone. Returns how many were removed; 0 when the entry has none (or there
/// is no entry of this tenant).
async fn drop_entry_segments(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    org_id: &str,
    session_id: &str,
    header_only: bool,
    limit: usize,
) -> ChatHistoryResult<usize> {
    if fts_segments::segment_rows(conn, session_id).await?.is_empty() {
        return Ok(0);
    }
    let Some(stored) = read_entry(conn, org_id, session_id).await? else {
        return Ok(0);
    };
    let payload = &stored.session.payload;
    fts_segments::delete_segments(
        conn,
        features,
        session_id,
        &payload.title,
        &payload.turns,
        &payload_turn_kinds(payload),
        |range| !header_only || range.is_header(),
        limit,
    )
    .await
}

/// The stored entry a batched replace removes segments from, decoded once
/// (0.6.18 HF-rebuild-parse), with the turn kinds its segments render from.
struct OldEntry {
    stored: StoredEntry,
    kinds: Vec<crate::IndexedTurnKind>,
}

/// Sets [`crate::BATCHED_REPLACE_PHASE`] and puts it back to idle when the
/// replace ends, however it ends.
struct ReplacePhase;

impl ReplacePhase {
    fn set(phase: u8) -> Self {
        Self::set_now(phase);
        Self
    }

    fn set_now(phase: u8) {
        crate::BATCHED_REPLACE_PHASE.store(phase, std::sync::atomic::Ordering::Relaxed);
    }
}

impl Drop for ReplacePhase {
    fn drop(&mut self) {
        Self::set_now(crate::BATCHED_REPLACE_IDLE);
    }
}

/// Tests only: each decode of a stored entry by [`drop_entry_segments_cached`],
/// by session.
#[cfg(test)]
static OLD_ENTRY_DECODES: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// [`drop_entry_segments`] for a batched replace (0.6.18 HF-rebuild-parse):
/// the stored entry is decoded once and kept in `old` while the stored row
/// still holds the same content (its hash), instead of once per batch. A row
/// rewritten meanwhile is decoded again, so its segments are always rendered
/// from the payload stored with them.
async fn drop_entry_segments_cached(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    org_id: &str,
    session_id: &str,
    limit: usize,
    old: &mut Option<OldEntry>,
) -> ChatHistoryResult<usize> {
    if fts_segments::segment_rows(conn, session_id).await?.is_empty() {
        return Ok(0);
    }
    let hash: Option<Vec<u8>> = sqlx::query(
        "SELECT content_hash FROM chat_sessions \
         WHERE session_id = ? AND org_id = ? AND session_kind = 'coding'",
    )
    .bind(session_id)
    .bind(org_id)
    .fetch_optional(&mut *conn)
    .await?
    .map(|row| row.try_get("content_hash"))
    .transpose()?;
    let Some(hash) = hash else {
        return Ok(0);
    };
    if old.as_ref().is_none_or(|old| old.stored.content_hash != hash) {
        let Some(stored) = read_entry(conn, org_id, session_id).await? else {
            return Ok(0);
        };
        #[cfg(test)]
        if let Ok(mut decodes) = OLD_ENTRY_DECODES.lock() {
            decodes.push(session_id.to_string());
        }
        let kinds = payload_turn_kinds(&stored.session.payload);
        *old = Some(OldEntry { stored, kinds });
    }
    let Some(old) = old.as_ref() else {
        return Ok(0);
    };
    let payload = &old.stored.session.payload;
    fts_segments::delete_segments(
        conn,
        features,
        session_id,
        &payload.title,
        &payload.turns,
        &old.kinds,
        |_| true,
        limit,
    )
    .await
}

/// Index `ranges` of the entry `session_id` of `org_id` with `payload`, the
/// payload just written with it.
async fn index_entry_ranges(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    org_id: &str,
    session_id: &str,
    payload: &crate::chat_history::ChatConversationPayload,
    ranges: &[SegmentRange],
) -> ChatHistoryResult<usize> {
    fts_segments::insert_segments(
        conn,
        features,
        org_id,
        session_id,
        fts_segments::CODING_SOURCE,
        &payload.title,
        &payload.turns,
        &payload_turn_kinds(payload),
        ranges,
    )
    .await
}

/// Whether the entry of `session_id` in `org_id` still holds `content_hash`.
async fn entry_holds(
    conn: &mut AnyConnection,
    org_id: &str,
    session_id: &str,
    content_hash: &[u8],
) -> ChatHistoryResult<bool> {
    Ok(sqlx::query(
        "SELECT 1 AS one FROM chat_sessions          WHERE session_id = ? AND org_id = ? AND content_hash = ?",
    )
    .bind(session_id)
    .bind(org_id)
    .bind(content_hash)
    .fetch_optional(&mut *conn)
    .await?
    .is_some())
}

/// How many segments one transaction of a rebuild in batches writes or
/// removes: `batch_rows` counted the token rows of one transaction, and a
/// segment of about 64 KiB of text writes on the order of a hundred
/// times as many index entries as one token row did.
fn segments_per_batch(batch_rows: usize) -> usize {
    (batch_rows / 125).clamp(1, 64)
}

/// The entry rows of `ids` in `org_id`, for decoding (in no order).
async fn entry_rows(
    conn: &mut AnyConnection,
    org_id: &str,
    ids: &[String],
) -> ChatHistoryResult<Vec<AnyRow>> {
    let mut rows = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(ID_CHUNK) {
        // `+org_id`, `+session_kind`: each id is looked up by its key; served
        // by `idx_chat_sessions_org_kind_updated` instead, every list scanned
        // the tenant's entries (`fts_lookup`'s `record_filter`).
        let sql = format!(
            "SELECT {} FROM chat_sessions \
             WHERE +org_id = ? AND +session_kind = 'coding' AND session_id IN ({})",
            entry_select(),
            vec!["?"; chunk.len()].join(", ")
        );
        let mut query = sqlx::query(&sql).bind(org_id);
        for id in chunk {
            query = query.bind(id);
        }
        rows.extend(query.fetch_all(&mut *conn).await?);
    }
    Ok(rows)
}

async fn recent_entries(
    conn: &mut AnyConnection,
    org_id: &str,
    limit: usize,
) -> ChatHistoryResult<Vec<AnyRow>> {
    Ok(sqlx::query(&format!(
        "SELECT {} FROM chat_sessions \
         WHERE org_id = ? AND session_kind = 'coding' AND index_source_seq IS NOT NULL \
         ORDER BY updated_at DESC, session_id ASC LIMIT ?",
        entry_select()
    ))
    .bind(org_id)
    .bind(i64::try_from(limit).unwrap_or(i64::MAX))
    .fetch_all(&mut *conn)
    .await?)
}

/// The entries of `ids` in `org_id`: whether each has one, and the sequence
/// it covers (`None` for `NULL`).
async fn entry_states(
    conn: &mut AnyConnection,
    org_id: &str,
    ids: &[String],
) -> ChatHistoryResult<BTreeMap<String, Option<i64>>> {
    let mut out = BTreeMap::new();
    for chunk in ids.chunks(ID_CHUNK) {
        let sql = format!(
            "SELECT session_id, index_source_seq FROM chat_sessions \
             WHERE +org_id = ? AND session_id IN ({})",
            vec!["?"; chunk.len()].join(", ")
        );
        let mut query = sqlx::query(&sql).bind(org_id);
        for id in chunk {
            query = query.bind(id);
        }
        for row in query.fetch_all(&mut *conn).await? {
            out.insert(row.try_get("session_id")?, row.try_get("index_source_seq")?);
        }
    }
    Ok(out)
}

/// Whether a session with recording sequence `acknowledged` and entry
/// `entry` (`None`: no entry; `Some(None)`: an entry with no sequence) is in
/// the backlog's `scope`, as the SDS8 statement's predicate decides.
fn in_backlog(
    scope: SessionIndexBacklogScope,
    entry: Option<&Option<i64>>,
    acknowledged: i64,
) -> bool {
    match (scope, entry) {
        (_, None) => true,
        (SessionIndexBacklogScope::Missing, Some(_)) => false,
        (SessionIndexBacklogScope::MissingOrStale, Some(None)) => true,
        (SessionIndexBacklogScope::MissingOrStale, Some(Some(seq))) => acknowledged > *seq,
    }
}

/// Drop `value` on the blocking pool when a runtime is there (0.6.18
/// HF-release-off-runtime): an entry decoded and merged for a live update
/// is two whole copies of it (up to tens of MB of small blocks), and
/// freeing them on a runtime worker stalled it on production (hff12: a
/// worker 14.8 s late while RSS fell). Without a runtime it drops here.
fn drop_off_runtime<T: Send + 'static>(value: T) {
    match tokio::runtime::Handle::try_current() {
        Ok(handle) => {
            handle.spawn_blocking(move || drop(value));
        }
        Err(_) => drop(value),
    }
}

impl Fts5HistoryStore {
    /// Render the entry `doc` describes, without touching a database (see
    /// `EncryptedChatHistoryStore::prepare_session_index`). The segments are
    /// rendered from the payload when they are written.
    pub fn prepare_entry(&self, doc: &SessionIndexDocument) -> PreparedSessionIndex {
        PreparedSessionIndex {
            org_id: doc.org_id.clone(),
            session_id: doc.session_id.clone(),
            payload: entry_payload(doc),
            sealed: None,
            tokens: Vec::new(),
            plain_tokens: Vec::new(),
            source_seq: doc.source_seq,
        }
    }

    /// Replace an entry in one `history.sqlite` transaction: the old
    /// payload's segments out, the row, the new payload's segments in.
    pub(crate) async fn replace_entry(&self, doc: &SessionIndexDocument) -> ChatHistoryResult<()> {
        let prepared = self.prepare_entry(doc);
        self.put_entry(&prepared).await
    }

    /// [`Self::replace_entry`] of an entry already rendered (the
    /// measurement of `super::measure` copies stored entries this way).
    pub(crate) async fn put_entry(&self, prepared: &PreparedSessionIndex) -> ChatHistoryResult<()> {
        let features = self.index_features();
        let org_id = prepared.org_id.as_str();
        let session_id = prepared.session_id.as_str();
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let result = Box::pin(async {
            drop_entry_segments(tx.conn(), features, org_id, session_id, false, usize::MAX).await?;
            write_entry_row(
                tx.conn(),
                org_id,
                session_id,
                &prepared.payload.extra_metadata.get("agent").cloned().unwrap_or_default(),
                &prepared.payload,
                prepared.source_seq,
                None,
            )
            .await?;
            index_entry_ranges(
                tx.conn(),
                features,
                org_id,
                session_id,
                &prepared.payload,
                &segments::all_ranges(&prepared.payload.turns),
            )
            .await?;
            Ok(())
        })
        .await;
        tx.finish(result).await
    }

    /// Replace an entry in transactions of a bounded number of segments
    /// each (see `EncryptedChatHistoryStore::replace_session_index_in_batches`
    /// and Fleet-Session-Archive.md §4 "How a rebuild writes"):
    ///
    /// 1. the entry is marked pending (it covers no recording sequence);
    /// 2. its old segments are removed a batch at a time, each batch's values
    ///    rendered from the payload stored then (an append meanwhile keeps
    ///    the segments in step with the payload it writes);
    /// 3. once none is left, the new row is written, still pending;
    /// 4. its segments are written a batch at a time while the row still
    ///    holds this payload (an append meanwhile leaves the entry pending,
    ///    for the next catch-up to rebuild);
    /// 5. the covered sequence, unless the entry changed meanwhile.
    ///
    /// So a segment row always names turns of the payload stored with it,
    /// which a contentless table's `delete` needs, and a rebuild that stops
    /// part-way leaves a pending entry the next catch-up rebuilds.
    pub(crate) async fn replace_entry_in_batches(
        &self,
        prepared: &PreparedSessionIndex,
        batch_rows: usize,
    ) -> ChatHistoryResult<()> {
        if prepared.sealed.is_some() {
            return Err(ChatHistoryError::InvalidArgument(
                "this entry was prepared by another chat-session store".to_string(),
            ));
        }
        let per_batch = segments_per_batch(batch_rows);
        let features = self.index_features();
        let org_id = prepared.org_id.as_str();
        let session_id = prepared.session_id.as_str();
        let provider = prepared.payload.extra_metadata.get("agent").cloned().unwrap_or_default();
        // 1. Pending.
        sqlx::query(
            "UPDATE chat_sessions SET index_source_seq = ? WHERE session_id = ? AND org_id = ?",
        )
        .bind(PENDING_SOURCE_SEQ)
        .bind(session_id)
        .bind(org_id)
        .execute(&self.pool)
        .await?;
        // 2 and 3. The old segments out, then the new row. The old entry is
        // decoded once for all the batches (0.6.18 HF-rebuild-parse).
        let _phase = ReplacePhase::set(crate::BATCHED_REPLACE_REMOVING);
        let mut old: Option<OldEntry> = None;
        let content_hash = loop {
            let mut tx = ImmediateTx::begin(&self.pool).await?;
            let result = Box::pin(async {
                let removed = drop_entry_segments_cached(
                    tx.conn(),
                    features,
                    org_id,
                    session_id,
                    per_batch,
                    &mut old,
                )
                .await?;
                if removed > 0 {
                    return Ok(None);
                }
                let hash = write_entry_row(
                    tx.conn(),
                    org_id,
                    session_id,
                    &provider,
                    &prepared.payload,
                    PENDING_SOURCE_SEQ,
                    None,
                )
                .await?;
                Ok(Some(hash))
            })
            .await;
            if let Some(hash) = tx.finish(result).await? {
                break hash;
            }
            tokio::time::sleep(SQLITE_WRITER_YIELD).await;
        };
        drop(old);
        ReplacePhase::set_now(crate::BATCHED_REPLACE_WRITING);
        // 4. The new segments.
        let ranges = segments::all_ranges(&prepared.payload.turns);
        for chunk in ranges.chunks(per_batch) {
            tokio::time::sleep(SQLITE_WRITER_YIELD).await;
            let mut tx = ImmediateTx::begin(&self.pool).await?;
            let result = Box::pin(async {
                if !entry_holds(tx.conn(), org_id, session_id, &content_hash).await? {
                    return Ok(false);
                }
                index_entry_ranges(
                    tx.conn(),
                    features,
                    org_id,
                    session_id,
                    &prepared.payload,
                    chunk,
                )
                .await?;
                Ok(true)
            })
            .await;
            if !tx.finish(result).await? {
                return Ok(());
            }
        }
        // 5. The covered sequence.
        sqlx::query(
            "UPDATE chat_sessions SET index_source_seq = ? \
             WHERE session_id = ? AND org_id = ? AND content_hash = ?",
        )
        .bind(prepared.source_seq)
        .bind(session_id)
        .bind(org_id)
        .bind(&content_hash)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Add events to an entry, retrying a lost compare-and-set at most
    /// `attempts` times (see
    /// `EncryptedChatHistoryStore::append_session_index_retrying`). The
    /// write re-indexes the header segment (metadata, pull requests and URL
    /// list, which the merge rewrites) and adds segments for the new event
    /// turns only.
    pub(crate) async fn append_entry(
        &self,
        append: &SessionIndexAppend,
        attempts: usize,
    ) -> ChatHistoryResult<SessionIndexAppendOutcome> {
        let features = self.index_features();
        for _attempt in 0..attempts.max(1) {
            let stored = {
                let mut conn = self.pool.acquire().await?;
                read_entry(&mut conn, &append.org_id, &append.session_id).await?
            };
            let Some(stored) = stored else {
                return Ok(SessionIndexAppendOutcome::Missing);
            };
            let (payload, _texts, added, source_seq) =
                append_payload(append, &stored.session, stored.source_seq);
            let provider = appended_agent(&payload, &stored.session);
            let mut tx = ImmediateTx::begin(&self.pool).await?;
            // The header's values are those of the payload stored now, which
            // the compare-and-set below proves is `stored`.
            let old = &stored.session.payload;
            let written = write_entry_row(
                tx.conn(),
                &append.org_id,
                &append.session_id,
                &provider,
                &payload,
                source_seq,
                Some((&stored.content_hash, stored.source_seq)),
            )
            .await;
            match written {
                Ok(_) => {
                    let result = Box::pin(async {
                        fts_segments::delete_segments(
                            tx.conn(),
                            features,
                            &append.session_id,
                            &old.title,
                            &old.turns,
                            &payload_turn_kinds(old),
                            SegmentRange::is_header,
                            usize::MAX,
                        )
                        .await?;
                        let mut ranges = vec![segments::header_range(payload.turns.len())];
                        ranges.extend(segments::event_ranges(&payload.turns, old.turns.len()));
                        index_entry_ranges(
                            tx.conn(),
                            features,
                            &append.org_id,
                            &append.session_id,
                            &payload,
                            &ranges,
                        )
                        .await?;
                        Ok(())
                    })
                    .await;
                    tx.finish(result).await?;
                    drop_off_runtime((stored, payload));
                    return Ok(SessionIndexAppendOutcome::Appended { added });
                }
                Err(ChatHistoryError::InvalidArgument(_)) => {
                    tx.rollback().await;
                    drop_off_runtime((stored, payload));
                }
                Err(other) => {
                    tx.rollback().await;
                    return Err(other);
                }
            }
        }
        Ok(SessionIndexAppendOutcome::Conflict)
    }

    /// Remove an entry and its segments.
    pub(crate) async fn delete_entry(
        &self,
        org_id: &str,
        session_id: &str,
    ) -> ChatHistoryResult<()> {
        let features = self.index_features();
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let result = Box::pin(async {
            drop_entry_segments(tx.conn(), features, org_id, session_id, false, usize::MAX).await?;
            sqlx::query("DELETE FROM chat_sessions WHERE session_id = ? AND org_id = ?")
                .bind(session_id)
                .bind(org_id)
                .execute(&mut *tx.conn())
                .await?;
            Ok(())
        })
        .await;
        tx.finish(result).await
    }

    /// The decoded entry of `session_id` in `org_id`, if any.
    pub(crate) async fn entry(
        &self,
        org_id: &str,
        session_id: &str,
    ) -> ChatHistoryResult<Option<DecryptedChatSession>> {
        let mut conn = self.pool.acquire().await?;
        Ok(read_entry(&mut conn, org_id, session_id).await?.map(|stored| stored.session))
    }

    /// The recording sequence the entry of `session_id` in `org_id` covers.
    pub(crate) async fn entry_source_seq(
        &self,
        org_id: &str,
        session_id: &str,
    ) -> ChatHistoryResult<Option<i64>> {
        let row = sqlx::query(
            "SELECT index_source_seq FROM chat_sessions WHERE session_id = ? AND org_id = ?",
        )
        .bind(session_id)
        .bind(org_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.and_then(|row| row.try_get::<Option<i64>, _>("index_source_seq").ok().flatten()))
    }

    /// The stored size of the entry of `session_id` (its payload's
    /// `uncompressed_bytes`), if it has one (0.6.18 HF-flush-coalesce).
    pub(crate) async fn entry_bytes(
        &self,
        org_id: &str,
        session_id: &str,
    ) -> ChatHistoryResult<Option<u64>> {
        let row = sqlx::query(
            "SELECT uncompressed_bytes FROM chat_sessions WHERE session_id = ? AND org_id = ?",
        )
        .bind(session_id)
        .bind(org_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row
            .and_then(|row| row.try_get::<i64, _>("uncompressed_bytes").ok())
            .and_then(|bytes| u64::try_from(bytes).ok()))
    }

    /// The backlog (see `EncryptedChatHistoryStore::session_index_backlog_scoped`),
    /// in two steps: the candidates from `daemon.sqlite` on `conn`, a keyset
    /// page at a time in the SDS8 statement's order, each page checked
    /// against the entries here; it stops when `limit` are found.
    pub(crate) async fn entry_backlog(
        &self,
        conn: &mut AnyConnection,
        org_id: &str,
        include_rowless_recordings: bool,
        scope: SessionIndexBacklogScope,
        limit: usize,
    ) -> ChatHistoryResult<Vec<SessionIndexBacklogItem>> {
        self.entry_backlog_paged(
            conn,
            org_id,
            include_rowless_recordings,
            scope,
            limit,
            limit.max(MIN_BACKLOG_PAGE),
        )
        .await
    }

    /// [`Self::entry_backlog`] with an explicit page size, so a test can
    /// make a backlog span several pages with a few rows.
    #[doc(hidden)]
    pub async fn entry_backlog_paged(
        &self,
        conn: &mut AnyConnection,
        org_id: &str,
        include_rowless_recordings: bool,
        scope: SessionIndexBacklogScope,
        limit: usize,
        page: usize,
    ) -> ChatHistoryResult<Vec<SessionIndexBacklogItem>> {
        let limit = limit.max(1);
        let page = i64::try_from(page.max(1)).unwrap_or(i64::MAX);
        let mut items = Vec::new();
        let mut history = self.pool.acquire().await?;
        // 1. Sessions of the tenant, most recently started first, then id.
        let mut cursor: Option<(String, String)> = None;
        'sessions: loop {
            let mut sql = String::from(
                "SELECT s.id AS session_id, s.started_at AS started_at, \
                 COALESCE(r.acknowledged_seq, 0) AS acknowledged_seq \
                 FROM sessions s LEFT JOIN recordings_index r ON r.session_id = s.id \
                 WHERE CAST(s.org_id AS TEXT) = ?",
            );
            if cursor.is_some() {
                sql.push_str(" AND (s.started_at < ? OR (s.started_at = ? AND s.id > ?))");
            }
            sql.push_str(" ORDER BY s.started_at DESC, s.id ASC LIMIT ?");
            let sql = crate::dialect::portable_conn(conn, &sql);
            let mut query = sqlx::query(&sql).bind(org_id);
            if let Some((started, id)) = &cursor {
                query = query.bind(started.as_str()).bind(started.as_str()).bind(id.as_str());
            }
            let rows = query.bind(page).fetch_all(&mut *conn).await?;
            let ids: Vec<String> = rows
                .iter()
                .map(|row| row.try_get::<String, _>("session_id"))
                .collect::<Result<_, _>>()?;
            let states = entry_states(&mut history, org_id, &ids).await?;
            for row in &rows {
                let session_id: String = row.try_get("session_id")?;
                let acknowledged: i64 = row.try_get("acknowledged_seq")?;
                if in_backlog(scope, states.get(&session_id), acknowledged) {
                    items.push(SessionIndexBacklogItem {
                        session_id,
                        has_session_row: true,
                        acknowledged_seq: acknowledged,
                    });
                    if items.len() >= limit {
                        break 'sessions;
                    }
                }
            }
            if (rows.len() as i64) < page {
                break;
            }
            let last = rows.last().expect("a full page has a last row");
            cursor = Some((last.try_get("started_at")?, last.try_get("session_id")?));
        }
        // 2. Recordings without a session row, by id.
        if include_rowless_recordings && items.len() < limit {
            let mut after: Option<String> = None;
            'recordings: loop {
                let mut sql = String::from(
                    "SELECT r.session_id AS session_id, r.acknowledged_seq AS acknowledged_seq \
                     FROM recordings_index r LEFT JOIN sessions s ON s.id = r.session_id \
                     WHERE s.id IS NULL",
                );
                if after.is_some() {
                    sql.push_str(" AND r.session_id > ?");
                }
                sql.push_str(" ORDER BY r.session_id ASC LIMIT ?");
                let sql = crate::dialect::portable_conn(conn, &sql);
                let mut query = sqlx::query(&sql);
                if let Some(after) = &after {
                    query = query.bind(after.as_str());
                }
                let rows = query.bind(page).fetch_all(&mut *conn).await?;
                let ids: Vec<String> = rows
                    .iter()
                    .map(|row| row.try_get::<String, _>("session_id"))
                    .collect::<Result<_, _>>()?;
                let states = entry_states(&mut history, org_id, &ids).await?;
                for row in &rows {
                    let session_id: String = row.try_get("session_id")?;
                    let acknowledged: i64 = row.try_get("acknowledged_seq")?;
                    if in_backlog(scope, states.get(&session_id), acknowledged) {
                        items.push(SessionIndexBacklogItem {
                            session_id,
                            has_session_row: false,
                            acknowledged_seq: acknowledged,
                        });
                        if items.len() >= limit {
                            break 'recordings;
                        }
                    }
                }
                if (rows.len() as i64) < page {
                    break;
                }
                after = ids.last().cloned();
            }
        }
        Ok(items)
    }

    /// Search the entries of `org_id` (see
    /// `EncryptedChatHistoryStore::search_session_index`). The candidates
    /// are the entries whose segments every word of the query finds (the
    /// shared lookup rule of [`segments`]), the most recently updated first,
    /// at most [`SESSION_SEARCH_MAX_CANDIDATES`], read by the bounded lookup
    /// of [`fts_lookup`] ("The latency target"), and they are ranked from
    /// the index alone (`specs/Encrypted-Chat-History-Database.md`, "Search
    /// ranks from the index"): which text classes' word rows hold each word
    /// and the whole query, then [`rank_index_candidates`]. Only the entries of the hits returned are
    /// decompressed, for their snippets and metadata
    /// ([`Self::entry_hit_details`]). A query without a
    /// word (only stop words or one-letter words) has nothing to look up:
    /// the most recent [`SESSION_SEARCH_SCAN_WITHOUT_TOKENS`] entries are
    /// verified against their transcripts as before.
    pub(crate) async fn search_entries(
        &self,
        org_id: &str,
        query: &SessionIndexQuery,
    ) -> ChatHistoryResult<SessionIndexSearch> {
        let mut found = self.rank_entries(org_id, query).await?;
        found.hits = self.entry_hit_details(org_id, query, found.hits).await?;
        Ok(found)
    }

    /// The ranking half of [`Self::search_entries`]: its hits without their
    /// details ([`ranked_hit`]), read from the index alone.
    pub(crate) async fn rank_entries(
        &self,
        org_id: &str,
        query: &SessionIndexQuery,
    ) -> ChatHistoryResult<SessionIndexSearch> {
        let features = self.index_features();
        let raw = query.query.trim();
        let plan = QueryPlan::for_features(raw, features);
        if plan.phrase.is_empty() {
            return Ok(SessionIndexSearch {
                features: features.features(),
                ..SessionIndexSearch::default()
            });
        }
        let probes = segments::word_probes(raw, &plan.words, features);
        let mut pooled = self.pool.acquire().await?;
        // Every read of the index in one snapshot: while the store is
        // upgraded from the previous segment format, a batch of the rebuild
        // that commits between two reads could otherwise hide a record from
        // both formats' rows (`super::fts_segment_upgrade`).
        let mut conn = sqlx::Connection::begin(&mut *pooled).await?;
        let previous = super::fts_segment_upgrade::upgrade_open(&mut conn).await?;
        if probes.is_empty() {
            let rows =
                recent_entries(&mut conn, org_id, SESSION_SEARCH_SCAN_WITHOUT_TOKENS).await?;
            let candidates = rows.len();
            let sessions = rows.iter().map(decode_entry).collect::<ChatHistoryResult<Vec<_>>>()?;
            return Ok(SessionIndexSearch {
                hits: rank_session_hits(sessions, &plan, query),
                candidates,
                truncated: false,
                features: features.features(),
                unserved: Vec::new(),
                suggestions: Vec::new(),
            });
        }
        // The index is read once per word, as rowids, and the records most
        // recently updated first until the cap is reached
        // (`fts_lookup`, "The latency target").
        let mut expansions = Vec::with_capacity(probes.len());
        let mut rows = Vec::with_capacity(probes.len());
        for probe in &probes {
            let expansion =
                fts_segments::probe_expansion(&mut conn, features, org_id, probe).await?;
            rows.push(
                fts_lookup::probe_rows(&mut conn, features, probe, &expansion, previous).await?,
            );
            expansions.push(expansion);
        }
        let scope = fts_lookup::LookupScope {
            org_id,
            source: fts_segments::CODING_SOURCE,
            agent: query.agent.as_deref(),
        };
        let suggestions = if features.vocabulary_trigrams {
            suggestions_for_unfound(&mut conn, &scope, &probes, &rows).await?
        } else {
            Vec::new()
        };
        let phrase_rows = if rows.iter().all(|r| !r.segments().is_empty()) {
            fts_lookup::phrase_rows(&mut conn, &plan.phrase, previous).await?
        } else {
            fts_lookup::PhraseRows::default()
        };
        let found = fts_lookup::bounded_candidates(
            &mut conn,
            &scope,
            &rows,
            &phrase_rows,
            SESSION_SEARCH_MAX_CANDIDATES,
        )
        .await?;
        // At most the cap, the most recently updated first; `considered` is
        // at most the cap and one, which says there were more.
        let (candidates, considered, truncated) = capped_candidates(found, query);
        let hits = rank_index_candidates(candidates, query)
            .into_iter()
            .map(|(candidate, rank)| ranked_hit(&candidate.session_id, rank))
            .collect();
        Ok(SessionIndexSearch {
            hits,
            candidates: considered,
            truncated,
            features: features.features(),
            unserved: segments::unserved_parts(&probes, features),
            suggestions,
        })
    }

    /// `hits` of `query` with their details
    /// (`SessionIndexStore::session_index_hit_details`): the entries of
    /// those without decoded, on several threads ([`map_in_parallel`]).
    pub(crate) async fn entry_hit_details(
        &self,
        org_id: &str,
        query: &SessionIndexQuery,
        hits: Vec<SessionIndexHit>,
    ) -> ChatHistoryResult<Vec<SessionIndexHit>> {
        let wanted: Vec<String> = hits
            .iter()
            .filter(|hit| !has_details(hit))
            .map(|hit| hit.session_id.clone())
            .collect();
        if wanted.is_empty() {
            return Ok(hits);
        }
        let plan = QueryPlan::for_features(query.query.trim(), self.index_features());
        let rows = {
            let mut conn = self.pool.acquire().await?;
            entry_rows(&mut conn, org_id, &wanted).await?
        };
        let ranks: BTreeMap<&str, _> =
            hits.iter().map(|hit| (hit.session_id.as_str(), rank_of_hit(hit))).collect();
        let mut detailed: BTreeMap<String, SessionIndexHit> = BTreeMap::new();
        for hit in map_in_parallel(&rows, |row| -> ChatHistoryResult<Option<SessionIndexHit>> {
            let session = decode_entry(row)?;
            Ok(ranks
                .get(session.session_id.as_str())
                .map(|rank| index_hit(&session, &plan, *rank)))
        }) {
            if let Some(hit) = hit? {
                detailed.insert(hit.session_id.clone(), hit);
            }
        }
        Ok(hits
            .into_iter()
            .filter_map(|hit| {
                if has_details(&hit) {
                    Some(hit)
                } else {
                    detailed.remove(&hit.session_id)
                }
            })
            .collect())
    }

    /// The excerpt of an entry around `query`.
    pub(crate) async fn entry_excerpt(
        &self,
        org_id: &str,
        session_id: &str,
        query: &str,
        context: usize,
        max_windows: usize,
    ) -> ChatHistoryResult<Option<SessionIndexExcerpt>> {
        let features = self.index_features();
        Ok(self
            .entry(org_id, session_id)
            .await?
            .map(|session| excerpt_for_features(&session, query, context, max_windows, features)))
    }
}

/// Did-you-mean suggestions for the words of a query that the tenant holds
/// nowhere (`vocabulary-trigrams`), as the lookup decided them when it read
/// each word's records in turn: the words are taken in order, a word no
/// entry of the tenant holds gets suggestions, and the words after the
/// point where the words so far share no entry get none.
async fn suggestions_for_unfound(
    conn: &mut AnyConnection,
    scope: &fts_lookup::LookupScope<'_>,
    probes: &[segments::WordProbe],
    rows: &[fts_lookup::ProbeRows],
) -> ChatHistoryResult<Vec<String>> {
    // The agent filter applies to the ranking, not to whether a word is held.
    let unscoped = fts_lookup::LookupScope {
        agent: None,
        ..*scope
    };
    let mut suggestions: Vec<String> = Vec::new();
    for (at, (probe, probe_rows)) in probes.iter().zip(rows).enumerate() {
        if !fts_lookup::scope_holds_any(conn, &unscoped, probe_rows).await? {
            if probe.has_trigrams() {
                for term in fts_segments::suggestions(conn, scope.org_id, &probe.word).await? {
                    if !suggestions.contains(&term) {
                        suggestions.push(term);
                    }
                }
            }
            break;
        }
        if at + 1 < probes.len()
            && fts_lookup::bounded_candidates(
                conn,
                &unscoped,
                &rows[..=at],
                &fts_lookup::PhraseRows::default(),
                0,
            )
            .await?
            .is_empty()
        {
            break;
        }
    }
    suggestions.truncate(segments::MAX_SUGGESTIONS);
    Ok(suggestions)
}

/// How long a rebuild in batches leaves the writer free between two batches
/// (`chat_history::session_index`'s `SQLITE_WRITER_YIELD`).
pub(crate) const SQLITE_WRITER_YIELD: std::time::Duration = std::time::Duration::from_millis(100);

#[cfg(test)]
mod rebuild_parse_tests {
    use super::*;
    use crate::chat_history::session_index::SessionIndexEntry;

    /// 0.6.18 HF-rebuild-parse: a batched replace of an entry with many
    /// segments decodes the entry it replaces once, not once per batch. Here
    /// 400 log events of about 5 KB make some 30 segments, written one per
    /// batch (`batch_rows` 125); the second replace removes them all.
    ///
    /// Revert check: the drop loop decodes the stored entry in every batch
    /// again, and the count is the number of batches.
    #[tokio::test]
    async fn a_batched_replace_decodes_the_old_entry_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let key = super::super::fts_store::history_database_key(&crate::SymmetricKey::from_bytes(
            [0x31; 32],
        ));
        let store = Fts5HistoryStore::open(&dir.path().join("history.sqlite"), key)
            .await
            .expect("open the store");
        let session_id = "7a0c5e2f-0000-4000-8000-000000000018";
        let doc = |source_seq: i64| SessionIndexDocument {
            org_id: "00000000-0000-0000-0000-000000000000".to_string(),
            session_id: session_id.to_string(),
            metadata: crate::SessionIndexMetadata::default(),
            entries: (1..=400u32)
                .map(|i| SessionIndexEntry {
                    event_idx: Some(i),
                    kind: crate::IndexedTurnKind::Log,
                    text: format!("w{i}x ").repeat(900),
                    created_at: None,
                })
                .collect(),
            urls: Vec::new(),
            source_seq,
        };
        let first = store.prepare_entry(&doc(400));
        let batches = segments::all_ranges(&first.payload.turns).len();
        assert!(batches > 10, "enough segments to batch: {batches}");
        store.replace_entry_in_batches(&first, 125).await.expect("first write");
        let count = || {
            OLD_ENTRY_DECODES
                .lock()
                .map(|decodes| decodes.iter().filter(|id| id.as_str() == session_id).count())
                .unwrap_or(0)
        };
        let before = count();
        store
            .replace_entry_in_batches(&store.prepare_entry(&doc(401)), 125)
            .await
            .expect("replace");
        let decodes = count() - before;
        assert_eq!(
            decodes, 1,
            "a batched replace decodes the old entry once ({batches} segments, one per batch)"
        );
    }
}
