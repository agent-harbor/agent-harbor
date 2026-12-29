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

use crate::chat_history::{self, status, sync};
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

    /// [`EncryptedChatHistoryStore::save_fts_snapshot`]: no store keeps a
    /// search snapshot (SDS30), so it writes nothing and returns how many
    /// sessions the store holds.
    async fn save_fts_snapshot(&self, snapshot_id: &str) -> ChatHistoryResult<usize>;

    /// What search covers, as `ah chat-history status` reports it: every
    /// stored session, and the latest `updated_at` among them. The SDS3
    /// store's on-disk index is always current, and the SDS8 store keeps no
    /// index (SDS30), so both answer from the records; `snapshot_id` names
    /// nothing any more.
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
/// tables, never a session record, so they are the same whichever store
/// keeps the records.
///
/// The tables are `daemon.sqlite`'s for the SDS8 and SDS3 stores, and the
/// PostgreSQL database's for a single-owner hub's content store (HSS6;
/// `specs/Encrypted-Chat-History-Database.md`, "A single-owner hub on
/// PostgreSQL serves them"). Both run the same statements
/// (`crate::chat_history::sync::state_sql`); on PostgreSQL each operation is
/// one transaction signed for the store's tenant and member
/// ([`crate::Database::begin_tenant_member_tx`], FSA12).
#[derive(Clone, Copy)]
pub struct ChatSyncState<'a>(SyncStateOf<'a>);

/// Where a [`ChatSyncState`]'s tables are.
#[derive(Clone, Copy)]
enum SyncStateOf<'a> {
    /// `daemon.sqlite`, through the SDS8 store, whose keys seal the listing
    /// envelopes.
    Sealed(&'a EncryptedChatHistoryStore),
    /// A single-owner hub's PostgreSQL database, where nothing is sealed.
    Signed(SignedSyncState<'a>),
}

/// The sync state of one tenant and member in a PostgreSQL database
/// ([`ChatSyncState::signed`]).
#[derive(Clone, Copy)]
pub(crate) struct SignedSyncState<'a> {
    db: &'a crate::Database,
    scope: &'a HistoryScope,
}

impl<'a> SignedSyncState<'a> {
    /// The sync state of `scope` in the PostgreSQL database `db`.
    pub(crate) fn new(db: &'a crate::Database, scope: &'a HistoryScope) -> Self {
        Self { db, scope }
    }

    /// A transaction signed for the tenant and the member, holding the
    /// member's sync-state lock (`lock_member_sync_state`).
    pub(crate) async fn begin(&self) -> ChatHistoryResult<sqlx::Transaction<'a, sqlx::Any>> {
        let mut tx = self
            .db
            .begin_tenant_member_tx(self.scope.org_id(), self.scope.owner_user_id())
            .await
            .map_err(super::pg_store::tx_error)?;
        lock_member_sync_state(&mut tx, self.scope).await?;
        Ok(tx)
    }
}

/// Take the member's sync-state lock for the rest of the transaction `conn`
/// (PostgreSQL: a transaction-scoped advisory lock keyed by the tenant and
/// the member, <https://www.postgresql.org/docs/current/explicit-locking.html#ADVISORY-LOCKS>).
///
/// SQLite runs every sync-state write under `BEGIN IMMEDIATE`, so a listing
/// page and a read never interleave; PostgreSQL's default isolation would
/// let them (two writers could both find no sync row and both insert one).
/// The lock gives the member's sync-state transactions the same order. It
/// names only the member's own state, so members never wait for each other.
pub(crate) async fn lock_member_sync_state(
    conn: &mut sqlx::AnyConnection,
    scope: &HistoryScope,
) -> ChatHistoryResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!(
            "ah-chat-sync-state\u{1f}{}\u{1f}{}",
            scope.org_id(),
            scope.owner_user_id()
        ))
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Commit `tx` when `result` is `Ok`; roll it back (by dropping it)
/// otherwise.
async fn finish_signed<T>(
    tx: sqlx::Transaction<'_, sqlx::Any>,
    result: ChatHistoryResult<T>,
) -> ChatHistoryResult<T> {
    let value = result?;
    tx.commit().await?;
    Ok(value)
}

/// Each operation of [`ChatSyncState`]: the SDS8 store's method of the same
/// name, or its statements (the `=` function, which that method runs too)
/// in a signed transaction.
macro_rules! sync_state_delegate {
    ($(
        $(#[$doc:meta])*
        fn $name:ident(&self $(, $arg:ident : $ty:ty)* $(,)?) -> $ret:ty = $statements:path;
    )*) => {
        impl ChatSyncState<'_> {
            $(
                $(#[$doc])*
                pub async fn $name(&self $(, $arg: $ty)*) -> $ret {
                    match self.0 {
                        SyncStateOf::Sealed(store) => store.$name($($arg),*).await,
                        SyncStateOf::Signed(state) => {
                            let mut tx = state.begin().await?;
                            let result = $statements(&mut tx, state.scope $(, $arg)*).await;
                            finish_signed(tx, result).await
                        }
                    }
                }
            )*
        }
    };
}

sync_state_delegate! {
    /// [`EncryptedChatHistoryStore::get_sync_account_state`].
    fn get_sync_account_state(&self, provider: &str, account_key: &str, account_context: &str)
        -> ChatHistoryResult<Option<SyncAccountState>> = sync::get_sync_account_state_in;
    /// [`EncryptedChatHistoryStore::list_sync_account_states`].
    fn list_sync_account_states(&self) -> ChatHistoryResult<Vec<SyncAccountState>>
        = sync::list_sync_account_states_in;
    /// [`EncryptedChatHistoryStore::record_sync_listing_started`].
    fn record_sync_listing_started(&self, provider: &str, account_key: &str,
        account_context: &str, started_at: DateTime<Utc>) -> ChatHistoryResult<()>
        = sync::record_sync_listing_started_in;
    /// [`EncryptedChatHistoryStore::record_sync_listing_untrusted`].
    fn record_sync_listing_untrusted(&self, provider: &str, account_key: &str,
        account_context: &str) -> ChatHistoryResult<()> = sync::record_sync_listing_untrusted_in;
    /// [`EncryptedChatHistoryStore::record_sync_watermark`].
    fn record_sync_watermark(&self, provider: &str, account_key: &str, account_context: &str,
        archived: bool, watermark: &str) -> ChatHistoryResult<()> = sync::record_sync_watermark_in;
    /// [`EncryptedChatHistoryStore::record_complete_listing`].
    fn record_complete_listing(&self, listing: &CompleteListing<'_>)
        -> ChatHistoryResult<GoneOutcome> = sync::complete_listing_in;
    /// [`EncryptedChatHistoryStore::sync_fetch_queue`].
    fn sync_fetch_queue(&self, provider: &str, account_key: &str, profile_name: &str,
        options: &SyncQueueOptions) -> ChatHistoryResult<Vec<SyncQueueItem>>
        = sync::sync_fetch_queue_in;
    /// [`EncryptedChatHistoryStore::record_sync_empty`].
    fn record_sync_empty(&self, provider: &str, account_key: &str, conversation_id: &str,
        pre_read_remote_updated_at: Option<&str>, read_at: DateTime<Utc>)
        -> ChatHistoryResult<()> = sync::record_sync_empty_in;
    /// [`EncryptedChatHistoryStore::record_sync_failure`].
    fn record_sync_failure(&self, provider: &str, account_key: &str, conversation_id: &str,
        failure: &SyncReadFailure, now: DateTime<Utc>) -> ChatHistoryResult<()>
        = sync::record_failure_in;
    /// [`EncryptedChatHistoryStore::get_account_throttle`].
    fn get_account_throttle(&self, provider: &str, account_key: &str)
        -> ChatHistoryResult<BackfillSweepState> = sync::get_account_throttle_in;
    /// [`EncryptedChatHistoryStore::record_account_throttle`].
    fn record_account_throttle(&self, provider: &str, account_key: &str,
        state: &BackfillSweepState, now: DateTime<Utc>) -> ChatHistoryResult<()>
        = sync::record_account_throttle_in;
    /// [`EncryptedChatHistoryStore::sync_status`].
    fn sync_status(&self) -> ChatHistoryResult<Vec<SyncStatusBlock>> = sync::sync_status_in;
    /// [`EncryptedChatHistoryStore::get_chat_account`].
    fn get_chat_account(&self, provider: &str, account_key: &str)
        -> ChatHistoryResult<Option<ChatAccountRow>> = status::get_chat_account_in;
    /// [`EncryptedChatHistoryStore::list_chat_accounts`].
    fn list_chat_accounts(&self) -> ChatHistoryResult<Vec<ChatAccountRow>>
        = status::list_chat_accounts_in;
    /// [`EncryptedChatHistoryStore::account_sync_summaries`].
    fn account_sync_summaries(&self) -> ChatHistoryResult<Vec<AccountSyncSummary>>
        = status::account_sync_summaries_in;
    /// [`EncryptedChatHistoryStore::list_account_throttles`].
    fn list_account_throttles(&self) -> ChatHistoryResult<Vec<AccountThrottleRow>>
        = status::list_account_throttles_in;
    /// [`EncryptedChatHistoryStore::record_backfill_sweep_report`].
    fn record_backfill_sweep_report(&self, provider: &str, profile_name: &str,
        record: &BackfillOutcomeRecord) -> ChatHistoryResult<()>
        = status::record_backfill_sweep_report_in;
    /// [`EncryptedChatHistoryStore::backfill_last_account_key`].
    fn backfill_last_account_key(&self, provider: &str, profile_name: &str)
        -> ChatHistoryResult<Option<String>> = status::backfill_last_account_key_in;
    /// [`EncryptedChatHistoryStore::list_backfill_profile_statuses`].
    fn list_backfill_profile_statuses(&self) -> ChatHistoryResult<Vec<BackfillProfileStatus>>
        = status::list_backfill_profile_statuses_in;
    /// [`EncryptedChatHistoryStore::get_backfill_sweep_state`].
    fn get_backfill_sweep_state(&self, provider: &str, profile_name: &str)
        -> ChatHistoryResult<BackfillSweepState> = chat_history::get_backfill_sweep_state_in;
    /// [`EncryptedChatHistoryStore::record_backfill_sweep_outcome`].
    fn record_backfill_sweep_outcome(&self, provider: &str, profile_name: &str,
        state: &BackfillSweepState) -> ChatHistoryResult<()>
        = chat_history::record_backfill_sweep_outcome_in;
    /// [`EncryptedChatHistoryStore::get_backfill_cursor`].
    fn get_backfill_cursor(&self, provider: &str, profile_name: &str)
        -> ChatHistoryResult<Option<BackfillCursor>> = chat_history::get_backfill_cursor_in;
    /// [`EncryptedChatHistoryStore::list_backfill_cursors`].
    fn list_backfill_cursors(&self) -> ChatHistoryResult<Vec<BackfillCursor>>
        = chat_history::list_backfill_cursors_in;
}

impl<'a> ChatSyncState<'a> {
    /// The sync state of `store`.
    pub(crate) fn of(store: &'a EncryptedChatHistoryStore) -> Self {
        Self(SyncStateOf::Sealed(store))
    }

    /// The sync state of `scope` in the PostgreSQL database `db` (a
    /// single-owner hub's content store; HSS6).
    pub(crate) fn signed(db: &'a crate::Database, scope: &'a HistoryScope) -> Self {
        Self(SyncStateOf::Signed(SignedSyncState::new(db, scope)))
    }

    /// The hub acknowledgements of `ah chat-history sync` (HSS6;
    /// `crate::chat_history::hub_acks`), kept beside the sync state in a
    /// device's `daemon.sqlite`.
    ///
    /// # Errors
    ///
    /// [`ChatHistoryError::InvalidArgument`] for the sync state of a
    /// PostgreSQL database: a hub sends no chats to another hub, so it keeps
    /// no acknowledgements.
    pub fn hub_acks(&self) -> ChatHistoryResult<chat_history::HubAcks<'a>> {
        match self.0 {
            SyncStateOf::Sealed(store) => {
                Ok(chat_history::HubAcks::new(store.pool(), store.scope()))
            }
            SyncStateOf::Signed(_) => Err(ChatHistoryError::InvalidArgument(
                "the hub acknowledgements of `ah chat-history sync` are kept in a device's \
                 daemon.sqlite; a PostgreSQL history keeps none"
                    .to_string(),
            )),
        }
    }

    /// The tenant and member the sync state's statements name (FSA12).
    pub fn scope(&self) -> &HistoryScope {
        match self.0 {
            SyncStateOf::Sealed(store) => store.scope(),
            SyncStateOf::Signed(state) => state.scope,
        }
    }

    /// [`EncryptedChatHistoryStore::sync_envelope_title`]: over PostgreSQL
    /// the envelope is an unsealed `AHZ1` frame
    /// (`crate::chat_history::sync::frame_envelope`).
    pub async fn sync_envelope_title(
        &self,
        provider: &str,
        account_key: &str,
        conversation_id: &str,
    ) -> ChatHistoryResult<Option<String>> {
        match self.0 {
            SyncStateOf::Sealed(store) => {
                store.sync_envelope_title(provider, account_key, conversation_id).await
            }
            SyncStateOf::Signed(state) => {
                let mut tx = state.begin().await?;
                let result = sync::envelope_blob_in(
                    &mut tx,
                    state.scope,
                    provider,
                    account_key,
                    conversation_id,
                )
                .await;
                let blob = finish_signed(tx, result).await?;
                blob.as_deref()
                    .map(sync::framed_envelope_title)
                    .transpose()
                    .map(Option::flatten)
            }
        }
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
        _snapshot_id: &str,
    ) -> ChatHistoryResult<Option<SearchIndexSummary>> {
        let row = sqlx::query(
            "SELECT COUNT(*) AS n, COALESCE(MAX(updated_at), '') AS latest FROM chat_sessions",
        )
        .fetch_one(self.pool())
        .await?;
        Ok(Some(SearchIndexSummary {
            documents: usize::try_from(row.try_get::<i64, _>("n")?).unwrap_or(0),
            covered_up_to: row.try_get("latest")?,
        }))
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
    /// The record's tenant: tenant zero for a chat session, the server's
    /// tenant for a coding-session index entry (FSA5).
    pub(crate) org_id: String,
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
            "SELECT {SESSION_COLUMNS}, last_synced_at, index_source_seq, org_id, \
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
            org_id: row.try_get("org_id")?,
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

/// The coding-session index of a server (`specs/Fleet-Session-Archive.md`
/// §4 "Index"), behind one interface: the SDS8 store keeps its entries as
/// `chat_sessions` rows of the database the caller's connection is on
/// (`daemon.sqlite`, or PostgreSQL, whose content store is still SDS3's open
/// item), the SDS3 store keeps them in `history.sqlite`
/// (`fts_session_index`). Every method behaves as the
/// [`EncryptedChatHistoryStore`] method of the same name; `conn` is the
/// caller's signed tenant transaction and `db` the database it opens them on.
#[async_trait::async_trait]
pub trait SessionIndexStore: Send + Sync {
    /// [`EncryptedChatHistoryStore::prepare_session_index`].
    fn prepare_session_index(
        &self,
        doc: &crate::chat_history::session_index::SessionIndexDocument,
    ) -> ChatHistoryResult<crate::chat_history::session_index::PreparedSessionIndex>;

    /// [`EncryptedChatHistoryStore::replace_session_index`].
    async fn replace_session_index(
        &self,
        conn: &mut sqlx::AnyConnection,
        doc: &crate::chat_history::session_index::SessionIndexDocument,
    ) -> ChatHistoryResult<()>;

    /// [`EncryptedChatHistoryStore::replace_session_index_in_batches`].
    async fn replace_session_index_in_batches(
        &self,
        db: &crate::Database,
        prepared: &crate::chat_history::session_index::PreparedSessionIndex,
        batch_rows: usize,
    ) -> ChatHistoryResult<()>;

    /// [`EncryptedChatHistoryStore::append_session_index_retrying`].
    async fn append_session_index_retrying(
        &self,
        db: &crate::Database,
        append: &crate::chat_history::session_index::SessionIndexAppend,
        attempts: usize,
    ) -> ChatHistoryResult<crate::chat_history::session_index::SessionIndexAppendOutcome>;

    /// [`EncryptedChatHistoryStore::delete_session_index`].
    async fn delete_session_index(
        &self,
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> ChatHistoryResult<()>;

    /// [`EncryptedChatHistoryStore::session_index_entry`].
    async fn session_index_entry(
        &self,
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> ChatHistoryResult<Option<DecryptedChatSession>>;

    /// The recording sequence the entry of `session_id` covers, if it has
    /// an entry with one.
    async fn session_index_source_seq(
        &self,
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> ChatHistoryResult<Option<i64>>;

    /// [`EncryptedChatHistoryStore::session_index_backlog_scoped`].
    async fn session_index_backlog_scoped(
        &self,
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        include_rowless_recordings: bool,
        scope: crate::chat_history::session_index::SessionIndexBacklogScope,
        limit: usize,
    ) -> ChatHistoryResult<Vec<crate::chat_history::session_index::SessionIndexBacklogItem>>;

    /// [`EncryptedChatHistoryStore::search_session_index`].
    async fn search_session_index(
        &self,
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        query: &crate::chat_history::session_index::SessionIndexQuery,
    ) -> ChatHistoryResult<crate::chat_history::session_index::SessionIndexSearch>;

    /// The hits of `query` ranked, without their details: each hit's id,
    /// score, tier and phrase flag, but no snippet, matched turn or metadata
    /// (`specs/Encrypted-Chat-History-Database.md`, "Search ranks from the
    /// index"). A caller that drops hits after ranking (the REST route drops
    /// those its caller may not address) ranks first and reads the details
    /// of the hits it returns only ([`Self::session_index_hit_details`]),
    /// since reading them is the one cost per hit left. By default the
    /// search itself, whose hits carry their details already.
    async fn rank_session_index(
        &self,
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        query: &crate::chat_history::session_index::SessionIndexQuery,
    ) -> ChatHistoryResult<crate::chat_history::session_index::SessionIndexSearch> {
        self.search_session_index(conn, org_id, query).await
    }

    /// `hits` (from [`Self::rank_session_index`] for `query`) with their
    /// details: each entry decoded once, its snippet, matched turn and
    /// metadata filled in. A hit that has its details already (a non-empty
    /// `metadata.updated_at`, which every entry has) is returned as it is,
    /// and one whose entry is gone is dropped. By default the hits as they
    /// are.
    async fn session_index_hit_details(
        &self,
        _conn: &mut sqlx::AnyConnection,
        _org_id: &str,
        _query: &crate::chat_history::session_index::SessionIndexQuery,
        hits: Vec<crate::chat_history::session_index::SessionIndexHit>,
    ) -> ChatHistoryResult<Vec<crate::chat_history::session_index::SessionIndexHit>> {
        Ok(hits)
    }

    /// [`EncryptedChatHistoryStore::session_index_excerpt`].
    #[allow(clippy::too_many_arguments)]
    async fn session_index_excerpt(
        &self,
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
        query: &str,
        context: usize,
        max_windows: usize,
    ) -> ChatHistoryResult<Option<crate::chat_history::session_index::SessionIndexExcerpt>>;
}

#[async_trait::async_trait]
impl SessionIndexStore for EncryptedChatHistoryStore {
    fn prepare_session_index(
        &self,
        doc: &crate::chat_history::session_index::SessionIndexDocument,
    ) -> ChatHistoryResult<crate::chat_history::session_index::PreparedSessionIndex> {
        EncryptedChatHistoryStore::prepare_session_index(self, doc)
    }

    async fn replace_session_index(
        &self,
        conn: &mut sqlx::AnyConnection,
        doc: &crate::chat_history::session_index::SessionIndexDocument,
    ) -> ChatHistoryResult<()> {
        EncryptedChatHistoryStore::replace_session_index(self, conn, doc).await
    }

    async fn replace_session_index_in_batches(
        &self,
        db: &crate::Database,
        prepared: &crate::chat_history::session_index::PreparedSessionIndex,
        batch_rows: usize,
    ) -> ChatHistoryResult<()> {
        EncryptedChatHistoryStore::replace_session_index_in_batches(self, db, prepared, batch_rows)
            .await
    }

    async fn append_session_index_retrying(
        &self,
        db: &crate::Database,
        append: &crate::chat_history::session_index::SessionIndexAppend,
        attempts: usize,
    ) -> ChatHistoryResult<crate::chat_history::session_index::SessionIndexAppendOutcome> {
        EncryptedChatHistoryStore::append_session_index_retrying(self, db, append, attempts).await
    }

    async fn delete_session_index(
        &self,
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> ChatHistoryResult<()> {
        EncryptedChatHistoryStore::delete_session_index(conn, org_id, session_id).await
    }

    async fn session_index_entry(
        &self,
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> ChatHistoryResult<Option<DecryptedChatSession>> {
        EncryptedChatHistoryStore::session_index_entry(self, conn, org_id, session_id).await
    }

    async fn session_index_source_seq(
        &self,
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> ChatHistoryResult<Option<i64>> {
        let sql = crate::dialect::portable_conn(
            conn,
            "SELECT index_source_seq FROM chat_sessions WHERE session_id = ? AND org_id = ?",
        );
        let row = sqlx::query(&sql)
            .bind(session_id)
            .bind(org_id)
            .fetch_optional(&mut *conn)
            .await?;
        Ok(row.and_then(|row| row.try_get::<Option<i64>, _>("index_source_seq").ok().flatten()))
    }

    async fn session_index_backlog_scoped(
        &self,
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        include_rowless_recordings: bool,
        scope: crate::chat_history::session_index::SessionIndexBacklogScope,
        limit: usize,
    ) -> ChatHistoryResult<Vec<crate::chat_history::session_index::SessionIndexBacklogItem>> {
        EncryptedChatHistoryStore::session_index_backlog_scoped(
            conn,
            org_id,
            include_rowless_recordings,
            scope,
            limit,
        )
        .await
    }

    async fn search_session_index(
        &self,
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        query: &crate::chat_history::session_index::SessionIndexQuery,
    ) -> ChatHistoryResult<crate::chat_history::session_index::SessionIndexSearch> {
        EncryptedChatHistoryStore::search_session_index(self, conn, org_id, query).await
    }

    async fn session_index_excerpt(
        &self,
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
        query: &str,
        context: usize,
        max_windows: usize,
    ) -> ChatHistoryResult<Option<crate::chat_history::session_index::SessionIndexExcerpt>> {
        EncryptedChatHistoryStore::session_index_excerpt(
            self,
            conn,
            org_id,
            session_id,
            query,
            context,
            max_windows,
        )
        .await
    }
}

#[async_trait::async_trait]
impl SessionIndexStore for super::Fts5HistoryStore {
    fn prepare_session_index(
        &self,
        doc: &crate::chat_history::session_index::SessionIndexDocument,
    ) -> ChatHistoryResult<crate::chat_history::session_index::PreparedSessionIndex> {
        Ok(self.prepare_entry(doc))
    }

    async fn replace_session_index(
        &self,
        _conn: &mut sqlx::AnyConnection,
        doc: &crate::chat_history::session_index::SessionIndexDocument,
    ) -> ChatHistoryResult<()> {
        self.replace_entry(doc).await
    }

    async fn replace_session_index_in_batches(
        &self,
        _db: &crate::Database,
        prepared: &crate::chat_history::session_index::PreparedSessionIndex,
        batch_rows: usize,
    ) -> ChatHistoryResult<()> {
        self.replace_entry_in_batches(prepared, batch_rows).await
    }

    async fn append_session_index_retrying(
        &self,
        _db: &crate::Database,
        append: &crate::chat_history::session_index::SessionIndexAppend,
        attempts: usize,
    ) -> ChatHistoryResult<crate::chat_history::session_index::SessionIndexAppendOutcome> {
        self.append_entry(append, attempts).await
    }

    async fn delete_session_index(
        &self,
        _conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> ChatHistoryResult<()> {
        self.delete_entry(org_id, session_id).await
    }

    async fn session_index_entry(
        &self,
        _conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> ChatHistoryResult<Option<DecryptedChatSession>> {
        self.entry(org_id, session_id).await
    }

    async fn session_index_source_seq(
        &self,
        _conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
    ) -> ChatHistoryResult<Option<i64>> {
        self.entry_source_seq(org_id, session_id).await
    }

    async fn session_index_backlog_scoped(
        &self,
        conn: &mut sqlx::AnyConnection,
        org_id: &str,
        include_rowless_recordings: bool,
        scope: crate::chat_history::session_index::SessionIndexBacklogScope,
        limit: usize,
    ) -> ChatHistoryResult<Vec<crate::chat_history::session_index::SessionIndexBacklogItem>> {
        self.entry_backlog(conn, org_id, include_rowless_recordings, scope, limit).await
    }

    async fn search_session_index(
        &self,
        _conn: &mut sqlx::AnyConnection,
        org_id: &str,
        query: &crate::chat_history::session_index::SessionIndexQuery,
    ) -> ChatHistoryResult<crate::chat_history::session_index::SessionIndexSearch> {
        self.search_entries(org_id, query).await
    }

    async fn rank_session_index(
        &self,
        _conn: &mut sqlx::AnyConnection,
        org_id: &str,
        query: &crate::chat_history::session_index::SessionIndexQuery,
    ) -> ChatHistoryResult<crate::chat_history::session_index::SessionIndexSearch> {
        self.rank_entries(org_id, query).await
    }

    async fn session_index_hit_details(
        &self,
        _conn: &mut sqlx::AnyConnection,
        org_id: &str,
        query: &crate::chat_history::session_index::SessionIndexQuery,
        hits: Vec<crate::chat_history::session_index::SessionIndexHit>,
    ) -> ChatHistoryResult<Vec<crate::chat_history::session_index::SessionIndexHit>> {
        self.entry_hit_details(org_id, query, hits).await
    }

    async fn session_index_excerpt(
        &self,
        _conn: &mut sqlx::AnyConnection,
        org_id: &str,
        session_id: &str,
        query: &str,
        context: usize,
        max_windows: usize,
    ) -> ChatHistoryResult<Option<crate::chat_history::session_index::SessionIndexExcerpt>> {
        self.entry_excerpt(org_id, session_id, query, context, max_windows).await
    }
}
