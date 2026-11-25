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
//! - there are no token rows: a search's candidates are the entries every
//!   word of the query finds by the lookup rule both backends share
//!   ([`super::segments`]): with `full-trigrams` a word of three or more
//!   characters as a substring of the folded title or body (`LIKE`, served
//!   by `pg_trgm`'s GIN index), otherwise as a stemmed word of
//!   `words_vector` (the `ah_history_stem` configuration), of
//!   `parts_vector` (`identifier-parts`, the parts split by
//!   [`super::identifiers`]) or, with `vocabulary-trigrams`, any word of the
//!   tenant's vocabulary (`history_index_words`) that holds it; the shared
//!   ranker then verifies every match (migration
//!   `20261125001000_history_index_features`);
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
use super::segments::{self, HistoryIndexFeatures, WordProbe};
use super::sessions::SessionIndexStore;
use crate::chat_history::session_index::{
    PreparedSessionIndex, QueryPlan, SESSION_INDEX_PROFILE, SESSION_SEARCH_MAX_CANDIDATES,
    SESSION_SEARCH_SCAN_WITHOUT_TOKENS, SessionIndexAppend, SessionIndexAppendOutcome,
    SessionIndexBacklogItem, SessionIndexBacklogScope, SessionIndexDocument, SessionIndexExcerpt,
    SessionIndexQuery, SessionIndexSearch, append_payload, appended_agent, entry_payload,
    entry_summary, entry_times, excerpt_for_features, rank_session_hits,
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
/// with the default ones, `words,full-trigrams`).
const fn backlog_predicate(scope: SessionIndexBacklogScope) -> &'static str {
    match scope {
        SessionIndexBacklogScope::MissingOrStale => {
            "(c.id IS NULL OR c.index_source_seq IS NULL \
             OR COALESCE(r.acknowledged_seq, 0) > c.index_source_seq \
             OR COALESCE(c.index_features, 'words,full-trigrams') <> $5)"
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
    write_index_columns(conn, features, org_id, session_id, payload).await?;
    Ok(content_hash)
}

/// The index data of an entry the application derives
/// ([`super::segments`]): its identifier parts (`parts_vector`), the
/// features it is indexed with, and (`vocabulary-trigrams`) its words in
/// the tenant's vocabulary. The text is rendered from the payload as the
/// SQLite segments are, so both backends index the same parts and words.
async fn write_index_columns(
    conn: &mut AnyConnection,
    features: HistoryIndexFeatures,
    org_id: &str,
    session_id: &str,
    payload: &ChatConversationPayload,
) -> ChatHistoryResult<()> {
    let mut parts = String::new();
    let mut vocabulary = std::collections::BTreeSet::new();
    for range in segments::all_ranges(&payload.turns) {
        let text = segments::render_segment(&payload.title, &payload.turns, range, features);
        if !text.parts.is_empty() {
            if !parts.is_empty() {
                parts.push('\n');
            }
            parts.push_str(&text.parts);
        }
        if features.vocabulary_trigrams {
            segments::vocabulary_words(&text.title, &mut vocabulary);
            segments::vocabulary_words(&text.body, &mut vocabulary);
        }
    }
    let parts = features.identifier_parts.then_some(parts);
    sqlx::query(
        "UPDATE conversations SET index_features = $1, \
             parts_vector = CASE WHEN $2::text IS NULL THEN NULL \
                 ELSE pg_catalog.to_tsvector('ah_history_stem'::regconfig, \
                     ah_history_words_text($2::text)) END \
         WHERE org_id = $3 AND owner_user_id = $4 AND id = $5 AND source = $6",
    )
    .bind(features.to_canonical())
    .bind(parts)
    .bind(org_id)
    .bind(TENANT_WIDE_OWNER)
    .bind(session_id)
    .bind(SESSION_HISTORY_SOURCE)
    .execute(&mut *conn)
    .await?;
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
            tokens: Vec::new(),
            plain_tokens: Vec::new(),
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
            let (payload, _texts, added, source_seq) =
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
    /// word of the query finds ([`probe_predicate`], the lookup rule the
    /// SQLite segment index applies too), the most recently active first,
    /// at most [`SESSION_SEARCH_MAX_CANDIDATES`]; without a word, the most
    /// recent [`SESSION_SEARCH_SCAN_WITHOUT_TOKENS`]. The shared ranker
    /// ([`rank_session_hits`]) verifies and ranks them, as it does for the
    /// other session indexes.
    async fn search_session_index(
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
        let mut binds: Vec<String> = Vec::new();
        let mut predicates: Vec<String> = Vec::new();
        let mut suggestions: Vec<String> = Vec::new();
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
            let predicate = probe_predicate(features, probe, &expansion, &mut binds);
            if features.vocabulary_trigrams && probe.has_trigrams() {
                // A word no entry holds gets did-you-mean suggestions, as on
                // SQLite.
                let alone = count_matching(conn, org_id, &predicate, &binds).await?;
                if alone == 0 {
                    for term in suggestions_from_vocabulary(conn, org_id, &probe.word).await? {
                        if !suggestions.contains(&term) {
                            suggestions.push(term);
                        }
                    }
                }
            }
            predicates.push(predicate);
        }
        let mut sql = format!(
            "SELECT {ENTRY_SELECT} FROM conversations \
             WHERE org_id = $1 AND owner_user_id = $2 AND source = $3 \
               AND record IS NOT NULL AND content_hash IS NOT NULL \
               AND index_source_seq IS NOT NULL"
        );
        for predicate in &predicates {
            sql.push_str(" AND ");
            sql.push_str(predicate);
        }
        let narrowed = !probes.is_empty();
        let cap = if narrowed {
            SESSION_SEARCH_MAX_CANDIDATES
        } else {
            SESSION_SEARCH_SCAN_WITHOUT_TOKENS
        };
        sql.push_str(&format!(
            " ORDER BY activity DESC, id ASC LIMIT ${}",
            4 + binds.len()
        ));
        let mut statement = sqlx::query(&sql)
            .bind(org_id)
            .bind(TENANT_WIDE_OWNER)
            .bind(SESSION_HISTORY_SOURCE);
        for value in &binds {
            statement = statement.bind(value.as_str());
        }
        // One more than the cap tells whether more matched.
        let fetch = i64::try_from(cap.saturating_add(1)).unwrap_or(i64::MAX);
        let rows = statement.bind(fetch).fetch_all(&mut *conn).await?;
        let truncated = narrowed && rows.len() > cap;
        let mut sessions = Vec::with_capacity(rows.len().min(cap));
        for row in rows.iter().take(cap) {
            sessions.push(decode_entry(row)?.session);
        }
        let candidates = sessions.len();
        suggestions.truncate(segments::MAX_SUGGESTIONS);
        Ok(SessionIndexSearch {
            hits: rank_session_hits(sessions, &plan, query),
            candidates,
            truncated,
            features: features.features(),
            unserved: segments::unserved_parts(&probes, features),
            suggestions,
        })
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

/// The predicate on an entry row that finds `probe`, by the rule the SQLite
/// segment index applies (`super::fts_segments::probe_sessions`): with
/// `full-trigrams` a word of three or more characters is a substring of the
/// folded title or body; otherwise it is a stemmed word or phrase of
/// `words_vector` or `parts_vector`, or one of `expansion` (its vocabulary
/// terms); its identifier phrase finds it either way. Its values are
/// appended to `binds`, numbered after the statement's first three.
fn probe_predicate(
    features: HistoryIndexFeatures,
    probe: &WordProbe,
    expansion: &[String],
    binds: &mut Vec<String>,
) -> String {
    let mut alternatives: Vec<String> = Vec::new();
    let words = |text: &str, binds: &mut Vec<String>| {
        binds.push(text.to_string());
        let n = 3 + binds.len();
        let query = format!(
            "pg_catalog.phraseto_tsquery('ah_history_stem'::regconfig, ah_history_words_text(${n}))"
        );
        format!("words_vector @@ {query} OR parts_vector @@ {query}")
    };
    if features.full_trigrams && probe.has_trigrams() {
        binds.push(format!("%{}%", like_escape(&probe.word)));
        let n = 3 + binds.len();
        alternatives.push(format!(
            "ah_history_fold(title) LIKE ah_history_fold(${n}) \
             OR ah_history_fold(body) LIKE ah_history_fold(${n})"
        ));
    } else {
        alternatives.push(words(&probe.word, binds));
        for term in expansion {
            alternatives.push(words(term, binds));
        }
    }
    if let Some(phrase) = &probe.part_phrase {
        alternatives.push(words(phrase, binds));
    }
    format!("({})", alternatives.join(" OR "))
}

/// How many entries of `org_id` `predicate` (with `binds`) finds.
async fn count_matching(
    conn: &mut AnyConnection,
    org_id: &str,
    predicate: &str,
    binds: &[String],
) -> ChatHistoryResult<i64> {
    let sql = format!(
        "SELECT COUNT(*) AS found FROM conversations \
         WHERE org_id = $1 AND owner_user_id = $2 AND source = $3 \
           AND index_source_seq IS NOT NULL AND {predicate}"
    );
    let mut statement = sqlx::query(&sql)
        .bind(org_id)
        .bind(TENANT_WIDE_OWNER)
        .bind(SESSION_HISTORY_SOURCE);
    for value in binds {
        statement = statement.bind(value.as_str());
    }
    Ok(statement.fetch_one(&mut *conn).await?.try_get("found")?)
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

/// Did-you-mean suggestions for `word` from the vocabulary of `org_id`: the
/// words sharing a trigram with it, ranked by the shared similarity
/// ([`segments::suggestions_for`]).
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
    Ok(segments::suggestions_for(word, terms))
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
