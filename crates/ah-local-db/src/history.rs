// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The history conversation model's store (Sensitive Data Sources SDS8;
//! `specs/Sensitive-Data-Sources.md` § "History conversation model and
//! delivery as implemented (SDS8)").
//!
//! [`HistoryStore`] is the seam between the history's readers (the daemon's
//! `/api/v1/history/*` endpoints, which `ah history` and `ah mcp history`
//! call) and how the history is kept. It speaks only the normalized model of
//! `ah_domain_types::conversation`: [`Conversation`], [`HistoryMessage`],
//! [`SyncCursor`].
//!
//! [`EncryptedHistoryStore`] is the implementation over today's store, the
//! row-encrypted `chat_sessions` of [`EncryptedChatHistoryStore`] in
//! `daemon.sqlite`:
//!
//! - a stored chat session is an `llm-chat-history` conversation partitioned
//!   by `<provider>:<account>`, a coding session a `session-history`
//!   conversation; each turn is a message;
//! - SDS9: the adapter sources (`messages`, `email`, `forums`) live in their
//!   own sealed tables (`adapter_store`), keyed by provider account;
//! - **search** narrows with the keyed blind index on disk (only HMACs of
//!   3-grams reach the database), decrypts the candidates, and runs the query
//!   with **FTS5** over an index built in memory for this one query: a
//!   `unicode61` table for words, phrases and prefixes and a `trigram` table
//!   for substrings, ranked by `bm25()` with a title weight and by recency.
//!   The index is an in-memory SQLite database, so no plaintext token reaches
//!   a disk; an FTS5 table in `daemon.sqlite` would write every word in the
//!   clear (`specs/Encrypted-Chat-History-Database.md` § 2.1);
//! - content passes through the caller's [`ContentFilter`] (the daemon's
//!   masking) **before** it is indexed, so a masked secret can be neither
//!   matched nor quoted in a snippet;
//! - sync cursors are rows of `history_sync_cursors`, their positions sealed
//!   under the history key like every payload.
//!
//! SDS3 replaces this implementation with one over the page-encrypted
//! `history.sqlite`, whose on-disk FTS5 indexes take the place of the blind
//! index and the per-query index; the query language ([`query`]), the model
//! and every caller stay as they are.

mod adapter_store;
pub mod backup;
pub(crate) mod fts_lookup;
pub(crate) mod fts_segment_upgrade;
pub(crate) mod fts_segments;
pub(crate) mod fts_session_index;
pub(crate) mod fts_sessions;
pub mod fts_store;
pub mod identifiers;
pub mod ingest_spool;
pub mod measure;
pub mod migration;
pub mod open;
pub mod pg_session_index;
pub mod pg_store;
pub mod query;
pub mod segments;
pub mod sessions;

pub use adapter_store::MAX_MESSAGES_PER_CONVERSATION;
pub use backup::{HistoryBackup, HistoryBackupError, HistoryBackupResult, backup_history_database};
pub use fts_segment_upgrade::{
    SegmentUpgradeStep, set_upgrade_record_max_frame_bytes_for_tests,
    whole_record_rebuilds_for_tests,
};
pub use fts_segments::{
    DEFAULT_REINDEX_PACING, DEFAULT_REINDEX_RETRY, ReindexPacing, ReindexRetry, ReindexWindow,
    SegmentIndexReport,
    begin_write_transaction_for_tests, fail_next_rebuild_drop_for_tests,
    fail_next_reindex_batches_for_tests, is_transient_reindex_error, rebuild_drops_for_tests,
    reindex_decodes_for_tests, reindex_pacing, set_reindex_pacing,
};
pub use fts_sessions::OpenRepairReport;
pub use fts_store::{
    Fts5HistoryStore, HISTORY_DATABASE_FILE_NAME, history_database_key,
    history_database_path_beside,
};
pub use open::{
    HistoryBackend, migration_recorded_beside, open_history_backend, open_history_backend_with,
};
pub use pg_session_index::PgSessionIndex;
pub use pg_store::{CodingSessionGate, NoCodingSessions, PgContentStore};
pub use segments::{HistoryIndexFeature, HistoryIndexFeatures, UnservedQueryPart};
pub use sessions::{ChatSessionStore, ChatSyncState, SearchIndexSummary, SessionIndexStore};

/// The conversation model (`ah_domain_types::conversation`), re-exported so
/// crates that depend on this one and not on `ah-domain-types` (`ah-bot-manager`,
/// whose dependency list the `platform` workspace's lockfile pins) reach the
/// shared live shapes through it.
pub use ah_domain_types::conversation;

use std::collections::BTreeMap;
use std::str::FromStr as _;

use ah_domain_types::conversation::{
    ADAPTER_SOURCES, Conversation, ConversationTranscript, ConversationUnit, HISTORY_MODEL_SOURCES,
    HistoryAttachment, HistoryAuthorRole, HistoryMessage, HistoryPartitionSummary, HistoryReaction,
    HistorySearchHit, HistorySourceSummary, HistorySources, HistoryThread, InboundMessage,
    LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE, SyncCursor, ThreadBounds,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::Row as _;

use crate::chat_history::{
    ChatAeadCipher, ChatCitation, ChatConversationPayload, ChatHistoryError, ChatOrigin, ChatRole,
    ChatSurface, ChatTurn, DecryptedChatSession, EncryptedChatHistoryStore, SessionIndexRow,
    SessionKind, UpsertChatSessionRequest, compress_and_encrypt_bytes,
    decrypt_and_decompress_bytes, format_chat_timestamp, parse_chat_timestamp,
};
use query::HistoryQuery;

/// The history store's own tables, created with the chat history schema
/// (`EncryptedChatHistoryStore::ensure_schema`), append-only like the
/// statements before them.
pub const HISTORY_SCHEMA_STATEMENTS: &[&str] = &[
    r#"
    CREATE TABLE IF NOT EXISTS history_sync_cursors (
        source                TEXT NOT NULL,
        partition_key         TEXT NOT NULL DEFAULT '',
        encrypted_position    BLOB,
        complete              INTEGER NOT NULL DEFAULT 0,
        synced_conversations  INTEGER NOT NULL DEFAULT 0,
        updated_at            TEXT NOT NULL,
        PRIMARY KEY (source, partition_key)
    )
    "#,
    // SDS9: the adapter sources' conversations and their blind index
    // (`adapter_store`).
    r#"
    CREATE TABLE IF NOT EXISTS history_conversations (
        conversation_id    TEXT NOT NULL PRIMARY KEY,
        source             TEXT NOT NULL,
        partition_tag      BLOB NOT NULL,
        sealed_partition   BLOB NOT NULL,
        first_activity     TEXT,
        last_activity      TEXT NOT NULL,
        updated_at         TEXT NOT NULL,
        encrypted_payload  BLOB NOT NULL
    )
    "#,
    r#"
    CREATE INDEX IF NOT EXISTS idx_history_conversations_activity
        ON history_conversations (last_activity DESC, conversation_id)
    "#,
    r#"
    CREATE TABLE IF NOT EXISTS history_blind_index (
        token_hmac       BLOB NOT NULL,
        token_kind       INTEGER NOT NULL,
        conversation_id  TEXT NOT NULL,
        PRIMARY KEY (token_hmac, token_kind, conversation_id)
    )
    "#,
    r#"
    CREATE INDEX IF NOT EXISTS idx_history_blind_index_conversation
        ON history_blind_index (conversation_id)
    "#,
];

/// The most conversations one search decrypts and indexes: the most
/// recently active of the blind index's candidates.
pub const MAX_SEARCH_CANDIDATES: usize = 1_000;
/// The most conversations a listing (or a search the blind index cannot
/// narrow) decrypts, newest first.
pub const MAX_SCAN: usize = 2_000;
/// The most hits a search returns.
pub const MAX_SEARCH_LIMIT: usize = 100;
/// Characters of context on each side of a snippet's match.
const SNIPPET_CONTEXT_CHARS: usize = 80;
/// The `bm25()` weight of a conversation's title against its body.
const TITLE_WEIGHT: f64 = 3.0;
/// How much a substring-only match counts against a word match.
const SUBSTRING_WEIGHT: f64 = 0.5;
/// The metadata key under which the model keeps the message fields a chat
/// turn has no column for (reply parent, reactions, edits, author).
const MESSAGE_EXTRAS_KEY: &str = "history.message-extras";

/// Errors of the history store.
#[derive(Debug, thiserror::Error)]
pub enum HistoryError {
    /// The underlying store failed.
    #[error(transparent)]
    Store(#[from] ChatHistoryError),
    /// The query is not a valid history query (`query`).
    #[error("invalid history query: {0}")]
    InvalidQuery(String),
    /// The store cannot hold this source yet.
    #[error("the history store does not hold the {0} source yet")]
    UnsupportedSource(String),
    /// A sync page does not belong to the cursor it advances.
    #[error("invalid sync page: {0}")]
    InvalidPage(String),
    /// The per-query search index failed.
    #[error("the search index failed: {0}")]
    Index(String),
    /// A history adapter failed to fetch a page.
    #[error("the history adapter failed: {0}")]
    Adapter(String),
}

impl From<sqlx::Error> for HistoryError {
    fn from(error: sqlx::Error) -> Self {
        Self::Store(ChatHistoryError::from(error))
    }
}

/// Result alias of the history store.
pub type HistoryResult<T> = Result<T, HistoryError>;

/// Which conversations a read may return. Every read is filtered: a
/// conversation outside the filter is never returned, not even by its id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistoryFilter {
    /// The sources the reader may read. Empty admits nothing.
    pub sources: Vec<String>,
    /// Only this partition (`<platform>:<account>`).
    pub partition: Option<String>,
    /// Only conversations with a participant containing this text
    /// (case-insensitive).
    pub participant: Option<String>,
    /// Only this platform (`chatgpt`, an agent's name).
    pub platform: Option<String>,
    /// Only conversations active at or after this instant.
    pub after: Option<DateTime<Utc>>,
    /// Only conversations that began at or before this instant.
    pub before: Option<DateTime<Utc>>,
}

impl HistoryFilter {
    /// A filter admitting every conversation of `sources`.
    pub fn of_sources(sources: &[&str]) -> Self {
        Self {
            sources: sources.iter().map(|s| (*s).to_string()).collect(),
            ..Self::default()
        }
    }

    /// Whether `conversation` passes the filter.
    pub fn admits(&self, conversation: &Conversation) -> bool {
        if !self.sources.contains(&conversation.source) {
            return false;
        }
        if let Some(partition) = &self.partition {
            if conversation.partition.as_deref() != Some(partition.as_str()) {
                return false;
            }
        }
        if let Some(platform) = &self.platform {
            if !conversation.platform.eq_ignore_ascii_case(platform) {
                return false;
            }
        }
        if let Some(participant) = &self.participant {
            let needle = participant.to_lowercase();
            if !conversation.participants.iter().any(|p| p.to_lowercase().contains(&needle)) {
                return false;
            }
        }
        let instant = |raw: &Option<String>| raw.as_deref().and_then(parse_chat_timestamp);
        if let Some(after) = self.after {
            let last =
                instant(&conversation.last_activity).or(instant(&conversation.first_activity));
            if last.is_none_or(|last| last < after) {
                return false;
            }
        }
        if let Some(before) = self.before {
            let first =
                instant(&conversation.first_activity).or(instant(&conversation.last_activity));
            if first.is_none_or(|first| first > before) {
                return false;
            }
        }
        true
    }
}

/// What content looks like when it leaves the store: the daemon's masking
/// for a principal whose content is masked, or the text unchanged.
pub trait ContentFilter: Send + Sync {
    /// `text` as the reader may see it, and how many secrets were replaced.
    fn apply(&self, text: &str) -> (String, usize);
}

/// The text unchanged.
#[derive(Debug, Clone, Copy, Default)]
pub struct Unfiltered;

impl ContentFilter for Unfiltered {
    fn apply(&self, text: &str) -> (String, usize) {
        (text.to_string(), 0)
    }
}

/// A search's hits and how many secrets their content had masked.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchOutcome {
    /// The hits, best first.
    pub hits: Vec<HistorySearchHit>,
    /// Secrets the filter replaced in what was indexed and returned.
    pub masked: usize,
}

/// The provider account a sync page belongs to
/// (`specs/Chat-History-Sync-State.md` §4.4 invariant 1, HBR8; SDS9): the
/// platform and the provider's own, stable account id, which the adapter read
/// from the platform's identity call, and an optional display label.
///
/// An adapter source's partition is `<platform>:<account id>`
/// ([`Self::partition`]); an `llm-chat-history` page of a backfill provider
/// is keyed `id:<account id>` and partitioned by the label, as the backfill
/// keys its chats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncAccount {
    /// The platform (`slack`, `gmail`, `chatgpt`).
    pub platform: String,
    /// The provider's account id.
    pub account_id: String,
    /// A display label (an e-mail address, a workspace name).
    pub label: Option<String>,
}

impl SyncAccount {
    /// The account's partition of an adapter source: `<platform>:<account id>`.
    pub fn partition(&self) -> String {
        format!("{}:{}", self.platform, self.account_id)
    }
}

/// One page an adapter fetched, to be written with the cursor it advances.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncPage {
    /// The data source.
    pub source: String,
    /// The partition (`None` for a source without partitions).
    pub partition: Option<String>,
    /// The provider account the page belongs to. Required for an adapter
    /// source and for an `llm-chat-history` page of a backfill provider;
    /// refused for `session-history`.
    pub account: Option<SyncAccount>,
    /// The page's conversations.
    pub conversations: Vec<ConversationTranscript>,
    /// The position after this page.
    pub position: Option<String>,
    /// Whether this was the last page.
    pub complete: bool,
}

/// The history store (see the module documentation).
#[async_trait::async_trait]
pub trait HistoryStore: Send + Sync {
    /// What each source of `filter` holds.
    async fn sources(&self, filter: &HistoryFilter) -> HistoryResult<HistorySources>;

    /// The conversations `filter` admits, most recently active first, at
    /// most `limit`.
    async fn conversations(
        &self,
        filter: &HistoryFilter,
        limit: usize,
    ) -> HistoryResult<Vec<Conversation>>;

    /// The conversations `filter` admits that match `query`, best first, at
    /// most `limit`; content passes through `content` before it is indexed.
    async fn search(
        &self,
        query: &HistoryQuery,
        filter: &HistoryFilter,
        limit: usize,
        content: &dyn ContentFilter,
    ) -> HistoryResult<SearchOutcome>;

    /// The conversation `id`, when `filter` admits it.
    async fn transcript(
        &self,
        id: &str,
        filter: &HistoryFilter,
    ) -> HistoryResult<Option<ConversationTranscript>>;

    /// The part of conversation `id` around message `anchor`.
    async fn thread(
        &self,
        id: &str,
        anchor: &str,
        bounds: ThreadBounds,
        filter: &HistoryFilter,
    ) -> HistoryResult<Option<HistoryThread>> {
        Ok(self
            .transcript(id, filter)
            .await?
            .and_then(|transcript| HistoryThread::around(transcript, anchor, bounds)))
    }

    /// The sync cursor of one source partition.
    async fn sync_cursor(
        &self,
        source: &str,
        partition: Option<&str>,
    ) -> HistoryResult<Option<SyncCursor>>;

    /// Write a page's conversations, then advance its cursor.
    ///
    /// Writing a conversation again replaces it, so a page written twice (a
    /// crash after the conversations and before the cursor) is harmless:
    /// the next sync fetches it again from the old cursor.
    async fn write_sync_page(&self, page: SyncPage) -> HistoryResult<SyncCursor>;

    /// Mark a complete cursor incomplete again, keeping its position, so the
    /// next sync runs an incremental pass from where the last one ended
    /// (SDS9; an adapter's final position is a valid starting point for the
    /// changes since). A missing cursor is left missing.
    async fn reopen_sync_cursor(&self, source: &str, partition: Option<&str>) -> HistoryResult<()>;
}

/// A history adapter (`specs/Sensitive-Data-Sources.md` § "History adapters
/// on the conversation model"): enumerates one account's conversations on
/// one platform, a page at a time from an opaque position.
#[async_trait::async_trait]
pub trait HistoryAdapter: Send + Sync {
    /// The source it writes.
    fn source(&self) -> &str;
    /// The partition it writes (one per account).
    fn partition(&self) -> Option<&str>;
    /// The provider account its pages belong to (SDS9: every adapter
    /// source's page carries one; see [`SyncAccount`]).
    fn account(&self) -> Option<SyncAccount> {
        None
    }
    /// The page after `position` (`None`: the first page).
    async fn fetch_page(&self, position: Option<&str>) -> Result<AdapterPage, String>;
}

/// A page from a [`HistoryAdapter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterPage {
    /// The page's conversations.
    pub conversations: Vec<ConversationTranscript>,
    /// The position after this page.
    pub next_position: Option<String>,
    /// Whether this was the last page.
    pub complete: bool,
}

/// Sync `adapter` into `store` from its cursor, for at most `max_pages`
/// pages, stopping when the adapter reports the end. Each page is written
/// with its cursor before the next is fetched, so an interrupted sync
/// resumes after the last page written.
///
/// # Errors
///
/// The adapter's failure ([`HistoryError::Adapter`]; the cursor stays after
/// the last page written) or the store's.
pub async fn sync_adapter(
    store: &dyn HistoryStore,
    adapter: &dyn HistoryAdapter,
    max_pages: usize,
) -> HistoryResult<SyncCursor> {
    let source = adapter.source().to_string();
    let partition = adapter.partition().map(str::to_string);
    let account = adapter.account();
    let mut cursor = store.sync_cursor(&source, partition.as_deref()).await?;
    for _ in 0..max_pages {
        if cursor.as_ref().is_some_and(|cursor| cursor.complete) {
            break;
        }
        let position = cursor.as_ref().and_then(|cursor| cursor.position.clone());
        let page = adapter.fetch_page(position.as_deref()).await.map_err(HistoryError::Adapter)?;
        let written = store
            .write_sync_page(SyncPage {
                source: source.clone(),
                partition: partition.clone(),
                account: account.clone(),
                conversations: page.conversations,
                position: page.next_position,
                complete: page.complete,
            })
            .await?;
        cursor = Some(written);
    }
    match cursor {
        Some(cursor) => Ok(cursor),
        None => store
            .sync_cursor(&source, partition.as_deref())
            .await?
            .ok_or_else(|| HistoryError::InvalidPage("the sync wrote no page".to_string())),
    }
}

/// [`HistoryStore`] over today's row-encrypted store (see the module
/// documentation).
#[derive(Clone)]
pub struct EncryptedHistoryStore {
    store: EncryptedChatHistoryStore,
    /// How many conversations a search decrypts at most
    /// ([`MAX_SEARCH_CANDIDATES`]).
    max_candidates: usize,
    /// How many conversations a listing (or an unnarrowed search) decrypts at
    /// most ([`MAX_SCAN`]).
    max_scan: usize,
}

impl std::fmt::Debug for EncryptedHistoryStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EncryptedHistoryStore").finish_non_exhaustive()
    }
}

impl EncryptedHistoryStore {
    /// The conversation model over `store`.
    pub fn new(store: EncryptedChatHistoryStore) -> Self {
        Self {
            store,
            max_candidates: MAX_SEARCH_CANDIDATES,
            max_scan: MAX_SCAN,
        }
    }

    /// The store with smaller caps on what one read decrypts, so a test can
    /// reach them with a handful of conversations.
    #[cfg(test)]
    fn with_caps(mut self, max_candidates: usize, max_scan: usize) -> Self {
        self.max_candidates = max_candidates;
        self.max_scan = max_scan;
        self
    }

    /// The stored conversations of a source `filter` admits, the most
    /// recently active first, classified by their plaintext columns before
    /// anything is decrypted: the `chat_sessions` rows of Agent Harbor's own
    /// sources and the adapter sources' rows (SDS9), in one order.
    ///
    /// The caps on how many conversations one read decrypts apply to this
    /// list, so they count only conversations the reader may read: a session
    /// granted one source gets the same results whatever the other sources
    /// hold, and cannot infer how much of another source matches its query
    /// from which of its own conversations the cap cut off. The decrypted
    /// conversation is still judged by [`HistoryFilter::admits`].
    async fn admissible_ids(&self, filter: &HistoryFilter) -> HistoryResult<Vec<StoredId>> {
        let admitted = |source: &str| filter.sources.iter().any(|s| s == source);
        let mut ordered: Vec<(String, StoredId)> = Vec::new();
        if admitted(LLM_CHAT_HISTORY_SOURCE) || admitted(SESSION_HISTORY_SOURCE) {
            for row in self.store.session_index_rows().await? {
                let (source, _) = classify_index_row(&row);
                if admitted(source) {
                    ordered.push((
                        crate::chat_history::normalize_chat_timestamp(&row.updated_at),
                        StoredId::Chat(row.session_id),
                    ));
                }
            }
        }
        if ADAPTER_SOURCES.iter().any(|source| admitted(source)) {
            let adapters = adapter_store::AdapterStore::new(&self.store);
            for row in adapters.index_rows().await? {
                if !admitted(&row.source) {
                    continue;
                }
                // The partition filter compares keyed tags: the account id is
                // not on disk in the clear.
                if let Some(partition) = &filter.partition {
                    if adapters.partition_tag(&row.source, partition) != row.partition_tag {
                        continue;
                    }
                }
                ordered.push((row.last_activity, StoredId::Adapter(row.id)));
            }
        }
        // Stable, so each table's own tie order stays.
        ordered.sort_by(|a, b| b.0.cmp(&a.0));
        Ok(ordered.into_iter().map(|(_, id)| id).collect())
    }

    /// The underlying store.
    pub fn inner(&self) -> &EncryptedChatHistoryStore {
        &self.store
    }

    /// The ids of every stored conversation of the sources `filter` admits
    /// (and, for an adapter source, of its partition), the most recently
    /// active first, read from the plaintext columns without decrypting
    /// anything and **without** the [`MAX_SCAN`] cap of a listing.
    ///
    /// The SDS3 migration walks this list a page at a time, so it copies a
    /// store of any size; [`HistoryStore::conversations`] stops at the cap.
    pub async fn conversation_ids(&self, filter: &HistoryFilter) -> HistoryResult<Vec<String>> {
        Ok(self
            .admissible_ids(filter)
            .await?
            .into_iter()
            .map(|id| match id {
                StoredId::Chat(id) | StoredId::Adapter(id) => id,
            })
            .collect())
    }

    /// One stored conversation, decrypted.
    async fn load(&self, id: &StoredId) -> HistoryResult<Option<ConversationTranscript>> {
        match id {
            StoredId::Chat(id) => Ok(self.store.get_session(id).await?.map(transcript_of)),
            StoredId::Adapter(id) => adapter_store::AdapterStore::new(&self.store).get(id).await,
        }
    }

    /// The conversations of the given ids that `filter` admits, decrypted,
    /// in the order given.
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

    /// The key a cursor row is stored under: the partition itself for Agent
    /// Harbor's own sources (SDS8; their partitions are the plaintext
    /// classification columns of `chat_sessions` already), and the keyed tag
    /// of the partition for an adapter source (SDS9), so that no provider
    /// account id reaches the cursor table in the clear.
    pub(crate) fn cursor_partition_key(&self, source: &str, partition: Option<&str>) -> String {
        match partition {
            None => String::new(),
            Some(partition) if ADAPTER_SOURCES.contains(&source) => format!(
                "tag:{}",
                hex::encode(
                    adapter_store::AdapterStore::new(&self.store).partition_tag(source, partition)
                )
            ),
            Some(partition) => partition.to_string(),
        }
    }

    /// The AAD and key of a sync cursor's sealed position.
    fn cursor_seal(&self, source: &str, partition_key: &str) -> (crate::SymmetricKey, Vec<u8>) {
        let label = format!("history-sync-cursor\0{source}\0{partition_key}");
        let key = self.store.keys().conversation_dek(&label);
        let aad = format!("AH/history/sync-cursor/v1\0{source}\0{partition_key}").into_bytes();
        (key, aad)
    }

    /// The per-partition counts of the adapter sources `filter` admits.
    async fn adapter_summaries(
        &self,
        filter: &HistoryFilter,
    ) -> HistoryResult<BTreeMap<String, SourceTally<String>>> {
        let adapters = adapter_store::AdapterStore::new(&self.store);
        let mut counts: BTreeMap<String, SourceTally<Vec<u8>>> = BTreeMap::new();
        for source in ADAPTER_SOURCES {
            if filter.sources.iter().any(|s| s == source) {
                counts.insert((*source).to_string(), (0, BTreeMap::new(), None));
            }
        }
        if counts.is_empty() {
            return Ok(BTreeMap::new());
        }
        for row in adapters.index_rows().await? {
            let Some(entry) = counts.get_mut(&row.source) else {
                continue;
            };
            if let Some(partition) = &filter.partition {
                if adapters.partition_tag(&row.source, partition) != row.partition_tag {
                    continue;
                }
            }
            entry.0 += 1;
            *entry.1.entry(row.partition_tag.clone()).or_default() += 1;
            if entry.2.as_ref().is_none_or(|latest| *latest < row.last_activity) {
                entry.2 = Some(row.last_activity.clone());
            }
        }
        let wanted: std::collections::BTreeSet<(String, Vec<u8>)> = counts
            .iter()
            .flat_map(|(source, (_, tags, _))| tags.keys().map(|tag| (source.clone(), tag.clone())))
            .collect();
        let names = adapters.partition_names(&wanted).await?;
        Ok(counts
            .into_iter()
            .map(|(source, (total, tags, last))| {
                let partitions = tags
                    .into_iter()
                    .filter_map(|(tag, n)| {
                        names.get(&(source.clone(), tag)).map(|name| (name.clone(), n))
                    })
                    .collect();
                (source, (total, partitions, last))
            })
            .collect())
    }
}

/// Check `page` against the rules every [`HistoryStore`] enforces before it
/// writes anything, and say whether it is a page of an adapter source
/// (`messages`, `email`, `forums`; SDS9) rather than one of Agent Harbor's
/// own sources.
///
/// The rules: the source is one the conversation model serves; every
/// conversation belongs to the page's source and partition; an adapter page
/// carries the account it belongs to, is written to that account's partition,
/// and holds only that platform's conversations; a `session-history` page
/// belongs to no account; and an `llm-chat-history` page of an account is
/// written to the partition the backfill keys that account's chats under.
/// Shared by the SDS8 store and the SDS3 store so the two refuse the same
/// pages with the same errors.
pub(crate) fn validate_sync_page(page: &SyncPage) -> HistoryResult<bool> {
    if !HISTORY_MODEL_SOURCES.contains(&page.source.as_str()) {
        return Err(HistoryError::UnsupportedSource(page.source.clone()));
    }
    for transcript in &page.conversations {
        let conversation = &transcript.conversation;
        if conversation.source != page.source || conversation.partition != page.partition {
            return Err(HistoryError::InvalidPage(format!(
                "conversation {} belongs to {} {:?}, not the page's {} {:?}",
                conversation.id,
                conversation.source,
                conversation.partition,
                page.source,
                page.partition
            )));
        }
    }
    if ADAPTER_SOURCES.contains(&page.source.as_str()) {
        check_adapter_page(page)?;
        return Ok(true);
    }
    if page.source == SESSION_HISTORY_SOURCE && page.account.is_some() {
        return Err(HistoryError::InvalidPage(
            "a session-history page belongs to no provider account".to_string(),
        ));
    }
    if let Some(account) = &page.account {
        // An `llm-chat-history` page of an account: its chats are
        // partitioned by the account's label (else its id), as the
        // backfill's are, and keyed by its id.
        let label = account.label.as_deref().unwrap_or(&account.account_id);
        let expected = chat_partition(&account.platform, label);
        if page.partition.as_deref() != Some(expected.as_str())
            || page.conversations.iter().any(|t| t.conversation.platform != account.platform)
        {
            return Err(HistoryError::InvalidPage(format!(
                "an llm-chat-history page of a {} account must be written to partition \
                 {expected}",
                account.platform
            )));
        }
    }
    Ok(false)
}

/// Check an adapter source's page against its account: the page and
/// every conversation in it belong to the account's partition and
/// platform (SDS9).
fn check_adapter_page(page: &SyncPage) -> HistoryResult<()> {
    let account = page.account.as_ref().ok_or_else(|| {
        HistoryError::InvalidPage(format!(
            "a {} page must carry the provider account it belongs to",
            page.source
        ))
    })?;
    let partition = account.partition();
    if page.partition.as_deref() != Some(partition.as_str()) {
        return Err(HistoryError::InvalidPage(format!(
            "a {} page of {} must be written to partition {partition}, not {:?}",
            page.source, account.platform, page.partition
        )));
    }
    for transcript in &page.conversations {
        if transcript.conversation.platform != account.platform {
            return Err(HistoryError::InvalidPage(format!(
                "conversation {} is a {} conversation, not one of the page's {} account",
                transcript.conversation.id, transcript.conversation.platform, account.platform
            )));
        }
    }
    Ok(())
}

/// The sources summary of Agent Harbor's own sources (`llm-chat-history`,
/// `session-history`) that `filter` names, counted from the plaintext
/// classification columns of the stored sessions, newest first. Shared by
/// the SDS8 and SDS3 stores, which keep the same columns.
pub(crate) fn tally_own_rows(
    rows: &[SessionIndexRow],
    filter: &HistoryFilter,
) -> BTreeMap<String, SourceTally<String>> {
    let mut by_source: BTreeMap<String, SourceTally<String>> = BTreeMap::new();
    for source in [LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE] {
        if filter.sources.iter().any(|s| s == source) {
            by_source.insert(source.to_string(), (0, BTreeMap::new(), None));
        }
    }
    if by_source.is_empty() {
        return by_source;
    }
    for row in rows {
        let (source, partition) = classify_index_row(row);
        let Some(entry) = by_source.get_mut(source) else {
            continue;
        };
        if filter.partition.is_some() && filter.partition != partition {
            continue;
        }
        entry.0 += 1;
        if let Some(partition) = partition {
            *entry.1.entry(partition).or_default() += 1;
        }
        let updated = crate::chat_history::normalize_chat_timestamp(&row.updated_at);
        if entry.2.as_ref().is_none_or(|latest| *latest < updated) {
            entry.2 = Some(updated);
        }
    }
    by_source
}

/// Whether `filter` admits one of Agent Harbor's own sources.
pub(crate) fn wants_own_sources(filter: &HistoryFilter) -> bool {
    filter
        .sources
        .iter()
        .any(|s| s == LLM_CHAT_HISTORY_SOURCE || s == SESSION_HISTORY_SOURCE)
}

/// The sources summary of `by_source`, the sources the model serves, in
/// source order.
pub(crate) fn sources_of(by_source: BTreeMap<String, SourceTally<String>>) -> HistorySources {
    HistorySources {
        sources: by_source
            .into_iter()
            .filter(|(source, _)| HISTORY_MODEL_SOURCES.contains(&source.as_str()))
            .map(
                |(source, (conversations, partitions, last_activity))| HistorySourceSummary {
                    source,
                    conversations,
                    partitions: partitions
                        .into_iter()
                        .map(|(partition, conversations)| HistoryPartitionSummary {
                            partition,
                            conversations,
                        })
                        .collect(),
                    last_activity,
                },
            )
            .collect(),
    }
}

/// What a source holds, as the sources listing counts it: the conversations,
/// the conversations per partition (keyed by `K`: the partition, or its keyed
/// tag), and the latest activity.
pub(crate) type SourceTally<K> = (u64, BTreeMap<K, u64>, Option<String>);

/// Where a stored conversation lives.
#[derive(Debug, Clone, PartialEq, Eq)]
enum StoredId {
    /// A `chat_sessions` row (`llm-chat-history`, `session-history`).
    Chat(String),
    /// An adapter source's conversation (`messages`, `email`, `forums`).
    Adapter(String),
}

impl StoredId {
    fn as_str(&self) -> &str {
        match self {
            Self::Chat(id) | Self::Adapter(id) => id,
        }
    }
}

#[async_trait::async_trait]
impl HistoryStore for EncryptedHistoryStore {
    async fn sources(&self, filter: &HistoryFilter) -> HistoryResult<HistorySources> {
        // Counted from the plaintext classification columns (and, for the
        // adapter sources, the keyed partition tags): no content is decrypted
        // to list what a source holds.
        let rows = if wants_own_sources(filter) {
            self.store.session_index_rows().await?
        } else {
            Vec::new()
        };
        let mut by_source = tally_own_rows(&rows, filter);
        by_source.extend(self.adapter_summaries(filter).await?);
        Ok(sources_of(by_source))
    }

    async fn conversations(
        &self,
        filter: &HistoryFilter,
        limit: usize,
    ) -> HistoryResult<Vec<Conversation>> {
        let ids = self.admissible_ids(filter).await?;
        let loaded = self
            .load_admitted(ids.into_iter().take(self.max_scan), filter, limit.max(1))
            .await?;
        Ok(loaded.into_iter().map(|transcript| transcript.conversation).collect())
    }

    async fn search(
        &self,
        query: &HistoryQuery,
        filter: &HistoryFilter,
        limit: usize,
        content: &dyn ContentFilter,
    ) -> HistoryResult<SearchOutcome> {
        let limit = limit.clamp(1, MAX_SEARCH_LIMIT);
        let ordered = self.admissible_ids(filter).await?;
        let words = query.index_words();
        let chat_narrowed = self.store.trigram_candidates(&words).await?;
        let adapter_narrowed =
            adapter_store::AdapterStore::new(&self.store).trigram_candidates(&words).await?;
        let candidates: Vec<StoredId> = match (chat_narrowed, adapter_narrowed) {
            (Some(chats), Some(adapters)) => ordered
                .into_iter()
                .filter(|id| match id {
                    StoredId::Chat(id) => chats.contains(id),
                    StoredId::Adapter(id) => adapters.contains(id),
                })
                .take(self.max_candidates)
                .collect(),
            // Both narrow or neither does: the same words decide it.
            _ => ordered.into_iter().take(self.max_scan).collect(),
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

    async fn transcript(
        &self,
        id: &str,
        filter: &HistoryFilter,
    ) -> HistoryResult<Option<ConversationTranscript>> {
        // An adapter conversation's id is minted by the store
        // (`adapter_store`), so it is looked up there first; every other id
        // is a chat session's.
        let adapter = StoredId::Adapter(id.to_string());
        let transcript = match self.load(&adapter).await? {
            Some(transcript) => Some(transcript),
            None => self.load(&StoredId::Chat(adapter.as_str().to_string())).await?,
        };
        Ok(transcript.filter(|transcript| filter.admits(&transcript.conversation)))
    }

    async fn sync_cursor(
        &self,
        source: &str,
        partition: Option<&str>,
    ) -> HistoryResult<Option<SyncCursor>> {
        let partition_key = self.cursor_partition_key(source, partition);
        let row = sqlx::query(
            "SELECT encrypted_position, complete, synced_conversations, updated_at \
             FROM history_sync_cursors WHERE source = ? AND partition_key = ?",
        )
        .bind(source)
        .bind(&partition_key)
        .fetch_optional(self.store.pool())
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let sealed: Option<Vec<u8>> = row.try_get("encrypted_position")?;
        let position = match sealed {
            None => None,
            Some(sealed) => {
                let (key, aad) = self.cursor_seal(source, &partition_key);
                let bytes = decrypt_and_decompress_bytes(&key, &sealed, &aad)?;
                Some(String::from_utf8(bytes).map_err(|_| {
                    HistoryError::Store(ChatHistoryError::InvalidFraming(
                        "a sync cursor position is not UTF-8".to_string(),
                    ))
                })?)
            }
        };
        let complete: i64 = row.try_get("complete")?;
        let synced: i64 = row.try_get("synced_conversations")?;
        Ok(Some(SyncCursor {
            source: source.to_string(),
            partition: partition.map(str::to_string),
            position,
            complete: complete != 0,
            synced_conversations: u64::try_from(synced).unwrap_or_default(),
            updated_at: row.try_get("updated_at")?,
        }))
    }

    async fn write_sync_page(&self, page: SyncPage) -> HistoryResult<SyncCursor> {
        if validate_sync_page(&page)? {
            let adapters = adapter_store::AdapterStore::new(&self.store);
            for transcript in &page.conversations {
                adapters.upsert(transcript).await?;
            }
        } else {
            for transcript in &page.conversations {
                self.store
                    .upsert_session(&request_of(transcript, page.account.as_ref())?)
                    .await?;
            }
        }
        let previous = self.sync_cursor(&page.source, page.partition.as_deref()).await?;
        let partition_key = self.cursor_partition_key(&page.source, page.partition.as_deref());
        let sealed = match &page.position {
            None => None,
            Some(position) => {
                let (key, aad) = self.cursor_seal(&page.source, &partition_key);
                Some(
                    compress_and_encrypt_bytes(
                        ChatAeadCipher::Aes256Gcm,
                        &key,
                        position.as_bytes(),
                        &aad,
                    )?
                    .0,
                )
            }
        };
        let synced = previous.as_ref().map_or(0, |cursor| cursor.synced_conversations)
            + page.conversations.len() as u64;
        let updated_at = format_chat_timestamp(Utc::now());
        sqlx::query(
            "INSERT INTO history_sync_cursors \
               (source, partition_key, encrypted_position, complete, synced_conversations, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?) \
             ON CONFLICT (source, partition_key) DO UPDATE SET \
               encrypted_position = excluded.encrypted_position, complete = excluded.complete, \
               synced_conversations = excluded.synced_conversations, updated_at = excluded.updated_at",
        )
        .bind(&page.source)
        .bind(&partition_key)
        .bind(sealed)
        .bind(i64::from(page.complete))
        .bind(i64::try_from(synced).unwrap_or(i64::MAX))
        .bind(&updated_at)
        .execute(self.store.pool())
        .await?;
        Ok(SyncCursor {
            source: page.source,
            partition: page.partition,
            position: page.position,
            complete: page.complete,
            synced_conversations: synced,
            updated_at,
        })
    }

    async fn reopen_sync_cursor(&self, source: &str, partition: Option<&str>) -> HistoryResult<()> {
        sqlx::query(
            "UPDATE history_sync_cursors SET complete = 0 \
             WHERE source = ? AND partition_key = ?",
        )
        .bind(source)
        .bind(self.cursor_partition_key(source, partition))
        .execute(self.store.pool())
        .await?;
        Ok(())
    }
}

// ===========================================================================
// The mapping between stored sessions and the conversation model
// ===========================================================================

/// Whether a stored session is a coding session, by the same rule as
/// [`DecryptedChatSession::session_kind`] over its plaintext columns.
fn index_row_is_coding(row: &SessionIndexRow) -> bool {
    row.session_kind.as_deref().map(SessionKind::parse) == Some(SessionKind::Coding)
        || row.provider == "coding"
        || row.task_id.as_deref().is_some_and(|task| !task.is_empty())
}

/// The source and partition of a stored session from its plaintext columns.
fn classify_index_row(row: &SessionIndexRow) -> (&'static str, Option<String>) {
    if index_row_is_coding(row) {
        (SESSION_HISTORY_SOURCE, None)
    } else {
        let account = row
            .account_email
            .as_deref()
            .filter(|email| !email.is_empty())
            .unwrap_or(&row.profile_name);
        (
            LLM_CHAT_HISTORY_SOURCE,
            Some(chat_partition(&row.provider, account)),
        )
    }
}

/// The partition of an LLM chat: `<provider>:<account>`, as
/// `[data-sources."llm-chat-history:<provider>:<account>"]` names it.
fn chat_partition(provider: &str, account: &str) -> String {
    format!("{provider}:{account}")
}

/// The fields of a [`HistoryMessage`] a chat turn has no column for, kept in
/// the encrypted payload's metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessageExtras {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    role: Option<HistoryAuthorRole>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    platform_message_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    platform_user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    author_display: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reply_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    edited_at: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    reactions: Vec<HistoryReaction>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<HistoryAttachment>,
}

impl MessageExtras {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// The participant that stands for the user in a conversation.
fn self_participant(session: &DecryptedChatSession, coding: bool) -> String {
    if coding {
        return "self".to_string();
    }
    session
        .account_email()
        .map(str::to_string)
        .unwrap_or_else(|| session.profile_name.clone())
}

/// A stored session as a conversation with its messages.
pub fn transcript_of(session: DecryptedChatSession) -> ConversationTranscript {
    let coding = session.session_kind() == SessionKind::Coding;
    let source = if coding {
        SESSION_HISTORY_SOURCE
    } else {
        LLM_CHAT_HISTORY_SOURCE
    };
    let me = self_participant(&session, coding);
    let partition = (!coding).then(|| chat_partition(&session.provider, &me));
    let extras: BTreeMap<u32, MessageExtras> = session
        .payload
        .extra_metadata
        .get(MESSAGE_EXTRAS_KEY)
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default();
    let mut participants = vec![me.clone(), session.provider.clone()];
    let messages: Vec<HistoryMessage> = session
        .payload
        .turns
        .iter()
        .map(|turn| {
            let extra = extras.get(&turn.turn_index).cloned().unwrap_or_default();
            let role = extra.role.unwrap_or(match turn.role {
                ChatRole::User => HistoryAuthorRole::SelfUser,
                ChatRole::Assistant => HistoryAuthorRole::Llm,
                ChatRole::System | ChatRole::Tool => HistoryAuthorRole::Bot,
            });
            let platform_user_id = extra.platform_user_id.clone().unwrap_or_else(|| match role {
                HistoryAuthorRole::SelfUser => me.clone(),
                _ => session.provider.clone(),
            });
            if let Some(author) = &extra.author_display {
                if !participants.contains(author) {
                    participants.push(author.clone());
                }
            }
            let platform_time =
                turn.created_at.as_deref().map(crate::chat_history::normalize_chat_timestamp);
            let timestamp = turn
                .created_at
                .as_deref()
                .and_then(parse_chat_timestamp)
                .map_or(0, |at| at.timestamp());
            let mut attachments: Vec<HistoryAttachment> = turn
                .citations
                .iter()
                .map(|citation| HistoryAttachment {
                    name: citation
                        .title
                        .clone()
                        .or_else(|| citation.url.clone())
                        .unwrap_or_else(|| format!("source {}", citation.index)),
                    media_type: Some(citation.kind.clone().unwrap_or_else(|| "web".to_string())),
                    url: citation.url.clone(),
                    extracted_text: citation.cited_text.clone(),
                })
                .collect();
            attachments.extend(extra.attachments.iter().cloned());
            HistoryMessage {
                message: InboundMessage {
                    channel_type: session.provider.clone(),
                    platform_message_id: extra
                        .platform_message_id
                        .clone()
                        .unwrap_or_else(|| turn.turn_index.to_string()),
                    platform_chat_id: session.session_id.clone(),
                    platform_user_id,
                    author_display: extra.author_display.clone().or_else(|| {
                        (role == HistoryAuthorRole::Llm).then(|| turn.model.clone()).flatten()
                    }),
                    body: turn.content.clone(),
                    timestamp,
                    thread_ref: extra.thread_ref.clone(),
                },
                role,
                platform_time,
                edited_at: extra.edited_at.clone(),
                reply_to: extra.reply_to.clone(),
                reactions: extra.reactions.clone(),
                attachments,
                model: turn.model.clone(),
            }
        })
        .collect();
    let title = if session.summary.title.is_empty() {
        session.payload.title.clone()
    } else {
        session.summary.title.clone()
    };
    ConversationTranscript {
        conversation: Conversation {
            id: session.session_id.clone(),
            source: source.to_string(),
            partition,
            platform: session.provider.clone(),
            platform_conversation_id: session.provider_conversation_id.clone(),
            unit: ConversationUnit::BoundedThread,
            title,
            participants,
            first_activity: Some(crate::chat_history::normalize_chat_timestamp(
                &session.created_at,
            )),
            last_activity: Some(crate::chat_history::normalize_chat_timestamp(
                &session.updated_at,
            )),
            message_count: u32::try_from(messages.len()).unwrap_or(u32::MAX),
            url: session.payload.provider_url.clone(),
        },
        messages,
    }
}

/// The store request that writes `transcript` (a sync page's conversation).
fn request_of(
    transcript: &ConversationTranscript,
    sync_account: Option<&SyncAccount>,
) -> HistoryResult<UpsertChatSessionRequest> {
    let conversation = &transcript.conversation;
    let coding = match conversation.source.as_str() {
        SESSION_HISTORY_SOURCE => true,
        LLM_CHAT_HISTORY_SOURCE => false,
        other => return Err(HistoryError::UnsupportedSource(other.to_string())),
    };
    let account = conversation
        .partition
        .as_deref()
        .and_then(|partition| partition.strip_prefix(&format!("{}:", conversation.platform)))
        .unwrap_or("default")
        .to_string();
    let mut extra_metadata = BTreeMap::new();
    if coding {
        extra_metadata.insert("session_kind".to_string(), "coding".to_string());
    } else if account.contains('@') {
        extra_metadata.insert("account_email".to_string(), account.clone());
    }
    let mut extras = BTreeMap::new();
    let turns = transcript
        .messages
        .iter()
        .enumerate()
        .map(|(index, message)| {
            let turn_index = u32::try_from(index).unwrap_or(u32::MAX);
            let role = match message.role {
                HistoryAuthorRole::SelfUser | HistoryAuthorRole::OtherHuman => ChatRole::User,
                HistoryAuthorRole::Llm => ChatRole::Assistant,
                HistoryAuthorRole::Bot => ChatRole::System,
            };
            let (citations, attachments): (Vec<_>, Vec<_>) = message
                .attachments
                .iter()
                .cloned()
                .partition(|attachment| attachment.url.is_some());
            let extra = MessageExtras {
                role: (!matches!(
                    (message.role, &role),
                    (HistoryAuthorRole::SelfUser, ChatRole::User)
                        | (HistoryAuthorRole::Llm, ChatRole::Assistant)
                        | (HistoryAuthorRole::Bot, ChatRole::System)
                ))
                .then_some(message.role),
                platform_message_id: (message.id() != turn_index.to_string())
                    .then(|| message.id().to_string()),
                // Kept only when it is not what `transcript_of` derives.
                platform_user_id: {
                    let derived = match message.role {
                        HistoryAuthorRole::SelfUser if coding => "self",
                        HistoryAuthorRole::SelfUser => account.as_str(),
                        _ => conversation.platform.as_str(),
                    };
                    (message.message.platform_user_id != derived)
                        .then(|| message.message.platform_user_id.clone())
                },
                author_display: message.message.author_display.clone(),
                thread_ref: message.message.thread_ref.clone(),
                reply_to: message.reply_to.clone(),
                edited_at: message.edited_at.clone(),
                reactions: message.reactions.clone(),
                attachments,
            };
            if !extra.is_empty() {
                extras.insert(turn_index, extra);
            }
            ChatTurn {
                turn_index,
                role,
                content: message.message.body.clone(),
                created_at: message.platform_time.clone(),
                model: message.model.clone(),
                citations: citations
                    .into_iter()
                    .enumerate()
                    .map(|(i, attachment)| ChatCitation {
                        index: u32::try_from(i + 1).unwrap_or(u32::MAX),
                        url: attachment.url,
                        title: Some(attachment.name),
                        cited_text: attachment.extracted_text,
                        kind: attachment.media_type.filter(|kind| kind != "web"),
                    })
                    .collect(),
            }
        })
        .collect();
    if !extras.is_empty() {
        extra_metadata.insert(
            MESSAGE_EXTRAS_KEY.to_string(),
            serde_json::to_string(&extras).map_err(ChatHistoryError::from)?,
        );
    }
    let now = format_chat_timestamp(Utc::now());
    Ok(UpsertChatSessionRequest {
        session_id: conversation.id.clone(),
        provider: conversation.platform.clone(),
        profile_name: if coding {
            "coding".to_string()
        } else {
            account
        },
        provider_conversation_id: conversation.platform_conversation_id.clone(),
        origin: ChatOrigin::Human {
            surface: ChatSurface::Backfill,
        },
        cipher: ChatAeadCipher::Aes256Gcm,
        created_at: conversation.first_activity.clone().unwrap_or_else(|| now.clone()),
        updated_at: conversation.last_activity.clone().unwrap_or(now),
        payload: ChatConversationPayload {
            title: conversation.title.clone(),
            provider_url: conversation.url.clone(),
            model: transcript.messages.iter().find_map(|m| m.model.clone()),
            turns,
            extra_metadata,
        },
        source: None,
        // A backfill provider's chat is keyed by its provider account id
        // (`specs/Chat-History-Sync-State.md` §4.1, §4.4 invariant 1): a page
        // that carries its account (SDS9) is written with the key
        // `id:<account id>`; one without is refused by the store rather than
        // keyed by a guess from its partition label. Every other session
        // carries no account.
        account: sync_account
            .filter(|_| !coding && crate::chat_history::is_sync_provider(&conversation.platform))
            .map(|account| crate::chat_history::ChatSessionAccount {
                account_key: crate::chat_history::account_key_for_id(&account.account_id),
                label: account.label.clone(),
            }),
    })
}

/// `transcript` with every text field passed through `content`.
///
/// Every field an adapter fills from the platform is filtered, identifiers
/// included (a message's ids, its author's, its reply parent and thread,
/// reaction labels, attachment kinds): the legacy chat-history detail masks
/// the whole metadata these come from, and a field left out here would
/// carry a secret past the masking. Ids are filtered the same way wherever
/// they occur, so a thread still finds its anchor in a filtered transcript.
/// Only the fixed vocabulary (source, unit, role) and times are left as
/// they are.
pub fn filter_transcript(
    mut transcript: ConversationTranscript,
    content: &dyn ContentFilter,
    masked: &mut usize,
) -> ConversationTranscript {
    let mut apply = |text: &mut String| {
        let (filtered, count) = content.apply(text);
        *text = filtered;
        *masked += count;
    };
    filter_conversation_with(&mut transcript.conversation, &mut apply);
    for message in &mut transcript.messages {
        let inbound = &mut message.message;
        for text in [
            &mut inbound.body,
            &mut inbound.channel_type,
            &mut inbound.platform_message_id,
            &mut inbound.platform_chat_id,
            &mut inbound.platform_user_id,
        ] {
            apply(text);
        }
        for text in [
            &mut inbound.author_display,
            &mut inbound.thread_ref,
            &mut message.reply_to,
            &mut message.model,
        ]
        .into_iter()
        .flatten()
        {
            apply(text);
        }
        for reaction in &mut message.reactions {
            apply(&mut reaction.label);
        }
        for attachment in &mut message.attachments {
            apply(&mut attachment.name);
            for text in [
                &mut attachment.media_type,
                &mut attachment.url,
                &mut attachment.extracted_text,
            ]
            .into_iter()
            .flatten()
            {
                apply(text);
            }
        }
    }
    transcript
}

/// `conversation` with its text fields (title, participants, URL, partition,
/// platform and the platform's conversation id) passed through `content`.
pub fn filter_conversation(
    conversation: &mut Conversation,
    content: &dyn ContentFilter,
    masked: &mut usize,
) {
    filter_conversation_with(conversation, &mut |text: &mut String| {
        let (filtered, count) = content.apply(text);
        *text = filtered;
        *masked += count;
    });
}

fn filter_conversation_with(conversation: &mut Conversation, apply: &mut dyn FnMut(&mut String)) {
    // The id is left as it is: it is the handle `show` and `thread` take and
    // the audit records. The store mints it from fields filtered here
    // (`<platform>:<account>:<id>` for a chat), so a secret-shaped account
    // name would show in it: a residual of the store's id scheme.
    apply(&mut conversation.title);
    apply(&mut conversation.platform);
    for participant in &mut conversation.participants {
        apply(participant);
    }
    for text in [
        &mut conversation.partition,
        &mut conversation.platform_conversation_id,
        &mut conversation.url,
    ]
    .into_iter()
    .flatten()
    {
        apply(text);
    }
}

// ===========================================================================
// FTS5 over the candidates, in memory
// ===========================================================================

/// Rank `transcripts` against `query` with FTS5 over an in-memory index:
/// `(index into transcripts, score)`, best first.
async fn rank_with_fts5(
    query: &HistoryQuery,
    transcripts: &[ConversationTranscript],
    now: DateTime<Utc>,
) -> HistoryResult<Vec<(usize, f64)>> {
    use sqlx::{ConnectOptions as _, Connection as _};
    let index_error = |error: sqlx::Error| HistoryError::Index(error.to_string());
    // A private in-memory database: its pages never reach a file, and it is
    // gone when the connection closes at the end of this function.
    let mut conn = sqlx::sqlite::SqliteConnectOptions::from_str("sqlite::memory:")
        .map_err(index_error)?
        .connect()
        .await
        .map_err(index_error)?;
    for statement in [
        "PRAGMA temp_store = MEMORY",
        "CREATE VIRTUAL TABLE words USING fts5(title, body, tokenize = 'unicode61 remove_diacritics 2')",
        "CREATE VIRTUAL TABLE subs USING fts5(title, body, tokenize = 'trigram')",
    ] {
        sqlx::query(statement).execute(&mut conn).await.map_err(index_error)?;
    }
    for (index, transcript) in transcripts.iter().enumerate() {
        let body = transcript.messages.iter().map(searchable_text).collect::<Vec<_>>().join("\n\n");
        let rowid = i64::try_from(index).unwrap_or(i64::MAX);
        for table in ["words", "subs"] {
            sqlx::query(&format!(
                "INSERT INTO {table} (rowid, title, body) VALUES (?, ?, ?)"
            ))
            .bind(rowid)
            .bind(&transcript.conversation.title)
            .bind(&body)
            .execute(&mut conn)
            .await
            .map_err(index_error)?;
        }
    }
    let mut relevance: BTreeMap<usize, f64> = BTreeMap::new();
    let rank_sql = |table: &str| {
        format!(
            "SELECT rowid, bm25({table}, {TITLE_WEIGHT}, 1.0) AS rank FROM {table} \
             WHERE {table} MATCH ?"
        )
    };
    let matches = |error: sqlx::Error| {
        // The compiled expression is literals and AND only; an error here is
        // a defect, reported as an invalid query rather than served.
        HistoryError::InvalidQuery(format!("the search index refused the query: {error}"))
    };
    for row in sqlx::query(&rank_sql("words"))
        .bind(query.fts_word_expression())
        .fetch_all(&mut conn)
        .await
        .map_err(matches)?
    {
        let rowid: i64 = row.try_get("rowid").map_err(index_error)?;
        let rank: f64 = row.try_get("rank").map_err(index_error)?;
        relevance.insert(usize::try_from(rowid).unwrap_or(usize::MAX), -rank);
    }
    if let Some(expression) = query.fts_substring_expression() {
        for row in sqlx::query(&rank_sql("subs"))
            .bind(expression)
            .fetch_all(&mut conn)
            .await
            .map_err(matches)?
        {
            let rowid: i64 = row.try_get("rowid").map_err(index_error)?;
            let rank: f64 = row.try_get("rank").map_err(index_error)?;
            relevance
                .entry(usize::try_from(rowid).unwrap_or(usize::MAX))
                .or_insert(-rank * SUBSTRING_WEIGHT);
        }
    }
    let _ = conn.close().await;
    let mut ranked: Vec<(usize, f64)> = relevance
        .into_iter()
        .filter(|(index, _)| *index < transcripts.len())
        .map(|(index, relevance)| {
            let last = transcripts[index]
                .conversation
                .last_activity
                .as_deref()
                .and_then(parse_chat_timestamp);
            (index, relevance.max(0.0) * recency_factor(last, now))
        })
        .collect();
    ranked.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                let last = |i: usize| transcripts[i].conversation.last_activity.clone();
                last(b.0).cmp(&last(a.0))
            })
            .then_with(|| transcripts[a.0].conversation.id.cmp(&transcripts[b.0].conversation.id))
    });
    Ok(ranked)
}

/// A boost for recent conversations: 1.5 for one active now, falling to 1.0
/// over a few months.
fn recency_factor(last: Option<DateTime<Utc>>, now: DateTime<Utc>) -> f64 {
    let Some(last) = last else {
        return 1.0;
    };
    let days = (now - last).num_seconds().max(0) as f64 / 86_400.0;
    1.0 + 0.5 / (1.0 + days / 30.0)
}

/// The message a hit's snippet comes from and the snippet: the message
/// holding the most of the query's texts, cut around the first one.
fn snippet_of(transcript: &ConversationTranscript, needles: &[String]) -> (Option<String>, String) {
    let lowered = |text: &str| -> Vec<char> {
        text.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect()
    };
    let needles: Vec<Vec<char>> = needles.iter().map(|needle| lowered(needle)).collect();
    let mut best: Option<(usize, usize, usize)> = None; // (matched needles, message, position)
    for (index, message) in transcript.messages.iter().enumerate() {
        let searchable = searchable_text(message);
        let text = lowered(&searchable);
        let mut matched = 0usize;
        let mut first: Option<usize> = None;
        for needle in &needles {
            if let Some(position) = find_chars(&text, needle) {
                matched += 1;
                first = Some(first.map_or(position, |f| f.min(position)));
            }
        }
        if let Some(position) = first {
            if best.is_none_or(|(count, _, _)| matched > count) {
                best = Some((matched, index, position));
            }
        }
    }
    match best {
        Some((_, index, position)) => {
            let message = &transcript.messages[index];
            (
                Some(message.id().to_string()),
                window(&searchable_text(message), position),
            )
        }
        None => (
            None,
            transcript
                .messages
                .first()
                .map(|message| window(&message.message.body, 0))
                .unwrap_or_default(),
        ),
    }
}

/// What a search matches in a message: its body, then the text extracted
/// from its attachments (SDS9), each attachment introduced by its name.
fn searchable_text(message: &HistoryMessage) -> String {
    let mut text = message.message.body.clone();
    for attachment in &message.attachments {
        if let Some(extracted) = attachment.extracted_text.as_deref().filter(|t| !t.is_empty()) {
            text.push_str("\n\n");
            text.push_str(&attachment.name);
            text.push_str(": ");
            text.push_str(extracted);
        }
    }
    text
}

fn find_chars(haystack: &[char], needle: &[char]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|window| window == needle)
}

/// About [`SNIPPET_CONTEXT_CHARS`] characters on each side of `position`,
/// on one line, with ellipses where text was cut.
fn window(text: &str, position: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let start = position.saturating_sub(SNIPPET_CONTEXT_CHARS);
    let end = (position + SNIPPET_CONTEXT_CHARS * 2).min(chars.len());
    let mut snippet: String = chars[start..end]
        .iter()
        .map(|c| if c.is_whitespace() { ' ' } else { *c })
        .collect();
    snippet = snippet.split_whitespace().collect::<Vec<_>>().join(" ");
    if start > 0 {
        snippet.insert(0, '…');
    }
    if end < chars.len() {
        snippet.push('…');
    }
    snippet
}

#[cfg(test)]
mod tests;
