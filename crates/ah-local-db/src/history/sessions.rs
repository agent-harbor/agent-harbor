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

use sqlx::Row as _;

use crate::chat_history::{
    ChatConversationPayload, ChatHistoryResult, ChatOriginFilter, ChatSearchHit, ChatSearchQuery,
    ChatSessionSummary, ChatSourceCapture, ChatStorageTotals, CodingSessionIndexInput,
    DecryptedChatSession, EncryptedChatHistoryStore, HistoryScope, SessionColumns,
    SessionKindFilter, UpsertChatSessionRequest, coding_session_request,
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
