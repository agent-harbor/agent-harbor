// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The page-encrypted history store (Sensitive Data Sources SDS3;
//! `specs/Encrypted-Chat-History-Database.md` § "Page-level encryption of the
//! history database (SDS2, SDS3)").
//!
//! [`Fts5HistoryStore`] is the SDS3 implementation of the [`super::HistoryStore`]
//! seam. It keeps the history in its own database file, `history.sqlite`,
//! opened with **SQLCipher page-level encryption**: every page — the turns,
//! the FTS5 shadow tables and the WAL — is encrypted, so the per-row AEAD
//! envelope of the SDS8 store (`EncryptedChatHistoryStore`) is no longer
//! needed. Payload `zstd` compression is kept, because it pays for itself in
//! size and page encryption cannot compress ciphertext.
//!
//! Search is split into the two layers the SDS8 store had, but the first now
//! lives on disk inside the encryption:
//!
//! - **Narrowing** uses two on-disk FTS5 indexes over the conversations:
//!   `unicode61` for words, phrases and prefixes, and `trigram` for
//!   substrings. These replace the HMAC-SHA-256 blind index of the SDS8
//!   store. Because every page is encrypted, the inverted token lists leak
//!   nothing beyond page counts and file size (the frequency leak the blind
//!   index accepted is gone, `specs/Encrypted-Chat-History-Database.md`
//!   § "Why not encrypt the trigrams themselves").
//! - **Ranking and masking** reuse the SDS8 helpers ([`super::rank_with_fts5`],
//!   [`super::snippet_of`]) over the decrypted, **masked** candidate
//!   transcripts. This step cannot move onto the shared on-disk index: masking
//!   is per-reader (the daemon masks differently for different principals,
//!   `specs/Sensitive-Data-Sources.md`), so a secret a reader may not see must
//!   be dropped from what is matched and quoted *after* the candidates are
//!   read, exactly as the SDS8 store does it. The on-disk index is therefore a
//!   recall-complete candidate layer, and the final `bm25()` ranking with a
//!   title weight and recency, and the snippet, are computed per query over
//!   the masked text. For an unmasked reader the result is identical to the
//!   SDS8 store's, which is what `test_history_store_fts5_search_matches_\
//!   previous_blind_index_results` asserts.
//!
//! The query language ([`super::query`]) and the conversation model are
//! unchanged. The external-content FTS5 tables are kept in step with the
//! conversations table by explicit inserts and `'delete'` commands, because
//! SQLCipher 4.5.3 is SQLite 3.39.4 and `contentless_delete` (3.43) is not
//! available (`specs/Encrypted-Chat-History-Database.md` § "SDS2 spike
//! results", constraints).

use std::path::Path;
use std::str::FromStr as _;
use std::sync::Arc;

use ah_domain_types::conversation::{
    Conversation, ConversationTranscript, ConversationUnit, HistorySearchHit,
};
use ah_vault_crypto::SymmetricKey;
use chrono::Utc;
use sqlx::any::{AnyConnectOptions, AnyPoolOptions};
use sqlx::{AnyPool, Executor as _, Row as _};

use super::query::HistoryQuery;
use super::{
    ContentFilter, HistoryError, HistoryFilter, HistoryResult, MAX_SEARCH_CANDIDATES,
    MAX_SEARCH_LIMIT, SearchOutcome, filter_transcript, rank_with_fts5, searchable_text,
    snippet_of,
};

/// The `zstd` frame magic SDS3 payloads share with the SDS8 store
/// (`chat_history::INNER_ZSTD_MAGIC`); the two framings are byte-compatible so
/// the migration can read either. Page encryption, not AEAD, protects these
/// bytes at rest in `history.sqlite`.
const ZSTD_MAGIC: &[u8; 4] = b"AHZ1";
/// The `zstd` level used for payloads (matches `chat_history`).
const ZSTD_LEVEL: i32 = 3;
/// The largest payload the store will decompress, a decompression-bomb guard
/// (matches `chat_history::MAX_UNCOMPRESSED_PAYLOAD_BYTES`).
const MAX_UNCOMPRESSED_BYTES: usize = 64 * 1024 * 1024;

/// The schema of `history.sqlite`, created on open. Every statement is
/// idempotent (`IF NOT EXISTS`) so reopening an existing store, or resuming a
/// migration, is safe.
///
/// `conversations.seq` is an `INTEGER PRIMARY KEY` (the table's rowid), used as
/// the external-content rowid of the two FTS5 tables. It is stable across
/// `UPDATE`s of a row, so an upsert can delete the old FTS entry and insert the
/// new one under the same rowid.
const SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS history_meta (
        key   TEXT PRIMARY KEY NOT NULL,
        value TEXT NOT NULL
    )",
    "CREATE TABLE IF NOT EXISTS conversations (
        seq                      INTEGER PRIMARY KEY,
        id                       TEXT NOT NULL UNIQUE,
        source                   TEXT NOT NULL,
        partition                TEXT,
        platform                 TEXT NOT NULL,
        platform_conversation_id TEXT,
        unit                     TEXT NOT NULL,
        title                    TEXT NOT NULL,
        participants             TEXT NOT NULL,
        first_activity           TEXT,
        last_activity            TEXT,
        message_count            INTEGER NOT NULL,
        url                      TEXT,
        body                     TEXT NOT NULL,
        payload                  BLOB NOT NULL
    )",
    "CREATE INDEX IF NOT EXISTS idx_conversations_source_activity
        ON conversations (source, last_activity DESC)",
    // External-content FTS5 indexes over conversations(title, body). `words`
    // tokenizes with `unicode61` (word, phrase and prefix matching); `subs`
    // with `trigram` (substring matching, >= 3 characters).
    "CREATE VIRTUAL TABLE IF NOT EXISTS conversations_words USING fts5(
        title, body,
        content = 'conversations', content_rowid = 'seq',
        tokenize = 'unicode61 remove_diacritics 2'
    )",
    "CREATE VIRTUAL TABLE IF NOT EXISTS conversations_subs USING fts5(
        title, body,
        content = 'conversations', content_rowid = 'seq',
        tokenize = 'trigram'
    )",
    // The per-source sync cursors, moved out of daemon.sqlite into the
    // page-encrypted file (SDS8's `history_sync_cursors`). Positions are stored
    // in the clear *within* the encrypted database, so the SDS8 per-position
    // AEAD seal is redundant here.
    "CREATE TABLE IF NOT EXISTS history_sync_cursors (
        source               TEXT NOT NULL,
        partition_key        TEXT NOT NULL DEFAULT '',
        position             TEXT,
        complete             INTEGER NOT NULL DEFAULT 0,
        synced_conversations INTEGER NOT NULL DEFAULT 0,
        updated_at           TEXT NOT NULL,
        PRIMARY KEY (source, partition_key)
    )",
];

/// `bytes` framed as `AHZ1` + little-endian uncompressed length + a `zstd`
/// frame. Shared with the SDS8 store's envelope so a migration can read either.
fn zstd_pack(bytes: &[u8]) -> HistoryResult<Vec<u8>> {
    let index_error = |error: std::io::Error| HistoryError::Index(error.to_string());
    let frame = zstd::bulk::compress(bytes, ZSTD_LEVEL).map_err(index_error)?;
    let mut out = Vec::with_capacity(frame.len() + 8);
    out.extend_from_slice(ZSTD_MAGIC);
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&frame);
    Ok(out)
}

/// The inverse of [`zstd_pack`], with the SDS8 store's decompression-bomb
/// guard: the declared length is validated against [`MAX_UNCOMPRESSED_BYTES`]
/// and the decompression is bounded to it.
fn zstd_unpack(packed: &[u8]) -> HistoryResult<Vec<u8>> {
    if packed.len() < 8 || &packed[0..4] != ZSTD_MAGIC {
        return Err(HistoryError::Index(
            "a history payload is missing its AHZ1 frame header".to_string(),
        ));
    }
    let declared = u32::from_le_bytes([packed[4], packed[5], packed[6], packed[7]]) as usize;
    if declared > MAX_UNCOMPRESSED_BYTES {
        return Err(HistoryError::Index(format!(
            "a history payload declares {declared} bytes, over the {MAX_UNCOMPRESSED_BYTES} guard"
        )));
    }
    zstd::bulk::decompress(&packed[8..], declared)
        .map_err(|error| HistoryError::Index(error.to_string()))
}

/// The wire spelling of a [`ConversationUnit`] stored in the `unit` column.
fn unit_to_str(unit: ConversationUnit) -> &'static str {
    match unit {
        ConversationUnit::SlidingWindow => "sliding-window",
        ConversationUnit::BoundedThread => "bounded-thread",
    }
}

/// The searchable body of a transcript: every message's searchable text joined
/// by blank lines, exactly as the SDS8 in-memory index builds it
/// ([`super::rank_with_fts5`]).
fn body_of(transcript: &ConversationTranscript) -> String {
    transcript.messages.iter().map(searchable_text).collect::<Vec<_>>().join("\n\n")
}

/// A history store backed by a page-encrypted `history.sqlite` (SDS3).
#[derive(Clone)]
pub struct Fts5HistoryStore {
    pool: AnyPool,
}

impl std::fmt::Debug for Fts5HistoryStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Fts5HistoryStore").finish_non_exhaustive()
    }
}

impl Fts5HistoryStore {
    /// Open (creating if absent) `history.sqlite` at `path`, keyed with `key`.
    ///
    /// The pool keys every physical connection in `after_connect`
    /// ([`crate::sqlcipher::key_connection`]), which also fails closed if the
    /// linked engine is not SQLCipher or if `key` is wrong (the schema read
    /// then returns "file is not a database"). Opening declares this process
    /// the history-key holder (`ah_foreign_sqlite::isolation`), so it must not
    /// also open foreign SQLite databases.
    pub async fn open(path: &Path, key: SymmetricKey) -> HistoryResult<Self> {
        sqlx::any::install_default_drivers();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| HistoryError::Index(error.to_string()))?;
        }
        let url = crate::connection::sqlite_url_from_path(path)
            .map_err(|error| HistoryError::Index(error.to_string()))?;
        let options = AnyConnectOptions::from_str(&url)
            .map_err(|error| HistoryError::Index(format!("invalid history URL: {error}")))?;
        // Statement logging off: `key_connection` runs `PRAGMA key`, whose text
        // carries the key (`specs/Encrypted-Chat-History-Database.md`).
        let options = crate::sqlcipher::keyed_any_connect_options(options);
        let hook_key = Arc::new(key);
        let pool = AnyPoolOptions::new()
            .max_connections(4)
            // A wrong key makes every connection fail to key; bound the retry
            // so an open with the wrong key fails closed promptly instead of
            // retrying for the default 30 seconds.
            .acquire_timeout(std::time::Duration::from_secs(10))
            .after_connect(move |conn, _meta| {
                let hook_key = hook_key.clone();
                Box::pin(async move {
                    // `PRAGMA key` must be the first statement on the file.
                    crate::sqlcipher::key_connection(conn, &hook_key).await?;
                    for (name, statement) in crate::connection::SQLITE_RUNTIME_CONNECTION_PRAGMAS {
                        conn.execute(statement).await.map_err(|error| {
                            sqlx::Error::Protocol(format!(
                                "failed to configure history runtime {name}: {error}"
                            ))
                        })?;
                    }
                    Ok(())
                })
            })
            .connect_with(options)
            .await
            .map_err(|error| {
                HistoryError::Index(format!("failed to open history.sqlite: {error}"))
            })?;
        let store = Self { pool };
        store.ensure_schema().await?;
        Ok(store)
    }

    /// The underlying pool, for the migration and tests.
    pub fn pool(&self) -> &AnyPool {
        &self.pool
    }

    /// Create the schema if it is not already present.
    pub async fn ensure_schema(&self) -> HistoryResult<()> {
        for statement in SCHEMA {
            self.pool.execute(*statement).await?;
        }
        Ok(())
    }

    /// Whether a conversation with `id` is stored.
    pub async fn has_conversation(&self, id: &str) -> HistoryResult<bool> {
        let row = sqlx::query("SELECT 1 FROM conversations WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.is_some())
    }

    /// The ids of every stored conversation, newest first.
    pub async fn conversation_ids(&self) -> HistoryResult<Vec<String>> {
        let rows = sqlx::query("SELECT id FROM conversations ORDER BY last_activity DESC, id")
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(|row| Ok(row.try_get::<String, _>("id")?)).collect()
    }

    /// How many conversations are stored.
    pub async fn conversation_count(&self) -> HistoryResult<u64> {
        let row = sqlx::query("SELECT COUNT(*) AS n FROM conversations")
            .fetch_one(&self.pool)
            .await?;
        let count: i64 = row.try_get("n")?;
        Ok(u64::try_from(count).unwrap_or_default())
    }

    /// Insert or replace `transcript`, keeping the two FTS5 indexes in step.
    ///
    /// Idempotent on the conversation id: re-upserting the same id replaces the
    /// stored copy (and its FTS entries) rather than adding a second.
    pub async fn upsert_transcript(
        &self,
        transcript: &ConversationTranscript,
    ) -> HistoryResult<()> {
        let conversation = &transcript.conversation;
        let body = body_of(transcript);
        let payload = zstd_pack(
            &serde_json::to_vec(transcript)
                .map_err(|error| HistoryError::Index(error.to_string()))?,
        )?;
        let participants = serde_json::to_string(&conversation.participants)
            .map_err(|error| HistoryError::Index(error.to_string()))?;

        let mut tx = self.pool.begin().await?;

        let existing = sqlx::query("SELECT seq, title, body FROM conversations WHERE id = ?")
            .bind(&conversation.id)
            .fetch_optional(&mut *tx)
            .await?;

        if let Some(row) = existing {
            let seq: i64 = row.try_get("seq")?;
            let old_title: String = row.try_get("title")?;
            let old_body: String = row.try_get("body")?;
            // Remove the old terms from both external-content indexes before
            // the content columns change, as FTS5 external-content tables
            // require (https://sqlite.org/fts5.html#external_content_tables).
            for table in ["conversations_words", "conversations_subs"] {
                sqlx::query(&format!(
                    "INSERT INTO {table} ({table}, rowid, title, body) VALUES ('delete', ?, ?, ?)"
                ))
                .bind(seq)
                .bind(&old_title)
                .bind(&old_body)
                .execute(&mut *tx)
                .await?;
            }
            sqlx::query(
                "UPDATE conversations SET source = ?, partition = ?, platform = ?, \
                 platform_conversation_id = ?, unit = ?, title = ?, participants = ?, \
                 first_activity = ?, last_activity = ?, message_count = ?, url = ?, body = ?, \
                 payload = ? WHERE seq = ?",
            )
            .bind(&conversation.source)
            .bind(&conversation.partition)
            .bind(&conversation.platform)
            .bind(&conversation.platform_conversation_id)
            .bind(unit_to_str(conversation.unit))
            .bind(&conversation.title)
            .bind(&participants)
            .bind(&conversation.first_activity)
            .bind(&conversation.last_activity)
            .bind(i64::from(conversation.message_count))
            .bind(&conversation.url)
            .bind(&body)
            .bind(&payload)
            .bind(seq)
            .execute(&mut *tx)
            .await?;
            Self::fts_insert(&mut tx, seq, &conversation.title, &body).await?;
        } else {
            sqlx::query(
                "INSERT INTO conversations (id, source, partition, platform, \
                 platform_conversation_id, unit, title, participants, first_activity, \
                 last_activity, message_count, url, body, payload) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&conversation.id)
            .bind(&conversation.source)
            .bind(&conversation.partition)
            .bind(&conversation.platform)
            .bind(&conversation.platform_conversation_id)
            .bind(unit_to_str(conversation.unit))
            .bind(&conversation.title)
            .bind(&participants)
            .bind(&conversation.first_activity)
            .bind(&conversation.last_activity)
            .bind(i64::from(conversation.message_count))
            .bind(&conversation.url)
            .bind(&body)
            .bind(&payload)
            .execute(&mut *tx)
            .await?;
            // The rowid of the row just inserted, read by its unique id so the
            // value is correct whatever connection served the insert.
            let seq: i64 = sqlx::query("SELECT seq FROM conversations WHERE id = ?")
                .bind(&conversation.id)
                .fetch_one(&mut *tx)
                .await?
                .try_get("seq")?;
            Self::fts_insert(&mut tx, seq, &conversation.title, &body).await?;
        }

        tx.commit().await?;
        Ok(())
    }

    /// Insert one row into both external-content FTS5 indexes.
    async fn fts_insert(
        tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        seq: i64,
        title: &str,
        body: &str,
    ) -> HistoryResult<()> {
        for table in ["conversations_words", "conversations_subs"] {
            sqlx::query(&format!(
                "INSERT INTO {table} (rowid, title, body) VALUES (?, ?, ?)"
            ))
            .bind(seq)
            .bind(title)
            .bind(body)
            .execute(&mut **tx)
            .await?;
        }
        Ok(())
    }

    /// The full transcript stored under `id`, decompressed and deserialized.
    pub async fn transcript(&self, id: &str) -> HistoryResult<Option<ConversationTranscript>> {
        let row = sqlx::query("SELECT payload FROM conversations WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let payload: Vec<u8> = row.try_get("payload")?;
        let bytes = zstd_unpack(&payload)?;
        let transcript: ConversationTranscript = serde_json::from_slice(&bytes)
            .map_err(|error| HistoryError::Index(error.to_string()))?;
        Ok(Some(transcript))
    }

    /// The conversations the `filter` admits, newest first, up to `limit`.
    pub async fn conversations(
        &self,
        filter: &HistoryFilter,
        limit: usize,
    ) -> HistoryResult<Vec<Conversation>> {
        let transcripts = self.admitted_transcripts(filter, limit.max(1)).await?;
        Ok(transcripts.into_iter().map(|transcript| transcript.conversation).collect())
    }

    /// Search with the on-disk FTS5 indexes for narrowing, then rank and mask
    /// the candidates exactly as the SDS8 store does.
    pub async fn search(
        &self,
        query: &HistoryQuery,
        filter: &HistoryFilter,
        limit: usize,
        content: &dyn ContentFilter,
    ) -> HistoryResult<SearchOutcome> {
        let limit = limit.clamp(1, MAX_SEARCH_LIMIT);
        let candidate_seqs = self.narrow(query).await?;
        if candidate_seqs.is_empty() {
            return Ok(SearchOutcome {
                hits: Vec::new(),
                masked: 0,
            });
        }
        // Load the candidate transcripts the filter admits, newest first, and
        // cap the number decrypted like the SDS8 store.
        let mut transcripts = self.transcripts_for_seqs(&candidate_seqs, filter).await?;
        transcripts.sort_by(|a, b| {
            b.conversation
                .last_activity
                .cmp(&a.conversation.last_activity)
                .then_with(|| a.conversation.id.cmp(&b.conversation.id))
        });
        transcripts.truncate(MAX_SEARCH_CANDIDATES);
        if transcripts.is_empty() {
            return Ok(SearchOutcome {
                hits: Vec::new(),
                masked: 0,
            });
        }
        let mut masked = 0usize;
        let filtered: Vec<ConversationTranscript> = transcripts
            .into_iter()
            .map(|transcript| filter_transcript(transcript, content, &mut masked))
            .collect();
        let ranked = rank_with_fts5(query, &filtered, Utc::now()).await?;
        let hits = ranked
            .into_iter()
            .take(limit)
            .map(|(index, score)| {
                let transcript = &filtered[index];
                let (matched_message, snippet) = snippet_of(transcript, &query.needles());
                HistorySearchHit {
                    conversation: transcript.conversation.clone(),
                    matched_message,
                    snippet,
                    score,
                }
            })
            .collect();
        Ok(SearchOutcome { hits, masked })
    }

    /// The `seq`s of the conversations the query matches in either on-disk FTS5
    /// index (recall-complete candidate set, before masking).
    async fn narrow(&self, query: &HistoryQuery) -> HistoryResult<Vec<i64>> {
        use std::collections::BTreeSet;
        let mut seqs: BTreeSet<i64> = BTreeSet::new();
        let matches = |error: sqlx::Error| {
            HistoryError::InvalidQuery(format!("the search index refused the query: {error}"))
        };
        for row in sqlx::query(
            "SELECT rowid AS seq FROM conversations_words WHERE conversations_words MATCH ?",
        )
        .bind(query.fts_word_expression())
        .fetch_all(&self.pool)
        .await
        .map_err(matches)?
        {
            seqs.insert(row.try_get::<i64, _>("seq")?);
        }
        if let Some(expression) = query.fts_substring_expression() {
            for row in sqlx::query(
                "SELECT rowid AS seq FROM conversations_subs WHERE conversations_subs MATCH ?",
            )
            .bind(expression)
            .fetch_all(&self.pool)
            .await
            .map_err(matches)?
            {
                seqs.insert(row.try_get::<i64, _>("seq")?);
            }
        }
        Ok(seqs.into_iter().collect())
    }

    /// Load the transcripts for `seqs` that `filter` admits.
    async fn transcripts_for_seqs(
        &self,
        seqs: &[i64],
        filter: &HistoryFilter,
    ) -> HistoryResult<Vec<ConversationTranscript>> {
        let mut out = Vec::with_capacity(seqs.len());
        for &seq in seqs {
            let row = sqlx::query("SELECT payload FROM conversations WHERE seq = ?")
                .bind(seq)
                .fetch_optional(&self.pool)
                .await?;
            let Some(row) = row else { continue };
            let payload: Vec<u8> = row.try_get("payload")?;
            let transcript: ConversationTranscript =
                serde_json::from_slice(&zstd_unpack(&payload)?)
                    .map_err(|error| HistoryError::Index(error.to_string()))?;
            if filter.admits(&transcript.conversation) {
                out.push(transcript);
            }
        }
        Ok(out)
    }

    /// Load every admitted transcript, newest first, up to `limit`.
    async fn admitted_transcripts(
        &self,
        filter: &HistoryFilter,
        limit: usize,
    ) -> HistoryResult<Vec<ConversationTranscript>> {
        let rows = sqlx::query("SELECT payload FROM conversations ORDER BY last_activity DESC, id")
            .fetch_all(&self.pool)
            .await?;
        let mut out = Vec::new();
        for row in rows {
            let payload: Vec<u8> = row.try_get("payload")?;
            let transcript: ConversationTranscript =
                serde_json::from_slice(&zstd_unpack(&payload)?)
                    .map_err(|error| HistoryError::Index(error.to_string()))?;
            if filter.admits(&transcript.conversation) {
                out.push(transcript);
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }
}
