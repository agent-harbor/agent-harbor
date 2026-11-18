// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The chat-session seam (Sensitive Data Sources SDS3, cutover step 2;
//! `specs/Encrypted-Chat-History-Database.md` § "Page-level encryption of the
//! history database (SDS2, SDS3)", "The chat-session records").
//!
//! [`ChatSessionStore`] is the interface the readers and writers of the
//! legacy `chat_sessions` table use instead of [`EncryptedChatHistoryStore`]
//! itself: what a chat or coding session keeps beside its transcript (the
//! origin and surface, the profile, the account key and label, the source
//! capture and the summary) has no place in the conversation model of
//! [`super::HistoryStore`], so these readers need their own interface.
//!
//! Two stores implement it with the same observable behaviour:
//!
//! - [`EncryptedChatHistoryStore`], the row-encrypted `chat_sessions` of
//!   `daemon.sqlite` (SDS1/SDS8), which serves every caller today;
//! - [`super::Fts5HistoryStore`], the SDS3 page-encrypted `history.sqlite`
//!   (`fts_sessions`), which keeps the same columns in its own
//!   `chat_sessions` table and the sync state (accounts, aliases, sync rows;
//!   FSA12's tenant-scoped tables) where it is, in `daemon.sqlite`.
//!
//! `tests/sds3_chat_session_seam.rs` drives both through the same cases and
//! compares every read. The migration (`super::migration`) carries each
//! session's record into `history.sqlite` with [`ChatSessionRecord`].

use chrono::{DateTime, Utc};
use sqlx::Row as _;

use crate::chat_history::{
    AccountSyncSummary, AccountThrottleRow, BackfillCursor, BackfillOutcomeRecord,
    BackfillProfileStatus, BackfillSweepState, BundleEntry, BundleError, BundleExportFilter,
    ChatAccountRow, ChatConversationPayload, ChatHistoryError, ChatHistoryFacets,
    ChatHistoryFilter, ChatHistoryResult, ChatModelFacetCache, ChatOriginFilter, ChatSearchHit,
    ChatSearchQuery, ChatSessionCount, ChatSessionSummary, ChatSourceCapture, ChatStorageTotals,
    ChatStructuredSearchHit, CodingSessionIndexInput, CompleteListing, ConflictingConversation,
    DecryptedChatSession, EncryptedChatHistoryStore, EnvelopePage, GoneOutcome, HistoryScope,
    ImportTarget, OpenMaintenanceReport, PageComparison, SessionColumns, SessionKindFilter,
    SyncAccountState, SyncQueueItem, SyncQueueOptions, SyncReadFailure, SyncReadStored,
    SyncReadWrite, SyncStatusBlock, UpsertChatSessionRequest, coding_session_request,
};

/// The stored chat and coding sessions, behind one interface (see the
/// module documentation). Every method behaves as the
/// [`EncryptedChatHistoryStore`] method of the same name.
#[async_trait::async_trait]
pub trait ChatSessionStore: Send + Sync {
    /// The tenant and member the store's sync-state statements name (FSA12).
    fn scope(&self) -> &HistoryScope;

    /// Insert or update a session ([`EncryptedChatHistoryStore::upsert_session`]):
    /// the row it matches, the `AgentAsk` origin a backfill keeps, the
    /// account row and the sync row of a keyed session. Returns the id the
    /// session is stored under.
    async fn upsert_session(&self, req: &UpsertChatSessionRequest) -> ChatHistoryResult<String>;

    /// Index a coding session ([`EncryptedChatHistoryStore::index_coding_session`]).
    async fn index_coding_session(
        &self,
        input: &CodingSessionIndexInput,
    ) -> ChatHistoryResult<String> {
        self.upsert_session(&coding_session_request(input)).await
    }

    /// One session by id; a merged-away id resolves to the session it was
    /// merged into.
    async fn get_session(
        &self,
        session_id: &str,
    ) -> ChatHistoryResult<Option<DecryptedChatSession>>;

    /// The sessions passing the filters, newest first, at most `limit`
    /// ([`EncryptedChatHistoryStore::list_sessions_filtered`]).
    async fn list_sessions_filtered(
        &self,
        kind_filter: SessionKindFilter,
        origin_filter: ChatOriginFilter,
        provider: Option<&str>,
        profile_name: Option<&str>,
        limit: usize,
    ) -> ChatHistoryResult<Vec<DecryptedChatSession>>;

    /// [`Self::list_sessions_filtered`] without a profile filter.
    async fn list_sessions(
        &self,
        kind_filter: SessionKindFilter,
        origin_filter: ChatOriginFilter,
        provider: Option<&str>,
        limit: usize,
    ) -> ChatHistoryResult<Vec<DecryptedChatSession>> {
        self.list_sessions_filtered(kind_filter, origin_filter, provider, None, limit)
            .await
    }

    /// The ranked hits of a chat-history search
    /// ([`EncryptedChatHistoryStore::search_unified`]).
    async fn search_unified(
        &self,
        query: &ChatSearchQuery,
        kind_filter: SessionKindFilter,
    ) -> ChatHistoryResult<Vec<ChatSearchHit>>;

    /// [`Self::search_unified`] over every kind of session.
    async fn search(&self, query: &ChatSearchQuery) -> ChatHistoryResult<Vec<ChatSearchHit>> {
        self.search_unified(query, SessionKindFilter::All).await
    }

    /// Whether a session has a stored source capture.
    async fn has_session_source(&self, session_id: &str) -> ChatHistoryResult<bool>;

    /// A session's source capture, if any.
    async fn get_session_source(
        &self,
        session_id: &str,
    ) -> ChatHistoryResult<Option<ChatSourceCapture>>;

    /// Stored sizes per provider ([`EncryptedChatHistoryStore::storage_totals`]).
    async fn storage_totals(&self) -> ChatHistoryResult<Vec<ChatStorageTotals>>;

    // --- The structured listing, search and facets (the WebUI sidebar) ---

    /// [`EncryptedChatHistoryStore::list_sessions_structured`].
    async fn list_sessions_structured(
        &self,
        filter: &ChatHistoryFilter,
        limit: usize,
    ) -> ChatHistoryResult<Vec<DecryptedChatSession>>;

    /// [`EncryptedChatHistoryStore::search_sessions_structured`].
    async fn search_sessions_structured(
        &self,
        text: &str,
        filter: &ChatHistoryFilter,
        limit: usize,
    ) -> ChatHistoryResult<Vec<ChatStructuredSearchHit>>;

    /// [`EncryptedChatHistoryStore::facets`].
    async fn facets(&self, cache: &ChatModelFacetCache) -> ChatHistoryResult<ChatHistoryFacets>;

    // --- What `ah chat-history status` reads of the records ---

    /// [`EncryptedChatHistoryStore::chat_session_counts`].
    async fn chat_session_counts(&self) -> ChatHistoryResult<Vec<ChatSessionCount>>;

    /// [`EncryptedChatHistoryStore::coding_session_count`].
    async fn coding_session_count(&self) -> ChatHistoryResult<u64>;

    /// [`EncryptedChatHistoryStore::conflicting_account_conversations`].
    async fn conflicting_account_conversations(
        &self,
    ) -> ChatHistoryResult<Vec<ConflictingConversation>>;

    /// [`EncryptedChatHistoryStore::save_fts_snapshot`]: the SDS8 store seals
    /// its warm search snapshot and returns how many sessions it holds; the
    /// SDS3 store, whose index is on disk, writes nothing and returns how
    /// many sessions it holds.
    async fn save_fts_snapshot(&self, snapshot_id: &str) -> ChatHistoryResult<usize>;

    /// What the search index covers, as `ah chat-history status` reports it:
    /// the SDS8 store's saved snapshot `snapshot_id` (`None` when none was
    /// saved), or the SDS3 store's on-disk index, which is always current.
    async fn search_index_summary(
        &self,
        snapshot_id: &str,
    ) -> ChatHistoryResult<Option<SearchIndexSummary>>;

    // --- The backfill's sync state machine ---

    /// What the duplicate merge, the seeding (and, for the SDS3 store, the
    /// repair) did when the store was opened.
    fn open_report(&self) -> &OpenMaintenanceReport;

    /// The sync state alone (accounts, listings, sync rows, throttles,
    /// backfill cursors and outcomes): the operations that touch no session
    /// record. Both stores keep it in `daemon.sqlite` (FSA12's tenant-scoped
    /// tables).
    ///
    /// # Errors
    ///
    /// [`ChatHistoryError::InvalidArgument`] for an SDS3 store opened without
    /// its sync state.
    fn sync_state(&self) -> ChatHistoryResult<ChatSyncState<'_>>;

    /// Commit one listing page, relabelling the account's sessions when the
    /// sighting reports a new label ([`EncryptedChatHistoryStore::apply_envelope_page`]).
    async fn apply_envelope_page(
        &self,
        page: &EnvelopePage<'_>,
    ) -> ChatHistoryResult<PageComparison>;

    /// Write a successful read: the session and its sync row
    /// ([`EncryptedChatHistoryStore::store_sync_read`]).
    async fn store_sync_read(
        &self,
        req: &UpsertChatSessionRequest,
        read: &SyncReadWrite,
    ) -> ChatHistoryResult<SyncReadStored>;

    // --- Bundles ---

    /// [`EncryptedChatHistoryStore::bundle_session_ids`].
    async fn bundle_session_ids(
        &self,
        filter: &BundleExportFilter,
    ) -> Result<Vec<String>, BundleError>;

    /// The stored session an import of `entry` would replace.
    async fn import_target(&self, entry: &BundleEntry) -> ChatHistoryResult<ImportTarget>;

    /// The store's `content_hash` of a payload's JSON, the value
    /// [`ImportTarget::Stored`] carries for the stored payload.
    fn content_hash_of(&self, payload_json: &[u8]) -> Vec<u8>;

    /// An upsert for a bundle import that replaces the stored body: the
    /// sync row compares again at the next listing.
    async fn upsert_imported_session(
        &self,
        req: &UpsertChatSessionRequest,
    ) -> ChatHistoryResult<String>;
}

/// What a chat-history search index covers
/// ([`ChatSessionStore::search_index_summary`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchIndexSummary {
    /// Sessions the index holds.
    pub documents: usize,
    /// The latest `updated_at` among them (text order), empty when none.
    pub covered_up_to: String,
}

/// The sync state of a chat-session store
/// ([`ChatSessionStore::sync_state`]): the operations of
/// [`EncryptedChatHistoryStore`] that read and write only the sync-state
/// tables of `daemon.sqlite`, never a session record, so they are the same
/// whichever store keeps the records.
#[derive(Clone, Copy)]
pub struct ChatSyncState<'a>(&'a EncryptedChatHistoryStore);

macro_rules! sync_state_delegate {
    ($(
        $(#[$doc:meta])*
        fn $name:ident(&self $(, $arg:ident : $ty:ty)* $(,)?) -> $ret:ty;
    )*) => {
        impl ChatSyncState<'_> {
            $(
                $(#[$doc])*
                pub async fn $name(&self $(, $arg: $ty)*) -> $ret {
                    self.0.$name($($arg),*).await
                }
            )*
        }
    };
}

sync_state_delegate! {
    /// [`EncryptedChatHistoryStore::get_sync_account_state`].
    fn get_sync_account_state(&self, provider: &str, account_key: &str, account_context: &str)
        -> ChatHistoryResult<Option<SyncAccountState>>;
    /// [`EncryptedChatHistoryStore::list_sync_account_states`].
    fn list_sync_account_states(&self) -> ChatHistoryResult<Vec<SyncAccountState>>;
    /// [`EncryptedChatHistoryStore::record_sync_listing_started`].
    fn record_sync_listing_started(&self, provider: &str, account_key: &str,
        account_context: &str, started_at: DateTime<Utc>) -> ChatHistoryResult<()>;
    /// [`EncryptedChatHistoryStore::record_sync_listing_untrusted`].
    fn record_sync_listing_untrusted(&self, provider: &str, account_key: &str,
        account_context: &str) -> ChatHistoryResult<()>;
    /// [`EncryptedChatHistoryStore::record_sync_watermark`].
    fn record_sync_watermark(&self, provider: &str, account_key: &str, account_context: &str,
        archived: bool, watermark: &str) -> ChatHistoryResult<()>;
    /// [`EncryptedChatHistoryStore::record_complete_listing`].
    fn record_complete_listing(&self, listing: &CompleteListing<'_>)
        -> ChatHistoryResult<GoneOutcome>;
    /// [`EncryptedChatHistoryStore::sync_fetch_queue`].
    fn sync_fetch_queue(&self, provider: &str, account_key: &str, profile_name: &str,
        options: &SyncQueueOptions) -> ChatHistoryResult<Vec<SyncQueueItem>>;
    /// [`EncryptedChatHistoryStore::record_sync_empty`].
    fn record_sync_empty(&self, provider: &str, account_key: &str, conversation_id: &str,
        pre_read_remote_updated_at: Option<&str>, read_at: DateTime<Utc>)
        -> ChatHistoryResult<()>;
    /// [`EncryptedChatHistoryStore::record_sync_failure`].
    fn record_sync_failure(&self, provider: &str, account_key: &str, conversation_id: &str,
        failure: &SyncReadFailure, now: DateTime<Utc>) -> ChatHistoryResult<()>;
    /// [`EncryptedChatHistoryStore::get_account_throttle`].
    fn get_account_throttle(&self, provider: &str, account_key: &str)
        -> ChatHistoryResult<BackfillSweepState>;
    /// [`EncryptedChatHistoryStore::record_account_throttle`].
    fn record_account_throttle(&self, provider: &str, account_key: &str,
        state: &BackfillSweepState, now: DateTime<Utc>) -> ChatHistoryResult<()>;
    /// [`EncryptedChatHistoryStore::sync_status`].
    fn sync_status(&self) -> ChatHistoryResult<Vec<SyncStatusBlock>>;
    /// [`EncryptedChatHistoryStore::sync_envelope_title`].
    fn sync_envelope_title(&self, provider: &str, account_key: &str, conversation_id: &str)
        -> ChatHistoryResult<Option<String>>;
    /// [`EncryptedChatHistoryStore::get_chat_account`].
    fn get_chat_account(&self, provider: &str, account_key: &str)
        -> ChatHistoryResult<Option<ChatAccountRow>>;
    /// [`EncryptedChatHistoryStore::list_chat_accounts`].
    fn list_chat_accounts(&self) -> ChatHistoryResult<Vec<ChatAccountRow>>;
    /// [`EncryptedChatHistoryStore::account_sync_summaries`].
    fn account_sync_summaries(&self) -> ChatHistoryResult<Vec<AccountSyncSummary>>;
    /// [`EncryptedChatHistoryStore::list_account_throttles`].
    fn list_account_throttles(&self) -> ChatHistoryResult<Vec<AccountThrottleRow>>;
    /// [`EncryptedChatHistoryStore::record_backfill_sweep_report`].
    fn record_backfill_sweep_report(&self, provider: &str, profile_name: &str,
        record: &BackfillOutcomeRecord) -> ChatHistoryResult<()>;
    /// [`EncryptedChatHistoryStore::backfill_last_account_key`].
    fn backfill_last_account_key(&self, provider: &str, profile_name: &str)
        -> ChatHistoryResult<Option<String>>;
    /// [`EncryptedChatHistoryStore::list_backfill_profile_statuses`].
    fn list_backfill_profile_statuses(&self) -> ChatHistoryResult<Vec<BackfillProfileStatus>>;
    /// [`EncryptedChatHistoryStore::get_backfill_sweep_state`].
    fn get_backfill_sweep_state(&self, provider: &str, profile_name: &str)
        -> ChatHistoryResult<BackfillSweepState>;
    /// [`EncryptedChatHistoryStore::record_backfill_sweep_outcome`].
    fn record_backfill_sweep_outcome(&self, provider: &str, profile_name: &str,
        state: &BackfillSweepState) -> ChatHistoryResult<()>;
    /// [`EncryptedChatHistoryStore::get_backfill_cursor`].
    fn get_backfill_cursor(&self, provider: &str, profile_name: &str)
        -> ChatHistoryResult<Option<BackfillCursor>>;
    /// [`EncryptedChatHistoryStore::list_backfill_cursors`].
    fn list_backfill_cursors(&self) -> ChatHistoryResult<Vec<BackfillCursor>>;
}

impl<'a> ChatSyncState<'a> {
    /// The sync state of `store`.
    pub(crate) fn of(store: &'a EncryptedChatHistoryStore) -> Self {
        Self(store)
    }

    /// The tenant and member the sync state's statements name (FSA12).
    pub fn scope(&self) -> &HistoryScope {
        self.0.scope()
    }
}

#[async_trait::async_trait]
impl ChatSessionStore for EncryptedChatHistoryStore {
    fn scope(&self) -> &HistoryScope {
        EncryptedChatHistoryStore::scope(self)
    }

    async fn upsert_session(&self, req: &UpsertChatSessionRequest) -> ChatHistoryResult<String> {
        EncryptedChatHistoryStore::upsert_session(self, req).await
    }

    async fn index_coding_session(
        &self,
        input: &CodingSessionIndexInput,
    ) -> ChatHistoryResult<String> {
        EncryptedChatHistoryStore::index_coding_session(self, input).await
    }

    async fn get_session(
        &self,
        session_id: &str,
    ) -> ChatHistoryResult<Option<DecryptedChatSession>> {
        EncryptedChatHistoryStore::get_session(self, session_id).await
    }

    async fn list_sessions_filtered(
        &self,
        kind_filter: SessionKindFilter,
        origin_filter: ChatOriginFilter,
        provider: Option<&str>,
        profile_name: Option<&str>,
        limit: usize,
    ) -> ChatHistoryResult<Vec<DecryptedChatSession>> {
        EncryptedChatHistoryStore::list_sessions_filtered(
            self,
            kind_filter,
            origin_filter,
            provider,
            profile_name,
            limit,
        )
        .await
    }

    async fn search_unified(
        &self,
        query: &ChatSearchQuery,
        kind_filter: SessionKindFilter,
    ) -> ChatHistoryResult<Vec<ChatSearchHit>> {
        EncryptedChatHistoryStore::search_unified(self, query, kind_filter).await
    }

    async fn has_session_source(&self, session_id: &str) -> ChatHistoryResult<bool> {
        EncryptedChatHistoryStore::has_session_source(self, session_id).await
    }

    async fn get_session_source(
        &self,
        session_id: &str,
    ) -> ChatHistoryResult<Option<ChatSourceCapture>> {
        EncryptedChatHistoryStore::get_session_source(self, session_id).await
    }

    async fn storage_totals(&self) -> ChatHistoryResult<Vec<ChatStorageTotals>> {
        EncryptedChatHistoryStore::storage_totals(self).await
    }

    async fn list_sessions_structured(
        &self,
        filter: &ChatHistoryFilter,
        limit: usize,
    ) -> ChatHistoryResult<Vec<DecryptedChatSession>> {
        EncryptedChatHistoryStore::list_sessions_structured(self, filter, limit).await
    }

    async fn search_sessions_structured(
        &self,
        text: &str,
        filter: &ChatHistoryFilter,
        limit: usize,
    ) -> ChatHistoryResult<Vec<ChatStructuredSearchHit>> {
        EncryptedChatHistoryStore::search_sessions_structured(self, text, filter, limit).await
    }

    async fn facets(&self, cache: &ChatModelFacetCache) -> ChatHistoryResult<ChatHistoryFacets> {
        EncryptedChatHistoryStore::facets(self, cache).await
    }

    async fn chat_session_counts(&self) -> ChatHistoryResult<Vec<ChatSessionCount>> {
        EncryptedChatHistoryStore::chat_session_counts(self).await
    }

    async fn coding_session_count(&self) -> ChatHistoryResult<u64> {
        EncryptedChatHistoryStore::coding_session_count(self).await
    }

    async fn conflicting_account_conversations(
        &self,
    ) -> ChatHistoryResult<Vec<ConflictingConversation>> {
        EncryptedChatHistoryStore::conflicting_account_conversations(self).await
    }

    async fn save_fts_snapshot(&self, snapshot_id: &str) -> ChatHistoryResult<usize> {
        EncryptedChatHistoryStore::save_fts_snapshot(self, snapshot_id).await
    }

    async fn search_index_summary(
        &self,
        snapshot_id: &str,
    ) -> ChatHistoryResult<Option<SearchIndexSummary>> {
        Ok(
            self.load_fts_snapshot(snapshot_id).await?.map(|snapshot| SearchIndexSummary {
                documents: snapshot.documents.len(),
                covered_up_to: snapshot.covered_up_to_updated_at,
            }),
        )
    }

    fn open_report(&self) -> &OpenMaintenanceReport {
        EncryptedChatHistoryStore::open_report(self)
    }

    fn sync_state(&self) -> ChatHistoryResult<ChatSyncState<'_>> {
        Ok(ChatSyncState::of(self))
    }

    async fn apply_envelope_page(
        &self,
        page: &EnvelopePage<'_>,
    ) -> ChatHistoryResult<PageComparison> {
        EncryptedChatHistoryStore::apply_envelope_page(self, page).await
    }

    async fn store_sync_read(
        &self,
        req: &UpsertChatSessionRequest,
        read: &SyncReadWrite,
    ) -> ChatHistoryResult<SyncReadStored> {
        EncryptedChatHistoryStore::store_sync_read(self, req, read).await
    }

    async fn bundle_session_ids(
        &self,
        filter: &BundleExportFilter,
    ) -> Result<Vec<String>, BundleError> {
        EncryptedChatHistoryStore::bundle_session_ids(self, filter).await
    }

    async fn import_target(&self, entry: &BundleEntry) -> ChatHistoryResult<ImportTarget> {
        self.import_target_of(entry).await
    }

    fn content_hash_of(&self, payload_json: &[u8]) -> Vec<u8> {
        self.content_hash_of_payload(payload_json)
    }

    async fn upsert_imported_session(
        &self,
        req: &UpsertChatSessionRequest,
    ) -> ChatHistoryResult<String> {
        EncryptedChatHistoryStore::upsert_imported_session(self, req).await
    }
}

/// The error of an operation an SDS3 store cannot run without its sync state.
pub(crate) fn no_sync_state() -> ChatHistoryError {
    ChatHistoryError::InvalidArgument(
        "history.sqlite has no sync state attached (Fts5HistoryStore::with_sync_state)".to_string(),
    )
}

/// Everything one stored session keeps, as the migration carries it from
/// `daemon.sqlite` into `history.sqlite`: the plaintext columns, the sizes
/// as recorded, the summary, the payload as it was written (without the
/// column values a read adds to its metadata), and the source capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ChatSessionRecord {
    pub(crate) columns: SessionColumns,
    pub(crate) last_synced_at: Option<String>,
    /// The recording sequence a recorded session's index entry covers
    /// (FSA5), carried for the session index.
    pub(crate) index_source_seq: Option<i64>,
    pub(crate) summary: ChatSessionSummary,
    pub(crate) payload: ChatConversationPayload,
    pub(crate) source: Option<ChatSourceCapture>,
    pub(crate) source_uncompressed_bytes: Option<i64>,
    pub(crate) source_compressed_bytes: Option<i64>,
}

/// The `chat_sessions` columns [`SessionColumns::from_row`] reads, shared by
/// both stores' statements.
pub(crate) const SESSION_COLUMNS: &str = "session_id, session_kind, provider, profile_name, \
     account_email, task_id, provider_conversation_id, origin_kind, surface, in_agent_shell, \
     incognito, ahr_session_id, ahr_path, turn_count, uncompressed_bytes, compressed_bytes, \
     aead_alg, schema_version, created_at, updated_at, account_key";

impl EncryptedChatHistoryStore {
    /// The id of every stored session, in id order (the migration's list).
    pub(crate) async fn all_session_ids(&self) -> ChatHistoryResult<Vec<String>> {
        let rows = sqlx::query("SELECT session_id FROM chat_sessions ORDER BY session_id")
            .fetch_all(self.pool())
            .await?;
        rows.iter().map(|row| Ok(row.try_get::<String, _>("session_id")?)).collect()
    }

    /// The whole record of the session stored under exactly `session_id`,
    /// decrypted (no alias is resolved).
    pub(crate) async fn session_record(
        &self,
        session_id: &str,
    ) -> ChatHistoryResult<Option<ChatSessionRecord>> {
        let row = sqlx::query(&format!(
            "SELECT {SESSION_COLUMNS}, last_synced_at, index_source_seq, \
                    source_uncompressed_bytes, source_compressed_bytes, \
                    encrypted_summary_blob, encrypted_payload_blob \
             FROM chat_sessions WHERE session_id = ?"
        ))
        .bind(session_id)
        .fetch_optional(self.pool())
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let (columns, summary, payload) = self.decrypt_session_parts(&row)?;
        let source = self.get_session_source(session_id).await?;
        Ok(Some(ChatSessionRecord {
            columns,
            last_synced_at: row.try_get("last_synced_at")?,
            index_source_seq: row.try_get("index_source_seq")?,
            summary,
            payload,
            source,
            source_uncompressed_bytes: row.try_get("source_uncompressed_bytes")?,
            source_compressed_bytes: row.try_get("source_compressed_bytes")?,
        }))
    }
}
