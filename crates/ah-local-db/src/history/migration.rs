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

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::str::FromStr as _;

use ah_domain_types::conversation::ADAPTER_SOURCES;
use ah_vault_crypto::SymmetricKey;
use sqlx::{ConnectOptions as _, Connection as _, Executor as _, Row as _};
use zeroize::Zeroizing;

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

/// The Linux key file of the daemon key, beside `daemon.sqlite`, used under
/// the same conditions as the chat-history key file (`[history] key-storage =
/// "file"`, or no Secret Service).
pub const DAEMON_DB_KEY_FILE_NAME: &str = "daemon-db.key";

/// The loader of the daemon key for the database at `daemon_database`: the
/// chat-history key's storage policy (SDS1: the OS store first, a `0600` file
/// on Linux only when configured or when no Secret Service exists, no
/// fallback key) applied to the daemon-key entry and its own key file.
///
/// Tests pass a loader with an injected credential store
/// ([`crate::ChatHistoryMasterKeyLoader::with_store`]) or a key directly to
/// [`crate::Database::open_sqlite_path_keyed`]; nothing here reads the real
/// user's store until a caller asks it to load.
pub fn daemon_database_key_loader(
    storage: crate::ChatHistoryKeyStorage,
    daemon_database: &Path,
) -> crate::ChatHistoryMasterKeyLoader {
    let key_file = daemon_database
        .parent()
        .map_or_else(|| Path::new(".").to_path_buf(), Path::to_path_buf)
        .join(DAEMON_DB_KEY_FILE_NAME);
    crate::ChatHistoryMasterKeyLoader::new(storage)
        .with_entry(DAEMON_DB_KEYCHAIN_SERVICE, DAEMON_DB_KEYCHAIN_ACCOUNT)
        .with_key_file(Some(key_file))
}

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
    /// Sync cursors copied into the target by this run.
    pub cursors_copied: u64,
    /// Legacy sync cursors not copied: an adapter source's cursor whose
    /// partition no migrated conversation names (the SDS8 store keys it by a
    /// keyed tag only, so its account cannot be recovered). Its source syncs
    /// again from the start, which rewrites nothing twice, because a
    /// conversation written again merges into the stored one.
    pub cursors_dropped: u64,
    /// Chat-session records (`chat_sessions`: what a chat or coding session
    /// keeps beside its transcript) copied into the target by this run.
    pub sessions_copied: u64,
    /// Chat-session records already present in the target and skipped.
    pub sessions_skipped: u64,
}

/// How many conversations [`copy_conversations`] reads from the legacy store
/// per page: the SDS8 listing cap, so a page decrypts no more than one
/// listing does.
pub const COPY_PAGE: usize = super::MAX_SCAN;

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

/// How the copy shares `history.sqlite` with the processes that write it
/// while the copy runs (a finalize indexing a recording, a reimport).
///
/// Each record is one write transaction. Back to back they hold the write lock
/// nearly continuously, and a writer that waits behind one while holding a
/// lock of its own (`complete_reimport` holds the events lock and a daemon
/// transaction while it waits for the history write lock) can wait for the
/// whole copy. After each copied record the copy pauses for the longer of
/// [`Self::min_gap`] and the time the record took times [`Self::idle_ratio`],
/// capped at [`Self::max_gap`], so the lock is free for at least that share
/// of the time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CopyPacing {
    /// The shortest pause after a copied record.
    pub min_gap: std::time::Duration,
    /// The pause as a multiple of the time the record's transaction took.
    pub idle_ratio: f64,
    /// The longest pause.
    pub max_gap: std::time::Duration,
}

impl CopyPacing {
    /// No pause: tests, and the explicit offline migration, which owns the
    /// database.
    pub const NONE: Self = Self {
        min_gap: std::time::Duration::ZERO,
        idle_ratio: 0.0,
        max_gap: std::time::Duration::ZERO,
    };

    /// The copy a running server does in the background: a quarter of the
    /// time a record took (so the copy takes about a quarter longer), never
    /// less than 250 ms and never more than 5 s. A waiting writer polls the
    /// lock every few milliseconds, so any gap of that size lets it in.
    pub const BACKGROUND: Self = Self {
        min_gap: std::time::Duration::from_millis(250),
        idle_ratio: 0.25,
        max_gap: std::time::Duration::from_secs(5),
    };

    /// The pause after a record whose transaction took `worked`.
    #[must_use]
    pub fn gap_after(&self, worked: std::time::Duration) -> std::time::Duration {
        worked.mul_f64(self.idle_ratio.max(0.0)).max(self.min_gap).min(self.max_gap)
    }

    async fn pause_after(&self, worked: std::time::Duration) {
        let gap = self.gap_after(worked);
        if !gap.is_zero() {
            tokio::time::sleep(gap).await;
        }
    }
}

/// Copy every conversation the legacy store holds into `target`, then its sync
/// cursors.
///
/// Idempotent and resumable: a conversation already in `target` is skipped, a
/// cursor `target` already has is kept, and nothing is dropped here (see
/// [`drop_legacy_history_tables`]).
///
/// The ids are read from the legacy store's plaintext columns in one pass
/// ([`EncryptedHistoryStore::conversation_ids`], which has no cap), and the
/// conversations are decrypted and copied [`COPY_PAGE`] at a time, so a store
/// larger than the [`super::MAX_SCAN`] cap of a listing migrates whole.
/// `target` first adopts the key the legacy store mints adapter conversation
/// ids with, so a migrated conversation keeps its id and a later sync of it
/// merges into it ([`Fts5HistoryStore::adopt_adapter_id_key`]).
pub async fn copy_conversations(
    legacy: &EncryptedHistoryStore,
    target: &Fts5HistoryStore,
) -> HistoryResult<MigrationReport> {
    copy_conversations_paced(legacy, target, CopyPacing::NONE).await
}

/// [`copy_conversations`], pausing between records as `pacing` says, so the
/// writers of a running server get the write lock between them.
pub async fn copy_conversations_paced(
    legacy: &EncryptedHistoryStore,
    target: &Fts5HistoryStore,
    pacing: CopyPacing,
) -> HistoryResult<MigrationReport> {
    target.adopt_adapter_id_key(legacy.inner().keys().blind_index_key()).await?;
    // The adapter sources (SDS9). Agent Harbor's own sources are chat-session
    // records, carried by `copy_session_records`, and derived from them on
    // read, as the SDS8 store derives them.
    let filter = HistoryFilter::of_sources(ADAPTER_SOURCES);
    let ids = legacy.conversation_ids(&filter).await?;
    let mut report = MigrationReport::default();
    for page in ids.chunks(COPY_PAGE) {
        for id in page {
            if target.has_conversation(id).await? {
                report.skipped += 1;
                continue;
            }
            let Some(transcript) = legacy.transcript(id, &filter).await? else {
                continue;
            };
            let started = std::time::Instant::now();
            target.upsert_transcript(&transcript).await?;
            report.copied += 1;
            pacing.pause_after(started.elapsed()).await;
        }
    }
    let (copied, dropped) = copy_sync_cursors(legacy, target).await?;
    report.cursors_copied = copied;
    report.cursors_dropped = dropped;
    let (copied, skipped) = copy_session_records(legacy.inner(), target, pacing).await?;
    report.sessions_copied = copied;
    report.sessions_skipped = skipped;
    Ok(report)
}

/// Copy every chat-session record of the legacy `chat_sessions` into
/// `target`'s, skipping one already there. Returns how many were copied and
/// skipped.
///
/// The record carries what the conversation model has no place for (the
/// origin and surface, the profile, the account key and label, the source
/// capture, the summary, the payload as written, the sizes as recorded and
/// the session index's sequence), so every reader of the chat-session seam
/// ([`super::ChatSessionStore`]) reads the same session from either store.
/// The session's conversation is copied by [`copy_conversations`] from the
/// same row, and the sync state (accounts, aliases, sync rows) stays in
/// `daemon.sqlite`, which the migration does not drop.
async fn copy_session_records(
    legacy: &EncryptedChatHistoryStore,
    target: &Fts5HistoryStore,
    pacing: CopyPacing,
) -> HistoryResult<(u64, u64)> {
    let (mut copied, mut skipped) = (0u64, 0u64);
    for id in legacy.all_session_ids().await? {
        if target.has_session_record(&id).await? {
            skipped += 1;
            continue;
        }
        let Some(record) = legacy.session_record(&id).await? else {
            continue;
        };
        let started = std::time::Instant::now();
        if target.put_session_record(&record).await? {
            copied += 1;
            pacing.pause_after(started.elapsed()).await;
        } else {
            skipped += 1;
        }
    }
    Ok((copied, skipped))
}

/// Copy the legacy store's sync cursors into `target`, keeping any cursor
/// `target` already has. Returns how many were copied and how many could not
/// be (see [`MigrationReport::cursors_dropped`]).
///
/// The SDS8 store keys an adapter source's cursor by the keyed tag of its
/// partition, not by the partition. The partitions the migrated adapter
/// conversations name are therefore tagged with the legacy keys, and each
/// cursor is matched to its partition by the tag; its position is then opened
/// through the legacy store and written in the clear inside `target`.
async fn copy_sync_cursors(
    legacy: &EncryptedHistoryStore,
    target: &Fts5HistoryStore,
) -> HistoryResult<(u64, u64)> {
    let rows = sqlx::query("SELECT source, partition_key FROM history_sync_cursors")
        .fetch_all(legacy.inner().pool())
        .await?;
    if rows.is_empty() {
        return Ok((0, 0));
    }
    // Legacy cursor key (source, partition_key) -> partition, for every
    // partition the target's adapter conversations name.
    let mut adapter_partitions: HashMap<(String, String), String> = HashMap::new();
    for row in sqlx::query(
        "SELECT DISTINCT source, partition FROM conversations WHERE partition IS NOT NULL",
    )
    .fetch_all(target.pool())
    .await?
    {
        let source: String = row.try_get("source")?;
        let partition: String = row.try_get("partition")?;
        if ADAPTER_SOURCES.contains(&source.as_str()) {
            let key = legacy.cursor_partition_key(&source, Some(&partition));
            adapter_partitions.insert((source, key), partition);
        }
    }
    let (mut copied, mut dropped) = (0u64, 0u64);
    for row in rows {
        let source: String = row.try_get("source")?;
        let partition_key: String = row.try_get("partition_key")?;
        let partition = if partition_key.is_empty() {
            None
        } else if ADAPTER_SOURCES.contains(&source.as_str()) {
            match adapter_partitions.get(&(source.clone(), partition_key)) {
                Some(partition) => Some(partition.clone()),
                None => {
                    dropped += 1;
                    continue;
                }
            }
        } else {
            Some(partition_key)
        };
        let Some(cursor) = legacy.sync_cursor(&source, partition.as_deref()).await? else {
            continue;
        };
        if target.put_sync_cursor(&cursor, false).await? {
            copied += 1;
        }
    }
    Ok((copied, dropped))
}

/// The legacy SDS8 history tables of `daemon.sqlite`: the payload tables, the
/// blind index, the in-memory BM25 snapshots, the adapter sources (SDS9) and
/// the sync cursors. `chat_history_meta` (the db_salt) and
/// `chat_backfill_cursors` are left: the salt is harmless and backfill state
/// is out of SDS3's scope.
pub const LEGACY_HISTORY_TABLES: [&str; 6] = [
    "chat_blind_index",
    "chat_fts_snapshots",
    "chat_sessions",
    "history_blind_index",
    "history_conversations",
    "history_sync_cursors",
];

/// Drop the legacy history tables of `daemon.sqlite`, one statement each, and
/// do NOT `VACUUM`: the space they held is reused by SQLite and returned to
/// the file system only by [`vacuum_database`].
///
/// Each `DROP TABLE` holds the database's write lock until it finishes, and
/// on a database of tens of gigabytes one table took over an hour, during
/// which every write failed after the busy timeout. Call this only while the
/// server is stopped (`ah server maintenance drop-legacy-history`); the
/// server's own open never drops anything (`open_history_backend`).
pub async fn drop_legacy_history_tables_only(pool: &sqlx::AnyPool) -> HistoryResult<()> {
    for table in LEGACY_HISTORY_TABLES {
        pool.execute(format!("DROP TABLE IF EXISTS {table}").as_str()).await?;
    }
    Ok(())
}

/// `VACUUM` the database behind `pool`, with SQLite's temporary storage in a
/// FILE, not in memory.
///
/// The bundled SQLCipher is compiled with `SQLITE_TEMP_STORE=2` (temporary
/// storage in memory unless `PRAGMA temp_store` says otherwise), and `VACUUM`
/// builds a temporary copy of every live page: on a 44 GB database that is
/// 44 GB of memory, on a host that has far less. `temp_store = FILE` puts the
/// copy in the directory named by `SQLITE_TMPDIR` (or `TMPDIR`), so point it
/// at a disk with room for the database. The pragma is per connection, so
/// both statements run on one.
///
/// Call this only while no server has the database open.
pub async fn vacuum_database(pool: &sqlx::AnyPool) -> HistoryResult<()> {
    let mut connection = pool.acquire().await?;
    connection.execute("PRAGMA temp_store = FILE").await?;
    connection.execute("VACUUM").await?;
    Ok(())
}

/// Drop the SDS8 history tables from `daemon.sqlite` and `VACUUM`, reclaiming
/// the space the now-migrated encrypted rows used. Call this only after
/// [`copy_conversations`] has copied everything, and never from a running
/// server (see [`drop_legacy_history_tables_only`] and [`vacuum_database`]).
pub async fn drop_legacy_history_tables(store: &EncryptedChatHistoryStore) -> HistoryResult<()> {
    drop_legacy_history_tables_only(store.pool()).await?;
    vacuum_database(store.pool()).await
}

/// Migrate the whole history from `daemon_path` (opened with `master_key`, the
/// SDS8 hierarchy) into `history_path` (opened with `history_key`, SQLCipher),
/// keeping a backup, idempotently and resumably, then dropping the legacy
/// tables and vacuuming.
///
/// Returns a report of what was copied. Safe to call repeatedly: a second call
/// finds the legacy tables empty (recreated empty on open) and is a no-op.
///
/// Not yet called by the daemon. It drops `chat_sessions`, whose records it
/// carries into `history.sqlite` ([`copy_session_records`]), but the
/// `/api/v1/chat-history/*` tree, the WebUI sidebar and `ah chat-history`
/// are still served by `EncryptedChatHistoryStore` over `daemon.sqlite`, and
/// some of them still read the table directly; running it before they all
/// read through the seam and the seam is switched would empty them
/// (`specs/Encrypted-Chat-History-Database.md` § "Page-level encryption of
/// the history database (SDS2, SDS3)", "What the live cutover still needs").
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
