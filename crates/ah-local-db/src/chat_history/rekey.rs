// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The automatic re-key of an account whose email changed at the provider
//! (HBR7, §4.1.2 of
//! [`specs/Chat-History-Sync-State.md`](../../../../specs/Chat-History-Sync-State.md)).
//!
//! The account key is `email:<lowercased email>` (§4.1), so an account whose
//! email changes would become a second account. ChatGPT and Claude report a
//! stable user id, recorded in `chat_sync_accounts.provider_user_id`. When a
//! sweep's session reports user id `U` with email `N`, and `U` is recorded
//! under exactly one other key `KO` (old email `O`) with no other user id
//! under `KO` or under `KN = email:N`, the store moves the account's rows from
//! `KO` to `KN` in one `BEGIN IMMEDIATE` transaction:
//!
//! 1. every chat session of the provider under `O`: the `account_email`
//!    column, and the sealed payload's `extra_metadata.account_email`, since
//!    a decrypted session reads the sealed value before the column; the
//!    payload is sealed again under the same session id, origin, provider and
//!    schema version (none of which the AAD changes), with its
//!    `content_hash` and sizes recomputed;
//! 2. the sync rows of `KO`, their envelopes sealed again under `KN`'s key
//!    and AAD; a collision with a `KN` row keeps the `KN` row, moves the
//!    listing rows onto it (they are listings of the same account) and merges
//!    the sessions by §6.3, and the §6.3 detection runs again for every group
//!    a moved session belongs to;
//! 3. the account rows, 4. the throttle row, 5. the per-profile
//!    `last_account_email`, and 7. one `chat_account_rekeys` row.
//!
//! The conditions are read again under the write lock: another sweep of the
//! same account may have re-keyed it between the caller's check and the lock.
//! The re-key is a function of the store's contents, so it runs at most once
//! per email change, and a crash before `COMMIT` leaves the store as it was.
//!
//! This is not the HBR6 adoption of a row of the unknown account `''`
//! (`rekey_sync_row`, §6.2), which deletes the adopted row's listing rows on a
//! collision; that path is unchanged.

use std::cmp::Ordering;
use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{AnyConnection, Row};

use super::sync::{
    BARE_CONVERSATION_ID_SQL, CANDIDATE_COLUMNS, ImmediateTx, candidate_from_row, canonical_now,
    delete_sync_row, drop_fts_snapshots, email_of_account_key, envelope_aad, load_candidates,
    load_sync_row, merge_set, merge_sets, normalized_email, sync_key_of_session, time_cmp,
};
use super::{
    ChatAeadCipher, ChatConversationPayload, ChatHistoryError, ChatHistoryResult,
    EncryptedChatHistoryStore, build_session_aad, compress_and_encrypt_bytes,
    decrypt_and_decompress_bytes, hmac_sha256,
};

/// The record of each automatic re-key (§4.1.2 step 7). An added table only,
/// created by `ensure_schema`, so an older release ignores it.
pub(super) const REKEY_SCHEMA_STATEMENT: &str = r#"
    CREATE TABLE IF NOT EXISTS chat_account_rekeys (
        provider              TEXT NOT NULL,
        from_account_key      TEXT NOT NULL,
        to_account_key        TEXT NOT NULL,
        provider_user_id      TEXT NOT NULL,
        rekeyed_at            TEXT NOT NULL,
        profile_name          TEXT NOT NULL,
        sessions_moved        INTEGER NOT NULL,
        conversations_moved   INTEGER NOT NULL,
        sessions_merged       INTEGER NOT NULL,
        PRIMARY KEY (provider, from_account_key, rekeyed_at)
    ) WITHOUT ROWID
"#;

/// Why an email change cannot be re-keyed automatically: the condition of
/// §4.1.2 "The match is unambiguous" that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RekeyAmbiguity {
    /// Condition 2: the user id is recorded under several account keys.
    UserIdUnderSeveralKeys { account_keys: Vec<String> },
    /// Condition 3: the old key is also recorded for another user id, so its
    /// rows may hold two accounts' conversations.
    OldKeyHasAnotherUserId { old_account_key: String },
    /// Condition 4: the new key is recorded for another user id, so the new
    /// email already names another account in this store.
    NewKeyHasAnotherUserId { old_account_key: String },
}

impl RekeyAmbiguity {
    /// The old account key the change is from, when there is exactly one.
    pub fn old_account_key(&self) -> Option<&str> {
        match self {
            Self::UserIdUnderSeveralKeys { .. } => None,
            Self::OldKeyHasAnotherUserId { old_account_key }
            | Self::NewKeyHasAnotherUserId { old_account_key } => Some(old_account_key),
        }
    }

    /// The failed condition, in words, for the sweep's message.
    pub fn describe(&self) -> String {
        let email = |key: &str| email_of_account_key(key).unwrap_or(key).to_string();
        match self {
            Self::UserIdUnderSeveralKeys { account_keys } => format!(
                "the provider user id is recorded under more than one email ({})",
                account_keys.iter().map(|k| email(k)).collect::<Vec<_>>().join(", ")
            ),
            Self::OldKeyHasAnotherUserId { old_account_key } => format!(
                "{} is also recorded for another provider user id, so its conversations may \
                 belong to two accounts",
                email(old_account_key)
            ),
            Self::NewKeyHasAnotherUserId { .. } => "the new email is already recorded for \
                 another provider user id in this store"
                .to_string(),
        }
    }
}

/// What the store records for a session's reported user id and email
/// (§4.1.2 "When it runs").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountEmailChange {
    /// The user id is recorded under no key, or only under the new one.
    Unchanged,
    /// Recorded only under `from_account_key`, unambiguously: re-key it.
    Rekey { from_account_key: String },
    /// Recorded elsewhere, but a condition does not hold.
    Ambiguous(RekeyAmbiguity),
}

/// One row of `chat_account_rekeys`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountRekeyRecord {
    pub provider: String,
    pub from_account_key: String,
    pub to_account_key: String,
    pub provider_user_id: String,
    /// Canonical UTC (§4.5).
    pub rekeyed_at: String,
    /// The profile whose sweep re-keyed.
    pub profile_name: String,
    /// Chat sessions whose email moved (step 1).
    pub sessions_moved: u64,
    /// Sync rows of the old key re-keyed or joined to a row of the new key (step 2).
    pub conversations_moved: u64,
    /// Sessions removed by step 2's merges.
    pub sessions_merged: u64,
}

impl AccountRekeyRecord {
    /// The old email (`from_account_key` without its `email:` prefix).
    pub fn from_email(&self) -> &str {
        email_of_account_key(&self.from_account_key).unwrap_or(&self.from_account_key)
    }

    /// The new email.
    pub fn to_email(&self) -> &str {
        email_of_account_key(&self.to_account_key).unwrap_or(&self.to_account_key)
    }
}

/// A committed re-key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountRekeyOutcome {
    pub record: AccountRekeyRecord,
    /// The profiles the store tied to the account before the move: they
    /// listed the old key, or their `last_account_email` for the provider was
    /// the old email (§4.1.2 "After the commit"). Sorted.
    pub tied_profiles: Vec<String>,
}

/// What [`EncryptedChatHistoryStore::rekey_account`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountRekeyResult {
    /// Nothing to move (another sweep re-keyed it first, or nothing is
    /// recorded for the user id); nothing was written.
    Unchanged,
    Rekeyed(AccountRekeyOutcome),
    /// A condition no longer holds under the lock; nothing was written.
    Ambiguous(RekeyAmbiguity),
}

/// What one re-key asks for.
#[derive(Debug, Clone, Copy)]
pub struct AccountRekeyRequest<'a> {
    pub provider: &'a str,
    /// `U`, as the session reported it.
    pub provider_user_id: &'a str,
    /// `N`, as the session reported it (lowercased here).
    pub new_email: &'a str,
    /// The profile whose sweep re-keys (for the record).
    pub profile_name: &'a str,
    pub now: DateTime<Utc>,
}

/// The distinct non-null user ids recorded under `(provider, key)` other than `user_id`.
async fn other_user_ids(
    conn: &mut AnyConnection,
    provider: &str,
    account_key: &str,
    user_id: &str,
) -> ChatHistoryResult<bool> {
    let row = sqlx::query(
        "SELECT 1 FROM chat_sync_accounts WHERE provider = ? AND account_key = ? \
         AND provider_user_id IS NOT NULL AND provider_user_id <> ? LIMIT 1",
    )
    .bind(provider)
    .bind(account_key)
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(row.is_some())
}

/// §4.1.2 "When it runs" and conditions 2 to 4, on one connection (the
/// caller's pool for the check, the transaction's for the re-check).
async fn classify_in(
    conn: &mut AnyConnection,
    provider: &str,
    user_id: &str,
    new_key: &str,
) -> ChatHistoryResult<AccountEmailChange> {
    let keys: Vec<String> = sqlx::query(
        "SELECT DISTINCT account_key FROM chat_sync_accounts \
         WHERE provider = ? AND provider_user_id = ? ORDER BY account_key",
    )
    .bind(provider)
    .bind(user_id)
    .fetch_all(&mut *conn)
    .await?
    .iter()
    .map(|r| r.try_get("account_key"))
    .collect::<Result<_, _>>()?;
    if keys.is_empty() || (keys.len() == 1 && keys[0] == new_key) {
        return Ok(AccountEmailChange::Unchanged);
    }
    if keys.len() > 1 {
        return Ok(AccountEmailChange::Ambiguous(
            RekeyAmbiguity::UserIdUnderSeveralKeys { account_keys: keys },
        ));
    }
    let old_key = keys.into_iter().next().unwrap_or_default();
    if email_of_account_key(&old_key).is_none() {
        // A row of the unknown account never records a user id (a sweep
        // without an email writes nothing, §4.1); never move it.
        return Ok(AccountEmailChange::Ambiguous(
            RekeyAmbiguity::UserIdUnderSeveralKeys {
                account_keys: vec![old_key],
            },
        ));
    }
    if other_user_ids(conn, provider, &old_key, user_id).await? {
        return Ok(AccountEmailChange::Ambiguous(
            RekeyAmbiguity::OldKeyHasAnotherUserId {
                old_account_key: old_key,
            },
        ));
    }
    if other_user_ids(conn, provider, new_key, user_id).await? {
        return Ok(AccountEmailChange::Ambiguous(
            RekeyAmbiguity::NewKeyHasAnotherUserId {
                old_account_key: old_key,
            },
        ));
    }
    Ok(AccountEmailChange::Rekey {
        from_account_key: old_key,
    })
}

/// The later of two optional times (§4.5 comparison; `None` is earliest).
fn later_of(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if time_cmp(&b, &a) == Ordering::Greater {
            b
        } else {
            a
        }),
        (a, b) => a.or(b),
    }
}

/// The earlier of two watermarks, or `None` when either is `None`: a lower
/// watermark only makes the next listing go further (§5.2), a higher one
/// could skip a change (§4.1.2 step 3).
fn earlier_watermark(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if time_cmp(&b, &a) == Ordering::Less {
            b
        } else {
            a
        }),
        _ => None,
    }
}

/// The counts the transaction accumulates for the record.
#[derive(Default)]
struct Moved {
    sessions: u64,
    conversations: u64,
    merged: u64,
    /// `(bare conversation id)` of every moved session and sync row, for the
    /// §6.3 detection that runs again.
    groups: BTreeSet<String>,
}

impl EncryptedChatHistoryStore {
    /// §4.1.2 "When it runs": whether the user id `U` a session reported with
    /// the account key `new_key` is an email change, and whether it can be
    /// re-keyed. Read-only; [`Self::rekey_account`] checks again under the
    /// write lock.
    pub async fn account_email_change(
        &self,
        provider: &str,
        provider_user_id: &str,
        new_key: &str,
    ) -> ChatHistoryResult<AccountEmailChange> {
        let mut conn = self.pool.acquire().await?;
        classify_in(&mut conn, provider, provider_user_id, new_key).await
    }

    /// Re-key the account of `request.provider_user_id` to `request.new_email`
    /// (§4.1.2 "What moves"), in one `BEGIN IMMEDIATE` transaction that reads
    /// the conditions again first. A payload that does not open fails the
    /// re-key, and the transaction is rolled back.
    pub async fn rekey_account(
        &self,
        request: &AccountRekeyRequest<'_>,
    ) -> ChatHistoryResult<AccountRekeyResult> {
        let Some(new_email) = normalized_email(Some(request.new_email)) else {
            return Err(ChatHistoryError::InvalidArgument(
                "an account re-key needs the new email".to_string(),
            ));
        };
        let mut tx = ImmediateTx::begin(&self.pool).await?;
        let result = self.rekey_in(tx.conn(), request, &new_email).await;
        match result {
            Ok(AccountRekeyResult::Rekeyed(outcome)) => {
                tx.commit().await?;
                Ok(AccountRekeyResult::Rekeyed(outcome))
            }
            // Nothing was written; end the transaction without a commit.
            Ok(other) => {
                tx.rollback().await;
                Ok(other)
            }
            Err(err) => {
                tx.rollback().await;
                Err(err)
            }
        }
    }

    /// Every recorded re-key (`chat_account_rekeys`), newest first.
    pub async fn list_account_rekeys(&self) -> ChatHistoryResult<Vec<AccountRekeyRecord>> {
        let rows = sqlx::query(
            "SELECT provider, from_account_key, to_account_key, provider_user_id, rekeyed_at, \
             profile_name, sessions_moved, conversations_moved, sessions_merged \
             FROM chat_account_rekeys ORDER BY rekeyed_at DESC, provider, from_account_key",
        )
        .fetch_all(&self.pool)
        .await?;
        let count = |row: &sqlx::any::AnyRow, column: &str| -> ChatHistoryResult<u64> {
            Ok(u64::try_from(row.try_get::<i64, _>(column)?).unwrap_or(0))
        };
        rows.iter()
            .map(|row| {
                Ok(AccountRekeyRecord {
                    provider: row.try_get("provider")?,
                    from_account_key: row.try_get("from_account_key")?,
                    to_account_key: row.try_get("to_account_key")?,
                    provider_user_id: row.try_get("provider_user_id")?,
                    rekeyed_at: row.try_get("rekeyed_at")?,
                    profile_name: row.try_get("profile_name")?,
                    sessions_moved: count(row, "sessions_moved")?,
                    conversations_moved: count(row, "conversations_moved")?,
                    sessions_merged: count(row, "sessions_merged")?,
                })
            })
            .collect()
    }

    async fn rekey_in(
        &self,
        conn: &mut AnyConnection,
        request: &AccountRekeyRequest<'_>,
        new_email: &str,
    ) -> ChatHistoryResult<AccountRekeyResult> {
        let provider = request.provider;
        let user_id = request.provider_user_id;
        let new_key = format!("email:{new_email}");
        let old_key = match classify_in(conn, provider, user_id, &new_key).await? {
            AccountEmailChange::Unchanged => return Ok(AccountRekeyResult::Unchanged),
            AccountEmailChange::Ambiguous(why) => return Ok(AccountRekeyResult::Ambiguous(why)),
            AccountEmailChange::Rekey { from_account_key } => from_account_key,
        };
        let old_email = email_of_account_key(&old_key).unwrap_or_default().to_string();

        // The profiles the store ties to the account, read before anything
        // moves (§4.1.2 "After the commit").
        let tied_profiles: Vec<String> = sqlx::query(
            "SELECT profile_name FROM chat_sync_listings WHERE provider = ? AND account_key = ? \
             UNION SELECT profile_name FROM chat_backfill_cursors \
             WHERE provider = ? AND lower(last_account_email) = ? ORDER BY profile_name",
        )
        .bind(provider)
        .bind(&old_key)
        .bind(provider)
        .bind(&old_email)
        .fetch_all(&mut *conn)
        .await?
        .iter()
        .map(|r| r.try_get("profile_name"))
        .collect::<Result<_, _>>()?;

        let mut moved = Moved::default();
        self.move_sessions(conn, provider, &old_email, new_email, &mut moved).await?;
        self.move_sync_rows(conn, provider, &old_key, &new_key, request.now, &mut moved)
            .await?;
        let merged_again =
            detect_and_merge(conn, provider, &new_key, &moved.groups, request.now).await?;
        moved.merged += merged_again;
        if moved.merged > 0 {
            drop_fts_snapshots(conn).await?;
        }
        move_account_rows(conn, provider, &old_key, &new_key, user_id).await?;
        move_throttle_row(conn, provider, &old_key, &new_key).await?;
        // Step 5: per-profile outcomes (§7.1 attributes profiles by them).
        sqlx::query(
            "UPDATE chat_backfill_cursors SET last_account_email = ? \
             WHERE provider = ? AND lower(last_account_email) = ?",
        )
        .bind(new_email)
        .bind(provider)
        .bind(&old_email)
        .execute(&mut *conn)
        .await?;

        // Step 7: the record.
        let record = AccountRekeyRecord {
            provider: provider.to_string(),
            from_account_key: old_key,
            to_account_key: new_key,
            provider_user_id: user_id.to_string(),
            rekeyed_at: canonical_now(request.now),
            profile_name: request.profile_name.to_string(),
            sessions_moved: moved.sessions,
            conversations_moved: moved.conversations,
            sessions_merged: moved.merged,
        };
        sqlx::query(
            "INSERT INTO chat_account_rekeys (provider, from_account_key, to_account_key, \
             provider_user_id, rekeyed_at, profile_name, sessions_moved, conversations_moved, \
             sessions_merged) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&record.provider)
        .bind(&record.from_account_key)
        .bind(&record.to_account_key)
        .bind(&record.provider_user_id)
        .bind(&record.rekeyed_at)
        .bind(&record.profile_name)
        .bind(i64::try_from(record.sessions_moved).unwrap_or(i64::MAX))
        .bind(i64::try_from(record.conversations_moved).unwrap_or(i64::MAX))
        .bind(i64::try_from(record.sessions_merged).unwrap_or(i64::MAX))
        .execute(&mut *conn)
        .await?;
        tracing::info!(
            provider,
            sessions_moved = record.sessions_moved,
            conversations_moved = record.conversations_moved,
            sessions_merged = record.sessions_merged,
            "chat history: re-keyed an account whose email changed"
        );
        Ok(AccountRekeyResult::Rekeyed(AccountRekeyOutcome {
            record,
            tied_profiles,
        }))
    }

    /// Step 1: every chat session of `provider` under `old_email` gets
    /// `new_email`, in the column and in its sealed payload.
    async fn move_sessions(
        &self,
        conn: &mut AnyConnection,
        provider: &str,
        old_email: &str,
        new_email: &str,
        moved: &mut Moved,
    ) -> ChatHistoryResult<()> {
        let rows = sqlx::query(&format!(
            "SELECT session_id, provider, origin_kind, aead_alg, schema_version, \
             encrypted_payload_blob, provider_conversation_id, {BARE_CONVERSATION_ID_SQL} AS bare_id \
             FROM chat_sessions WHERE session_kind = 'chat' AND provider = ? \
             AND lower(account_email) = ? ORDER BY session_id"
        ))
        .bind(provider)
        .bind(old_email)
        .fetch_all(&mut *conn)
        .await?;
        for row in &rows {
            let session_id: String = row.try_get("session_id")?;
            let origin_kind: String = row.try_get("origin_kind")?;
            let aead_alg: String = row.try_get("aead_alg")?;
            let schema_version: i64 = row.try_get("schema_version")?;
            let blob: Vec<u8> = row.try_get("encrypted_payload_blob")?;
            let conversation: Option<String> = row.try_get("provider_conversation_id")?;
            if conversation.is_some() {
                moved.groups.insert(row.try_get("bare_id")?);
            }
            let cipher = ChatAeadCipher::parse(&aead_alg).ok_or_else(|| {
                ChatHistoryError::InvalidFraming(format!("unknown aead_alg '{aead_alg}'"))
            })?;
            let schema_version = u32::try_from(schema_version).map_err(|_| {
                ChatHistoryError::InvalidFraming(format!("bad schema_version {schema_version}"))
            })?;
            // The AAD binds the role, session id, origin, provider and schema
            // version; neither the email nor the account key, so sealing again
            // under it is the same binding.
            let dek = self.keys.conversation_dek(&session_id);
            let aad = build_session_aad(
                "payload",
                &session_id,
                &origin_kind,
                provider,
                schema_version,
            );
            let plain = decrypt_and_decompress_bytes(&dek, &blob, &aad)?;
            let mut payload: ChatConversationPayload = serde_json::from_slice(&plain)?;
            let reseal = match payload.extra_metadata.get_mut("account_email") {
                Some(email) => {
                    *email = new_email.to_string();
                    true
                }
                None => false,
            };
            if reseal {
                // As `upsert_session` computes them: the hash over the
                // serialized payload, the uncompressed size, and the zstd
                // frame's size.
                let json = serde_json::to_vec(&payload)?;
                let content_hash = hmac_sha256(self.keys.payload_aead_key().as_bytes(), &json);
                let (sealed, compressed) = compress_and_encrypt_bytes(cipher, &dek, &json, &aad)?;
                sqlx::query(
                    "UPDATE chat_sessions SET account_email = ?, encrypted_payload_blob = ?, \
                     content_hash = ?, uncompressed_bytes = ?, compressed_bytes = ? \
                     WHERE session_id = ?",
                )
                .bind(new_email)
                .bind(&sealed)
                .bind(&content_hash[..])
                .bind(i64::try_from(json.len()).unwrap_or(i64::MAX))
                .bind(i64::try_from(compressed).unwrap_or(i64::MAX))
                .bind(&session_id)
                .execute(&mut *conn)
                .await?;
            } else {
                // The payload names no email; the column is what a decrypted
                // session reads (`decrypt_session_row`).
                sqlx::query("UPDATE chat_sessions SET account_email = ? WHERE session_id = ?")
                    .bind(new_email)
                    .bind(&session_id)
                    .execute(&mut *conn)
                    .await?;
            }
            moved.sessions += 1;
        }
        Ok(())
    }

    /// The envelope of `(provider, from_key, id)` sealed again under
    /// `to_key`'s key and AAD; `None` when it does not open (the next listing
    /// that names the conversation writes it again).
    fn reseal_envelope(
        &self,
        provider: &str,
        from_key: &str,
        to_key: &str,
        id: &str,
        blob: &[u8],
    ) -> Option<Vec<u8>> {
        let from = self.envelope_key(provider, from_key, id);
        let plain =
            decrypt_and_decompress_bytes(&from, blob, &envelope_aad(provider, from_key, id))
                .ok()?;
        let to = self.envelope_key(provider, to_key, id);
        compress_and_encrypt_bytes(
            ChatAeadCipher::Aes256Gcm,
            &to,
            &plain,
            &envelope_aad(provider, to_key, id),
        )
        .ok()
        .map(|(sealed, _)| sealed)
    }

    /// Step 2: the sync rows of `(provider, old_key)`.
    async fn move_sync_rows(
        &self,
        conn: &mut AnyConnection,
        provider: &str,
        old_key: &str,
        new_key: &str,
        now: DateTime<Utc>,
        moved: &mut Moved,
    ) -> ChatHistoryResult<()> {
        let rows = sqlx::query(
            "SELECT provider_conversation_id, encrypted_envelope_blob FROM chat_sync_conversations \
             WHERE provider = ? AND account_key = ? ORDER BY provider_conversation_id",
        )
        .bind(provider)
        .bind(old_key)
        .fetch_all(&mut *conn)
        .await?;
        for row in &rows {
            let id: String = row.try_get("provider_conversation_id")?;
            let envelope: Option<Vec<u8>> = row.try_get("encrypted_envelope_blob")?;
            moved.groups.insert(id.clone());
            moved.conversations += 1;
            if load_sync_row(conn, provider, new_key, &id).await?.is_none() {
                let resealed = envelope
                    .as_deref()
                    .and_then(|blob| self.reseal_envelope(provider, old_key, new_key, &id, blob));
                sqlx::query(
                    "UPDATE chat_sync_conversations SET account_key = ?, encrypted_envelope_blob = ? \
                     WHERE provider = ? AND account_key = ? AND provider_conversation_id = ?",
                )
                .bind(new_key)
                .bind(&resealed)
                .bind(provider)
                .bind(old_key)
                .bind(&id)
                .execute(&mut *conn)
                .await?;
                // Explicitly: the cascade applies only when foreign keys are enforced.
                sqlx::query(
                    "UPDATE chat_sync_listings SET account_key = ? \
                     WHERE provider = ? AND account_key = ? AND provider_conversation_id = ?",
                )
                .bind(new_key)
                .bind(provider)
                .bind(old_key)
                .bind(&id)
                .execute(&mut *conn)
                .await?;
                continue;
            }
            moved.merged += join_colliding_row(conn, provider, old_key, new_key, &id, now).await?;
        }
        Ok(())
    }
}

/// A collision (§4.1.2 step 2): `(provider, new_key, id)` exists. It is kept,
/// with its envelope and context; the old row's listing rows move onto it
/// (for one (profile, context), the later `last_listed_at` wins, with its
/// rank); the old row is deleted; its session is taken over or merged by
/// §6.3. Returns the sessions the merge removed.
async fn join_colliding_row(
    conn: &mut AnyConnection,
    provider: &str,
    old_key: &str,
    new_key: &str,
    id: &str,
    now: DateTime<Utc>,
) -> ChatHistoryResult<u64> {
    let (Some(from), Some(to)) = (
        load_sync_row(conn, provider, old_key, id).await?,
        load_sync_row(conn, provider, new_key, id).await?,
    ) else {
        return Ok(0);
    };
    let listings = sqlx::query(
        "SELECT profile_name, account_context, context_rank, last_listed_at FROM chat_sync_listings \
         WHERE provider = ? AND account_key = ? AND provider_conversation_id = ?",
    )
    .bind(provider)
    .bind(old_key)
    .bind(id)
    .fetch_all(&mut *conn)
    .await?;
    for listing in &listings {
        let profile: String = listing.try_get("profile_name")?;
        let context: String = listing.try_get("account_context")?;
        let rank: i64 = listing.try_get("context_rank")?;
        let listed_at: String = listing.try_get("last_listed_at")?;
        let kept = sqlx::query(
            "SELECT last_listed_at FROM chat_sync_listings WHERE provider = ? AND account_key = ? \
             AND provider_conversation_id = ? AND profile_name = ? AND account_context = ?",
        )
        .bind(provider)
        .bind(new_key)
        .bind(id)
        .bind(&profile)
        .bind(&context)
        .fetch_optional(&mut *conn)
        .await?;
        match kept {
            None => {
                sqlx::query(
                    "INSERT INTO chat_sync_listings (provider, account_key, provider_conversation_id, \
                     profile_name, account_context, context_rank, last_listed_at) \
                     VALUES (?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(provider)
                .bind(new_key)
                .bind(id)
                .bind(&profile)
                .bind(&context)
                .bind(rank)
                .bind(&listed_at)
                .execute(&mut *conn)
                .await?;
            }
            Some(kept) => {
                let kept_at: String = kept.try_get("last_listed_at")?;
                if time_cmp(&listed_at, &kept_at) == Ordering::Greater {
                    sqlx::query(
                        "UPDATE chat_sync_listings SET context_rank = ?, last_listed_at = ? \
                         WHERE provider = ? AND account_key = ? AND provider_conversation_id = ? \
                         AND profile_name = ? AND account_context = ?",
                    )
                    .bind(rank)
                    .bind(&listed_at)
                    .bind(provider)
                    .bind(new_key)
                    .bind(id)
                    .bind(&profile)
                    .bind(&context)
                    .execute(&mut *conn)
                    .await?;
                }
            }
        }
    }
    // The old row and its listing rows (now copied) go; then its session,
    // as the HBR6 adoption does (`rekey_sync_row`).
    delete_sync_row(conn, provider, old_key, id).await?;
    let mut removed = 0;
    match (from.session_id, to.session_id) {
        (Some(from_session), None) => {
            sqlx::query(
                "UPDATE chat_sync_conversations SET session_id = ?, \
                 body_state = CASE WHEN body_state = 'discovered' THEN ? ELSE body_state END, \
                 fetched_remote_updated_at = COALESCE(fetched_remote_updated_at, ?) \
                 WHERE provider = ? AND account_key = ? AND provider_conversation_id = ?",
            )
            .bind(&from_session)
            .bind(from.body_state.as_str())
            .bind(&from.fetched_remote_updated_at)
            .bind(provider)
            .bind(new_key)
            .bind(id)
            .execute(&mut *conn)
            .await?;
        }
        (Some(from_session), Some(to_session)) if from_session != to_session => {
            let candidates = load_candidates(conn, &[from_session, to_session]).await?;
            let (winner, n) = merge_set(conn, candidates, now).await?;
            removed = n;
            sqlx::query(
                "UPDATE chat_sync_conversations SET session_id = ? \
                 WHERE provider = ? AND account_key = ? AND provider_conversation_id = ?",
            )
            .bind(&winner)
            .bind(provider)
            .bind(new_key)
            .bind(id)
            .execute(&mut *conn)
            .await?;
        }
        _ => {}
    }
    Ok(removed)
}

/// The §6.3 detection again, for every `(provider, conversation id)` group a
/// moved session or row belongs to: email-less sessions that were kept apart
/// while the group held both emails join it now. Where a set holds a session
/// the new key's row links, an email-less member's row of the unknown
/// account `''` (never listed) is dropped first, so the new key's row, with
/// its listings, is the one that links the winner. Returns the sessions
/// removed.
async fn detect_and_merge(
    conn: &mut AnyConnection,
    provider: &str,
    new_key: &str,
    groups: &BTreeSet<String>,
    now: DateTime<Utc>,
) -> ChatHistoryResult<u64> {
    let mut removed = 0;
    for bare_id in groups {
        let rows = sqlx::query(&format!(
            "SELECT {CANDIDATE_COLUMNS}, {BARE_CONVERSATION_ID_SQL} AS bare_id FROM chat_sessions \
             WHERE session_kind = 'chat' AND provider = ? AND provider_conversation_id IS NOT NULL \
             AND {BARE_CONVERSATION_ID_SQL} = ? ORDER BY session_id"
        ))
        .bind(provider)
        .bind(bare_id)
        .fetch_all(&mut *conn)
        .await?;
        if rows.len() < 2 {
            continue;
        }
        let candidates =
            rows.iter().map(candidate_from_row).collect::<ChatHistoryResult<Vec<_>>>()?;
        let (sets, _) = merge_sets(candidates);
        for set in sets {
            if set.len() < 2 {
                continue;
            }
            let mut keyed = false;
            let mut unknown_rows = Vec::new();
            for member in &set {
                match sync_key_of_session(conn, &member.session_id).await? {
                    Some((_, key, _)) if key == new_key => keyed = true,
                    Some((p, key, id)) if key.is_empty() => unknown_rows.push((p, id)),
                    _ => {}
                }
            }
            if keyed {
                for (p, id) in unknown_rows {
                    delete_sync_row(conn, &p, "", &id).await?;
                }
            }
            let (_, n) = merge_set(conn, set, now).await?;
            removed += n;
        }
    }
    Ok(removed)
}

/// Step 3: the account rows of `(provider, old_key)`, per context.
async fn move_account_rows(
    conn: &mut AnyConnection,
    provider: &str,
    old_key: &str,
    new_key: &str,
    user_id: &str,
) -> ChatHistoryResult<()> {
    let olds = sqlx::query(
        "SELECT account_context, watermark, archived_watermark, last_listing_started_at, \
         last_listing_completed_at, last_complete_listing_count, listing_trusted \
         FROM chat_sync_accounts WHERE provider = ? AND account_key = ? ORDER BY account_context",
    )
    .bind(provider)
    .bind(old_key)
    .fetch_all(&mut *conn)
    .await?;
    for old in &olds {
        let context: String = old.try_get("account_context")?;
        let kept = sqlx::query(
            "SELECT watermark, archived_watermark, last_listing_started_at, \
             last_listing_completed_at, last_complete_listing_count, listing_trusted \
             FROM chat_sync_accounts WHERE provider = ? AND account_key = ? AND account_context = ?",
        )
        .bind(provider)
        .bind(new_key)
        .bind(&context)
        .fetch_optional(&mut *conn)
        .await?;
        let Some(kept) = kept else {
            sqlx::query(
                "UPDATE chat_sync_accounts SET account_key = ? \
                 WHERE provider = ? AND account_key = ? AND account_context = ?",
            )
            .bind(new_key)
            .bind(provider)
            .bind(old_key)
            .bind(&context)
            .execute(&mut *conn)
            .await?;
            continue;
        };
        let text = |row: &sqlx::any::AnyRow, c: &str| row.try_get::<Option<String>, _>(c);
        let watermark = earlier_watermark(text(old, "watermark")?, text(&kept, "watermark")?);
        let archived = earlier_watermark(
            text(old, "archived_watermark")?,
            text(&kept, "archived_watermark")?,
        );
        let started = later_of(
            text(old, "last_listing_started_at")?,
            text(&kept, "last_listing_started_at")?,
        );
        let old_completed = text(old, "last_listing_completed_at")?;
        let kept_completed = text(&kept, "last_listing_completed_at")?;
        let old_is_later = match (&old_completed, &kept_completed) {
            (Some(o), Some(k)) => time_cmp(o, k) == Ordering::Greater,
            (Some(_), None) => true,
            _ => false,
        };
        let (completed, count) = if old_is_later {
            (
                old_completed,
                old.try_get::<Option<i64>, _>("last_complete_listing_count")?,
            )
        } else {
            (
                kept_completed,
                kept.try_get::<Option<i64>, _>("last_complete_listing_count")?,
            )
        };
        let trusted = i64::from(
            old.try_get::<i64, _>("listing_trusted")? != 0
                && kept.try_get::<i64, _>("listing_trusted")? != 0,
        );
        sqlx::query(
            "UPDATE chat_sync_accounts SET provider_user_id = ?, watermark = ?, \
             archived_watermark = ?, last_listing_started_at = ?, last_listing_completed_at = ?, \
             last_complete_listing_count = ?, listing_trusted = ? \
             WHERE provider = ? AND account_key = ? AND account_context = ?",
        )
        .bind(user_id)
        .bind(&watermark)
        .bind(&archived)
        .bind(&started)
        .bind(&completed)
        .bind(count)
        .bind(trusted)
        .bind(provider)
        .bind(new_key)
        .bind(&context)
        .execute(&mut *conn)
        .await?;
        sqlx::query(
            "DELETE FROM chat_sync_accounts WHERE provider = ? AND account_key = ? AND account_context = ?",
        )
        .bind(provider)
        .bind(old_key)
        .bind(&context)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// Step 4: the throttle row of `(provider, old_key)`. The provider throttles
/// the account, whatever its email.
async fn move_throttle_row(
    conn: &mut AnyConnection,
    provider: &str,
    old_key: &str,
    new_key: &str,
) -> ChatHistoryResult<()> {
    let select = "SELECT throttled_until, last_outcome, deferred_count, updated_at \
                  FROM chat_sync_account_throttle WHERE provider = ? AND account_key = ?";
    let Some(old) = sqlx::query(select)
        .bind(provider)
        .bind(old_key)
        .fetch_optional(&mut *conn)
        .await?
    else {
        return Ok(());
    };
    let kept = sqlx::query(select)
        .bind(provider)
        .bind(new_key)
        .fetch_optional(&mut *conn)
        .await?;
    let Some(kept) = kept else {
        sqlx::query(
            "UPDATE chat_sync_account_throttle SET account_key = ? WHERE provider = ? AND account_key = ?",
        )
        .bind(new_key)
        .bind(provider)
        .bind(old_key)
        .execute(&mut *conn)
        .await?;
        return Ok(());
    };
    let until = |row: &sqlx::any::AnyRow| row.try_get::<Option<String>, _>("throttled_until");
    let old_until = until(&old)?;
    let kept_until = until(&kept)?;
    let old_wins = match (&old_until, &kept_until) {
        (Some(o), Some(k)) => time_cmp(o, k) == Ordering::Greater,
        (Some(_), None) => true,
        _ => false,
    };
    let updated_at = later_of(
        Some(old.try_get::<String, _>("updated_at")?),
        Some(kept.try_get::<String, _>("updated_at")?),
    );
    let winner = if old_wins { &old } else { &kept };
    sqlx::query(
        "UPDATE chat_sync_account_throttle SET throttled_until = ?, last_outcome = ?, \
         deferred_count = ?, updated_at = ? WHERE provider = ? AND account_key = ?",
    )
    .bind(until(winner)?)
    .bind(winner.try_get::<Option<String>, _>("last_outcome")?)
    .bind(winner.try_get::<i64, _>("deferred_count")?)
    .bind(&updated_at)
    .bind(provider)
    .bind(new_key)
    .execute(&mut *conn)
    .await?;
    sqlx::query("DELETE FROM chat_sync_account_throttle WHERE provider = ? AND account_key = ?")
        .bind(provider)
        .bind(old_key)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watermarks_combine_to_the_earlier_or_none() {
        let a = Some("2026-10-01T00:00:00.000Z".to_string());
        let b = Some("2026-10-02T00:00:00.000Z".to_string());
        assert_eq!(earlier_watermark(a.clone(), b.clone()), a);
        assert_eq!(earlier_watermark(b.clone(), a.clone()), a);
        assert_eq!(earlier_watermark(a.clone(), None), None);
        assert_eq!(later_of(a.clone(), b.clone()), b);
        assert_eq!(later_of(None, a.clone()), a);
    }
}
