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
//! - **Narrowing** uses the on-disk FTS5 segment tables
//!   (`super::fts_segments`), which index the conversations and the
//!   chat-session records alike: a stemmed word table (`porter unicode61`)
//!   for words, phrases and prefixes, and a `trigram` table for substrings.
//!   These replace the HMAC-SHA-256 blind index of the SDS8 store. Because
//!   every page is encrypted, the inverted token lists leak nothing beyond
//!   page counts and file size (the frequency leak the blind index accepted
//!   is gone, `specs/Encrypted-Chat-History-Database.md` § "Why not encrypt
//!   the trigrams themselves").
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
//! The store implements the whole [`HistoryStore`] seam with the SDS8 store's
//! semantics: the same page checks (`validate_sync_page`), an adapter source's
//! conversation merged into the stored one under the id minted from its
//! platform identity (`adapter_store`), and per-source sync cursors, kept here
//! in the clear inside the encrypted file. `tests/sds3_history_store_seam.rs`
//! drives both stores through the seam with the same pages and compares what
//! every read returns.
//!
//! The query language ([`super::query`]) and the conversation model are
//! unchanged. The contentless FTS5 tables are kept in step with the
//! conversations table by explicit inserts and `'delete'` commands, because
//! SQLCipher 4.5.3 is SQLite 3.39.4 and `contentless_delete` (3.43) is not
//! available (`specs/Encrypted-Chat-History-Database.md` § "SDS2 spike
//! results", constraints).

use std::collections::BTreeMap;
use std::path::Path;
use std::str::FromStr as _;
use std::sync::Arc;

use ah_domain_types::conversation::{
    ADAPTER_SOURCES, Conversation, ConversationTranscript, ConversationUnit, HistorySearchHit,
    HistorySources, SyncCursor,
};
use ah_vault_crypto::SymmetricKey;
use chrono::Utc;
use sqlx::any::{AnyConnectOptions, AnyPoolOptions};
use sqlx::{AnyPool, Executor as _, Row as _};

use super::query::HistoryQuery;
use super::{
    ContentFilter, HistoryError, HistoryFilter, HistoryResult, HistoryStore, MAX_SCAN,
    MAX_SEARCH_CANDIDATES, MAX_SEARCH_LIMIT, SearchOutcome, SyncPage, adapter_store,
    classify_index_row, filter_transcript, rank_with_fts5, searchable_text, snippet_of, sources_of,
    tally_own_rows, transcript_of, validate_sync_page, wants_own_sources,
};

/// Where a stored conversation lives in `history.sqlite`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum StoredId {
    /// A chat-session record (`llm-chat-history`, `session-history`).
    Chat(String),
    /// An adapter source's conversation (`messages`, `email`, `forums`).
    Adapter(String),
}

/// The admissible conversations of a read, in order, and whether a search's
/// words narrowed them.
struct AdmissibleIds {
    ordered: Vec<StoredId>,
    narrowed: bool,
}
use crate::chat_history::{ChatHistoryError, ImmediateTx, format_chat_timestamp};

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

/// The file name of the history database, next to `daemon.sqlite`
/// (`specs/Encrypted-Chat-History-Database.md` § "Page-level encryption of
/// the history database (SDS2, SDS3)").
pub const HISTORY_DATABASE_FILE_NAME: &str = "history.sqlite";

/// The HKDF label that derives the SQLCipher key of `history.sqlite` from the
/// history master key ([`history_database_key`]).
pub const INFO_HISTORY_DATABASE_KEY: &[u8] = b"AH/chat-history/history-sqlite-key/v1";

/// The `history_meta` key under which the store keeps the key its adapter
/// conversation ids are minted with ([`Fts5HistoryStore::adopt_adapter_id_key`]).
const META_ADAPTER_ID_KEY: &str = "adapter-id-key";

/// The SQLCipher key of `history.sqlite`, derived from the history master key
/// (tenant zero's `agent-harbor.chat-history` / `master-key-v1`, the key SDS4's
/// passphrase wraps) with HKDF-SHA-256 under [`INFO_HISTORY_DATABASE_KEY`]
/// and an empty salt.
///
/// The derivation takes no input from `daemon.sqlite` (not its `db_salt`), so
/// `history.sqlite` opens with the master key alone: the two files can be
/// moved, backed up and locked independently. A separate label keeps the
/// page key apart from every key of the SDS8 hierarchy, so the page key of
/// one file never doubles as a row key of the other
/// (`specs/Encrypted-Chat-History-Database.md` § "Keys" under "Tenant-scoped
/// history (FSA12)").
pub fn history_database_key(master_key: &SymmetricKey) -> SymmetricKey {
    let bytes = ah_vault_crypto::hkdf_util::hkdf_sha256::<32>(
        &[],
        master_key.as_bytes(),
        INFO_HISTORY_DATABASE_KEY,
    )
    .expect("32-byte HKDF with a non-empty info label cannot fail");
    SymmetricKey::from_bytes(bytes)
}

/// The path of `history.sqlite` next to the daemon database at
/// `daemon_database`.
pub fn history_database_path_beside(daemon_database: &Path) -> std::path::PathBuf {
    daemon_database
        .parent()
        .map_or_else(|| Path::new(".").to_path_buf(), Path::to_path_buf)
        .join(HISTORY_DATABASE_FILE_NAME)
}

/// The schema of `history.sqlite`, created on open. Every statement is
/// idempotent (`IF NOT EXISTS`) so reopening an existing store, or resuming a
/// migration, is safe.
///
/// `conversations.seq` is an `INTEGER PRIMARY KEY` (the table's rowid), used as
/// the external-content rowid of the two FTS5 tables. It is stable across
/// `UPDATE`s of a row, so an upsert can delete the old FTS entry and insert the
/// new one under the same rowid. `activity` is the canonical RFC 3339 instant
/// a listing orders by (the last activity, else the first, else the epoch),
/// the order the SDS8 store lists in.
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
        activity                 TEXT NOT NULL,
        message_count            INTEGER NOT NULL,
        url                      TEXT,
        body                     TEXT NOT NULL,
        payload                  BLOB NOT NULL
    )",
    "CREATE INDEX IF NOT EXISTS idx_conversations_source_activity
        ON conversations (source, activity DESC, id)",
    // The conversations are indexed by the segment tables
    // (`super::fts_segments`), as the chat-session records are; the
    // external-content FTS5 tables of earlier builds (`conversations_words`,
    // `conversations_subs`) are dropped by the segment index's rebuild.
    // The per-source sync cursors, moved out of daemon.sqlite into the
    // page-encrypted file (SDS8's `history_sync_cursors`). Positions and
    // partitions are stored in the clear *within* the encrypted database, so
    // the SDS8 per-position AEAD seal and keyed partition tag are not needed
    // here. `partition_key` is the partition, or '' for none.
    "CREATE TABLE IF NOT EXISTS history_sync_cursors (
        source               TEXT NOT NULL,
        partition_key        TEXT NOT NULL DEFAULT '',
        position             TEXT,
        complete             INTEGER NOT NULL DEFAULT 0,
        synced_conversations INTEGER NOT NULL DEFAULT 0,
        updated_at           TEXT NOT NULL,
        PRIMARY KEY (source, partition_key)
    )",
    // SDS3 cutover step 2: the chat-session records (`super::sessions`,
    // `super::fts_sessions`), what a chat or coding session keeps beside its
    // transcript. The columns are those of `daemon.sqlite`'s `chat_sessions`;
    // the summary, payload and source capture are the same `AHZ1` zstd frames
    // without the AEAD seal, which page encryption replaces. `content_hash`
    // is the SHA-256 of the payload JSON (keyless: it is inside the file).
    "CREATE TABLE IF NOT EXISTS chat_sessions (
        session_id                TEXT PRIMARY KEY NOT NULL,
        session_kind              TEXT NOT NULL DEFAULT 'chat',
        provider                  TEXT NOT NULL,
        profile_name              TEXT NOT NULL DEFAULT 'default',
        account_email             TEXT,
        account_key               TEXT,
        task_id                   TEXT,
        provider_conversation_id  TEXT,
        origin_kind               TEXT NOT NULL,
        surface                   TEXT NOT NULL,
        in_agent_shell            INTEGER NOT NULL DEFAULT 0,
        incognito                 INTEGER NOT NULL DEFAULT 0,
        ahr_session_id            TEXT,
        ahr_path                  TEXT,
        turn_count                INTEGER NOT NULL DEFAULT 0,
        uncompressed_bytes        INTEGER NOT NULL DEFAULT 0,
        compressed_bytes          INTEGER NOT NULL DEFAULT 0,
        aead_alg                  TEXT NOT NULL DEFAULT 'aes-256-gcm',
        schema_version            INTEGER NOT NULL DEFAULT 1,
        created_at                TEXT NOT NULL,
        updated_at                TEXT NOT NULL,
        last_synced_at            TEXT,
        content_hash              BLOB NOT NULL,
        index_source_seq          INTEGER,
        summary_frame             BLOB NOT NULL,
        payload_frame             BLOB NOT NULL,
        source_frame              BLOB,
        source_uncompressed_bytes INTEGER,
        source_compressed_bytes   INTEGER,
        org_id                    TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000'
    )",
    "CREATE INDEX IF NOT EXISTS idx_chat_sessions_updated
        ON chat_sessions (updated_at DESC)",
    "CREATE INDEX IF NOT EXISTS idx_chat_sessions_account_conv
        ON chat_sessions (provider, account_key, provider_conversation_id)",
    // Search tokens are no longer kept (`chat_session_tokens` of earlier
    // builds, which the segment index's rebuild drops): every record is
    // indexed by the segment tables (`super::fts_segments`, operator
    // decision 2026-11-25).
    "CREATE INDEX IF NOT EXISTS idx_chat_sessions_org_kind_updated
        ON chat_sessions (org_id, session_kind, updated_at DESC)",
    // The session index's candidate lookup reads a tenant's indexed coding
    // entries in recency order, a page at a time, and stops at the cap
    // (`super::fts_lookup`; specs/Encrypted-Chat-History-Database.md, "The
    // latency target"). This index holds every column that read needs, so
    // a page reads index pages only, not one table page per entry (the
    // rows carry their payloads inline); `session_kind` and
    // `index_source_seq` are in it, though its condition fixes them,
    // because SQLite does not treat a partial index as covering a column
    // only its condition names. Created on open, so a store from before
    // gains it; no segment table changes.
    "CREATE INDEX IF NOT EXISTS idx_chat_sessions_coding_recency
        ON chat_sessions (org_id, updated_at DESC, session_id, provider, session_kind,
                          index_source_seq)
        WHERE session_kind = 'coding' AND index_source_seq IS NOT NULL",
];

/// `bytes` framed as `AHZ1` + little-endian uncompressed length + a `zstd`
/// frame. Shared with the SDS8 store's envelope so a migration can read either.
pub(super) fn zstd_pack(bytes: &[u8]) -> HistoryResult<Vec<u8>> {
    let index_error = |error: std::io::Error| HistoryError::Index(error.to_string());
    let declared = u32::try_from(bytes.len())
        .map_err(|_| HistoryError::Index("a history payload is larger than 4 GiB".to_string()))?;
    let frame = zstd::bulk::compress(bytes, ZSTD_LEVEL).map_err(index_error)?;
    let mut out = Vec::with_capacity(frame.len() + 8);
    out.extend_from_slice(ZSTD_MAGIC);
    out.extend_from_slice(&declared.to_le_bytes());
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

/// A stored payload as the transcript it frames.
pub(super) fn transcript_from_payload(payload: &[u8]) -> HistoryResult<ConversationTranscript> {
    serde_json::from_slice(&zstd_unpack(payload)?)
        .map_err(|error| HistoryError::Index(error.to_string()))
}

/// The wire spelling of a [`ConversationUnit`] stored in the `unit` column.
pub(super) fn unit_to_str(unit: ConversationUnit) -> &'static str {
    match unit {
        ConversationUnit::SlidingWindow => "sliding-window",
        ConversationUnit::BoundedThread => "bounded-thread",
    }
}

/// The searchable body of a transcript: every message's searchable text joined
/// by blank lines, exactly as the SDS8 in-memory index builds it
/// ([`super::rank_with_fts5`]).
pub(super) fn body_of(transcript: &ConversationTranscript) -> String {
    transcript.messages.iter().map(searchable_text).collect::<Vec<_>>().join("\n\n")
}

/// The `WHERE` clause (and its bound values) that limits a read of
/// `conversations` to the adapter sources a filter admits and, when it names
/// one, to its partition. Agent Harbor's own sources are not kept there: they
/// are derived from the chat-session records, as the SDS8 store derives them. The rest of
/// [`HistoryFilter`] (participant, platform, time) is judged on the decoded
/// conversation by [`HistoryFilter::admits`], as the SDS8 store judges it.
///
/// `None` when the filter admits no source: such a read returns nothing.
fn adapter_scope_clause(filter: &HistoryFilter) -> Option<(String, Vec<String>)> {
    let sources: Vec<String> = filter
        .sources
        .iter()
        .filter(|source| ADAPTER_SOURCES.contains(&source.as_str()))
        .cloned()
        .collect();
    if sources.is_empty() {
        return None;
    }
    let mut clause = format!("source IN ({})", vec!["?"; sources.len()].join(", "));
    let mut binds = sources;
    if let Some(partition) = &filter.partition {
        clause.push_str(" AND partition = ?");
        binds.push(partition.clone());
    }
    Some((clause, binds))
}

/// A history store backed by a page-encrypted `history.sqlite` (SDS3).
#[derive(Clone)]
pub struct Fts5HistoryStore {
    pub(super) pool: AnyPool,
    /// How many conversations a search decodes at most
    /// ([`MAX_SEARCH_CANDIDATES`]).
    max_candidates: usize,
    /// How many conversations a listing decodes at most ([`MAX_SCAN`]).
    max_scan: usize,
    /// The chat history's sync state (accounts, aliases, sync rows,
    /// listings, throttles) in `daemon.sqlite`, the store of the FSA12
    /// tenant-scoped tables, which the chat-session seam reads and writes
    /// beside the records here (`super::fts_sessions`); `None` until
    /// [`Self::with_sync_state`].
    pub(super) sync: Option<crate::chat_history::EncryptedChatHistoryStore>,
    /// The tenant and member the sync-state statements name (FSA12): tenant
    /// zero's one member, the only one a `history.sqlite` holds.
    pub(super) scope: crate::chat_history::HistoryScope,
    /// What the open-time merge, seeding and repair did
    /// ([`Self::with_sync_state`]).
    pub(super) open_report: Arc<crate::chat_history::OpenMaintenanceReport>,
    /// What the open-time repair of the two-file commit window did.
    pub(super) repair_report: Arc<super::fts_sessions::OpenRepairReport>,
    /// The index features the segment tables are built with
    /// (`super::fts_segments`), as `history_meta` records them; shared by
    /// every clone, so a rebuild ([`Self::apply_index_features`]) is seen by
    /// all of them.
    pub(super) index_features: Arc<std::sync::RwLock<super::segments::HistoryIndexFeatures>>,
    /// Where the segment upgrade's pass is: the last key a step took, so a
    /// record deferred for size is passed, not found again (0.6.18
    /// HF-history-wal). Shared by the store's clones.
    pub(super) upgrade_after: Arc<std::sync::Mutex<Option<String>>>,
}

impl std::fmt::Debug for Fts5HistoryStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Fts5HistoryStore").finish_non_exhaustive()
    }
}

/// Put `history.sqlite` in WAL mode, as the SDS3 spec requires
/// (`specs/Encrypted-Chat-History-Database.md` § "Page-level encryption of the
/// history database": every page is encrypted, "including FTS shadow tables
/// and the WAL"). It was left in SQLite's default rollback journal, where a
/// write transaction blocks every reader: the migration, which writes one
/// record after another, then starved every history read.
///
/// WAL is persistent in the file, so the mode is read first and assigned only
/// when it is not already WAL (assigning it asks for a lock that the busy
/// handler cannot wait on, see `connection.rs`). The transition needs the
/// file to itself; if another process holds it, the store stays in the mode
/// it has and the next open tries again.
async fn ensure_wal(pool: &AnyPool) {
    let current: Result<String, _> =
        sqlx::query_scalar("PRAGMA journal_mode").fetch_one(pool).await;
    match current {
        Ok(mode) if mode.eq_ignore_ascii_case("wal") => {}
        Ok(mode) => match sqlx::query_scalar::<_, String>("PRAGMA journal_mode = WAL")
            .fetch_one(pool)
            .await
        {
            Ok(applied) if applied.eq_ignore_ascii_case("wal") => {}
            Ok(applied) => tracing::warn!(
                previous = %mode,
                now = %applied,
                "history.sqlite stayed out of WAL mode"
            ),
            Err(error) => tracing::warn!(
                error = %error,
                previous = %mode,
                "history.sqlite could not move to WAL mode; the next open tries again"
            ),
        },
        Err(error) => {
            tracing::warn!(error = %error, "could not read history.sqlite's journal mode")
        }
    }
}

impl Fts5HistoryStore {
    /// Open (creating if absent) `history.sqlite` at `path`, keyed with `key`
    /// (in production, [`history_database_key`] of the history master key).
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
        let store = Self {
            pool,
            max_candidates: MAX_SEARCH_CANDIDATES,
            max_scan: MAX_SCAN,
            sync: None,
            scope: crate::chat_history::HistoryScope::single_user(),
            open_report: Arc::default(),
            repair_report: Arc::default(),
            index_features: Arc::default(),
            upgrade_after: Arc::default(),
        };
        ensure_wal(&store.pool).await;
        store.ensure_schema().await?;
        Ok(store)
    }

    /// The store with smaller caps on what one read decodes, so a test can
    /// reach them with a handful of conversations.
    #[doc(hidden)]
    pub fn with_caps(mut self, max_candidates: usize, max_scan: usize) -> Self {
        self.max_candidates = max_candidates.max(1);
        self.max_scan = max_scan.max(1);
        self
    }

    /// The underlying pool, for the migration and tests.
    pub fn pool(&self) -> &AnyPool {
        &self.pool
    }

    /// Start `history.sqlite`'s WAL checkpointer: a passive checkpoint every
    /// `interval` and the HF10 reset (`crate::wal_reset`), as `daemon.sqlite`
    /// has ([`crate::Database::spawn_wal_checkpointer`]), recorded under the
    /// pool label `history` (0.6.18 HF-history-wal). Without it, only SQLite's
    /// auto-checkpoint ran, inside commits, and nothing ever reset the log:
    /// production's `history.sqlite-wal` reached 1.44 GiB with the main file
    /// unchanged for a day. One per process: the server starts it when it
    /// opens its history store.
    pub fn spawn_wal_checkpointer(
        &self,
        interval: std::time::Duration,
    ) -> tokio::task::JoinHandle<()> {
        self.spawn_wal_checkpointer_with(
            interval,
            Some(crate::wal_reset::ResetPolicy::production()),
        )
    }

    /// [`Self::spawn_wal_checkpointer`] under `reset` (tests set it).
    pub fn spawn_wal_checkpointer_with(
        &self,
        interval: std::time::Duration,
        reset: Option<crate::wal_reset::ResetPolicy>,
    ) -> tokio::task::JoinHandle<()> {
        crate::connection::spawn_wal_checkpointer_on(
            self.pool.clone(),
            crate::group_commit::HISTORY_POOL,
            interval,
            reset,
        )
    }

    /// Create the schema if it is not already present, and bring the
    /// segment index (`super::fts_segments`) to the features it records: a
    /// store from before the segment index has its coding entries indexed
    /// from their payloads, and their token rows removed, here.
    pub async fn ensure_schema(&self) -> HistoryResult<()> {
        for statement in SCHEMA {
            self.pool.execute(*statement).await?;
        }
        // Boxed: the rebuild it may run is a large future, and an open runs
        // inside other large futures (the server's first history open).
        Box::pin(self.prepare_segment_index(None)).await.map_err(HistoryError::Store)?;
        Ok(())
    }

    /// The key the store mints adapter conversation ids with, creating a
    /// random one the first time a store needs it.
    ///
    /// The id of a `messages`, `email` or `forums` conversation is a keyed
    /// HMAC of its platform identity (`adapter_store`), so a second sync of
    /// the same platform conversation merges into the stored one. A store
    /// migrated from the SDS8 store mints with the key the SDS8 store used
    /// ([`Self::adopt_adapter_id_key`]), so migrated conversations keep their
    /// ids and later syncs still merge into them. The key is kept inside the
    /// page-encrypted file, which the history key already protects.
    pub(super) async fn adapter_id_key(&self) -> HistoryResult<SymmetricKey> {
        if let Some(key) = self.stored_adapter_id_key().await? {
            return Ok(key);
        }
        let fresh = SymmetricKey::generate();
        // A concurrent first write may have stored one meanwhile; the first
        // stored key wins and is the one returned.
        sqlx::query("INSERT OR IGNORE INTO history_meta (key, value) VALUES (?, ?)")
            .bind(META_ADAPTER_ID_KEY)
            .bind(hex::encode(fresh.as_bytes()))
            .execute(&self.pool)
            .await?;
        self.stored_adapter_id_key()
            .await?
            .ok_or_else(|| HistoryError::Index("the adapter id key was not stored".to_string()))
    }

    async fn stored_adapter_id_key(&self) -> HistoryResult<Option<SymmetricKey>> {
        let row = sqlx::query("SELECT value FROM history_meta WHERE key = ?")
            .bind(META_ADAPTER_ID_KEY)
            .fetch_optional(&self.pool)
            .await?;
        let Some(row) = row else { return Ok(None) };
        let value: String = row.try_get("value")?;
        let bytes: [u8; 32] = hex::decode(value)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or_else(|| HistoryError::Index("the stored adapter id key is malformed".into()))?;
        Ok(Some(SymmetricKey::from_bytes(bytes)))
    }

    /// Mint adapter conversation ids with `key` from now on: the SDS8 store's
    /// blind-index key, when the store takes over that store's conversations.
    ///
    /// Idempotent for the same key. Refused when the store already mints with
    /// another key and holds adapter conversations, because their ids would
    /// then no longer match what a later sync mints and a second copy of each
    /// would appear.
    pub async fn adopt_adapter_id_key(&self, key: &SymmetricKey) -> HistoryResult<()> {
        if let Some(current) = self.stored_adapter_id_key().await? {
            if current.as_bytes() == key.as_bytes() {
                return Ok(());
            }
            let placeholders = vec!["?"; ADAPTER_SOURCES.len()].join(", ");
            let sql =
                format!("SELECT 1 FROM conversations WHERE source IN ({placeholders}) LIMIT 1");
            let mut query = sqlx::query(&sql);
            for source in ADAPTER_SOURCES {
                query = query.bind(*source);
            }
            if query.fetch_optional(&self.pool).await?.is_some() {
                return Err(HistoryError::Index(
                    "history.sqlite already holds adapter conversations minted under another key"
                        .to_string(),
                ));
            }
        }
        sqlx::query(
            "INSERT INTO history_meta (key, value) VALUES (?, ?) \
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        )
        .bind(META_ADAPTER_ID_KEY)
        .bind(hex::encode(key.as_bytes()))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Whether a conversation with `id` is stored.
    pub async fn has_conversation(&self, id: &str) -> HistoryResult<bool> {
        let row = sqlx::query(
            "SELECT 1 FROM conversations WHERE id = ? \
             UNION ALL SELECT 1 FROM chat_sessions WHERE session_id = ? LIMIT 1",
        )
        .bind(id)
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.is_some())
    }

    /// The ids of every stored conversation: the adapter sources' newest
    /// first, then the chat-session records' newest first.
    pub async fn conversation_ids(&self) -> HistoryResult<Vec<String>> {
        let mut ids: Vec<String> = Vec::new();
        for row in sqlx::query("SELECT id FROM conversations ORDER BY activity DESC, id")
            .fetch_all(&self.pool)
            .await?
        {
            ids.push(row.try_get("id")?);
        }
        // Agent Harbor's own sources: the chat-session records.
        for row in
            sqlx::query("SELECT session_id FROM chat_sessions ORDER BY updated_at DESC, session_id")
                .fetch_all(&self.pool)
                .await?
        {
            ids.push(row.try_get("session_id")?);
        }
        Ok(ids)
    }

    /// How many conversations are stored, of every source.
    pub async fn conversation_count(&self) -> HistoryResult<u64> {
        // The adapter sources' conversations and the chat-session records
        // (Agent Harbor's own sources).
        let row = sqlx::query(
            "SELECT (SELECT COUNT(*) FROM conversations) \
                  + (SELECT COUNT(*) FROM chat_sessions) AS n",
        )
        .fetch_one(&self.pool)
        .await?;
        let count: i64 = row.try_get("n")?;
        Ok(u64::try_from(count).unwrap_or_default())
    }

    /// Insert or replace `transcript` under its own id, keeping the two FTS5
    /// indexes in step.
    ///
    /// Idempotent on the conversation id: re-upserting the same id replaces the
    /// stored copy (and its FTS entries) rather than adding a second. This is
    /// the raw write the migration and the SDS4 spool use; a sync page goes
    /// through [`HistoryStore::write_sync_page`], which merges an adapter
    /// source's conversation into the stored one first.
    pub async fn upsert_transcript(
        &self,
        transcript: &ConversationTranscript,
    ) -> HistoryResult<()> {
        // Agent Harbor's own sources are chat-session records here, as in the
        // SDS8 store, written as a sync page of theirs is
        // (`super::request_of`).
        if !ADAPTER_SOURCES.contains(&transcript.conversation.source.as_str()) {
            crate::history::ChatSessionStore::upsert_session(
                self,
                &super::request_of(transcript, None)?,
            )
            .await?;
            return Ok(());
        }
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let result = Self::upsert_in(tx.conn(), transcript).await;
        tx.finish(result.map_err(into_store_error)).await?;
        Ok(())
    }

    /// Write `incoming`, an adapter source's conversation, merged with the
    /// stored conversation of the same platform identity, under the id the
    /// store mints for it (as the SDS8 store's `adapter_store` does).
    async fn upsert_adapter_transcript(
        &self,
        id_key: &SymmetricKey,
        incoming: &ConversationTranscript,
    ) -> HistoryResult<()> {
        let (partition, platform_id) = adapter_store::adapter_identity(incoming)?;
        let conversation = &incoming.conversation;
        let id = adapter_store::mint_conversation_id(
            id_key.as_bytes(),
            &conversation.source,
            partition,
            &conversation.platform,
            platform_id,
        )?;
        let mut incoming = incoming.clone();
        incoming.conversation.id = id.clone();

        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let result = async {
            let stored = sqlx::query("SELECT payload FROM conversations WHERE id = ?")
                .bind(&id)
                .fetch_optional(&mut *tx.conn())
                .await?;
            let merged = match stored {
                Some(row) => {
                    let payload: Vec<u8> = row.try_get("payload")?;
                    adapter_store::merge(transcript_from_payload(&payload)?, incoming)
                }
                None => adapter_store::normalize(incoming),
            };
            Self::upsert_in(tx.conn(), &merged).await
        }
        .await;
        tx.finish(result.map_err(into_store_error)).await?;
        Ok(())
    }

    /// The write of [`Self::upsert_transcript`] on an open transaction.
    pub(super) async fn upsert_in(
        conn: &mut sqlx::AnyConnection,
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
        let activity = adapter_store::activity_key(transcript);

        let features =
            super::fts_segments::stored_features(conn).await.map_err(HistoryError::Store)?;
        let existing = sqlx::query("SELECT seq, title, body FROM conversations WHERE id = ?")
            .bind(&conversation.id)
            .fetch_optional(&mut *conn)
            .await?;

        if let Some(row) = existing {
            let seq: i64 = row.try_get("seq")?;
            let old_title: String = row.try_get("title")?;
            let old_body: String = row.try_get("body")?;
            // Remove the old segment, rendered from the stored title and
            // body, before they change: the segment tables are contentless
            // (`super::fts_segments`).
            Box::pin(super::fts_segments::drop_conversation(
                conn,
                features,
                &conversation.id,
                &old_title,
                &old_body,
            ))
            .await
            .map_err(HistoryError::Store)?;
            sqlx::query(
                "UPDATE conversations SET source = ?, partition = ?, platform = ?, \
                 platform_conversation_id = ?, unit = ?, title = ?, participants = ?, \
                 first_activity = ?, last_activity = ?, activity = ?, message_count = ?, \
                 url = ?, body = ?, payload = ? WHERE seq = ?",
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
            .bind(&activity)
            .bind(i64::from(conversation.message_count))
            .bind(&conversation.url)
            .bind(&body)
            .bind(&payload)
            .bind(seq)
            .execute(&mut *conn)
            .await?;
        } else {
            sqlx::query(
                "INSERT INTO conversations (id, source, partition, platform, \
                 platform_conversation_id, unit, title, participants, first_activity, \
                 last_activity, activity, message_count, url, body, payload) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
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
            .bind(&activity)
            .bind(i64::from(conversation.message_count))
            .bind(&conversation.url)
            .bind(&body)
            .bind(&payload)
            .execute(&mut *conn)
            .await?;
        }
        Box::pin(super::fts_segments::index_conversation(
            conn,
            features,
            &conversation.id,
            &conversation.source,
            &conversation.title,
            &body,
        ))
        .await
        .map_err(HistoryError::Store)?;
        Ok(())
    }

    /// The full transcript stored under `id`, decompressed and deserialized,
    /// whatever its source (the migration's and the tests' unfiltered read;
    /// readers use [`HistoryStore::transcript`], which applies their filter).
    pub async fn transcript(&self, id: &str) -> HistoryResult<Option<ConversationTranscript>> {
        match self.adapter_transcript(id).await? {
            Some(transcript) => Ok(Some(transcript)),
            None => self.load(&StoredId::Chat(id.to_string())).await,
        }
    }

    /// The conversations the `filter` admits, newest first, up to `limit`.
    pub async fn conversations(
        &self,
        filter: &HistoryFilter,
        limit: usize,
    ) -> HistoryResult<Vec<Conversation>> {
        let ids = self.admissible_ids(filter, None).await?;
        let loaded = self
            .load_admitted(
                ids.ordered.into_iter().take(self.max_scan),
                filter,
                limit.max(1),
            )
            .await?;
        Ok(loaded.into_iter().map(|transcript| transcript.conversation).collect())
    }

    /// Search: the candidates are narrowed on disk (an adapter source's by
    /// its FTS5 indexes, Agent Harbor's own sources by the tokens their
    /// records keep, as the SDS8 blind index narrows them), then ranked and
    /// masked exactly as the SDS8 store does.
    pub async fn search(
        &self,
        query: &HistoryQuery,
        filter: &HistoryFilter,
        limit: usize,
        content: &dyn ContentFilter,
    ) -> HistoryResult<SearchOutcome> {
        let limit = limit.clamp(1, MAX_SEARCH_LIMIT);
        let ids = self.admissible_ids(filter, Some(query)).await?;
        let candidates: Vec<StoredId> = if ids.narrowed {
            ids.ordered.into_iter().take(self.max_candidates).collect()
        } else {
            ids.ordered.into_iter().take(self.max_scan).collect()
        };
        let transcripts = self.load_admitted(candidates, filter, usize::MAX).await?;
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

    /// The plaintext classification columns of every chat-session record,
    /// as the SDS8 store reads them from its `chat_sessions`.
    async fn own_rows(&self) -> HistoryResult<Vec<crate::chat_history::SessionIndexRow>> {
        let rows = sqlx::query(
            "SELECT session_id, session_kind, provider, profile_name, account_email, task_id, \
                    updated_at \
             FROM chat_sessions ORDER BY updated_at DESC, session_id ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(crate::chat_history::SessionIndexRow {
                session_id: row.try_get("session_id")?,
                session_kind: row.try_get::<Option<String>, _>("session_kind").ok().flatten(),
                provider: row.try_get("provider")?,
                profile_name: row.try_get("profile_name")?,
                account_email: row.try_get::<Option<String>, _>("account_email").ok().flatten(),
                task_id: row.try_get::<Option<String>, _>("task_id").ok().flatten(),
                updated_at: row.try_get("updated_at")?,
            });
        }
        Ok(out)
    }

    /// The records whose blind-index tokens would hold every character
    /// 3-gram of every word of `words`: the SDS8 store's narrowing
    /// (`EncryptedChatHistoryStore::trigram_candidates`), found through the
    /// segment tables and checked against the tokens each record's payload
    /// yields (`Fts5HistoryStore::record_candidates`); `None` when no word
    /// has a 3-gram.
    async fn own_trigram_candidates(
        &self,
        words: &[String],
    ) -> HistoryResult<Option<std::collections::BTreeSet<String>>> {
        let trigrams: Vec<String> = words
            .iter()
            .flat_map(|word| crate::chat_history::extract_word_trigrams(word))
            .collect::<std::collections::BTreeSet<String>>()
            .into_iter()
            .collect();
        if trigrams.is_empty() {
            return Ok(None);
        }
        Ok(Some(
            Box::pin(self.record_candidates(words, &trigrams)).await?,
        ))
    }

    /// The stored conversations `filter` admits, the most recently active
    /// first, in the SDS8 store's order: Agent Harbor's own sources from the
    /// records' plaintext columns, the adapter sources from `conversations`,
    /// merged by time with each table's own tie order kept. With a `query`,
    /// both are narrowed when its words can narrow them (`narrowed`).
    async fn admissible_ids(
        &self,
        filter: &HistoryFilter,
        query: Option<&HistoryQuery>,
    ) -> HistoryResult<AdmissibleIds> {
        let admitted = |source: &str| filter.sources.iter().any(|s| s == source);
        // Both kinds are narrowed exactly when a word of the query has a
        // 3-gram, as the SDS8 store's blind indexes narrow both or neither.
        let narrowed = query.is_some_and(|query| {
            query
                .index_words()
                .iter()
                .any(|word| !crate::chat_history::extract_word_trigrams(word).is_empty())
        });
        let own_narrowed = match query {
            Some(query) if narrowed && wants_own_sources(filter) => {
                self.own_trigram_candidates(&query.index_words()).await?
            }
            _ => None,
        };
        let mut ordered: Vec<(String, StoredId)> = Vec::new();
        if wants_own_sources(filter) {
            for row in self.own_rows().await? {
                let (source, _) = classify_index_row(&row);
                if !admitted(source) {
                    continue;
                }
                if narrowed
                    && own_narrowed.as_ref().is_some_and(|ids| !ids.contains(&row.session_id))
                {
                    continue;
                }
                ordered.push((
                    crate::chat_history::normalize_chat_timestamp(&row.updated_at),
                    StoredId::Chat(row.session_id),
                ));
            }
        }
        if let Some((scope, binds)) = adapter_scope_clause(filter) {
            // Narrowed by the segment tables (`super::fts_segments`): the
            // word table under its stemmed words, and the full-trigram table
            // for substrings when the store has it; the in-memory ranker then
            // keeps exactly what FTS5's word and trigram match keep.
            let narrowed_ids = match (narrowed, query) {
                (true, Some(query)) => {
                    let sources: Vec<String> = filter
                        .sources
                        .iter()
                        .filter(|source| ADAPTER_SOURCES.contains(&source.as_str()))
                        .cloned()
                        .collect();
                    let mut conn = self.pool.acquire().await?;
                    let found = Box::pin(super::fts_segments::conversation_candidates(
                        &mut conn,
                        self.index_features(),
                        &sources,
                        &query.fts_word_expression(),
                        query.fts_substring_expression().as_deref(),
                    ))
                    .await
                    .map_err(|error| match error {
                        // FTS5 refuses a MATCH string it cannot parse; the
                        // query compiler quotes every term, so this is a
                        // defect, reported as an invalid query rather than a
                        // store failure.
                        ChatHistoryError::Database(error) => HistoryError::InvalidQuery(format!(
                            "the search index refused the query: {error}"
                        )),
                        other => HistoryError::Store(other),
                    })?;
                    Some(found)
                }
                _ => None,
            };
            let sql = format!(
                "SELECT id, activity FROM conversations WHERE {scope} ORDER BY activity DESC, id"
            );
            let mut statement = sqlx::query(&sql);
            for value in &binds {
                statement = statement.bind(value.as_str());
            }
            let rows = statement.fetch_all(&self.pool).await?;
            for row in rows {
                let id: String = row.try_get("id")?;
                if narrowed_ids.as_ref().is_some_and(|ids| !ids.contains(&id)) {
                    continue;
                }
                ordered.push((row.try_get("activity")?, StoredId::Adapter(id)));
            }
        }
        // Stable, so each table's own tie order stays.
        ordered.sort_by(|a, b| b.0.cmp(&a.0));
        Ok(AdmissibleIds {
            ordered: ordered.into_iter().map(|(_, id)| id).collect(),
            narrowed,
        })
    }

    /// One stored conversation: an adapter source's from `conversations`, an
    /// own source's derived from its record ([`super::transcript_of`]).
    async fn load(&self, id: &StoredId) -> HistoryResult<Option<ConversationTranscript>> {
        match id {
            StoredId::Adapter(id) => self.adapter_transcript(id).await,
            StoredId::Chat(id) => Ok(crate::history::ChatSessionStore::get_session(self, id)
                .await?
                .map(transcript_of)),
        }
    }

    /// The conversations of `ids` that `filter` admits, in the order given,
    /// at most `limit`.
    async fn load_admitted(
        &self,
        ids: impl IntoIterator<Item = StoredId>,
        filter: &HistoryFilter,
        limit: usize,
    ) -> HistoryResult<Vec<ConversationTranscript>> {
        let mut out = Vec::new();
        for id in ids {
            if out.len() >= limit {
                break;
            }
            let Some(transcript) = self.load(&id).await? else {
                continue;
            };
            if filter.admits(&transcript.conversation) {
                out.push(transcript);
            }
        }
        Ok(out)
    }

    /// An adapter source's conversation stored under `id` in
    /// `conversations`.
    async fn adapter_transcript(&self, id: &str) -> HistoryResult<Option<ConversationTranscript>> {
        let row = sqlx::query("SELECT payload FROM conversations WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let payload: Vec<u8> = row.try_get("payload")?;
        Ok(Some(transcript_from_payload(&payload)?))
    }

    /// Write a cursor row as it is, keeping an existing row unchanged unless
    /// `replace` (the migration copies the SDS8 store's cursors with
    /// `replace = false`, so a cursor this store already advanced wins).
    pub(super) async fn put_sync_cursor(
        &self,
        cursor: &SyncCursor,
        replace: bool,
    ) -> HistoryResult<bool> {
        let conflict = if replace {
            "DO UPDATE SET position = excluded.position, complete = excluded.complete, \
             synced_conversations = excluded.synced_conversations, \
             updated_at = excluded.updated_at"
        } else {
            "DO NOTHING"
        };
        let done = sqlx::query(&format!(
            "INSERT INTO history_sync_cursors \
               (source, partition_key, position, complete, synced_conversations, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (source, partition_key) {conflict}"
        ))
        .bind(&cursor.source)
        .bind(cursor.partition.as_deref().unwrap_or_default())
        .bind(&cursor.position)
        .bind(i64::from(cursor.complete))
        .bind(i64::try_from(cursor.synced_conversations).unwrap_or(i64::MAX))
        .bind(&cursor.updated_at)
        .execute(&self.pool)
        .await?;
        Ok(done.rows_affected() > 0)
    }
}

/// A [`HistoryError`] as the `ChatHistoryError` an [`ImmediateTx`] finishes
/// with, keeping a store failure as it is.
fn into_store_error(error: HistoryError) -> ChatHistoryError {
    match error {
        HistoryError::Store(inner) => inner,
        other => ChatHistoryError::InvalidArgument(other.to_string()),
    }
}

#[async_trait::async_trait]
impl HistoryStore for Fts5HistoryStore {
    async fn sources(&self, filter: &HistoryFilter) -> HistoryResult<HistorySources> {
        // Counted from the columns, without decoding a payload: Agent
        // Harbor's own sources from the records' classification columns, as
        // the SDS8 store counts them, the adapter sources from
        // `conversations`. Every source the filter names is listed, empty or
        // not; a partition is counted for the sources that have them.
        let rows = if wants_own_sources(filter) {
            self.own_rows().await?
        } else {
            Vec::new()
        };
        let mut by_source = tally_own_rows(&rows, filter);
        for source in &filter.sources {
            if ADAPTER_SOURCES.contains(&source.as_str()) {
                by_source.insert(source.clone(), (0, BTreeMap::new(), None));
            }
        }
        if let Some((scope, binds)) = adapter_scope_clause(filter) {
            let sql = format!(
                "SELECT source, partition, COUNT(*) AS n, MAX(activity) AS latest \
                 FROM conversations WHERE {scope} GROUP BY source, partition"
            );
            let mut statement = sqlx::query(&sql);
            for value in &binds {
                statement = statement.bind(value.as_str());
            }
            for row in statement.fetch_all(&self.pool).await? {
                let source: String = row.try_get("source")?;
                let partition: Option<String> = row.try_get("partition")?;
                let count = u64::try_from(row.try_get::<i64, _>("n")?).unwrap_or_default();
                let latest: Option<String> = row.try_get("latest")?;
                let Some(entry) = by_source.get_mut(&source) else {
                    continue;
                };
                entry.0 += count;
                if let Some(partition) = partition {
                    *entry.1.entry(partition).or_default() += count;
                }
                if latest
                    .as_ref()
                    .is_some_and(|latest| entry.2.as_ref().is_none_or(|seen| seen < latest))
                {
                    entry.2 = latest;
                }
            }
        }
        Ok(sources_of(by_source))
    }

    async fn conversations(
        &self,
        filter: &HistoryFilter,
        limit: usize,
    ) -> HistoryResult<Vec<Conversation>> {
        Fts5HistoryStore::conversations(self, filter, limit).await
    }

    async fn search(
        &self,
        query: &HistoryQuery,
        filter: &HistoryFilter,
        limit: usize,
        content: &dyn ContentFilter,
    ) -> HistoryResult<SearchOutcome> {
        Fts5HistoryStore::search(self, query, filter, limit, content).await
    }

    async fn transcript(
        &self,
        id: &str,
        filter: &HistoryFilter,
    ) -> HistoryResult<Option<ConversationTranscript>> {
        // An adapter conversation's id is minted by the store, so it is
        // looked up there first; every other id is a chat session's.
        let transcript = match self.adapter_transcript(id).await? {
            Some(transcript) => Some(transcript),
            None => self.load(&StoredId::Chat(id.to_string())).await?,
        };
        Ok(transcript.filter(|transcript| filter.admits(&transcript.conversation)))
    }

    async fn sync_cursor(
        &self,
        source: &str,
        partition: Option<&str>,
    ) -> HistoryResult<Option<SyncCursor>> {
        let row = sqlx::query(
            "SELECT position, complete, synced_conversations, updated_at \
             FROM history_sync_cursors WHERE source = ? AND partition_key = ?",
        )
        .bind(source)
        .bind(partition.unwrap_or_default())
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let complete: i64 = row.try_get("complete")?;
        let synced: i64 = row.try_get("synced_conversations")?;
        Ok(Some(SyncCursor {
            source: source.to_string(),
            partition: partition.map(str::to_string),
            position: row.try_get("position")?,
            complete: complete != 0,
            synced_conversations: u64::try_from(synced).unwrap_or_default(),
            updated_at: row.try_get("updated_at")?,
        }))
    }

    async fn write_sync_page(&self, page: SyncPage) -> HistoryResult<SyncCursor> {
        if validate_sync_page(&page)? {
            let id_key = self.adapter_id_key().await?;
            for transcript in &page.conversations {
                self.upsert_adapter_transcript(&id_key, transcript).await?;
            }
        } else {
            // Agent Harbor's own sources are chat-session records, written as
            // the SDS8 store writes them (`super::request_of`).
            for transcript in &page.conversations {
                crate::history::ChatSessionStore::upsert_session(
                    self,
                    &super::request_of(transcript, page.account.as_ref())?,
                )
                .await?;
            }
        }
        let previous =
            HistoryStore::sync_cursor(self, &page.source, page.partition.as_deref()).await?;
        let cursor = SyncCursor {
            synced_conversations: previous.as_ref().map_or(0, |cursor| cursor.synced_conversations)
                + page.conversations.len() as u64,
            source: page.source,
            partition: page.partition,
            position: page.position,
            complete: page.complete,
            updated_at: format_chat_timestamp(Utc::now()),
        };
        self.put_sync_cursor(&cursor, true).await?;
        Ok(cursor)
    }

    async fn reopen_sync_cursor(&self, source: &str, partition: Option<&str>) -> HistoryResult<()> {
        sqlx::query(
            "UPDATE history_sync_cursors SET complete = 0 \
             WHERE source = ? AND partition_key = ?",
        )
        .bind(source)
        .bind(partition.unwrap_or_default())
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The page key is a fixed function of the master key, differs from it,
    /// and differs between master keys, so `history.sqlite` opens with the
    /// master key alone and never with the master key itself.
    #[test]
    fn the_history_database_key_is_derived_from_the_master_key() {
        let master = SymmetricKey::from_bytes([0x5D; 32]);
        let derived = history_database_key(&master);
        assert_eq!(derived.as_bytes(), history_database_key(&master).as_bytes());
        assert_ne!(derived.as_bytes(), master.as_bytes());
        let other = history_database_key(&SymmetricKey::from_bytes([0x5E; 32]));
        assert_ne!(derived.as_bytes(), other.as_bytes());
    }

    #[test]
    fn history_sqlite_lives_beside_the_daemon_database() {
        assert_eq!(
            history_database_path_beside(Path::new("/state/agent-harbor/daemon.sqlite")),
            Path::new("/state/agent-harbor/history.sqlite")
        );
        assert_eq!(
            history_database_path_beside(Path::new("custom-daemon.db")),
            Path::new("history.sqlite")
        );
    }
}
