// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The coding-session index over `history.sqlite` (SDS3 cutover step 2;
//! `specs/Fleet-Session-Archive.md` §4 "Index", and
//! `specs/Encrypted-Chat-History-Database.md` § "Page-level encryption of the
//! history database (SDS2, SDS3)", "The coding-session index").
//!
//! An entry is a `chat_sessions` record of kind `coding` in `history.sqlite`,
//! with its tenant (`org_id`), and its tokens are rows of
//! `chat_session_tokens` with the same tenant: the same rows the SDS8 store
//! keeps in `daemon.sqlite` (`chat_history::session_index`), the payload as
//! an `AHZ1` frame and the tokens in the clear inside the encrypted file. The
//! rendering, the ranking, the excerpts and the append's merge are the SDS8
//! functions; only where the rows live differs.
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

use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest as _, Sha256};
use sqlx::any::AnyRow;
use sqlx::{AnyConnection, Row as _};

use super::fts_store::Fts5HistoryStore;
use super::sessions::SESSION_COLUMNS;
use crate::chat_history::session_index::{
    PENDING_SOURCE_SEQ, PreparedSessionIndex, QueryPlan, SESSION_SEARCH_MAX_CANDIDATES,
    SESSION_SEARCH_SCAN_WITHOUT_TOKENS, SessionIndexAppend, SessionIndexAppendOutcome,
    SessionIndexBacklogItem, SessionIndexBacklogScope, SessionIndexDocument, SessionIndexExcerpt,
    SessionIndexQuery, SessionIndexSearch, append_payload, appended_agent, entry_payload,
    entry_summary, entry_times, excerpt_of, query_plain_tokens, rank_session_hits,
    session_index_plain_tokens,
};
use crate::chat_history::{
    BlindTokenKind, ChatHistoryError, ChatHistoryResult, ChatSessionSummary, DecryptedChatSession,
    ImmediateTx, SessionColumns, compress_framed, decompress_framed, format_chat_timestamp,
    parse_chat_timestamp,
};

/// Rows per multi-row token insert (four binds each).
const TOKEN_INSERT_CHUNK: usize = 400;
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

/// What a session's tokens must gain and lose.
struct TokenDifference {
    missing: Vec<(BlindTokenKind, String)>,
    stale: Vec<(i64, String)>,
}

async fn token_difference(
    conn: &mut AnyConnection,
    org_id: &str,
    session_id: &str,
    tokens: &[(BlindTokenKind, String)],
) -> ChatHistoryResult<TokenDifference> {
    let rows = sqlx::query(
        "SELECT token, token_kind, org_id FROM chat_session_tokens WHERE session_id = ?",
    )
    .bind(session_id)
    .fetch_all(&mut *conn)
    .await?;
    let mut held: BTreeSet<(i64, String)> = BTreeSet::new();
    for row in &rows {
        // Another tenant's rows under the same id are neither kept nor
        // removed.
        if row.try_get::<String, _>("org_id")? == org_id {
            held.insert((row.try_get("token_kind")?, row.try_get("token")?));
        }
    }
    let mut missing = Vec::new();
    for (kind, token) in tokens {
        if !held.remove(&(i64::from(kind.as_i32()), token.clone())) {
            missing.push((*kind, token.clone()));
        }
    }
    Ok(TokenDifference {
        missing,
        stale: held.into_iter().collect(),
    })
}

async fn insert_tokens(
    conn: &mut AnyConnection,
    org_id: &str,
    session_id: &str,
    tokens: &[(BlindTokenKind, String)],
) -> ChatHistoryResult<()> {
    for chunk in tokens.chunks(TOKEN_INSERT_CHUNK) {
        let values = vec!["(?, ?, ?, ?)"; chunk.len()].join(", ");
        let sql = format!(
            "INSERT INTO chat_session_tokens (token, token_kind, session_id, org_id) \
             VALUES {values} ON CONFLICT DO NOTHING"
        );
        let mut query = sqlx::query(&sql);
        for (kind, token) in chunk {
            query = query
                .bind(token.as_str())
                .bind(i64::from(kind.as_i32()))
                .bind(session_id)
                .bind(org_id);
        }
        query.execute(&mut *conn).await?;
    }
    Ok(())
}

async fn delete_tokens(
    conn: &mut AnyConnection,
    org_id: &str,
    session_id: &str,
    stale: &[(i64, String)],
) -> ChatHistoryResult<()> {
    let mut by_kind: BTreeMap<i64, Vec<&str>> = BTreeMap::new();
    for (kind, token) in stale {
        by_kind.entry(*kind).or_default().push(token);
    }
    for (kind, tokens) in &by_kind {
        for chunk in tokens.chunks(ID_CHUNK) {
            let sql = format!(
                "DELETE FROM chat_session_tokens WHERE session_id = ? AND org_id = ? \
                 AND token_kind = ? AND token IN ({})",
                vec!["?"; chunk.len()].join(", ")
            );
            let mut query = sqlx::query(&sql).bind(session_id).bind(org_id).bind(*kind);
            for token in chunk {
                query = query.bind(*token);
            }
            query.execute(&mut *conn).await?;
        }
    }
    Ok(())
}

/// Make the tokens of `session_id` in `org_id` exactly `tokens`.
async fn replace_tokens(
    conn: &mut AnyConnection,
    org_id: &str,
    session_id: &str,
    tokens: &[(BlindTokenKind, String)],
) -> ChatHistoryResult<()> {
    let difference = token_difference(conn, org_id, session_id, tokens).await?;
    delete_tokens(conn, org_id, session_id, &difference.stale).await?;
    insert_tokens(conn, org_id, session_id, &difference.missing).await
}

/// The entries of `org_id` holding every probe.
async fn candidate_ids(
    conn: &mut AnyConnection,
    org_id: &str,
    probes: &[(BlindTokenKind, String)],
) -> ChatHistoryResult<Vec<String>> {
    let mut by_kind: BTreeMap<i64, Vec<&str>> = BTreeMap::new();
    for (kind, token) in probes {
        by_kind.entry(i64::from(kind.as_i32())).or_default().push(token);
    }
    let clauses: Vec<String> = by_kind
        .values()
        .map(|tokens| {
            format!(
                "(token_kind = ? AND token IN ({}))",
                vec!["?"; tokens.len()].join(", ")
            )
        })
        .collect();
    let sql = format!(
        "SELECT session_id FROM chat_session_tokens WHERE org_id = ? AND ({}) \
         GROUP BY session_id HAVING COUNT(*) = ?",
        clauses.join(" OR ")
    );
    let mut query = sqlx::query(&sql).bind(org_id);
    for (kind, tokens) in &by_kind {
        query = query.bind(*kind);
        for token in tokens {
            query = query.bind(*token);
        }
    }
    let rows = query
        .bind(i64::try_from(probes.len()).unwrap_or(i64::MAX))
        .fetch_all(&mut *conn)
        .await?;
    rows.iter()
        .map(|row| row.try_get::<String, _>("session_id").map_err(Into::into))
        .collect()
}

/// The entries of `ids` in `org_id`, most recently updated first, at most
/// `max`; whether more matched.
async fn load_entries(
    conn: &mut AnyConnection,
    org_id: &str,
    ids: &[String],
    max: usize,
) -> ChatHistoryResult<(Vec<AnyRow>, bool)> {
    let mut dated: Vec<(String, String)> = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(ID_CHUNK) {
        let sql = format!(
            "SELECT session_id, updated_at FROM chat_sessions \
             WHERE org_id = ? AND session_kind = 'coding' AND index_source_seq IS NOT NULL \
               AND session_id IN ({})",
            vec!["?"; chunk.len()].join(", ")
        );
        let mut query = sqlx::query(&sql).bind(org_id);
        for id in chunk {
            query = query.bind(id);
        }
        for row in query.fetch_all(&mut *conn).await? {
            dated.push((row.try_get("updated_at")?, row.try_get("session_id")?));
        }
    }
    dated.sort_by(|a, b| {
        parse_chat_timestamp(&b.0)
            .cmp(&parse_chat_timestamp(&a.0))
            .then_with(|| a.1.cmp(&b.1))
    });
    let truncated = dated.len() > max;
    dated.truncate(max);
    let mut rows = Vec::with_capacity(dated.len());
    for chunk in dated.chunks(ID_CHUNK) {
        let sql = format!(
            "SELECT {} FROM chat_sessions \
             WHERE org_id = ? AND session_kind = 'coding' AND session_id IN ({})",
            entry_select(),
            vec!["?"; chunk.len()].join(", ")
        );
        let mut query = sqlx::query(&sql).bind(org_id);
        for (_, id) in chunk {
            query = query.bind(id);
        }
        rows.extend(query.fetch_all(&mut *conn).await?);
    }
    Ok((rows, truncated))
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
             WHERE org_id = ? AND session_id IN ({})",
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

impl Fts5HistoryStore {
    /// Render and tokenize the entry `doc` describes, without touching a
    /// database (see `EncryptedChatHistoryStore::prepare_session_index`).
    pub fn prepare_entry(&self, doc: &SessionIndexDocument) -> PreparedSessionIndex {
        let payload = entry_payload(doc);
        let plain_tokens = session_index_plain_tokens(
            &payload.title,
            payload.turns.iter().map(|t| t.content.as_str()),
        );
        PreparedSessionIndex {
            org_id: doc.org_id.clone(),
            session_id: doc.session_id.clone(),
            payload,
            sealed: None,
            tokens: Vec::new(),
            plain_tokens,
            source_seq: doc.source_seq,
        }
    }

    /// Replace an entry in one `history.sqlite` transaction.
    pub(crate) async fn replace_entry(&self, doc: &SessionIndexDocument) -> ChatHistoryResult<()> {
        let prepared = self.prepare_entry(doc);
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let result = async {
            write_entry_row(
                tx.conn(),
                &prepared.org_id,
                &prepared.session_id,
                &prepared.payload.extra_metadata.get("agent").cloned().unwrap_or_default(),
                &prepared.payload,
                prepared.source_seq,
                None,
            )
            .await?;
            replace_tokens(
                tx.conn(),
                &prepared.org_id,
                &prepared.session_id,
                &prepared.plain_tokens,
            )
            .await
        }
        .await;
        tx.finish(result).await
    }

    /// Replace an entry in transactions of at most `batch_rows` token rows
    /// each (see `EncryptedChatHistoryStore::replace_session_index_in_batches`):
    /// the row first, marked pending; the missing tokens; the stale ones;
    /// then the covered sequence, unless the entry changed meanwhile.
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
        let batch_rows = batch_rows.max(1);
        let org_id = prepared.org_id.as_str();
        let session_id = prepared.session_id.as_str();
        let provider = prepared.payload.extra_metadata.get("agent").cloned().unwrap_or_default();
        let (content_hash, difference) = {
            let mut tx = ImmediateTx::begin(&self.pool).await?;
            let result = async {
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
                let difference =
                    token_difference(tx.conn(), org_id, session_id, &prepared.plain_tokens).await?;
                Ok((hash, difference))
            }
            .await;
            tx.finish(result).await?
        };
        for chunk in difference.missing.chunks(batch_rows) {
            tokio::time::sleep(SQLITE_WRITER_YIELD).await;
            let mut tx = ImmediateTx::begin(&self.pool).await?;
            let result = insert_tokens(tx.conn(), org_id, session_id, chunk).await;
            tx.finish(result).await?;
        }
        for chunk in difference.stale.chunks(batch_rows) {
            tokio::time::sleep(SQLITE_WRITER_YIELD).await;
            let mut tx = ImmediateTx::begin(&self.pool).await?;
            let result = delete_tokens(tx.conn(), org_id, session_id, chunk).await;
            tx.finish(result).await?;
        }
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
    /// `EncryptedChatHistoryStore::append_session_index_retrying`).
    pub(crate) async fn append_entry(
        &self,
        append: &SessionIndexAppend,
        attempts: usize,
    ) -> ChatHistoryResult<SessionIndexAppendOutcome> {
        for _attempt in 0..attempts.max(1) {
            let stored = {
                let mut conn = self.pool.acquire().await?;
                read_entry(&mut conn, &append.org_id, &append.session_id).await?
            };
            let Some(stored) = stored else {
                return Ok(SessionIndexAppendOutcome::Missing);
            };
            let (payload, texts, added, source_seq) =
                append_payload(append, &stored.session, stored.source_seq);
            let provider = appended_agent(&payload, &stored.session);
            let tokens =
                session_index_plain_tokens(&payload.title, texts.iter().map(String::as_str));
            let mut tx = ImmediateTx::begin(&self.pool).await?;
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
                    let result =
                        insert_tokens(tx.conn(), &append.org_id, &append.session_id, &tokens).await;
                    tx.finish(result).await?;
                    return Ok(SessionIndexAppendOutcome::Appended { added });
                }
                Err(ChatHistoryError::InvalidArgument(_)) => tx.rollback().await,
                Err(other) => {
                    tx.rollback().await;
                    return Err(other);
                }
            }
        }
        Ok(SessionIndexAppendOutcome::Conflict)
    }

    /// Remove an entry and its tokens.
    pub(crate) async fn delete_entry(
        &self,
        org_id: &str,
        session_id: &str,
    ) -> ChatHistoryResult<()> {
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let result = async {
            sqlx::query("DELETE FROM chat_session_tokens WHERE session_id = ? AND org_id = ?")
                .bind(session_id)
                .bind(org_id)
                .execute(&mut *tx.conn())
                .await?;
            sqlx::query("DELETE FROM chat_sessions WHERE session_id = ? AND org_id = ?")
                .bind(session_id)
                .bind(org_id)
                .execute(&mut *tx.conn())
                .await?;
            Ok(())
        }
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
    /// `EncryptedChatHistoryStore::search_session_index`).
    pub(crate) async fn search_entries(
        &self,
        org_id: &str,
        query: &SessionIndexQuery,
    ) -> ChatHistoryResult<SessionIndexSearch> {
        let plan = QueryPlan::new(query.query.trim());
        if plan.phrase.is_empty() {
            return Ok(SessionIndexSearch::default());
        }
        let mut conn = self.pool.acquire().await?;
        let (rows, truncated) = match query_plain_tokens(&plan) {
            Some(probes) => {
                let ids = candidate_ids(&mut conn, org_id, &probes).await?;
                load_entries(&mut conn, org_id, &ids, SESSION_SEARCH_MAX_CANDIDATES).await?
            }
            None => (
                recent_entries(&mut conn, org_id, SESSION_SEARCH_SCAN_WITHOUT_TOKENS).await?,
                false,
            ),
        };
        let candidates = rows.len();
        let sessions = rows.iter().map(decode_entry).collect::<ChatHistoryResult<Vec<_>>>()?;
        Ok(SessionIndexSearch {
            hits: rank_session_hits(sessions, &plan, query),
            candidates,
            truncated,
        })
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
        Ok(self
            .entry(org_id, session_id)
            .await?
            .map(|session| excerpt_of(&session, query, context, max_windows)))
    }
}

/// How long a rebuild in batches leaves the writer free between two batches
/// (`chat_history::session_index`'s `SQLITE_WRITER_YIELD`).
const SQLITE_WRITER_YIELD: std::time::Duration = std::time::Duration::from_millis(100);
