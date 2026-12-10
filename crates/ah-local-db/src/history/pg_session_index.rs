// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The coding-session index over PostgreSQL's history content store (FSA12;
//! `specs/Fleet-Session-Archive.md` §4 "Index", and
//! `specs/Encrypted-Chat-History-Database.md` § "Tenant-scoped history
//! (FSA12)", "The PostgreSQL content store").
//!
//! An entry is the tenant's `session-history` row of `conversations` (owner
//! `''`): its chat-session record (`record`) holds the rendered entry, as a
//! `chat_sessions` row of kind `coding` holds it in `history.sqlite`
//! ([`super::fts_session_index`]); `index_source_seq` is the recording
//! sequence it covers and `content_hash` the SHA-256 of its payload, the
//! guard of an append's compare-and-set. The rendering, the append's merge,
//! the ranking and the excerpts are the shared FSA5 functions; only where the
//! rows live and how the candidates are found differ:
//!
//! - an entry's index is its rows of `history_index_segments` (migration
//!   `20261126001000_history_index_segments`): per segment and text class,
//!   pieces of at most 64 KiB of the text the SQLite store's word rows hold,
//!   each with its identifier parts and a stemmed vector, because
//!   PostgreSQL refuses a `tsvector` over 1 MiB and an entry holds up to
//!   16 MiB. A search's candidates are the entries every word of the query
//!   finds there by the lookup rule both backends share
//!   ([`super::segments`]): with `full-trigrams` a word of three or more
//!   characters as a substring of a row's folded text (`LIKE`, served by
//!   `pg_trgm`'s GIN index), otherwise as a stemmed word or phrase of a
//!   row's vector, or, with `vocabulary-trigrams`, any word of the tenant's
//!   vocabulary (`history_index_words`) that holds it; its identifier
//!   phrase finds it either way. The ranking reads which classes' rows hold
//!   each word and the whole query, as on SQLite, and decodes only the
//!   records of the page it returns;
//! - an entry records the features it was indexed with
//!   (`index_features`): one indexed with other features than the index's
//!   is in the backlog, so changing the setting rebuilds the entries through
//!   the ordinary catch-up;
//! - every statement runs on the caller's connection, its transaction signed
//!   for the entry's tenant, or in a transaction this index signs itself
//!   ([`crate::Database::begin_tenant_tx`]): such a transaction has no
//!   member, so the owner policy admits exactly the tenant's rows.
//!
//! Nothing here is sealed or keyed: the relation holds the history in the
//! clear, protected at rest by the database's own encryption (the spec's
//! "Keys"). So the index needs no master key, and no `chat_history_meta`
//! salt.

use sha2::{Digest as _, Sha256};
use sqlx::{AnyConnection, Row as _};

use ah_domain_types::conversation::SESSION_HISTORY_SOURCE;

use super::pg_store::{
    StoredSessionRecord, conversation_of_session, into_store_error, placeholders, tx_error,
    write_row,
};
use super::segments::{self, ClassMask, HistoryIndexFeatures, TextClass};
use super::sessions::SessionIndexStore;
use crate::chat_history::session_index::{
    IndexCandidate, IndexEvidence, PreparedSessionIndex, QueryPlan, RANK_STEPS,
    SESSION_INDEX_PROFILE, SESSION_SEARCH_MAX_CANDIDATES, SESSION_SEARCH_SCAN_WITHOUT_TOKENS,
    SessionIndexAppend, SessionIndexAppendOutcome, SessionIndexBacklogItem,
    SessionIndexBacklogScope, SessionIndexDocument, SessionIndexExcerpt, SessionIndexHit,
    SessionIndexQuery, SessionIndexSearch, append_payload, appended_agent, capped_candidates,
    entry_payload, entry_summary, entry_times, excerpt_for_features, has_details, index_hit,
    index_rank, map_in_parallel, payload_turn_kinds, rank_index_candidates, rank_of_hit,
    rank_session_hits, ranked_hit, summed_word_scores,
};
use crate::chat_history::{
    ChatAeadCipher, ChatConversationPayload, ChatHistoryError, ChatHistoryResult, ChatOrigin,
    ChatSurface, DecryptedChatSession, TENANT_WIDE_OWNER, compress_framed,
};

/// The columns an entry read selects.
const ENTRY_SELECT: &str = "record, content_hash, index_source_seq";

/// The predicate on an entry's rows (`c`) that the backlog of `scope`
/// selects, as `chat_history::session_index`'s statement decides it over
/// `chat_sessions`.
/// `MissingOrStale` also selects an entry indexed with other features than
/// `$5` (an entry from before the features were recorded counts as indexed
/// with the default ones, `words,full-trigrams`), and one written before
/// its segment rows (`index_updated_at` NULL), which a search cannot find.
const fn backlog_predicate(scope: SessionIndexBacklogScope) -> &'static str {
    match scope {
        SessionIndexBacklogScope::MissingOrStale => {
            "(c.id IS NULL OR c.index_source_seq IS NULL \
             OR COALESCE(r.acknowledged_seq, 0) > c.index_source_seq \
             OR COALESCE(c.index_features, 'words,full-trigrams') <> $5 \
             OR c.index_updated_at IS NULL)"
        }
        SessionIndexBacklogScope::Missing => "(c.id IS NULL AND $5::text IS NOT NULL)",
    }
}

/// Rows per multi-row vocabulary insert (three binds each).
const VOCAB_INSERT_CHUNK: usize = 300;

/// The session index over PostgreSQL's `conversations` (see the module
/// documentation). It keeps no state: every operation is given the
/// connection or the database it runs on.
#[derive(Debug, Clone, Copy, Default)]
pub struct PgSessionIndex {
    features: HistoryIndexFeatures,
}

/// An entry as read: decoded, with its content hash and the recording
/// sequence it covers (`NULL` as 0).
struct StoredEntry {
    session: DecryptedChatSession,
    content_hash: Vec<u8>,
    source_seq: i64,
}

/// The session an entry of `session_id` with `payload` is, under the
/// provider `provider`: the columns `chat_history::session_index` writes
/// for an entry, as a decoded row reads them back.
fn entry_session(
    session_id: &str,
    provider: &str,
    payload: &ChatConversationPayload,
) -> ChatHistoryResult<(DecryptedChatSession, Vec<u8>)> {
    let payload_json = serde_json::to_vec(payload)?;
    let content_hash = Sha256::digest(&payload_json).to_vec();
    let (_, compressed) = compress_framed(&payload_json)?;
    let (created_at, updated_at) = entry_times(payload);
    let mut payload = payload.clone();
    payload
        .extra_metadata
        .entry("session_kind".to_string())
        .or_insert_with(|| "coding".to_string());
    let session = DecryptedChatSession {
        session_id: session_id.to_string(),
        provider: provider.to_string(),
        profile_name: SESSION_INDEX_PROFILE.to_string(),
        provider_conversation_id: Some(format!("coding:{session_id}")),
        origin: ChatOrigin::Human {
            surface: ChatSurface::Cli,
        },
        cipher: ChatAeadCipher::default(),
        turn_count: u32::try_from(payload.turns.len()).unwrap_or(u32::MAX),
        uncompressed_bytes: payload_json.len(),
        compressed_bytes: compressed,
        created_at,
        updated_at,
        summary: entry_summary(&payload),
        payload,
        account_key: None,
        account_label: None,
    };
    Ok((session, content_hash))
}

/// The provider an entry built from `payload` is written under: the agent
/// its metadata names (`chat_history::session_index`'s `agent` key).
fn payload_provider(payload: &ChatConversationPayload) -> String {
    payload.extra_metadata.get("agent").cloned().unwrap_or_default()
}

/// Write the entry of `session_id` in `org_id` on `conn`. With `expected`,
/// only the row holding that content hash and sequence is replaced (an
/// append's compare-and-set), and a lost race is
/// [`ChatHistoryError::InvalidArgument`]. Returns the content hash written.
#[allow(clippy::too_many_arguments)]
pub(super) async fn write_entry(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    org_id: &str,
    session_id: &str,
    provider: &str,
    payload: &ChatConversationPayload,
    source_seq: i64,
    expected: Option<(&[u8], i64)>,
) -> ChatHistoryResult<Vec<u8>> {
    let (session, content_hash) = entry_session(session_id, provider, payload)?;
    let record = StoredSessionRecord::of(&session, None)?.frame()?;
    let transcript = conversation_of_session(&session, true);
    if let Some((expected_hash, expected_seq)) = expected {
        // The row must still be the one the append read; the guard is part
        // of the statement, so a concurrent writer cannot slip in between.
        let current = sqlx::query(
            "SELECT 1 AS one FROM conversations \
             WHERE org_id = $1 AND owner_user_id = $2 AND id = $3 AND source = $4 \
               AND content_hash = $5 AND COALESCE(index_source_seq, 0) = $6 FOR UPDATE",
        )
        .bind(org_id)
        .bind(TENANT_WIDE_OWNER)
        .bind(session_id)
        .bind(SESSION_HISTORY_SOURCE)
        .bind(expected_hash)
        .bind(expected_seq)
        .fetch_optional(&mut *conn)
        .await?;
        if current.is_none() {
            return Err(ChatHistoryError::InvalidArgument(format!(
                "the index entry of session {session_id} changed concurrently"
            )));
        }
    }
    write_row(
        conn,
        org_id,
        TENANT_WIDE_OWNER,
        &transcript,
        Some(record),
        Some((&content_hash, source_seq)),
    )
    .await
    .map_err(into_store_error)?;
    write_index_columns(conn, features, org_id, session_id, provider, payload).await?;
    Ok(content_hash)
}

/// One row of `history_index_segments` (migration
/// `20261126001000_history_index_segments`): a piece of at most
/// [`segments::PG_ROW_MAX_BYTES`] of one text class of one segment.
#[derive(Debug, Clone, PartialEq, Eq)]
struct IndexRow {
    class: TextClass,
    body: String,
    parts: String,
}

/// The index rows of `payload`: for each segment, its word rows as the
/// SQLite store writes them ([`segments::render_segment_words`]; the
/// header's title opens its authored row), each cut into bounded pieces
/// ([`segments::bounded_pieces`]) with its identifier parts cut alike, so no
/// row's vector can reach PostgreSQL's 1 MiB limit and every word is in a
/// row.
fn index_rows(payload: &ChatConversationPayload, features: HistoryIndexFeatures) -> Vec<IndexRow> {
    let kinds = payload_turn_kinds(payload);
    let mut rows = Vec::new();
    for range in segments::all_ranges(&payload.turns) {
        for (class, text) in
            segments::render_segment_words(&payload.title, &payload.turns, &kinds, range, features)
        {
            let body = match (text.title.is_empty(), text.body.is_empty()) {
                (true, _) => text.body,
                (false, true) => text.title,
                (false, false) => format!("{}\n\n{}", text.title, text.body),
            };
            let bodies = segments::bounded_pieces(&body, segments::PG_ROW_MAX_BYTES);
            let parts = segments::bounded_pieces(&text.parts, segments::PG_ROW_MAX_BYTES);
            for i in 0..bodies.len().max(parts.len()) {
                rows.push(IndexRow {
                    class,
                    body: bodies.get(i).copied().unwrap_or_default().to_string(),
                    parts: parts.get(i).copied().unwrap_or_default().to_string(),
                });
            }
        }
    }
    rows
}

/// Rows per multi-row insert into `history_index_segments` (seven binds
/// each, well under PostgreSQL's 65,535).
const SEGMENT_INSERT_CHUNK: usize = 200;

/// The index data of an entry the application derives
/// ([`super::segments`]): its segment rows (`history_index_segments`,
/// replaced whole), the features it is indexed with, its update time and
/// agent for the ranking, its identifier parts for an earlier release
/// (`parts_vector`, over at most the first 64 KiB of them, as the generated
/// vectors are bounded) and (`vocabulary-trigrams`) its words in the
/// tenant's vocabulary. The text is rendered from the payload as the SQLite
/// segments are, so both backends index the same words.
async fn write_index_columns(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    org_id: &str,
    session_id: &str,
    provider: &str,
    payload: &ChatConversationPayload,
) -> ChatHistoryResult<()> {
    let mut vocabulary = std::collections::BTreeSet::new();
    if features.vocabulary_trigrams {
        for range in segments::all_ranges(&payload.turns) {
            let text = segments::render_segment(&payload.title, &payload.turns, range, features);
            segments::vocabulary_words(&text.title, &mut vocabulary);
            segments::vocabulary_words(&text.body, &mut vocabulary);
        }
    }
    let rows = index_rows(payload, features);
    let parts = features.identifier_parts.then(|| {
        let all: String = rows
            .iter()
            .filter(|row| !row.parts.is_empty())
            .map(|row| row.parts.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        segments::bounded_pieces(&all, segments::PG_ROW_MAX_BYTES)
            .first()
            .map(|piece| (*piece).to_string())
            .unwrap_or_default()
    });
    let (_, updated_at) = entry_times(payload);
    sqlx::query(
        "UPDATE conversations SET index_features = $1, \
             parts_vector = CASE WHEN $2::text IS NULL THEN NULL \
                 ELSE pg_catalog.to_tsvector('ah_history_stem'::regconfig, \
                     ah_history_words_text($2::text)) END, \
             index_updated_at = $7, index_agent = $8 \
         WHERE org_id = $3 AND owner_user_id = $4 AND id = $5 AND source = $6",
    )
    .bind(features.to_canonical())
    .bind(parts)
    .bind(org_id)
    .bind(TENANT_WIDE_OWNER)
    .bind(session_id)
    .bind(SESSION_HISTORY_SOURCE)
    .bind(updated_at)
    .bind(provider)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        "DELETE FROM history_index_segments \
         WHERE org_id = $1 AND owner_user_id = $2 AND conversation_id = $3",
    )
    .bind(org_id)
    .bind(TENANT_WIDE_OWNER)
    .bind(session_id)
    .execute(&mut *conn)
    .await?;
    for (chunk_no, chunk) in rows.chunks(SEGMENT_INSERT_CHUNK).enumerate() {
        let values = (0..chunk.len())
            .map(|i| {
                let b = 7 * i;
                format!(
                    "(${}, ${}, ${}, ${}::integer, ${}::smallint, ${}, ${})",
                    b + 1,
                    b + 2,
                    b + 3,
                    b + 4,
                    b + 5,
                    b + 6,
                    b + 7
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "INSERT INTO history_index_segments \
                 (org_id, owner_user_id, conversation_id, row_no, class, body, parts) \
             VALUES {values}"
        );
        let mut statement = sqlx::query(&sql);
        for (i, row) in chunk.iter().enumerate() {
            let row_no = i32::try_from(chunk_no * SEGMENT_INSERT_CHUNK + i).unwrap_or(i32::MAX);
            statement = statement
                .bind(org_id)
                .bind(TENANT_WIDE_OWNER)
                .bind(session_id)
                .bind(row_no)
                .bind(i16::from(row.class.code()))
                .bind(super::pg_store::pg_text(&row.body).into_owned())
                .bind(super::pg_store::pg_text(&row.parts).into_owned());
        }
        statement.execute(&mut *conn).await?;
    }
    let words: Vec<String> = vocabulary.into_iter().collect();
    for chunk in words.chunks(VOCAB_INSERT_CHUNK) {
        let values = (0..chunk.len())
            .map(|i| format!("(${}, ${}, ${})", 3 * i + 1, 3 * i + 2, 3 * i + 3))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "INSERT INTO history_index_words (org_id, owner_user_id, word) VALUES {values} \
             ON CONFLICT DO NOTHING"
        );
        let mut statement = sqlx::query(&sql);
        for word in chunk {
            statement = statement.bind(org_id).bind(TENANT_WIDE_OWNER).bind(word.as_str());
        }
        statement.execute(&mut *conn).await?;
    }
    Ok(())
}

/// The entry of `session_id` in `org_id`, read on `conn`.
async fn read_entry(
    conn: &mut AnyConnection,
    org_id: &str,
    session_id: &str,
) -> ChatHistoryResult<Option<StoredEntry>> {
    let row = sqlx::query(&format!(
        "SELECT {ENTRY_SELECT} FROM conversations \
         WHERE org_id = $1 AND owner_user_id = $2 AND id = $3 AND source = $4 \
           AND record IS NOT NULL AND content_hash IS NOT NULL"
    ))
    .bind(org_id)
    .bind(TENANT_WIDE_OWNER)
    .bind(session_id)
    .bind(SESSION_HISTORY_SOURCE)
    .fetch_optional(&mut *conn)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    decode_entry(&row).map(Some)
}

/// An entry row decoded.
fn decode_entry(row: &sqlx::any::AnyRow) -> ChatHistoryResult<StoredEntry> {
    let frame: Vec<u8> = row.try_get("record")?;
    Ok(StoredEntry {
        session: StoredSessionRecord::from_frame(&frame)?.session(),
        content_hash: row.try_get("content_hash")?,
        source_seq: row.try_get::<Option<i64>, _>("index_source_seq")?.unwrap_or(0),
    })
}

/// Delete the entry of `session_id` in `org_id` on `conn`.
async fn delete_entry(
    conn: &mut AnyConnection,
    org_id: &str,
    session_id: &str,
) -> ChatHistoryResult<()> {
    sqlx::query(
        "DELETE FROM conversations WHERE org_id = $1 AND owner_user_id = $2 AND id = $3 \
         AND source = $4",
    )
    .bind(org_id)
    .bind(TENANT_WIDE_OWNER)
    .bind(session_id)
    .bind(SESSION_HISTORY_SOURCE)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

impl PgSessionIndex {
    /// The session index over PostgreSQL's content store, with the default
    /// index features.
    pub fn new() -> Self {
        Self::default()
    }

    /// The session index with `features` (`[history] index-features`).
    pub fn with_features(features: HistoryIndexFeatures) -> Self {
        Self { features }
    }

    /// The features this index writes and searches with.
    pub fn features(&self) -> HistoryIndexFeatures {
        self.features
    }
}

#[async_trait::async_trait]
impl SessionIndexStore for PgSessionIndex {
    /// Render the entry `doc` describes; nothing is sealed or tokenized.
    fn prepare_session_index(
        &self,
        doc: &SessionIndexDocument,
    ) -> ChatHistoryResult<PreparedSessionIndex> {
        Ok(PreparedSessionIndex {
            org_id: doc.org_id.clone(),
            session_id: doc.session_id.clone(),
            payload: entry_payload(doc),
            sealed: None,
            source_seq: doc.source_seq,
        })
    }

    async fn replace_session_index(
        &self,
        conn: &mut AnyConnection,
        doc: &SessionIndexDocument,
    ) -> ChatHistoryResult<()> {
        let prepared = self.prepare_session_index(doc)?;
        write_entry(
            conn,
            self.features,
            &prepared.org_id,
            &prepared.session_id,
            &payload_provider(&prepared.payload),
            &prepared.payload,
            prepared.source_seq,
            None,
        )
        .await
        .map(|_| ())
    }

    /// The entry is one row, so it is written in one transaction signed for
    /// its tenant whatever `batch_rows` says: the batches of the other
    /// stores bound how many token rows one transaction writes, and there
    /// are none here.
    async fn replace_session_index_in_batches(
        &self,
        db: &crate::Database,
        prepared: &PreparedSessionIndex,
        _batch_rows: usize,
    ) -> ChatHistoryResult<()> {
        if prepared.sealed.is_some() {
            return Err(ChatHistoryError::InvalidArgument(
                "this entry was prepared by another session index".to_string(),
            ));
        }
        let mut tx = db.begin_tenant_tx(&prepared.org_id).await.map_err(tx_error)?;
        write_entry(
            &mut tx,
            self.features,
            &prepared.org_id,
            &prepared.session_id,
            &payload_provider(&prepared.payload),
            &prepared.payload,
            prepared.source_seq,
            None,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Add events to an entry, retrying a lost compare-and-set at most
    /// `attempts` times, as the other session indexes do: the entry is read
    /// in a transaction of its own, merged with no transaction open, and
    /// written only if it is still the row that was read.
    async fn append_session_index_retrying(
        &self,
        db: &crate::Database,
        append: &SessionIndexAppend,
        attempts: usize,
    ) -> ChatHistoryResult<SessionIndexAppendOutcome> {
        for _attempt in 0..attempts.max(1) {
            let stored = {
                let mut tx = db.begin_tenant_tx(&append.org_id).await.map_err(tx_error)?;
                let stored = read_entry(&mut tx, &append.org_id, &append.session_id).await?;
                tx.rollback().await?;
                stored
            };
            let Some(stored) = stored else {
                return Ok(SessionIndexAppendOutcome::Missing);
            };
            let (payload, added, source_seq) =
                append_payload(append, &stored.session, stored.source_seq);
            let provider = appended_agent(&payload, &stored.session);
            let mut tx = db.begin_tenant_tx(&append.org_id).await.map_err(tx_error)?;
            let written = write_entry(
                &mut tx,
                self.features,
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
                    tx.commit().await?;
                    return Ok(SessionIndexAppendOutcome::Appended { added });
                }
                Err(ChatHistoryError::InvalidArgument(_)) => {
                    tx.rollback().await?;
                }
                Err(other) => {
                    let _ = tx.rollback().await;
                    return Err(other);
                }
            }
        }
        Ok(SessionIndexAppendOutcome::Conflict)
    }

    async fn delete_session_index(
        &self,
        conn: &mut AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> ChatHistoryResult<()> {
        delete_entry(conn, org_id, session_id).await
    }

    async fn session_index_entry(
        &self,
        conn: &mut AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> ChatHistoryResult<Option<DecryptedChatSession>> {
        Ok(read_entry(conn, org_id, session_id).await?.map(|stored| stored.session))
    }

    async fn session_index_source_seq(
        &self,
        conn: &mut AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> ChatHistoryResult<Option<i64>> {
        let row = sqlx::query(
            "SELECT index_source_seq FROM conversations \
             WHERE org_id = $1 AND owner_user_id = $2 AND id = $3 AND source = $4",
        )
        .bind(org_id)
        .bind(TENANT_WIDE_OWNER)
        .bind(session_id)
        .bind(SESSION_HISTORY_SOURCE)
        .fetch_optional(&mut *conn)
        .await?;
        Ok(match row {
            Some(row) => row.try_get::<Option<i64>, _>("index_source_seq")?,
            None => None,
        })
    }

    /// The sessions of `org_id` (and, with `include_rowless_recordings`,
    /// the recordings without a session row) whose entry is in `scope`'s
    /// backlog, as `chat_history::session_index`'s statement selects them,
    /// with the entries on `conversations`.
    async fn session_index_backlog_scoped(
        &self,
        conn: &mut AnyConnection,
        org_id: &str,
        include_rowless_recordings: bool,
        scope: SessionIndexBacklogScope,
        limit: usize,
    ) -> ChatHistoryResult<Vec<SessionIndexBacklogItem>> {
        let limit = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
        let predicate = backlog_predicate(scope);
        // `sessions.org_id` is a `uuid` on PostgreSQL; compared as text.
        let rows = sqlx::query(&format!(
            "SELECT s.id AS session_id, COALESCE(r.acknowledged_seq, 0) AS acknowledged_seq \
             FROM sessions s \
             LEFT JOIN recordings_index r ON r.session_id = s.id \
             LEFT JOIN conversations c \
                    ON c.org_id = CAST(s.org_id AS TEXT) AND c.owner_user_id = $2 \
                   AND c.id = s.id AND c.source = $3 \
             WHERE CAST(s.org_id AS TEXT) = $1 \
               AND {predicate} \
             ORDER BY s.started_at DESC, s.id ASC \
             LIMIT $4"
        ))
        .bind(org_id)
        .bind(TENANT_WIDE_OWNER)
        .bind(SESSION_HISTORY_SOURCE)
        .bind(limit)
        .bind(self.features.to_canonical())
        .fetch_all(&mut *conn)
        .await?;
        let mut items = Vec::with_capacity(rows.len());
        for row in &rows {
            items.push(SessionIndexBacklogItem {
                session_id: row.try_get("session_id")?,
                has_session_row: true,
                acknowledged_seq: row.try_get("acknowledged_seq")?,
            });
        }
        if include_rowless_recordings && (items.len() as i64) < limit {
            let rest = limit - items.len() as i64;
            let rows = sqlx::query(&format!(
                "SELECT r.session_id AS session_id, r.acknowledged_seq AS acknowledged_seq \
                 FROM recordings_index r \
                 LEFT JOIN sessions s ON s.id = r.session_id \
                 LEFT JOIN conversations c \
                        ON c.org_id = $1 AND c.owner_user_id = $2 \
                       AND c.id = r.session_id AND c.source = $3 \
                 WHERE s.id IS NULL \
                   AND {predicate} \
                 ORDER BY r.session_id ASC \
                 LIMIT $4"
            ))
            .bind(org_id)
            .bind(TENANT_WIDE_OWNER)
            .bind(SESSION_HISTORY_SOURCE)
            .bind(rest)
            .bind(self.features.to_canonical())
            .fetch_all(&mut *conn)
            .await?;
            for row in &rows {
                items.push(SessionIndexBacklogItem {
                    session_id: row.try_get("session_id")?,
                    has_session_row: false,
                    acknowledged_seq: row.try_get("acknowledged_seq")?,
                });
            }
        }
        Ok(items)
    }

    /// Search the entries of `org_id`. The candidates are the entries every
    /// word of the query finds in their segment rows
    /// (`history_index_segments`; [`probe_rows`], the lookup rule the SQLite
    /// segment index applies too), ranked from the index alone
    /// (`specs/Encrypted-Chat-History-Database.md`, "Search ranks from the
    /// index"): which classes' rows hold each word and the whole query
    /// ([`class_masks`]), then [`index_rank`] and [`rank_index_candidates`];
    /// only the records of the page returned are decoded. A query without a
    /// word verifies the most recent [`SESSION_SEARCH_SCAN_WITHOUT_TOKENS`]
    /// entries against their transcripts, as before.
    async fn rank_session_index(
        &self,
        conn: &mut AnyConnection,
        org_id: &str,
        query: &SessionIndexQuery,
    ) -> ChatHistoryResult<SessionIndexSearch> {
        let features = self.features;
        let raw = query.query.trim();
        let plan = QueryPlan::for_features(raw, features);
        if plan.phrase.is_empty() {
            return Ok(SessionIndexSearch {
                features: features.features(),
                ..SessionIndexSearch::default()
            });
        }
        let probes = segments::word_probes(raw, &plan.words, features);
        if probes.is_empty() {
            let rows = sqlx::query(&format!(
                "SELECT {ENTRY_SELECT} FROM conversations \
                 WHERE org_id = $1 AND owner_user_id = $2 AND source = $3 \
                   AND record IS NOT NULL AND content_hash IS NOT NULL \
                   AND index_source_seq IS NOT NULL \
                 ORDER BY activity DESC, id ASC LIMIT $4"
            ))
            .bind(org_id)
            .bind(TENANT_WIDE_OWNER)
            .bind(SESSION_HISTORY_SOURCE)
            .bind(i64::try_from(SESSION_SEARCH_SCAN_WITHOUT_TOKENS).unwrap_or(i64::MAX))
            .fetch_all(&mut *conn)
            .await?;
            let sessions = rows
                .iter()
                .map(|row| decode_entry(row).map(|stored| stored.session))
                .collect::<ChatHistoryResult<Vec<_>>>()?;
            let candidates = sessions.len();
            return Ok(SessionIndexSearch {
                hits: rank_session_hits(sessions, &plan, query),
                candidates,
                truncated: false,
                features: features.features(),
                unserved: Vec::new(),
                suggestions: Vec::new(),
            });
        }
        // Each word as a predicate over a segment row, and the texts whose
        // word rows tell its classes (`ProbePredicate`).
        let mut predicates = Vec::with_capacity(probes.len());
        for probe in &probes {
            let expansion = if features.vocabulary_trigrams
                && !features.full_trigrams
                && probe.has_trigrams()
                && probe.word_runs().len() == 1
            {
                vocabulary_expansion(conn, org_id, &probe.word).await?
            } else {
                Vec::new()
            };
            predicates.push(ProbePredicate::of(features, probe, &expansion));
        }
        let suggestions = if features.vocabulary_trigrams {
            suggestions_for_unfound(conn, org_id, &probes, &predicates).await?
        } else {
            Vec::new()
        };
        // The candidates, the most recently updated first, at most the cap
        // and one (`recent_candidates`); only the capped ones are ranked, as
        // on SQLite.
        let found = recent_candidates(
            conn,
            org_id,
            query.agent.as_deref(),
            &predicates,
            SESSION_SEARCH_MAX_CANDIDATES + 1,
        )
        .await?;
        let (mut candidates, considered, truncated) = capped_candidates(found, query);
        let capped: Vec<String> = candidates.iter().map(|c| c.session_id.clone()).collect();
        let mut evidence = Vec::with_capacity(predicates.len());
        let mut phrase_classes = std::collections::BTreeMap::new();
        if !capped.is_empty() {
            for predicate in &predicates {
                evidence.push(class_masks(conn, org_id, &predicate.words, Some(&capped)).await?);
            }
            phrase_classes = class_masks(
                conn,
                org_id,
                std::slice::from_ref(&plan.phrase),
                Some(&capped),
            )
            .await?;
        }
        for candidate in &mut candidates {
            candidate.rank = index_rank(&IndexEvidence {
                words: evidence
                    .iter()
                    .map(|classes| classes.get(&candidate.session_id).copied().unwrap_or(0))
                    .collect(),
                phrase: phrase_classes.get(&candidate.session_id).copied().unwrap_or(0),
            });
        }
        // The score (SDS-AREQ17, operator decision 2026-12-05): for each
        // query word, each candidate's best class-weighted `ts_rank_cd`.
        let mut per_word = Vec::with_capacity(predicates.len());
        if !capped.is_empty() {
            for predicate in &predicates {
                per_word.push(rank_scores(conn, org_id, &predicate.words, &capped).await?);
            }
        }
        let scores = summed_word_scores(per_word);
        let hits = rank_index_candidates(candidates, &scores, query)
            .into_iter()
            .map(|(candidate, rank, score)| ranked_hit(&candidate.session_id, rank, score))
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

    async fn search_session_index(
        &self,
        conn: &mut AnyConnection,
        org_id: &str,
        query: &SessionIndexQuery,
    ) -> ChatHistoryResult<SessionIndexSearch> {
        let mut found = self.rank_session_index(conn, org_id, query).await?;
        found.hits = self.session_index_hit_details(conn, org_id, query, found.hits).await?;
        Ok(found)
    }

    /// The records of the hits without details decoded, on several threads
    /// ([`map_in_parallel`]), for their snippets and metadata.
    async fn session_index_hit_details(
        &self,
        conn: &mut AnyConnection,
        org_id: &str,
        query: &SessionIndexQuery,
        hits: Vec<SessionIndexHit>,
    ) -> ChatHistoryResult<Vec<SessionIndexHit>> {
        let wanted: Vec<&str> = hits
            .iter()
            .filter(|hit| !has_details(hit))
            .map(|hit| hit.session_id.as_str())
            .collect();
        if wanted.is_empty() {
            return Ok(hits);
        }
        let plan = QueryPlan::for_features(query.query.trim(), self.features);
        let sql = format!(
            "SELECT id, {ENTRY_SELECT} FROM conversations \
             WHERE org_id = $1 AND owner_user_id = $2 AND source = $3 AND id IN ({})",
            placeholders(4, wanted.len())
        );
        let mut statement = sqlx::query(&sql)
            .bind(org_id)
            .bind(TENANT_WIDE_OWNER)
            .bind(SESSION_HISTORY_SOURCE);
        for id in &wanted {
            statement = statement.bind(*id);
        }
        let rows = statement.fetch_all(&mut *conn).await?;
        let ranks: std::collections::BTreeMap<&str, _> = hits
            .iter()
            .map(|hit| (hit.session_id.as_str(), (rank_of_hit(hit), hit.score)))
            .collect();
        let mut detailed = std::collections::BTreeMap::new();
        for hit in map_in_parallel(&rows, |row| -> ChatHistoryResult<Option<_>> {
            let id: String = row.try_get("id")?;
            let session = decode_entry(row)?.session;
            Ok(ranks
                .get(id.as_str())
                .map(|(rank, score)| (id, index_hit(&session, &plan, *rank, *score))))
        }) {
            if let Some((id, hit)) = hit? {
                detailed.insert(id, hit);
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

    async fn session_index_excerpt(
        &self,
        conn: &mut AnyConnection,
        org_id: &str,
        session_id: &str,
        query: &str,
        context: usize,
        max_windows: usize,
    ) -> ChatHistoryResult<Option<SessionIndexExcerpt>> {
        let features = self.features;
        Ok(read_entry(conn, org_id, session_id).await?.map(|stored| {
            excerpt_for_features(&stored.session, query, context, max_windows, features)
        }))
    }
}

/// One word of a query as a predicate over a segment row `h` of
/// `history_index_segments`, by the lookup rule both backends share
/// ([`segments`]): with `full-trigrams` a word of three or more characters
/// is a substring of the row's folded text (`LIKE`, narrowed by `pg_trgm`)
/// or its identifier phrase is a phrase of the row's vector; otherwise one
/// of its word alternatives (the word, its vocabulary terms, its identifier
/// phrase) is a stemmed word or phrase of the row's vector.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ProbePredicate {
    /// The `LIKE` pattern of the substring rule, when it applies.
    substring: Option<String>,
    /// The texts whose phrases find the word: the identifier phrase alone
    /// with the substring rule, every word alternative without it.
    phrases: Vec<String>,
    /// The word alternatives: the texts whose rows tell the word's classes
    /// ([`class_masks`]).
    words: Vec<String>,
}

impl ProbePredicate {
    fn of(
        features: HistoryIndexFeatures,
        probe: &segments::WordProbe,
        expansion: &[String],
    ) -> Self {
        let mut words = vec![probe.word.clone()];
        words.extend(expansion.iter().cloned());
        words.extend(probe.part_phrase.clone());
        if features.full_trigrams && probe.has_trigrams() {
            Self {
                substring: Some(format!("%{}%", like_escape(&probe.word))),
                phrases: probe.part_phrase.iter().cloned().collect(),
                words,
            }
        } else {
            Self {
                substring: None,
                phrases: words.clone(),
                words,
            }
        }
    }

    /// The predicate as SQL over `h`, its values bound from `binds` on.
    fn sql(&self, binds: &mut Vec<String>) -> String {
        let mut alternatives = Vec::new();
        if let Some(pattern) = &self.substring {
            binds.push(pattern.clone());
            alternatives.push(format!(
                "ah_history_fold(h.body) LIKE ah_history_fold(${})",
                binds.len()
            ));
        }
        for text in &self.phrases {
            binds.push(text.clone());
            alternatives.push(format!(
                "h.words_vector @@ pg_catalog.phraseto_tsquery('ah_history_stem'::regconfig, \
                     ah_history_words_text(${}))",
                binds.len()
            ));
        }
        if alternatives.is_empty() {
            "FALSE".to_string()
        } else {
            format!("({})", alternatives.join(" OR "))
        }
    }
}

/// The most segment rows of one word the lookup reads to find its entries
/// ([`recent_candidates`]): a word with fewer rows is rare, and its entries
/// are where the candidates are looked for.
const PG_RARE_WORD_ROWS: usize = 8_192;

/// The tenant's entries that every word of `predicates` finds (of `agent`
/// when it is given), the most recently updated first, at most `limit`
/// (`specs/Encrypted-Chat-History-Database.md`, "The latency target").
///
/// Each word's segment rows are first read up to [`PG_RARE_WORD_ROWS`]
/// (its index narrows them, and the read stops there). When a word has
/// fewer, its entries are all of them, and the candidates are looked for
/// among them only: the entries of the rarest such word, read by id, each
/// other word an `EXISTS` over the entry's rows. When every word has more,
/// the words are common, and one statement reads the tenant's entries in
/// recency order (`idx_conversations_index_recency`) with an `EXISTS` per
/// word and stops at `limit`, which a common word reaches soon. Either way
/// no candidate past `limit` is returned, and no class is read for one.
/// Leaving the choice to the planner did not work: with a rare word it
/// still walked the entries in recency order, checking each entry's
/// vectors, seconds at 10,000 entries (measured 2026-11-26).
async fn recent_candidates(
    conn: &mut AnyConnection,
    org_id: &str,
    agent: Option<&str>,
    predicates: &[ProbePredicate],
    limit: usize,
) -> ChatHistoryResult<Vec<IndexCandidate>> {
    if predicates.is_empty() || limit == 0 {
        return Ok(Vec::new());
    }
    let mut rarest: Option<(usize, std::collections::BTreeSet<String>)> = None;
    for (at, predicate) in predicates.iter().enumerate() {
        let mut binds = vec![org_id.to_string(), TENANT_WIDE_OWNER.to_string()];
        let condition = predicate.sql(&mut binds);
        let sql = format!(
            "SELECT h.conversation_id AS id FROM history_index_segments h \
             WHERE h.org_id = $1 AND h.owner_user_id = $2 AND {condition} \
             LIMIT {}",
            PG_RARE_WORD_ROWS + 1
        );
        let mut statement = sqlx::query(&sql);
        for value in &binds {
            statement = statement.bind(value.as_str());
        }
        let rows = statement.fetch_all(&mut *conn).await?;
        if rows.len() > PG_RARE_WORD_ROWS {
            continue;
        }
        let ids = rows
            .iter()
            .map(|row| row.try_get::<String, _>("id"))
            .collect::<Result<std::collections::BTreeSet<_>, _>>()?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        if rarest.as_ref().is_none_or(|(_, best)| ids.len() < best.len()) {
            rarest = Some((at, ids));
        }
    }
    let mut binds = vec![
        org_id.to_string(),
        TENANT_WIDE_OWNER.to_string(),
        SESSION_HISTORY_SOURCE.to_string(),
    ];
    let mut filter = String::from(
        "c.org_id = $1 AND c.owner_user_id = $2 AND c.source = $3 \
         AND c.record IS NOT NULL AND c.content_hash IS NOT NULL \
         AND c.index_source_seq IS NOT NULL",
    );
    if let Some(agent) = agent {
        binds.push(agent.to_string());
        filter.push_str(&format!(
            " AND COALESCE(c.index_agent, '') = ${}",
            binds.len()
        ));
    }
    for (at, predicate) in predicates.iter().enumerate() {
        if rarest.as_ref().is_some_and(|(rare, _)| *rare == at) {
            continue;
        }
        let condition = predicate.sql(&mut binds);
        filter.push_str(&format!(
            " AND EXISTS (SELECT 1 FROM history_index_segments h \
               WHERE h.org_id = c.org_id AND h.owner_user_id = c.owner_user_id \
                 AND h.conversation_id = c.id AND {condition})"
        ));
    }
    let columns = "c.id AS id, c.index_updated_at AS index_updated_at, \
                   c.index_agent AS index_agent";
    let order = "ORDER BY c.index_updated_at DESC NULLS LAST, c.id ASC";
    let candidate = |row: &sqlx::any::AnyRow| -> ChatHistoryResult<IndexCandidate> {
        Ok(IndexCandidate {
            session_id: row.try_get("id")?,
            updated_at: row.try_get::<Option<String>, _>("index_updated_at")?.unwrap_or_default(),
            agent: row.try_get::<Option<String>, _>("index_agent")?.unwrap_or_default(),
            rank: index_rank(&IndexEvidence::default()),
        })
    };
    let Some((_, ids)) = rarest else {
        let sql =
            format!("SELECT {columns} FROM conversations c WHERE {filter} {order} LIMIT {limit}");
        let mut statement = sqlx::query(&sql);
        for value in &binds {
            statement = statement.bind(value.as_str());
        }
        return statement.fetch_all(&mut *conn).await?.iter().map(candidate).collect();
    };
    let ids: Vec<String> = ids.into_iter().collect();
    let mut found = Vec::new();
    for chunk in ids.chunks(1_000) {
        let sql = format!(
            "SELECT {columns} FROM conversations c WHERE {filter} AND c.id IN ({}) {order} \
             LIMIT {limit}",
            placeholders(binds.len() + 1, chunk.len())
        );
        let mut statement = sqlx::query(&sql);
        for value in binds.iter().map(String::as_str).chain(chunk.iter().map(String::as_str)) {
            statement = statement.bind(value);
        }
        for row in statement.fetch_all(&mut *conn).await? {
            found.push(candidate(&row)?);
        }
    }
    // The most recent `limit` of every chunk's (`capped_candidates` orders
    // them again, by the parsed time).
    found.sort_by(|a, b| {
        b.updated_at.cmp(&a.updated_at).then_with(|| a.session_id.cmp(&b.session_id))
    });
    found.truncate(limit);
    Ok(found)
}

/// Whether one of the tenant's segment rows satisfies `predicate`.
async fn tenant_holds(
    conn: &mut AnyConnection,
    org_id: &str,
    predicate: &ProbePredicate,
) -> ChatHistoryResult<bool> {
    let mut binds = vec![org_id.to_string(), TENANT_WIDE_OWNER.to_string()];
    let condition = predicate.sql(&mut binds);
    let sql = format!(
        "SELECT 1 AS one FROM history_index_segments h \
         WHERE h.org_id = $1 AND h.owner_user_id = $2 AND {condition} LIMIT 1"
    );
    let mut statement = sqlx::query(&sql);
    for value in &binds {
        statement = statement.bind(value.as_str());
    }
    Ok(statement.fetch_optional(&mut *conn).await?.is_some())
}

/// Whether an entry of `org_id` still holds `word` as a word of its word
/// index (a stemmed word of a segment row's vector, the lookup the search
/// applies without `full-trigrams`; segment rows are deleted with their
/// entry). The vocabulary (`history_index_words`) only grows, so a word in
/// it may be held by no entry any more: a deleted session's.
async fn entries_hold_word(
    conn: &mut AnyConnection,
    org_id: &str,
    word: &str,
) -> ChatHistoryResult<bool> {
    let probe = segments::WordProbe {
        word: word.to_string(),
        part_phrase: None,
    };
    let predicate = ProbePredicate::of(HistoryIndexFeatures::WORDS_ONLY, &probe, &[]);
    tenant_holds(conn, org_id, &predicate).await
}

/// Did-you-mean suggestions for the words of a query that the tenant holds
/// nowhere (`vocabulary-trigrams`), as on SQLite
/// (`fts_session_index::suggestions_for_unfound`): the words in order, a
/// word no entry holds gets suggestions, and none after the point where the
/// words so far share no entry.
///
/// A suggestion is a vocabulary word that an entry of the tenant still
/// holds ([`entries_hold_word`]), so a word of a deleted session is never
/// offered (issue
/// `2026-12-10-session-search-did-you-mean-suggestions-name-words-from-chats-deleted-sessions-and-other-teams-sessions`).
/// The entries are the tenant's, not the caller's: the search takes no
/// caller, and a route that admits only some of the tenant's sessions
/// (a team's) cuts the hits, not these words.
async fn suggestions_for_unfound(
    conn: &mut AnyConnection,
    org_id: &str,
    probes: &[segments::WordProbe],
    predicates: &[ProbePredicate],
) -> ChatHistoryResult<Vec<String>> {
    let mut suggestions: Vec<String> = Vec::new();
    for (at, (probe, predicate)) in probes.iter().zip(predicates).enumerate() {
        if !tenant_holds(conn, org_id, predicate).await? {
            if probe.has_trigrams() {
                for term in suggestions_from_vocabulary(conn, org_id, &probe.word).await? {
                    if suggestions.len() >= segments::MAX_SUGGESTIONS {
                        break;
                    }
                    if !suggestions.contains(&term)
                        && entries_hold_word(conn, org_id, &term).await?
                    {
                        suggestions.push(term);
                    }
                }
            }
            break;
        }
        if at + 1 < probes.len()
            && recent_candidates(conn, org_id, None, &predicates[..=at], 1).await?.is_empty()
        {
            break;
        }
    }
    suggestions.truncate(segments::MAX_SUGGESTIONS);
    Ok(suggestions)
}

/// The entries of `org_id` whose segment rows hold one of `texts` as a
/// stemmed word or phrase (`phraseto_tsquery` under `ah_history_stem`),
/// each with the classes of the rows that do
/// (`specs/Encrypted-Chat-History-Database.md`, "Search ranks from the
/// index"), as the SQLite store's `fts_lookup::ProbeRows` reads them. Read from the index alone.
async fn class_masks(
    conn: &mut AnyConnection,
    org_id: &str,
    texts: &[String],
    among: Option<&[String]>,
) -> ChatHistoryResult<std::collections::BTreeMap<String, ClassMask>> {
    if texts.is_empty() {
        return Ok(std::collections::BTreeMap::new());
    }
    let alternatives = (0..texts.len())
        .map(|i| {
            format!(
                "words_vector @@ pg_catalog.phraseto_tsquery('ah_history_stem'::regconfig, \
                     ah_history_words_text(${}))",
                3 + i
            )
        })
        .collect::<Vec<_>>()
        .join(" OR ");
    let mut out = std::collections::BTreeMap::new();
    // `among` (the ranked candidates) in lists of at most 1,000 ids; `None`
    // reads every entry of the tenant (a candidate lookup).
    let chunks: Vec<Option<&[String]>> = match among {
        None => vec![None],
        Some(ids) => ids.chunks(1_000).map(Some).collect(),
    };
    for chunk in chunks {
        let restriction = chunk.map_or(String::new(), |ids| {
            format!(
                " AND conversation_id IN ({})",
                placeholders(3 + texts.len(), ids.len())
            )
        });
        let sql = format!(
            "SELECT conversation_id, pg_catalog.bit_or(1 << class)::integer AS mask \
             FROM history_index_segments \
             WHERE org_id = $1 AND owner_user_id = $2 AND ({alternatives}){restriction} \
             GROUP BY conversation_id"
        );
        let mut statement = sqlx::query(&sql).bind(org_id).bind(TENANT_WIDE_OWNER);
        for text in texts {
            statement = statement.bind(text.as_str());
        }
        for id in chunk.unwrap_or_default() {
            statement = statement.bind(id.as_str());
        }
        for row in statement.fetch_all(&mut *conn).await? {
            let mask: i32 = row.try_get("mask")?;
            out.insert(
                row.try_get::<String, _>("conversation_id")?,
                u8::try_from(mask).unwrap_or(0) & RANK_STEPS[3],
            );
        }
    }
    Ok(out)
}

/// Each of `among` (the ranked candidates) whose rows hold one of `texts`
/// (a query word's alternatives) as a phrase of the word index, with its
/// best row's `ts_rank_cd` times the row's class weight
/// ([`crate::history::segments::TextClass::weight`]): a word's score on
/// PostgreSQL (SDS-AREQ17; `ts_rank_cd`,
/// <https://www.postgresql.org/docs/current/textsearch-controls.html#TEXTSEARCH-RANKING>).
/// It is PostgreSQL's own rank, not SQLite's `bm25()`: the two backends
/// agree on the hits, not on their order (`specs/Encrypted-Chat-History-Database.md`
/// § "One ranking for chat-history and coding-session search"). A word
/// found only as a substring has no rank here and adds nothing.
async fn rank_scores(
    conn: &mut AnyConnection,
    org_id: &str,
    texts: &[String],
    among: &[String],
) -> ChatHistoryResult<std::collections::BTreeMap<String, f64>> {
    let weight = crate::history::segments::TextClass::weight_sql("class");
    let mut out: std::collections::BTreeMap<String, f64> = std::collections::BTreeMap::new();
    for text in texts {
        for chunk in among.chunks(1_000) {
            let sql = format!(
                "SELECT conversation_id, \
                        pg_catalog.max(pg_catalog.ts_rank_cd(words_vector, q)::double precision \
                                       * {weight}::double precision) AS best \
                 FROM history_index_segments, \
                      pg_catalog.phraseto_tsquery('ah_history_stem'::regconfig, \
                          ah_history_words_text($3)) AS q \
                 WHERE org_id = $1 AND owner_user_id = $2 AND words_vector @@ q \
                   AND conversation_id IN ({}) \
                 GROUP BY conversation_id",
                placeholders(4, chunk.len())
            );
            let mut statement =
                sqlx::query(&sql).bind(org_id).bind(TENANT_WIDE_OWNER).bind(text.as_str());
            for id in chunk {
                statement = statement.bind(id.as_str());
            }
            for row in statement.fetch_all(&mut *conn).await? {
                let id: String = row.try_get("conversation_id")?;
                let best: f64 = row.try_get("best")?;
                out.entry(id).and_modify(|kept| *kept = kept.max(best)).or_insert(best);
            }
        }
    }
    Ok(out)
}

/// The words of the vocabulary of `org_id` that hold `word`, at most
/// [`segments::MAX_VOCABULARY_EXPANSION`], in word order (served by the
/// `pg_trgm` index of `history_index_words`).
async fn vocabulary_expansion(
    conn: &mut AnyConnection,
    org_id: &str,
    word: &str,
) -> ChatHistoryResult<Vec<String>> {
    let rows = sqlx::query(
        "SELECT word FROM history_index_words \
         WHERE org_id = $1 AND owner_user_id = $2 AND word LIKE $3 \
         ORDER BY word LIMIT $4",
    )
    .bind(org_id)
    .bind(TENANT_WIDE_OWNER)
    .bind(format!("%{}%", like_escape(word)))
    .bind(i64::try_from(segments::MAX_VOCABULARY_EXPANSION).unwrap_or(i64::MAX))
    .fetch_all(&mut *conn)
    .await?;
    rows.iter().map(|row| Ok(row.try_get::<String, _>("word")?)).collect()
}

/// Did-you-mean candidates for `word` from the vocabulary of `org_id`: the
/// words sharing a trigram with it, ranked by the shared similarity and not
/// cut ([`segments::ranked_suggestions`]); [`suggestions_for_unfound`]
/// keeps the first held ones.
async fn suggestions_from_vocabulary(
    conn: &mut AnyConnection,
    org_id: &str,
    word: &str,
) -> ChatHistoryResult<Vec<String>> {
    let grams: Vec<String> = segments::trigrams(word).into_iter().collect();
    if grams.is_empty() {
        return Ok(Vec::new());
    }
    let alternatives = (0..grams.len())
        .map(|i| format!("word LIKE ${}", 3 + i))
        .collect::<Vec<_>>()
        .join(" OR ");
    let sql = format!(
        "SELECT word FROM history_index_words WHERE org_id = $1 AND owner_user_id = $2 \
           AND ({alternatives}) ORDER BY word LIMIT {}",
        segments::SUGGESTION_POOL
    );
    let mut statement = sqlx::query(&sql).bind(org_id).bind(TENANT_WIDE_OWNER);
    for gram in &grams {
        statement = statement.bind(format!("%{}%", like_escape(gram)));
    }
    let rows = statement.fetch_all(&mut *conn).await?;
    let terms = rows
        .iter()
        .map(|row| row.try_get::<String, _>("word"))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(segments::ranked_suggestions(word, terms))
}

/// `text` with `LIKE`'s wildcards and its escape character escaped
/// (<https://www.postgresql.org/docs/current/functions-matching.html#FUNCTIONS-LIKE>):
/// a probe is a word or a 3-gram of one, which may hold `_`, `%` or `\`.
fn like_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// The ids of `ids` that are entries of `org_id` on `conn`: used by tests to
/// prove an entry lives on `conversations`.
#[doc(hidden)]
pub async fn entry_ids(
    conn: &mut AnyConnection,
    org_id: &str,
    ids: &[String],
) -> ChatHistoryResult<Vec<String>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT id FROM conversations WHERE org_id = $1 AND owner_user_id = $2 \
           AND source = $3 AND index_source_seq IS NOT NULL AND id IN ({}) ORDER BY id",
        placeholders(4, ids.len())
    );
    let mut statement = sqlx::query(&sql)
        .bind(org_id)
        .bind(TENANT_WIDE_OWNER)
        .bind(SESSION_HISTORY_SOURCE);
    for id in ids {
        statement = statement.bind(id.as_str());
    }
    let rows = statement.fetch_all(&mut *conn).await?;
    rows.iter().map(|row| Ok(row.try_get::<String, _>("id")?)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every row of a large entry stays under the size a row may hold, and
    /// every word of the entry is in exactly one row of its class.
    #[test]
    fn a_large_entry_is_indexed_in_bounded_rows() {
        let words: Vec<String> = (0..200_000).map(|n| format!("w{n:06}x")).collect();
        let mut payload = ChatConversationPayload {
            title: "t".to_string(),
            provider_url: None,
            model: None,
            turns: Vec::new(),
            extra_metadata: Default::default(),
        };
        for (i, chunk) in words.chunks(4_000).enumerate() {
            payload.turns.push(crate::chat_history::ChatTurn {
                turn_index: u32::try_from(i).unwrap_or(0),
                role: crate::chat_history::ChatRole::User,
                content: chunk.join(" "),
                created_at: None,
                model: None,
                citations: Vec::new(),
            });
        }
        let rows = index_rows(&payload, HistoryIndexFeatures::default());
        assert!(rows.len() > 20, "{} rows", rows.len());
        assert!(rows.iter().all(|row| row.body.len() <= segments::PG_ROW_MAX_BYTES));
        let mut indexed: Vec<&str> =
            rows.iter().flat_map(|row| row.body.split_whitespace()).collect();
        indexed.sort_unstable();
        let mut expected: Vec<&str> = words.iter().map(String::as_str).collect();
        expected.push("t");
        expected.sort_unstable();
        assert_eq!(indexed, expected);
    }

    #[test]
    fn like_wildcards_in_a_probe_are_literal() {
        assert_eq!(like_escape("a_b%c\\d"), "a\\_b\\%c\\\\d");
        assert_eq!(like_escape("plain"), "plain");
    }

    /// The backlog predicates are `chat_history::session_index`'s, over the
    /// entry rows of `conversations`.
    /// The features an entry written before `index_features` existed was
    /// indexed with, as [`backlog_predicate`] spells them.
    const DEFAULT_FEATURES_SQL: &str = "words,full-trigrams";

    #[test]
    fn the_backlog_predicates_follow_the_scope() {
        assert_eq!(
            backlog_predicate(SessionIndexBacklogScope::Missing),
            "(c.id IS NULL AND $5::text IS NOT NULL)"
        );
        assert!(
            backlog_predicate(SessionIndexBacklogScope::MissingOrStale)
                .contains("COALESCE(r.acknowledged_seq, 0) > c.index_source_seq")
        );
        assert!(
            backlog_predicate(SessionIndexBacklogScope::MissingOrStale).contains(&format!(
                "COALESCE(c.index_features, '{DEFAULT_FEATURES_SQL}') <> $5"
            ))
        );
        assert_eq!(
            DEFAULT_FEATURES_SQL,
            HistoryIndexFeatures::default().to_canonical()
        );
    }

    /// An entry is the coding session the other indexes decode: kind
    /// `coding`, the synthetic profile, `coding:<id>` as its conversation,
    /// and its agent as the provider.
    #[test]
    fn an_entry_decodes_as_a_coding_session() {
        let mut payload = ChatConversationPayload {
            title: "t".to_string(),
            provider_url: None,
            model: None,
            turns: Vec::new(),
            extra_metadata: Default::default(),
        };
        payload.extra_metadata.insert("agent".to_string(), "claude-code".to_string());
        let (session, hash) =
            entry_session("s-1", &payload_provider(&payload), &payload).expect("entry");
        assert_eq!(session.provider, "claude-code");
        assert_eq!(session.profile_name, SESSION_INDEX_PROFILE);
        assert_eq!(
            session.provider_conversation_id.as_deref(),
            Some("coding:s-1")
        );
        assert_eq!(
            session.session_kind(),
            crate::chat_history::SessionKind::Coding
        );
        assert_eq!(hash.len(), 32);
    }
}
