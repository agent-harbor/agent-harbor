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
//! - **search** finds its candidates with the tokens the SDS8 blind index
//!   keys (`chat_session_tokens`, the same tokens in the clear inside the
//!   encrypted file), and ranks them with the same function, so the hits and
//!   scores are the same;
//! - each write also keeps the session's `llm-chat-history` or
//!   `session-history` conversation (`transcript_of`) in `conversations`, so
//!   the [`super::HistoryStore`] reads of Agent Harbor's own sources see what
//!   the SDS8 store derives from `chat_sessions`.
//!
//! One difference is not observable through the seam and is recorded in the
//! spec: a keyed write commits `history.sqlite` and then `daemon.sqlite`, two
//! files, so a crash between the two commits leaves the record without its
//! account or sync row; the next write of the session restores both.

use std::collections::BTreeSet;

use sha2::{Digest as _, Sha256};
use sqlx::any::AnyRow;
use sqlx::{AnyConnection, Row as _};

use super::fts_store::Fts5HistoryStore;
use super::sessions::{ChatSessionRecord, ChatSessionStore, SESSION_COLUMNS};
use super::transcript_of;
use crate::chat_history::sync::{
    SyncWriteMode, WriteIdentity, ensure_account_row_in, resolve_write_target_in,
    unmatched_write_collides, update_sync_after_write, write_is_keyed,
};
use crate::chat_history::{
    BindHistoryScope as _, ChatHistoryError, ChatHistoryResult, ChatOriginFilter, ChatSearchHit,
    ChatSearchQuery, ChatSessionSummary, ChatSourceCapture, ChatStorageTotals,
    DecryptedChatSession, HistoryScope, ImmediateTx, ListingFilter, SearchProbes, SessionColumns,
    SessionKind, SessionKindFilter, UpsertChatSessionRequest, classify_upsert, compress_framed,
    decompress_framed, for_each_session_token, format_chat_timestamp, kept_identity,
    listing_fetch_limit, normalize_chat_timestamp, origin_columns, select_listed, summary_of,
};

/// The source-capture column of `history.sqlite`'s `chat_sessions`.
const SOURCE_COLUMN: &str = "source_frame";

/// The plaintext tokens of a session, as the SDS8 blind index keys them.
fn session_tokens(
    payload: &crate::chat_history::ChatConversationPayload,
) -> BTreeSet<(i32, String)> {
    let mut tokens = BTreeSet::new();
    for_each_session_token(
        &payload.title,
        payload.turns.iter().map(|turn| turn.content.as_str()),
        |kind, token| {
            tokens.insert((kind.as_i32(), token.to_string()));
        },
    );
    tokens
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
    /// The store with the chat history's sync state attached: `pool` is
    /// `daemon.sqlite`'s, whose schema
    /// ([`crate::chat_history::EncryptedChatHistoryStore::ensure_schema`]) is
    /// in place. A keyed session (a chat of a backfill provider) can only be
    /// written, and an alias only resolved, with the sync state attached.
    ///
    /// # Errors
    ///
    /// The database error when the backend cannot be determined.
    pub async fn with_sync_state(mut self, pool: sqlx::AnyPool) -> ChatHistoryResult<Self> {
        let postgres = crate::db_time::backend_is_postgres(&pool).await?;
        self.scope = HistoryScope::single_user().stored_for(postgres);
        self.sync_state = Some(pool);
        Ok(self)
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
        let row = match (conn, &self.sync_state) {
            (Some(conn), _) => statement.fetch_optional(conn).await?,
            (None, Some(pool)) => statement.fetch_optional(pool).await?,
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
    async fn session_exact_in(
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

    /// Replace the search tokens of `session_id`.
    async fn write_tokens_in(
        conn: &mut AnyConnection,
        session_id: &str,
        tokens: &BTreeSet<(i32, String)>,
    ) -> ChatHistoryResult<()> {
        sqlx::query("DELETE FROM chat_session_tokens WHERE session_id = ?")
            .bind(session_id)
            .execute(&mut *conn)
            .await?;
        for (kind, token) in tokens {
            sqlx::query(
                "INSERT OR IGNORE INTO chat_session_tokens (token, token_kind, session_id) \
                 VALUES (?, ?, ?)",
            )
            .bind(token.as_str())
            .bind(*kind)
            .bind(session_id)
            .execute(&mut *conn)
            .await?;
        }
        Ok(())
    }

    /// Keep the session's conversation (an own source of the conversation
    /// model) in step with its record: the transcript the SDS8 store derives
    /// from the same session.
    async fn refresh_conversation_in(
        conn: &mut AnyConnection,
        session_id: &str,
    ) -> ChatHistoryResult<()> {
        let Some(session) = Self::session_exact_in(conn, session_id).await? else {
            return Ok(());
        };
        Self::upsert_in(conn, &transcript_of(session))
            .await
            .map_err(|error| match error {
                super::HistoryError::Store(inner) => inner,
                other => ChatHistoryError::InvalidArgument(other.to_string()),
            })
    }

    /// The upsert of [`ChatSessionStore::upsert_session`] on the open
    /// `history.sqlite` transaction `conn` and, for a session with an
    /// account, the open sync-state transaction `state`.
    async fn upsert_session_in(
        &self,
        conn: &mut AnyConnection,
        mut state: Option<&mut AnyConnection>,
        req: &UpsertChatSessionRequest,
    ) -> ChatHistoryResult<String> {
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
        .bind(content_hash(&payload_json))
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
        Self::write_tokens_in(conn, &session_id, &session_tokens(&req.payload)).await?;
        Self::refresh_conversation_in(conn, &session_id).await?;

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
                &SyncWriteMode::Generic,
                &req.provider,
                conversation,
                &session_id,
                key,
                had_source || req.source.is_some(),
                req.payload.turns.len(),
            )
            .await?;
        }
        Ok(session_id)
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
                    source_uncompressed_bytes, source_compressed_bytes, account_key
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?,
                          ?, ?, ?, ?, ?, ?)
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
            .execute(&mut *conn)
            .await?;
            if done.rows_affected() == 0 {
                return Ok(false);
            }
            Self::write_tokens_in(conn, &columns.session_id, &session_tokens(&record.payload))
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

    /// The sessions holding every token of `tokens` of `kind`.
    async fn intersect_tokens(
        &self,
        tokens: &[String],
        kind: i32,
    ) -> ChatHistoryResult<BTreeSet<String>> {
        let mut intersection: Option<BTreeSet<String>> = None;
        for token in tokens {
            let rows = sqlx::query(
                "SELECT session_id FROM chat_session_tokens WHERE token = ? AND token_kind = ?",
            )
            .bind(token.as_str())
            .bind(kind)
            .fetch_all(&self.pool)
            .await?;
            let set: BTreeSet<String> = rows
                .into_iter()
                .filter_map(|r| r.try_get::<String, _>("session_id").ok())
                .collect();
            intersection = Some(match intersection {
                None => set,
                Some(prev) => prev.intersection(&set).cloned().collect(),
            });
            if intersection.as_ref().is_some_and(BTreeSet::is_empty) {
                break;
            }
        }
        Ok(intersection.unwrap_or_default())
    }
}

#[async_trait::async_trait]
impl ChatSessionStore for Fts5HistoryStore {
    fn scope(&self) -> &HistoryScope {
        &self.scope
    }

    async fn upsert_session(&self, req: &UpsertChatSessionRequest) -> ChatHistoryResult<String> {
        // The sync state's write lock is taken first and released last, so
        // two writers always take the two files' locks in the same order.
        let mut state_tx = match (&req.account, &self.sync_state) {
            (Some(_), Some(pool)) => Some(ImmediateTx::begin(pool).await?),
            _ => None,
        };
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let result = self
            .upsert_session_in(tx.conn(), state_tx.as_mut().map(ImmediateTx::conn), req)
            .await;
        let committed = tx.finish(result).await;
        match (committed, state_tx) {
            (Ok(id), Some(state)) => state.commit().await.map(|()| id),
            (Ok(id), None) => Ok(id),
            (Err(error), Some(state)) => {
                state.rollback().await;
                Err(error)
            }
            (Err(error), None) => Err(error),
        }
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
            "SELECT {SESSION_COLUMNS}, summary_frame, payload_frame FROM chat_sessions \
             ORDER BY updated_at DESC LIMIT ?"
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
        use crate::chat_history::BlindTokenKind;
        let mut candidate_ids: BTreeSet<String> = BTreeSet::new();
        if !probes.word_tokens.is_empty() {
            candidate_ids.extend(
                self.intersect_tokens(&probes.word_tokens, BlindTokenKind::Word.as_i32())
                    .await?,
            );
        }
        if !probes.trigram_tokens.is_empty() {
            candidate_ids.extend(
                self.intersect_tokens(&probes.trigram_tokens, BlindTokenKind::Trigram.as_i32())
                    .await?,
            );
        }
        if candidate_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut candidates = Vec::new();
        for session_id in &candidate_ids {
            if let Some(session) = ChatSessionStore::get_session(self, session_id).await? {
                candidates.push(session);
            }
        }
        Ok(probes.rank(candidates, query, kind_filter))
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
}
