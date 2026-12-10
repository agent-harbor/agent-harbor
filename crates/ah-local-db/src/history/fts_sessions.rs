// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The chat-session seam over `history.sqlite` (SDS3 cutover step 2;
//! [`super::sessions`]).
//!
//! [`Fts5HistoryStore`] keeps a chat or coding session's record in its own
//! `chat_sessions` table, with the columns of `daemon.sqlite`'s, and the
//! summary, payload and source capture as the same `AHZ1` zstd frames
//! without the AEAD seal (page encryption protects them). It behaves as
//! [`crate::chat_history::EncryptedChatHistoryStore`] does:
//!
//! - **writes** match the stored session by the same rule
//!   (`resolve_write_target_in`, shared), keep an `AgentAsk` origin the same
//!   way (`kept_identity`), and keep the account row and the sync row of a
//!   keyed session in `daemon.sqlite`'s sync state, the FSA12 tenant-scoped
//!   tables, which stay there;
//! - **search** finds its candidates by the SDS8 blind index's rule through
//!   the FTS5 segment tables (`super::fts_segments`), each checked against
//!   the tokens its payload yields, and ranks them with the same function,
//!   so the hits and scores are the same;
//! - each write also keeps the session's `llm-chat-history` or
//!   `session-history` conversation (`transcript_of`) in `conversations`, so
//!   the [`super::HistoryStore`] reads of Agent Harbor's own sources see what
//!   the SDS8 store derives from `chat_sessions`.
//!
//! The sync state machine (listing pages, reads, the open-time duplicate
//! merge and seeding, label rewrites) runs the SDS8 code
//! (`chat_history::sync`) with the records on a second connection
//! (`RecordConn::Paged`). Every operation that writes both files holds the
//! `daemon.sqlite` write lock first ([`commit_both`]). A write that adds or
//! changes records (an upsert, a listing page) commits `history.sqlite`
//! first: a crash between the two commits leaves records ahead of the sync
//! state, and the open-time repair ([`Fts5HistoryStore::with_sync_state`])
//! restores the account rows and labels such records need, and the seeding
//! links them to sync rows. The open-time steps, whose duplicate merge
//! removes records, commit `daemon.sqlite` first: a crash between the
//! commits leaves the loser beside its winner, which the next open merges
//! again. Neither order leaves a sync row or an alias naming a record that
//! is not there, as the spec describes.

use std::sync::Arc;

use sha2::{Digest, Sha256};
use sqlx::any::AnyRow;
use sqlx::{AnyConnection, Row as _};

use super::fts_store::Fts5HistoryStore;
use super::sessions::{ChatSessionRecord, ChatSessionStore, SESSION_COLUMNS};
use super::sessions::{ChatSyncState, no_sync_state};
use crate::chat_history::structured::{
    CANDIDATE_CHUNK, RecordTable, facets_in, list_structured_in, search_structured_ranked_in,
};
use crate::chat_history::sync::{
    PAGED_SOURCE_COLUMN, RecordConn, SyncWriteMode, WriteIdentity, apply_page_in,
    ensure_account_row_in, open_maintenance_in, record_failure_in, resolve_write_target_in,
    rewrite_account_labels, unmatched_write_collides, update_sync_after_write, write_is_keyed,
};
use crate::chat_history::{
    BindHistoryScope as _, BundleEntry, BundleError, BundleExportFilter, ChatHistoryError,
    ChatHistoryFacets, ChatHistoryFilter, ChatHistoryResult, ChatModelFacetCache, ChatOriginFilter,
    ChatSearchHit, ChatSearchQuery, ChatSessionCount, ChatSessionSummary, ChatSourceCapture,
    ChatStorageTotals, ChatStructuredSearchHit, ConflictingConversation, DecryptedChatSession,
    EncryptedChatHistoryStore, EnvelopePage, HistoryScope, ImmediateTx, ImportTarget, IndexRanked,
    ListingFilter, OpenMaintenanceReport, PageComparison, SearchProbes, SessionColumns,
    SessionKind, SessionKindFilter, SyncReadStored, SyncReadWrite, UpsertChatSessionRequest,
    classify_upsert, compress_framed, decompress_framed, format_chat_timestamp, index_search_hit,
    kept_identity, listing_fetch_limit, normalize_chat_timestamp, order_index_ranked,
    origin_columns, search_admits, select_listed, summary_of,
};

/// The source-capture column of `history.sqlite`'s `chat_sessions`.
const SOURCE_COLUMN: &str = PAGED_SOURCE_COLUMN;

/// What the open-time repair of the two-file commit window did
/// ([`Fts5HistoryStore::with_sync_state`]). Never carries ids.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenRepairReport {
    /// Account rows created for keyed sessions that had none.
    pub accounts_restored: u64,
    /// Accounts whose sessions' labels were brought back to the account's.
    pub labels_restored: u64,
}

/// The decode of a summary-only row (`session_id, summary_frame`).
fn decode_summary(row: &AnyRow) -> ChatHistoryResult<ChatSessionSummary> {
    let frame: Vec<u8> = row.try_get("summary_frame")?;
    Ok(serde_json::from_slice(&decompress_framed(&frame)?)?)
}

/// The columns a full decode selects.
fn full_select() -> String {
    format!("{SESSION_COLUMNS}, summary_frame, payload_frame")
}

/// The SHA-256 of a payload's JSON, the record's `content_hash`.
fn content_hash(payload_json: &[u8]) -> Vec<u8> {
    Sha256::digest(payload_json).to_vec()
}

/// A JSON value as the `AHZ1` frame the record keeps, with its length
/// before and after compression.
fn frame_json<T: serde::Serialize>(value: &T) -> ChatHistoryResult<(Vec<u8>, usize, usize)> {
    let json = serde_json::to_vec(value)?;
    let (frame, compressed) = compress_framed(&json)?;
    Ok((frame, json.len(), compressed))
}

impl Fts5HistoryStore {
    /// The store with the chat history's sync state attached: `sync` is the
    /// SDS8 store over `daemon.sqlite`, whose sync-state tables (FSA12) stay
    /// there and whose keys seal what they hold (listing envelopes). A keyed
    /// session (a chat of a backfill provider) can only be written, an alias
    /// only resolved and the backfill only run with the sync state attached.
    ///
    /// Attaching runs the open-time steps over `history.sqlite`'s records,
    /// as opening the SDS8 store runs them over its own: the duplicate merge
    /// and the seeding, then the repair of what a crash between the two
    /// files' commits can leave (a keyed session without its account row, or
    /// with a label its account no longer has), in one transaction of each
    /// file, `daemon.sqlite`'s committed first ([`CommitOrder::StateFirst`]):
    /// the merge re-points the loser's sync row and aliases there and
    /// deletes the loser from `history.sqlite`, so a crash between the
    /// commits leaves the loser beside its winner for the next open to merge
    /// again, never a sync row or alias naming the deleted loser. The
    /// seeding and the repair are safe in this order too: they link and
    /// restore only sessions `history.sqlite` holds, and the records this
    /// transaction can roll back are only the merge's deletions and the
    /// repair's label rewrites, which the next open makes again.
    ///
    /// # Errors
    ///
    /// [`ChatHistoryError::ScopeRefused`] for a sync state scoped to any
    /// member but tenant zero's one, or the database error.
    pub async fn with_sync_state(
        mut self,
        sync: EncryptedChatHistoryStore,
    ) -> ChatHistoryResult<Self> {
        if !sync.scope().is_single_user()
            && sync.scope() != &HistoryScope::single_user().stored_for(true)
        {
            return Err(ChatHistoryError::ScopeRefused(
                "history.sqlite holds tenant zero's one member only".to_string(),
            ));
        }
        self.scope = sync.scope().clone();
        let mut state_tx = ImmediateTx::begin(sync.pool()).await?;
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let result = async {
            let now = chrono::Utc::now();
            let report = open_maintenance_in(
                state_tx.conn(),
                &mut RecordConn::Paged(tx.conn()),
                &self.scope,
                now,
            )
            .await?;
            let repair = repair_in(state_tx.conn(), tx.conn(), &self.scope, now).await?;
            Ok((report, repair))
        }
        .await;
        let (report, repair) =
            commit_both(tx, Some(state_tx), CommitOrder::StateFirst, result).await?;
        if repair != OpenRepairReport::default() {
            tracing::info!(
                accounts_restored = repair.accounts_restored,
                labels_restored = repair.labels_restored,
                "history.sqlite: repaired sessions a crash left ahead of the sync state"
            );
        }
        self.open_report = Arc::new(combined_open_report(sync.open_report(), report));
        self.repair_report = Arc::new(repair);
        self.sync = Some(sync);
        Ok(self)
    }

    /// The store with the sync state `sync` attached, without the open-time
    /// steps: for a store this process already opened with
    /// [`Self::with_sync_state`] (`super::open`'s per-process cache), whose
    /// merge, seeding and repair ran then. The scope rule is the same. The
    /// open report is what `sync`'s own open did.
    ///
    /// # Errors
    ///
    /// [`ChatHistoryError::ScopeRefused`] as [`Self::with_sync_state`].
    pub(crate) fn attach_sync_state(
        mut self,
        sync: EncryptedChatHistoryStore,
    ) -> ChatHistoryResult<Self> {
        if !sync.scope().is_single_user()
            && sync.scope() != &HistoryScope::single_user().stored_for(true)
        {
            return Err(ChatHistoryError::ScopeRefused(
                "history.sqlite holds tenant zero's one member only".to_string(),
            ));
        }
        self.scope = sync.scope().clone();
        self.open_report = Arc::new(combined_open_report(
            sync.open_report(),
            OpenMaintenanceReport::default(),
        ));
        self.repair_report = Arc::default();
        self.sync = Some(sync);
        Ok(self)
    }

    /// This store without its sync state: what the per-process cache keeps.
    pub(crate) fn without_sync_state(&self) -> Self {
        let mut store = self.clone();
        store.sync = None;
        store
    }

    /// What the open-time repair did ([`Self::with_sync_state`]).
    pub fn repair_report(&self) -> &OpenRepairReport {
        &self.repair_report
    }

    /// The attached sync state.
    fn sync(&self) -> ChatHistoryResult<&EncryptedChatHistoryStore> {
        self.sync.as_ref().ok_or_else(no_sync_state)
    }

    /// The store scoped to `scope` (FSA12): a `history.sqlite` holds tenant
    /// zero's one member only, so every other scope is refused, as an SDS8
    /// store over SQLite refuses it.
    ///
    /// # Errors
    ///
    /// [`ChatHistoryError::ScopeRefused`] for any scope other than
    /// [`HistoryScope::single_user`].
    pub fn for_scope(self, scope: &HistoryScope) -> ChatHistoryResult<Self> {
        if !scope.is_single_user() {
            return Err(ChatHistoryError::ScopeRefused(format!(
                "history.sqlite holds tenant zero's one member only; refusing tenant {} and \
                 member {:?}",
                scope.org_id(),
                scope.owner_user_id()
            )));
        }
        Ok(self)
    }

    /// The session a merged-away id names, from the sync state's aliases.
    async fn alias_target(
        &self,
        conn: Option<&mut AnyConnection>,
        session_id: &str,
    ) -> ChatHistoryResult<Option<String>> {
        let statement = sqlx::query(
            "SELECT session_id FROM chat_session_aliases WHERE old_session_id = ? \
             AND org_id = ? AND owner_user_id = ?",
        )
        .bind(session_id)
        .bind_scope(&self.scope);
        let row = match (conn, &self.sync) {
            (Some(conn), _) => statement.fetch_optional(conn).await?,
            (None, Some(sync)) => statement.fetch_optional(sync.pool()).await?,
            (None, None) => return Ok(None),
        };
        Ok(match row {
            Some(row) => Some(row.try_get("session_id")?),
            None => None,
        })
    }

    /// A stored row decoded as a session.
    fn decode_session(row: &AnyRow) -> ChatHistoryResult<DecryptedChatSession> {
        let columns = SessionColumns::from_row(row)?;
        columns.cipher()?;
        let summary_frame: Vec<u8> = row.try_get("summary_frame")?;
        let payload_frame: Vec<u8> = row.try_get("payload_frame")?;
        let summary: ChatSessionSummary =
            serde_json::from_slice(&decompress_framed(&summary_frame)?)?;
        let payload = serde_json::from_slice(&decompress_framed(&payload_frame)?)?;
        Ok(columns.into_session(summary, payload))
    }

    /// The session stored under exactly `session_id`, read on `conn`.
    pub(super) async fn session_exact_in(
        conn: &mut AnyConnection,
        session_id: &str,
    ) -> ChatHistoryResult<Option<DecryptedChatSession>> {
        let row = sqlx::query(&format!(
            "SELECT {SESSION_COLUMNS}, summary_frame, payload_frame \
             FROM chat_sessions WHERE session_id = ?"
        ))
        .bind(session_id)
        .fetch_optional(&mut *conn)
        .await?;
        row.as_ref().map(Self::decode_session).transpose()
    }

    async fn session_exact(
        &self,
        session_id: &str,
    ) -> ChatHistoryResult<Option<DecryptedChatSession>> {
        let mut conn = self.pool.acquire().await?;
        Self::session_exact_in(&mut conn, session_id).await
    }

    /// The upsert of [`ChatSessionStore::upsert_session`] on the open
    /// `history.sqlite` transaction `conn` and, for a session with an
    /// account, the open sync-state transaction `state`.
    async fn upsert_session_in(
        &self,
        conn: &mut AnyConnection,
        mut state: Option<&mut AnyConnection>,
        req: &UpsertChatSessionRequest,
        mode: &SyncWriteMode<'_>,
    ) -> ChatHistoryResult<SyncReadStored> {
        let (session_kind, payload_email) = classify_upsert(req)?;
        let payload_json = serde_json::to_vec(&req.payload)?;
        let is_chat = session_kind == SessionKind::Chat;
        let account_key = req.account.as_ref().map(|a| a.account_key.as_str());
        let write = WriteIdentity {
            session_id: &req.session_id,
            provider: &req.provider,
            profile_name: &req.profile_name,
            provider_conversation_id: req.provider_conversation_id.as_deref(),
            is_chat,
            account_key,
        };
        // A keyed write names the session a merged-away id now is: the id
        // itself when it is stored, else the alias's target.
        let target_id = if write_is_keyed(&write) {
            let stored = sqlx::query("SELECT 1 AS one FROM chat_sessions WHERE session_id = ?")
                .bind(&req.session_id)
                .fetch_optional(&mut *conn)
                .await?
                .is_some();
            if stored {
                req.session_id.clone()
            } else {
                self.alias_target(state.as_deref_mut(), &req.session_id)
                    .await?
                    .unwrap_or_else(|| req.session_id.clone())
            }
        } else {
            req.session_id.clone()
        };
        let existing = resolve_write_target_in(conn, &write, &target_id, SOURCE_COLUMN).await?;
        let payload_hash = content_hash(&payload_json);
        if let (SyncWriteMode::Read(read), Some(existing), Some(state)) =
            (mode, &existing, state.as_deref_mut())
        {
            // A page-scraped body never replaces one read through the
            // endpoint (§6.6 of the domain spec), not even under `--force`.
            if req.source.is_none() && existing.has_source {
                if let Some(failure) = &read.page_only {
                    record_failure_in(
                        state,
                        &self.scope,
                        &read.provider,
                        &read.account_key,
                        &read.conversation_id,
                        failure,
                        read.read_at,
                    )
                    .await?;
                }
                return Ok(SyncReadStored::KeptCaptured {
                    session_id: existing.session_id.clone(),
                });
            }
            // An unversioned refresh (spec §5.6.1) replaces the body only
            // when its content changed; otherwise only `fetched_at` moves.
            if read.pre_read_remote_updated_at.is_none()
                && existing.content_hash == payload_hash
                && (existing.has_source || req.source.is_none())
            {
                update_sync_after_write(
                    state,
                    &self.scope,
                    mode,
                    &req.provider,
                    req.provider_conversation_id.as_deref().unwrap_or_default(),
                    &existing.session_id,
                    &read.account_key,
                    existing.has_source,
                    req.payload.turns.len(),
                )
                .await?;
                return Ok(SyncReadStored::Unchanged {
                    session_id: existing.session_id.clone(),
                });
            }
        }
        let had_source = existing.as_ref().is_some_and(|e| e.has_source);
        let (session_id, origin) = match existing {
            Some(row) => kept_identity(row, req),
            None => {
                if unmatched_write_collides(conn, &write).await? {
                    return Err(ChatHistoryError::InvalidArgument(format!(
                        "session {} is stored for another account; not overwriting it",
                        req.session_id
                    )));
                }
                (req.session_id.clone(), req.origin.clone())
            }
        };
        let (in_agent_shell, incognito, ahr_session_id, ahr_path) = origin_columns(&origin, req);
        let task_id = req.payload.extra_metadata.get("task_id").cloned().filter(|s| !s.is_empty());
        let (summary_frame, _, _) = frame_json(&summary_of(req))?;
        let (payload_frame, compressed_bytes) = compress_framed(&payload_json)?;
        let now = chrono::Utc::now();

        // A keyed session's `account_email` is its account's label, from the
        // sync state's account row, created when there is none (spec §4.1.3,
        // §6.4); any other session keeps the e-mail its payload names.
        let account_email = match (&req.account, state.as_deref_mut()) {
            (Some(account), Some(state)) => {
                let hint = account.label.as_deref().or(payload_email.as_deref());
                ensure_account_row_in(
                    state,
                    &self.scope,
                    &req.provider,
                    &account.account_key,
                    hint,
                    now,
                )
                .await?
            }
            (Some(_), None) => {
                return Err(ChatHistoryError::InvalidArgument(format!(
                    "session {}: history.sqlite has no sync state attached, so it cannot \
                     write a session with an account",
                    req.session_id
                )));
            }
            (None, _) => payload_email,
        };

        // The record's segments (a coding session's, `super::fts_segments`)
        // are rendered from the payload stored now, so they go before it is
        // replaced.
        let features = self.index_features();
        Box::pin(super::fts_segments::drop_record_segments(
            conn,
            features,
            &session_id,
        ))
        .await?;
        sqlx::query(
            r#"
            INSERT INTO chat_sessions (
                session_id, session_kind, provider, profile_name, account_email, task_id,
                provider_conversation_id, origin_kind, surface, in_agent_shell, incognito,
                ahr_session_id, ahr_path, turn_count,
                uncompressed_bytes, compressed_bytes, aead_alg, schema_version,
                created_at, updated_at, last_synced_at,
                content_hash, summary_frame, payload_frame, account_key
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
            ON CONFLICT(session_id) DO UPDATE SET
                session_kind             = excluded.session_kind,
                account_email            = CASE WHEN excluded.account_key IS NOT NULL
                                                THEN excluded.account_email
                                                ELSE COALESCE(excluded.account_email, chat_sessions.account_email) END,
                account_key              = COALESCE(excluded.account_key, chat_sessions.account_key),
                task_id                  = COALESCE(excluded.task_id, chat_sessions.task_id),
                provider_conversation_id = excluded.provider_conversation_id,
                origin_kind              = excluded.origin_kind,
                surface                  = excluded.surface,
                in_agent_shell           = excluded.in_agent_shell,
                incognito                = excluded.incognito,
                ahr_session_id           = excluded.ahr_session_id,
                ahr_path                 = excluded.ahr_path,
                turn_count               = excluded.turn_count,
                uncompressed_bytes       = excluded.uncompressed_bytes,
                compressed_bytes         = excluded.compressed_bytes,
                aead_alg                 = excluded.aead_alg,
                created_at               = excluded.created_at,
                updated_at               = excluded.updated_at,
                last_synced_at           = excluded.last_synced_at,
                content_hash             = excluded.content_hash,
                summary_frame            = excluded.summary_frame,
                payload_frame            = excluded.payload_frame
            "#,
        )
        .bind(&session_id)
        .bind(session_kind.as_str())
        .bind(&req.provider)
        .bind(&req.profile_name)
        .bind(&account_email)
        .bind(&task_id)
        .bind(&req.provider_conversation_id)
        .bind(origin.origin_kind_str())
        .bind(origin.surface_str())
        .bind(in_agent_shell)
        .bind(incognito)
        .bind(&ahr_session_id)
        .bind(&ahr_path)
        .bind(req.payload.turns.len() as i64)
        .bind(payload_json.len() as i64)
        .bind(compressed_bytes as i64)
        .bind(req.cipher.as_str())
        .bind(1i64)
        .bind(normalize_chat_timestamp(&req.created_at))
        .bind(normalize_chat_timestamp(&req.updated_at))
        .bind(format_chat_timestamp(now))
        .bind(&payload_hash)
        .bind(&summary_frame)
        .bind(&payload_frame)
        .bind(account_key)
        .execute(&mut *conn)
        .await?;

        if let Some(source) = &req.source {
            let (frame, uncompressed, compressed) = frame_json(source)?;
            sqlx::query(
                "UPDATE chat_sessions SET source_frame = ?, source_uncompressed_bytes = ?, \
                 source_compressed_bytes = ? WHERE session_id = ?",
            )
            .bind(&frame)
            .bind(uncompressed as i64)
            .bind(compressed as i64)
            .bind(&session_id)
            .execute(&mut *conn)
            .await?;
        }
        // Every record is searched through its segments (operator decision
        // 2026-11-25: one kind of index for coding sessions and chat
        // history).
        Box::pin(super::fts_segments::index_record(
            conn,
            features,
            &session_id,
            &req.payload,
        ))
        .await?;

        let syncs = is_chat && crate::chat_history::is_sync_provider(&req.provider);
        if let (true, Some(conversation), Some(key), Some(state)) = (
            syncs,
            req.provider_conversation_id.as_deref(),
            account_key,
            state,
        ) {
            update_sync_after_write(
                state,
                &self.scope,
                mode,
                &req.provider,
                conversation,
                &session_id,
                key,
                had_source || req.source.is_some(),
                req.payload.turns.len(),
            )
            .await?;
        }
        Ok(SyncReadStored::Written { session_id })
    }

    /// Run an upsert in `mode`: the sync state's write lock first, then
    /// `history.sqlite`'s; `history.sqlite` committed first.
    async fn upsert_with(
        &self,
        req: &UpsertChatSessionRequest,
        mode: &SyncWriteMode<'_>,
    ) -> ChatHistoryResult<SyncReadStored> {
        let state_tx = match (&req.account, &self.sync) {
            (Some(_), Some(sync)) => Some(ImmediateTx::begin(sync.pool()).await?),
            _ => None,
        };
        let mut state_tx = state_tx;
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let result = self
            .upsert_session_in(
                tx.conn(),
                state_tx.as_mut().map(ImmediateTx::conn),
                req,
                mode,
            )
            .await;
        commit_both(tx, state_tx, CommitOrder::RecordsFirst, result).await
    }

    /// Store `record` under its own id unless a session with that id is
    /// already stored (the migration's idempotent copy). Returns whether it
    /// was written. The session's conversation is the migration's to copy.
    pub(crate) async fn put_session_record(
        &self,
        record: &ChatSessionRecord,
    ) -> ChatHistoryResult<bool> {
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let result = async {
            let conn = tx.conn();
            let columns = &record.columns;
            let payload_json = serde_json::to_vec(&record.payload)?;
            let (payload_frame, _) = compress_framed(&payload_json)?;
            let (summary_frame, _, _) = frame_json(&record.summary)?;
            let source_frame = match &record.source {
                Some(source) => Some(frame_json(source)?.0),
                None => None,
            };
            let done = sqlx::query(
                r#"
                INSERT OR IGNORE INTO chat_sessions (
                    session_id, session_kind, provider, profile_name, account_email, task_id,
                    provider_conversation_id, origin_kind, surface, in_agent_shell, incognito,
                    ahr_session_id, ahr_path, turn_count,
                    uncompressed_bytes, compressed_bytes, aead_alg, schema_version,
                    created_at, updated_at, last_synced_at, content_hash, index_source_seq,
                    summary_frame, payload_frame, source_frame,
                    source_uncompressed_bytes, source_compressed_bytes, account_key, org_id
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?,
                          ?, ?, ?, ?, ?, ?, ?)
                "#,
            )
            .bind(&columns.session_id)
            .bind(columns.session_kind.as_deref().unwrap_or("chat"))
            .bind(&columns.provider)
            .bind(&columns.profile_name)
            .bind(&columns.account_email)
            .bind(&columns.task_id)
            .bind(&columns.provider_conversation_id)
            .bind(&columns.origin_kind)
            .bind(&columns.surface)
            .bind(columns.in_agent_shell)
            .bind(columns.incognito)
            .bind(&columns.ahr_session_id)
            .bind(&columns.ahr_path)
            .bind(columns.turn_count)
            .bind(columns.uncompressed_bytes)
            .bind(columns.compressed_bytes)
            .bind(&columns.aead_alg)
            .bind(columns.schema_version)
            .bind(&columns.created_at)
            .bind(&columns.updated_at)
            .bind(&record.last_synced_at)
            .bind(content_hash(&payload_json))
            .bind(record.index_source_seq)
            .bind(&summary_frame)
            .bind(&payload_frame)
            .bind(source_frame)
            .bind(record.source_uncompressed_bytes)
            .bind(record.source_compressed_bytes)
            .bind(&columns.account_key)
            .bind(&record.org_id)
            .execute(&mut *conn)
            .await?;
            if done.rows_affected() == 0 {
                return Ok(false);
            }
            // Every record is indexed by its segments, under its own tenant
            // and its kind's source.
            Box::pin(super::fts_segments::index_record(
                conn,
                self.index_features(),
                &columns.session_id,
                &record.payload,
            ))
            .await?;
            Ok(true)
        }
        .await;
        tx.finish(result).await
    }

    /// Whether a chat-session record with `session_id` is stored.
    pub(crate) async fn has_session_record(&self, session_id: &str) -> ChatHistoryResult<bool> {
        Ok(
            sqlx::query("SELECT 1 AS one FROM chat_sessions WHERE session_id = ?")
                .bind(session_id)
                .fetch_optional(&self.pool)
                .await?
                .is_some(),
        )
    }

    /// The records a search finds, scored from the segment index alone
    /// (`Fts5HistoryStore::index_scores`), with the plaintext columns of
    /// each: what the filters and the ranking read before any payload is
    /// decompressed.
    async fn index_ranked(
        &self,
        probes: &SearchProbes,
    ) -> ChatHistoryResult<Vec<(IndexRanked, SessionColumns)>> {
        let scores = Box::pin(self.index_scores(&probes.query_words, &probes.query_lower)).await?;
        let ids: Vec<&String> = scores.keys().collect();
        let mut out = Vec::with_capacity(ids.len());
        for chunk in ids.chunks(CANDIDATE_CHUNK) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = format!(
                "SELECT {SESSION_COLUMNS} FROM chat_sessions WHERE session_id IN ({placeholders})"
            );
            let mut query = sqlx::query(&sql);
            for id in chunk {
                query = query.bind(id.as_str());
            }
            for row in &query.fetch_all(&self.pool).await? {
                let columns = SessionColumns::from_row(row)?;
                let Some(score) = scores.get(&columns.session_id) else {
                    continue;
                };
                out.push((
                    IndexRanked {
                        session_id: columns.session_id.clone(),
                        score: *score,
                        updated_at: columns.updated_at.clone(),
                    },
                    columns,
                ));
            }
        }
        Ok(out)
    }
}

#[async_trait::async_trait]
impl ChatSessionStore for Fts5HistoryStore {
    fn scope(&self) -> &HistoryScope {
        &self.scope
    }

    async fn upsert_session(&self, req: &UpsertChatSessionRequest) -> ChatHistoryResult<String> {
        Ok(self.upsert_with(req, &SyncWriteMode::Generic).await?.session_id())
    }

    async fn get_session(
        &self,
        session_id: &str,
    ) -> ChatHistoryResult<Option<DecryptedChatSession>> {
        if let Some(session) = self.session_exact(session_id).await? {
            return Ok(Some(session));
        }
        match self.alias_target(None, session_id).await? {
            Some(target) if target != session_id => self.session_exact(&target).await,
            _ => Ok(None),
        }
    }

    async fn list_sessions_filtered(
        &self,
        kind_filter: SessionKindFilter,
        origin_filter: ChatOriginFilter,
        provider: Option<&str>,
        profile_name: Option<&str>,
        limit: usize,
    ) -> ChatHistoryResult<Vec<DecryptedChatSession>> {
        let rows = sqlx::query(&format!(
            "SELECT {} FROM chat_sessions ORDER BY updated_at DESC LIMIT ?",
            full_select()
        ))
        .bind(listing_fetch_limit(limit))
        .fetch_all(&self.pool)
        .await?;
        let sessions = rows.iter().filter_map(|row| Self::decode_session(row).ok());
        Ok(select_listed(
            sessions,
            &ListingFilter {
                kind: kind_filter,
                origin: origin_filter,
                provider,
                profile_name,
            },
            limit,
        ))
    }

    async fn search_unified(
        &self,
        query: &ChatSearchQuery,
        kind_filter: SessionKindFilter,
    ) -> ChatHistoryResult<Vec<ChatSearchHit>> {
        let Some(probes) = SearchProbes::of(&query.query) else {
            return Ok(Vec::new());
        };
        // The filters first, on the plaintext columns; then the index's
        // order; then only the hits returned are decompressed, for their
        // snippet and turn (`specs/Encrypted-Chat-History-Database.md`
        // § "One ranking for chat-history and coding-session search").
        let mut ranked: Vec<IndexRanked> = self
            .index_ranked(&probes)
            .await?
            .into_iter()
            .filter(|(_, columns)| search_admits(columns, query, kind_filter))
            .map(|(ranked, _)| ranked)
            .collect();
        order_index_ranked(&mut ranked);
        let mut hits = Vec::new();
        for ranked in ranked.into_iter().take(query.limit.max(1)) {
            if let Some(session) = self.session_exact(&ranked.session_id).await? {
                hits.push(index_search_hit(&session, &probes, ranked.score));
            }
        }
        Ok(hits)
    }

    async fn has_session_source(&self, session_id: &str) -> ChatHistoryResult<bool> {
        let row = sqlx::query(
            "SELECT CASE WHEN source_frame IS NULL THEN 0 ELSE 1 END AS has_source \
             FROM chat_sessions WHERE session_id = ?",
        )
        .bind(session_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(match row {
            Some(row) => row.try_get::<i64, _>("has_source")? != 0,
            None => false,
        })
    }

    async fn get_session_source(
        &self,
        session_id: &str,
    ) -> ChatHistoryResult<Option<ChatSourceCapture>> {
        let row = sqlx::query("SELECT source_frame FROM chat_sessions WHERE session_id = ?")
            .bind(session_id)
            .fetch_optional(&self.pool)
            .await?;
        let Some(frame) = row
            .map(|row| row.try_get::<Option<Vec<u8>>, _>("source_frame"))
            .transpose()?
            .flatten()
        else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_slice(&decompress_framed(&frame)?)?))
    }

    async fn storage_totals(&self) -> ChatHistoryResult<Vec<ChatStorageTotals>> {
        let rows = sqlx::query(
            "SELECT provider, COUNT(*) AS sessions, \
                    COALESCE(SUM(uncompressed_bytes), 0) AS payload_uncompressed, \
                    COALESCE(SUM(compressed_bytes), 0) AS payload_compressed, \
                    COALESCE(SUM(CASE WHEN source_frame IS NULL THEN 0 ELSE 1 END), 0) AS with_source, \
                    COALESCE(SUM(source_uncompressed_bytes), 0) AS source_uncompressed, \
                    COALESCE(SUM(source_compressed_bytes), 0) AS source_compressed \
             FROM chat_sessions GROUP BY provider ORDER BY provider",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            let get = |name: &str| -> ChatHistoryResult<u64> {
                let value: i64 = row.try_get(name)?;
                Ok(value.max(0) as u64)
            };
            out.push(ChatStorageTotals {
                provider: row.try_get("provider")?,
                sessions: get("sessions")?,
                payload_uncompressed_bytes: get("payload_uncompressed")?,
                payload_compressed_bytes: get("payload_compressed")?,
                sessions_with_source: get("with_source")?,
                source_uncompressed_bytes: get("source_uncompressed")?,
                source_compressed_bytes: get("source_compressed")?,
            });
        }
        Ok(out)
    }

    async fn list_sessions_structured(
        &self,
        filter: &ChatHistoryFilter,
        limit: usize,
    ) -> ChatHistoryResult<Vec<DecryptedChatSession>> {
        let select = full_select();
        let decode = |row: &AnyRow| Self::decode_session(row);
        let table = RecordTable {
            pool: &self.pool,
            select: &select,
            decode: &decode,
        };
        list_structured_in(&table, filter, limit).await
    }

    async fn search_sessions_structured(
        &self,
        text: &str,
        filter: &ChatHistoryFilter,
        limit: usize,
    ) -> ChatHistoryResult<Vec<ChatStructuredSearchHit>> {
        let Some(probes) = SearchProbes::of(text) else {
            return Ok(Vec::new());
        };
        let mut ranked: Vec<IndexRanked> = self
            .index_ranked(&probes)
            .await?
            .into_iter()
            .map(|(ranked, _)| ranked)
            .collect();
        order_index_ranked(&mut ranked);
        let select = full_select();
        let decode = |row: &AnyRow| Self::decode_session(row);
        let table = RecordTable {
            pool: &self.pool,
            select: &select,
            decode: &decode,
        };
        search_structured_ranked_in(&table, &probes, ranked, filter, limit).await
    }

    async fn facets(&self, cache: &ChatModelFacetCache) -> ChatHistoryResult<ChatHistoryFacets> {
        // The file's own random adapter-id key tells two `history.sqlite`
        // files apart in the shared cache, as the SDS8 store's keys do.
        let id_key = self.adapter_id_key().await.map_err(|error| match error {
            super::HistoryError::Store(inner) => inner,
            other => ChatHistoryError::InvalidArgument(other.to_string()),
        })?;
        let digest = Sha256::new()
            .chain_update(b"AH/history-sqlite/model-facet-cache/v1")
            .chain_update(id_key.as_bytes())
            .finalize();
        let mut identity = [0u8; 16];
        identity.copy_from_slice(&digest[..16]);
        facets_in(
            &self.pool,
            cache,
            identity,
            "session_id, summary_frame",
            &decode_summary,
        )
        .await
    }

    async fn chat_session_counts(&self) -> ChatHistoryResult<Vec<ChatSessionCount>> {
        crate::chat_history::status::chat_session_counts_in(&self.pool).await
    }

    async fn coding_session_count(&self) -> ChatHistoryResult<u64> {
        crate::chat_history::status::coding_session_count_in(&self.pool).await
    }

    async fn conflicting_account_conversations(
        &self,
    ) -> ChatHistoryResult<Vec<ConflictingConversation>> {
        crate::chat_history::status::conflicting_account_conversations_in(&self.pool).await
    }

    async fn save_fts_snapshot(&self, _snapshot_id: &str) -> ChatHistoryResult<usize> {
        let row = sqlx::query("SELECT COUNT(*) AS n FROM chat_sessions")
            .fetch_one(&self.pool)
            .await?;
        Ok(usize::try_from(row.try_get::<i64, _>("n")?).unwrap_or(0))
    }

    async fn search_index_summary(
        &self,
        _snapshot_id: &str,
    ) -> ChatHistoryResult<Option<super::sessions::SearchIndexSummary>> {
        let row = sqlx::query(
            "SELECT COUNT(*) AS n, COALESCE(MAX(updated_at), '') AS latest FROM chat_sessions",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(Some(super::sessions::SearchIndexSummary {
            documents: usize::try_from(row.try_get::<i64, _>("n")?).unwrap_or(0),
            covered_up_to: row.try_get("latest")?,
        }))
    }

    fn open_report(&self) -> &OpenMaintenanceReport {
        &self.open_report
    }

    fn sync_state(&self) -> ChatHistoryResult<ChatSyncState<'_>> {
        Ok(ChatSyncState::of(self.sync()?))
    }

    async fn apply_envelope_page(
        &self,
        page: &EnvelopePage<'_>,
    ) -> ChatHistoryResult<PageComparison> {
        let sync = self.sync()?;
        // Sealed outside the write locks, as the SDS8 store seals them.
        let mut sealed = Vec::with_capacity(page.items.len());
        for item in page.items {
            let id = crate::chat_history::sync_conversation_id(page.provider, &item.id);
            sealed.push(sync.seal_envelope(page.provider, page.account_key, &id, item)?);
        }
        let mut state_tx = ImmediateTx::begin(sync.pool()).await?;
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let result = apply_page_in(
            state_tx.conn(),
            &mut RecordConn::Paged(tx.conn()),
            &self.scope,
            page,
            &sealed,
        )
        .await;
        commit_both(tx, Some(state_tx), CommitOrder::RecordsFirst, result).await
    }

    async fn store_sync_read(
        &self,
        req: &UpsertChatSessionRequest,
        read: &SyncReadWrite,
    ) -> ChatHistoryResult<SyncReadStored> {
        self.sync()?;
        self.upsert_with(req, &SyncWriteMode::Read(read)).await
    }

    async fn bundle_session_ids(
        &self,
        filter: &BundleExportFilter,
    ) -> Result<Vec<String>, BundleError> {
        crate::chat_history::bundle::bundle_session_ids_in(&self.pool, filter).await
    }

    async fn import_target(&self, entry: &BundleEntry) -> ChatHistoryResult<ImportTarget> {
        let mut conn = self.pool.acquire().await?;
        let identity = crate::chat_history::bundle::import_identity(entry);
        let target_id = if write_is_keyed(&identity) {
            let stored = sqlx::query("SELECT 1 AS one FROM chat_sessions WHERE session_id = ?")
                .bind(&entry.session_id)
                .fetch_optional(&mut *conn)
                .await?
                .is_some();
            if stored {
                entry.session_id.clone()
            } else {
                self.alias_target(None, &entry.session_id)
                    .await?
                    .unwrap_or_else(|| entry.session_id.clone())
            }
        } else {
            entry.session_id.clone()
        };
        crate::chat_history::bundle::import_target_in(&mut conn, entry, &target_id, SOURCE_COLUMN)
            .await
    }

    fn content_hash_of(&self, payload_json: &[u8]) -> Vec<u8> {
        content_hash(payload_json)
    }

    async fn upsert_imported_session(
        &self,
        req: &UpsertChatSessionRequest,
    ) -> ChatHistoryResult<String> {
        Ok(self.upsert_with(req, &SyncWriteMode::Import).await?.session_id())
    }
}

/// What this open did, as `ah chat-history status` reports it: the merges and
/// seeding the SDS8 store's own open did over `daemon.sqlite` (on the first
/// open after an upgrade, before the migration took its rows over) added to
/// what this store's open did over `history.sqlite`; the conflicting groups
/// are this store's count, the store that now holds the sessions.
fn combined_open_report(
    sealed: &OpenMaintenanceReport,
    paged: OpenMaintenanceReport,
) -> OpenMaintenanceReport {
    let mut merged = paged;
    for (provider, counts) in &sealed.merged_duplicates {
        let entry = merged.merged_duplicates.entry(provider.clone()).or_default();
        entry.groups_merged += counts.groups_merged;
        entry.rows_removed += counts.rows_removed;
    }
    merged.seeded += sealed.seeded;
    merged
}

/// Which file's transaction [`commit_both`] commits first (spec
/// `Encrypted-Chat-History-Database.md` § "Page-level encryption of the
/// history database (SDS2, SDS3)", "Every write to both files").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommitOrder {
    /// `history.sqlite` first, for a write that adds or changes records (an
    /// upsert, a listing page): a crash between the two commits leaves
    /// records ahead of the sync state, which the open-time repair and
    /// seeding restore ([`Fts5HistoryStore::with_sync_state`]).
    RecordsFirst,
    /// `daemon.sqlite` first, for a write that removes records (the
    /// open-time duplicate merge, `Chat-History-Sync-State.md` §6.3): it
    /// re-points the loser's sync row and aliases before the loser's
    /// deletion commits, so a crash between the two commits leaves the loser
    /// beside its winner, which the next open merges again.
    StateFirst,
}

/// Commit `history.sqlite`'s transaction `tx` and the sync state's
/// `state_tx` in `order` when `result` is `Ok`; roll both back otherwise
/// (and the second one when the first one's commit fails). Either order
/// keeps the spec's guarantee for the writes it is chosen for: a crash
/// between the two commits never leaves a sync row or an alias naming a
/// record that is not there. Without a sync-state transaction, `order` does
/// not apply.
async fn commit_both<T>(
    tx: ImmediateTx,
    state_tx: Option<ImmediateTx>,
    order: CommitOrder,
    result: ChatHistoryResult<T>,
) -> ChatHistoryResult<T> {
    let Some(state_tx) = state_tx else {
        return tx.finish(result).await;
    };
    let (first, second) = match order {
        CommitOrder::RecordsFirst => (tx, state_tx),
        CommitOrder::StateFirst => (state_tx, tx),
    };
    let value = match first.finish(result).await {
        Ok(value) => value,
        Err(error) => {
            second.rollback().await;
            return Err(error);
        }
    };
    if crash_after_first_commit() {
        second.rollback().await;
        return Err(injected_crash());
    }
    second.commit().await.map(|()| value)
}

/// The open-time repair of what a crash between the two commits of a write
/// committed `history.sqlite` first ([`CommitOrder::RecordsFirst`]) can
/// leave: a keyed session whose account has no row gets one, with the
/// session's label, as the write would have created it; and the sessions of
/// an account whose label differs from the account's (a label rewrite
/// committed in `history.sqlite` only) take the account's label again, so
/// that every keyed session's label is its account's (spec
/// `Chat-History-Sync-State.md` §4.1.3). A missing sync row is the
/// seeding's to restore, which runs before this. What a crash in the
/// open-time steps' own commits ([`CommitOrder::StateFirst`]) leaves, a
/// loser beside its winner, is the duplicate merge's to finish, which runs
/// before both.
async fn repair_in(
    state: &mut AnyConnection,
    records: &mut AnyConnection,
    scope: &HistoryScope,
    now: chrono::DateTime<chrono::Utc>,
) -> ChatHistoryResult<OpenRepairReport> {
    let mut report = OpenRepairReport::default();
    let rows = sqlx::query(&format!(
        "SELECT provider, account_key, MIN(account_email) AS label, \
         COUNT(DISTINCT COALESCE(account_email, '')) AS labels FROM chat_sessions \
         WHERE session_kind = 'chat' AND account_key IS NOT NULL \
         AND provider IN {} GROUP BY provider, account_key ORDER BY provider, account_key",
        crate::chat_history::sync::SYNC_PROVIDERS_SQL
    ))
    .fetch_all(&mut *records)
    .await?;
    for row in &rows {
        let provider: String = row.try_get("provider")?;
        let account_key: String = row.try_get("account_key")?;
        let label: Option<String> = row.try_get("label")?;
        let labels: i64 = row.try_get("labels")?;
        let stored = sqlx::query(
            "SELECT email FROM chat_accounts WHERE provider = ? AND account_key = ? \
             AND org_id = ? AND owner_user_id = ?",
        )
        .bind(&provider)
        .bind(&account_key)
        .bind_scope(scope)
        .fetch_optional(&mut *state)
        .await?;
        let email: Option<String> = match stored {
            Some(row) => row.try_get("email")?,
            None => {
                report.accounts_restored += 1;
                ensure_account_row_in(state, scope, &provider, &account_key, label.as_deref(), now)
                    .await?
            }
        };
        let Some(email) = email else {
            continue;
        };
        if labels > 1 || label.as_deref() != Some(email.as_str()) {
            report.labels_restored += 1;
            rewrite_account_labels(
                &mut RecordConn::Paged(&mut *records),
                state,
                &provider,
                &account_key,
                &email,
            )
            .await?;
        }
    }
    Ok(report)
}

#[cfg(test)]
tokio::task_local! {
    /// Test seam: while the task runs in a scope of this set to `true`, the
    /// next [`commit_both`] of two files rolls the second transaction back
    /// after the first one committed and fails, as a crash between the two
    /// commits leaves the files. One-shot.
    static CRASH_AFTER_FIRST_COMMIT: std::cell::Cell<bool>;
}

/// Whether the test seam asks this [`commit_both`] to crash after its first
/// commit (and disarms it).
#[cfg(test)]
fn crash_after_first_commit() -> bool {
    CRASH_AFTER_FIRST_COMMIT.try_with(|armed| armed.replace(false)).unwrap_or(false)
}

#[cfg(not(test))]
const fn crash_after_first_commit() -> bool {
    false
}

/// The error the test seam's crash returns.
fn injected_crash() -> ChatHistoryError {
    ChatHistoryError::Database(sqlx::Error::Io(std::io::Error::other(
        "injected crash between the two files' commits",
    )))
}

#[cfg(test)]
#[path = "fts_sessions_tests.rs"]
mod tests;
