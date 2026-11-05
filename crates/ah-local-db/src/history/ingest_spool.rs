// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The sealed ingest spool — Sensitive Data Sources SDS4.
//!
//! Normative text: `specs/Encrypted-Chat-History-Database.md` § "Lockable
//! history key" and `specs/Sensitive-Data-Sources.md` § SDS4.
//!
//! While a `human-access = "locked"` history is **locked**, the in-memory
//! history key is wiped, so a write (backfill, `ah ask` capture) cannot be
//! applied to `history.sqlite`. Instead each write is **sealed to the database's
//! X25519 recipient public key** (which is available without the passphrase)
//! and queued here, in a table of `daemon.sqlite`. On the next unlock the
//! recipient private key is recovered (see [`crate::chat_history_lock`]) and
//! [`drain_and_apply`] unseals every spooled write and upserts it into the
//! history store.
//!
//! The protection of a spool row is the sealing, not the database: a row holds
//! only `id`, `created_at` and the opaque sealed blob. No title, body,
//! participant or conversation id is stored in the clear, so a reader of
//! `daemon.sqlite` learns only that *some* number of writes are pending and
//! roughly how large and when — the residual leakage the spec accepts — not
//! what they say. The blob opens only with the recipient private key, which
//! needs the passphrase.

use ah_domain_types::conversation::ConversationTranscript;
use ah_vault_crypto::wrap::{self, RecipientKeypair, RecipientPublicKey};
use chrono::Utc;
use sqlx::{AnyPool, Row as _};

use super::fts_store::Fts5HistoryStore;
use super::{HistoryError, HistoryResult};
use crate::chat_history::ChatHistoryError;

/// AEAD additional-authenticated-data binding a sealed blob to the spool
/// context, so a blob from another sealing purpose cannot be replayed into the
/// spool and opened here.
const SPOOL_AAD: &[u8] = b"AH/chat-history/ingest-spool/v1";

/// The spool table name in `daemon.sqlite`.
const SPOOL_TABLE: &str = "history_ingest_spool";

fn crypto_err(e: ah_vault_crypto::error::CryptoError) -> HistoryError {
    HistoryError::Store(ChatHistoryError::Crypto(e))
}

/// Create the spool table if it does not yet exist. Idempotent, so it is safe
/// to call on every daemon start and before every spool write.
///
/// The table is created outside the migration runner on purpose: it is an
/// SDS4 library-core artifact of `daemon.sqlite` that the daemon seam has not
/// yet adopted (the live-daemon wiring is the deferred SDS3/SDS4 seam), so it
/// is self-provisioning exactly as `Fts5HistoryStore` provisions
/// `history.sqlite`. Wiring it into the embedded migration set is an
/// Outstanding Task.
pub async fn ensure_schema(pool: &AnyPool) -> HistoryResult<()> {
    sqlx::query(&format!(
        "CREATE TABLE IF NOT EXISTS {SPOOL_TABLE} (
            id          INTEGER PRIMARY KEY AUTOINCREMENT,
            created_at  TEXT NOT NULL,
            sealed_blob BLOB NOT NULL
        )"
    ))
    .execute(pool)
    .await?;
    Ok(())
}

/// Seal a write to the recipient public key and queue it in the spool.
///
/// The transcript is serialized to JSON, sealed with
/// [`wrap::seal_to_recipient`] (a fresh per-write DEK seals the JSON under the
/// key-committing AEAD, and that DEK is wrapped to the recipient), and the
/// opaque blob is stored. Returns the new row id.
pub async fn spool_sealed_write(
    pool: &AnyPool,
    recipient: &RecipientPublicKey,
    transcript: &ConversationTranscript,
) -> HistoryResult<i64> {
    ensure_schema(pool).await?;

    let plaintext =
        serde_json::to_vec(transcript).map_err(|e| HistoryError::Index(e.to_string()))?;
    let sealed = wrap::seal_to_recipient(recipient, &plaintext, SPOOL_AAD).map_err(crypto_err)?;

    let created_at = Utc::now().to_rfc3339();
    let row = sqlx::query(&format!(
        "INSERT INTO {SPOOL_TABLE} (created_at, sealed_blob) VALUES (?, ?) RETURNING id"
    ))
    .bind(created_at)
    .bind(sealed)
    .fetch_one(pool)
    .await?;
    let id: i64 = row.try_get("id")?;
    Ok(id)
}

/// How many writes are queued in the spool.
pub async fn pending_count(pool: &AnyPool) -> HistoryResult<i64> {
    ensure_schema(pool).await?;
    let row = sqlx::query(&format!("SELECT COUNT(*) AS n FROM {SPOOL_TABLE}"))
        .fetch_one(pool)
        .await?;
    Ok(row.try_get("n")?)
}

/// Read every spooled sealed blob and its row id, oldest first. Exposed for
/// tests that assert the blobs are ciphertext at rest; production code uses
/// [`drain_and_apply`].
pub async fn sealed_blobs(pool: &AnyPool) -> HistoryResult<Vec<(i64, Vec<u8>)>> {
    ensure_schema(pool).await?;
    let rows = sqlx::query(&format!(
        "SELECT id, sealed_blob FROM {SPOOL_TABLE} ORDER BY id ASC"
    ))
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let id: i64 = row.try_get("id")?;
        let blob: Vec<u8> = row.try_get("sealed_blob")?;
        out.push((id, blob));
    }
    Ok(out)
}

/// Unseal every spooled write with the recipient private key and apply it to
/// the history `store`, deleting each row only after it is durably upserted.
///
/// Returns the number of writes applied. Idempotent and resumable: an upsert
/// is keyed by conversation id, and a row is removed only after its upsert
/// succeeds, so an interrupted drain re-applies at most the one in flight.
///
/// Fails closed on a blob that does not open under the recipient key (a wrong
/// recipient, or tamper): that row is left in place and the error is returned,
/// rather than silently dropping queued content.
pub async fn drain_and_apply(
    pool: &AnyPool,
    recipient: &RecipientKeypair,
    store: &Fts5HistoryStore,
) -> HistoryResult<usize> {
    ensure_schema(pool).await?;
    let rows = sealed_blobs(pool).await?;
    let mut applied = 0usize;
    for (id, blob) in rows {
        let plaintext = wrap::open_sealed(recipient, &blob, SPOOL_AAD).map_err(crypto_err)?;
        let transcript: ConversationTranscript =
            serde_json::from_slice(&plaintext).map_err(|e| HistoryError::Index(e.to_string()))?;
        store.upsert_transcript(&transcript).await?;
        sqlx::query(&format!("DELETE FROM {SPOOL_TABLE} WHERE id = ?"))
            .bind(id)
            .execute(pool)
            .await?;
        applied += 1;
    }
    Ok(applied)
}
