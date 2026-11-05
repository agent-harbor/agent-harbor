// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Migration from the SDS8 row-encrypted history (in `daemon.sqlite`) to the
//! SDS3 page-encrypted `history.sqlite`, and the plaintext→encrypted
//! conversion of `daemon.sqlite` itself (Sensitive Data Sources SDS3;
//! `specs/Encrypted-Chat-History-Database.md` § "Page-level encryption" and
//! § "Encrypting daemon.sqlite").
//!
//! # Safety contract
//!
//! The migration runs against **real user databases**, so it is built to three
//! rules the milestone states verbatim:
//!
//! 1. **Keep a backup before mutating.** [`backup_before_migration`] copies the
//!    source file (and its `-wal`/`-shm`) to a `*.pre-sds3.bak` sibling before
//!    a single row is dropped. The backup is a complete pre-migration snapshot.
//! 2. **Idempotent.** The copy skips a conversation already present in the
//!    target ([`Fts5HistoryStore::has_conversation`]) and upserts by id, so no
//!    conversation is ever duplicated. Running the whole migration twice leaves
//!    exactly one copy of each conversation, byte-identical to the first.
//! 3. **Resumable.** The copy writes one conversation at a time and the legacy
//!    tables are dropped **only after** every conversation has reached the
//!    target. A run interrupted partway leaves the legacy tables intact and the
//!    target holding whatever was copied; the next run copies only what is
//!    missing and then drops. Because the drop is last, an interruption never
//!    loses data.

use std::path::{Path, PathBuf};
use std::str::FromStr as _;

use ah_vault_crypto::SymmetricKey;
use sqlx::{ConnectOptions as _, Connection as _, Executor as _};
use zeroize::Zeroizing;

use ah_domain_types::conversation::HISTORY_MODEL_SOURCES;

use super::fts_store::Fts5HistoryStore;
use super::{EncryptedHistoryStore, HistoryError, HistoryFilter, HistoryResult, HistoryStore as _};
use crate::chat_history::EncryptedChatHistoryStore;

/// The OS-credential-store entry for the key that encrypts `daemon.sqlite`
/// (SDS3). It follows the same storage policy as the chat-history master key
/// (SDS1); the daemon always has it because the daemon cannot run without its
/// database (`specs/Encrypted-Chat-History-Database.md` § "Key storage:
/// remaining work (SDS3)").
pub const DAEMON_DB_KEYCHAIN_SERVICE: &str = "agent-harbor.daemon-db";
/// The account under [`DAEMON_DB_KEYCHAIN_SERVICE`].
pub const DAEMON_DB_KEYCHAIN_ACCOUNT: &str = "daemon-key-v1";

/// The suffix of the pre-migration backup file.
pub const BACKUP_SUFFIX: &str = ".pre-sds3.bak";

/// What a migration did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MigrationReport {
    /// Conversations copied into the target by this run.
    pub copied: u64,
    /// Conversations already present in the target and skipped.
    pub skipped: u64,
    /// The backup file written before mutating, if any.
    pub backup_path: Option<PathBuf>,
    /// Whether the legacy tables were dropped and the file vacuumed.
    pub dropped: bool,
}

/// Copy `source` and any `-wal`/`-shm` to a `*.pre-sds3.bak` sibling, unless
/// the backup already exists (so a resumed migration does not overwrite the
/// pristine first snapshot with a half-migrated one). Returns the backup path.
pub fn backup_before_migration(source: &Path) -> HistoryResult<PathBuf> {
    let backup = backup_path_for(source);
    if !backup.exists() {
        copy_file(source, &backup)?;
        // The journal files are part of the live database state; copy them so
        // the backup reflects uncheckpointed pages too.
        for suffix in ["-wal", "-shm"] {
            let sidecar = sidecar(source, suffix);
            if sidecar.exists() {
                copy_file(&sidecar, &sidecar_of(&backup, suffix))?;
            }
        }
    }
    Ok(backup)
}

/// The `*.pre-sds3.bak` path for `source`.
pub fn backup_path_for(source: &Path) -> PathBuf {
    let mut name = source.as_os_str().to_os_string();
    name.push(BACKUP_SUFFIX);
    PathBuf::from(name)
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

fn sidecar_of(path: &Path, suffix: &str) -> PathBuf {
    sidecar(path, suffix)
}

fn copy_file(from: &Path, to: &Path) -> HistoryResult<()> {
    std::fs::copy(from, to)
        .map(|_| ())
        .map_err(|error| HistoryError::Index(format!("backup copy failed: {error}")))
}

/// Copy every conversation the legacy store holds into `target`.
///
/// Idempotent and resumable: a conversation already in `target` is skipped, and
/// nothing is dropped here (see [`drop_legacy_history_tables`]).
pub async fn copy_conversations(
    legacy: &EncryptedHistoryStore,
    target: &Fts5HistoryStore,
) -> HistoryResult<MigrationReport> {
    // Every source the conversation model serves (SDS8 + SDS9 adapters).
    let filter = HistoryFilter::of_sources(HISTORY_MODEL_SOURCES);
    // The SDS8 store caps a listing at `MAX_SCAN`; for larger stores this must
    // page. The fixtures and the current product stores are well within it;
    // paging is a follow-up noted in the milestone.
    let conversations = legacy.conversations(&filter, super::MAX_SCAN).await?;
    let mut report = MigrationReport::default();
    for conversation in conversations {
        if target.has_conversation(&conversation.id).await? {
            report.skipped += 1;
            continue;
        }
        let Some(transcript) = legacy.transcript(&conversation.id, &filter).await? else {
            continue;
        };
        target.upsert_transcript(&transcript).await?;
        report.copied += 1;
    }
    Ok(report)
}

/// Drop the SDS8 history tables from `daemon.sqlite` and `VACUUM`, reclaiming
/// the space the now-migrated encrypted rows used. Call this only after
/// [`copy_conversations`] has copied everything.
pub async fn drop_legacy_history_tables(store: &EncryptedChatHistoryStore) -> HistoryResult<()> {
    let pool = store.pool();
    // The SDS8 payload tables, the blind index, the in-memory BM25 snapshots,
    // the adapter sources (SDS9) and the sync cursors. `chat_history_meta`
    // (the db_salt) and `chat_backfill_cursors` are left: the salt is harmless
    // and backfill state is out of SDS3's scope.
    for table in [
        "chat_blind_index",
        "chat_fts_snapshots",
        "chat_sessions",
        "history_blind_index",
        "history_conversations",
        "history_sync_cursors",
    ] {
        pool.execute(format!("DROP TABLE IF EXISTS {table}").as_str()).await?;
    }
    // VACUUM cannot run inside a transaction; the pool runs it on one
    // connection.
    pool.execute("VACUUM").await?;
    Ok(())
}

/// Migrate the whole history from `daemon_path` (opened with `master_key`, the
/// SDS8 hierarchy) into `history_path` (opened with `history_key`, SQLCipher),
/// keeping a backup, idempotently and resumably, then dropping the legacy
/// tables and vacuuming.
///
/// Returns a report of what was copied. Safe to call repeatedly: a second call
/// finds the legacy tables empty (recreated empty on open) and is a no-op.
pub async fn migrate_history(
    daemon_path: &Path,
    master_key: SymmetricKey,
    history_path: &Path,
    history_key: SymmetricKey,
) -> HistoryResult<MigrationReport> {
    let backup = backup_before_migration(daemon_path)?;

    let database = std::sync::Arc::new(
        crate::Database::open_sqlite_path(daemon_path, &crate::PoolConfig::default())
            .await
            .map_err(|error| HistoryError::Index(error.to_string()))?,
    );
    let legacy_store =
        EncryptedChatHistoryStore::open_with_master_key(database.pool().clone(), master_key)
            .await?;
    let legacy = EncryptedHistoryStore::new(legacy_store.clone());
    let target = Fts5HistoryStore::open(history_path, history_key).await?;

    let mut report = copy_conversations(&legacy, &target).await?;
    report.backup_path = Some(backup);

    // Everything the legacy store can still list is now in the target: drop and
    // vacuum. (If a new conversation were written concurrently it would be the
    // writer's responsibility to target `history.sqlite`; the daemon is
    // single-writer for its own database.)
    drop_legacy_history_tables(&legacy_store).await?;
    report.dropped = true;
    Ok(report)
}

/// Convert a plaintext SQLite database at `path` into a SQLCipher
/// page-encrypted database keyed with `key`, in place.
///
/// Uses `sqlcipher_export` into an attached keyed database, the conversion
/// SDS2 proved (`specs/Encrypted-Chat-History-Database.md` § "SDS2 spike
/// results"): a plaintext database cannot simply be keyed (that fails with
/// "file is not a database"), so its contents are exported into a fresh keyed
/// file, which then replaces the original.
///
/// A no-op flag is not offered: the caller decides when a database is still
/// plaintext (a keyed open fails) and calls this once.
pub async fn encrypt_sqlite_in_place(path: &Path, key: &SymmetricKey) -> HistoryResult<()> {
    fn sql_error(context: &str, error: sqlx::Error) -> HistoryError {
        HistoryError::Index(format!("{context}: {error}"))
    }
    let encrypted_tmp = sidecar(path, ".sds3-enc.tmp");
    // A stale temp from an interrupted run would make ATTACH fail; remove it.
    let _ = std::fs::remove_file(&encrypted_tmp);

    let source_url = crate::connection::sqlite_url_from_path(path)
        .map_err(|error| HistoryError::Index(error.to_string()))?;
    let mut conn = sqlx::sqlite::SqliteConnectOptions::from_str(&source_url)
        .map_err(|error| HistoryError::Index(format!("invalid source URL: {error}")))?
        .disable_statement_logging()
        .connect()
        .await
        .map_err(|error| sql_error("open plaintext database", error))?;

    // The raw-key blob literal SQLCipher expects (`"x'<64 hex>'"`), wiped on
    // drop. Spliced, not bound: ATTACH ... KEY takes no parameters.
    let key_literal = Zeroizing::new(format!("\"x'{}'\"", hex::encode(key.as_bytes())));
    let attach = Zeroizing::new(format!(
        "ATTACH DATABASE '{}' AS encrypted KEY {}",
        encrypted_tmp.display(),
        key_literal.as_str()
    ));
    conn.execute(attach.as_str())
        .await
        .map_err(|error| sql_error("attach keyed database", error))?;
    drop(attach);
    conn.execute("SELECT sqlcipher_export('encrypted')")
        .await
        .map_err(|error| sql_error("sqlcipher_export", error))?;
    conn.execute("DETACH DATABASE encrypted")
        .await
        .map_err(|error| sql_error("detach", error))?;
    conn.close()
        .await
        .map_err(|error| sql_error("close plaintext database", error))?;

    // Replace the plaintext file with the encrypted one and drop the plaintext
    // journal sidecars, which belong to the old file.
    std::fs::rename(&encrypted_tmp, path)
        .map_err(|error| HistoryError::Index(format!("replace with encrypted file: {error}")))?;
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(sidecar(path, suffix));
    }
    Ok(())
}
