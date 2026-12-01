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
//!    source file (and its `-wal`) to a `*.pre-sds3.bak` sibling before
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
/// "file"`, or no Secret Service). Every sandbox hides it
/// (`ah_domain_types::agent_harbor_state`, which owns the name).
pub const DAEMON_DB_KEY_FILE_NAME: &str =
    ah_domain_types::agent_harbor_state::DAEMON_DB_KEY_FILE_NAME;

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

/// Copy `source` and any `-wal` to a `*.pre-sds3.bak` sibling, unless the
/// backup already exists (so a resumed migration does not overwrite the
/// pristine first snapshot with a half-migrated one). Returns the backup path.
///
/// The daemon makes this backup while its own connections have `source` open,
/// so no copy may close a plain descriptor of a file those connections lock:
/// on Unix that drops every POSIX lock the process holds on the file
/// ([`crate::connection::read_sqlite_file_prefix`]). The main file is read
/// through SQLite's file layer
/// ([`crate::connection::copy_sqlite_main_file`]). The `-wal` file is copied
/// as is: SQLite takes no lock on it (a WAL database's locks are on the
/// database file and the `-shm` wal-index;
/// <https://www.sqlite.org/walformat.html>, "Locks"). The `-shm` file is not
/// copied: closing a descriptor of it would drop this process's wal-index
/// locks, and the first connection to open the backup rebuilds the index
/// from the `-wal` it finds (<https://www.sqlite.org/walformat.html>, "Recovery").
pub fn backup_before_migration(source: &Path) -> HistoryResult<PathBuf> {
    let backup = backup_path_for(source);
    if !backup.exists() {
        crate::connection::copy_sqlite_main_file(source, &backup)
            .map_err(|error| HistoryError::Index(format!("backup copy failed: {error}")))?;
        // The WAL holds uncheckpointed pages of the live database; copy it so
        // the backup reflects them too.
        let wal = sidecar(source, "-wal");
        if wal.exists() {
            copy_file(&wal, &sidecar_of(&backup, "-wal"))?;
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
async fn copy_sync_cursors(
    legacy: &EncryptedHistoryStore,
    target: &Fts5HistoryStore,
) -> HistoryResult<(u64, u64)> {
    let (named, unnameable) = {
        let mut conn = legacy.inner().pool().acquire().await?;
        name_legacy_cursors(&mut conn, legacy, target).await?
    };
    let mut copied = 0u64;
    for (source, partition) in named {
        let Some(cursor) = legacy.sync_cursor(&source, partition.as_deref()).await? else {
            continue;
        };
        if target.put_sync_cursor(&cursor, false).await? {
            copied += 1;
        }
    }
    Ok((copied, unnameable))
}

/// The `(source, partition)` of every sync cursor of the legacy store that
/// can be named, and how many cannot.
///
/// The SDS8 store keys an adapter source's cursor by the keyed tag of its
/// partition, not by the partition. The partitions the migrated adapter
/// conversations name are therefore tagged with the legacy keys, and each
/// cursor is matched to its partition by the tag. A cursor whose partition
/// no conversation in `target` names cannot be matched; the copy drops it
/// (its source syncs again from the start).
///
/// `legacy_conn` is a connection to `legacy`'s database, which the rows are
/// read on.
async fn name_legacy_cursors(
    legacy_conn: &mut sqlx::AnyConnection,
    legacy: &EncryptedHistoryStore,
    target: &Fts5HistoryStore,
) -> HistoryResult<(Vec<(String, Option<String>)>, u64)> {
    let rows = sqlx::query("SELECT source, partition_key FROM history_sync_cursors")
        .fetch_all(&mut *legacy_conn)
        .await?;
    if rows.is_empty() {
        return Ok((Vec::new(), 0));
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
    let mut named = Vec::with_capacity(rows.len());
    let mut unnameable = 0u64;
    for row in rows {
        let source: String = row.try_get("source")?;
        let partition_key: String = row.try_get("partition_key")?;
        let partition = if partition_key.is_empty() {
            None
        } else if ADAPTER_SOURCES.contains(&source.as_str()) {
            match adapter_partitions.get(&(source.clone(), partition_key)) {
                Some(partition) => Some(partition.clone()),
                None => {
                    unnameable += 1;
                    continue;
                }
            }
        } else {
            Some(partition_key)
        };
        named.push((source, partition));
    }
    Ok((named, unnameable))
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
/// server is stopped; the server's own open never drops anything
/// (`open_history_backend`).
///
/// It checks nothing first. An operator's drop goes through
/// [`drop_legacy_history_tables_after_parity`], which refuses while
/// `history.sqlite` lacks any legacy row.
pub async fn drop_legacy_history_tables_only(pool: &sqlx::AnyPool) -> HistoryResult<()> {
    for table in LEGACY_HISTORY_TABLES {
        pool.execute(format!("DROP TABLE IF EXISTS {table}").as_str()).await?;
    }
    Ok(())
}

/// How many legacy rows [`legacy_history_parity`] reads per page, so a
/// legacy table of any size is checked in bounded memory.
const PARITY_PAGE: i64 = 1000;

/// What [`legacy_history_parity`] found: for each kind of legacy history row,
/// how many `daemon.sqlite` holds and how many of them `history.sqlite` does
/// not hold as they are now.
///
/// A row is *missing* when `history.sqlite` has no row with its id, and
/// *stale* when its copy is older than the legacy row: the copy skips a row
/// it already has (by id), so an update written to the legacy tables after
/// the copy (an older binary still writing `daemon.sqlite`) never reaches
/// `history.sqlite`. Either one means the legacy row is the only copy of
/// that history, and the legacy tables must not be dropped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LegacyParityReport {
    /// Legacy chat-session records (`chat_sessions`).
    pub sessions: u64,
    /// ... with no record of their id in `history.sqlite`.
    pub sessions_missing: u64,
    /// ... whose record in `history.sqlite` has an older `updated_at`.
    pub sessions_stale: u64,
    /// Legacy adapter conversations (`history_conversations`, SDS9).
    pub conversations: u64,
    /// ... with no conversation of their id in `history.sqlite`.
    pub conversations_missing: u64,
    /// ... whose copy's last activity is older than theirs.
    pub conversations_stale: u64,
    /// Legacy sync cursors (`history_sync_cursors`) that name a partition.
    pub cursors: u64,
    /// ... with no cursor of their source and partition in `history.sqlite`.
    pub cursors_missing: u64,
    /// Legacy cursors whose partition no conversation names, which no copy
    /// can carry ([`MigrationReport::cursors_dropped`]). They do not block
    /// the drop: a source without its cursor syncs again from the start, and
    /// the conversations it would sync are checked above.
    pub cursors_unnameable: u64,
}

impl LegacyParityReport {
    /// Whether `history.sqlite` holds every legacy row as it is now, so the
    /// legacy tables may be dropped.
    #[must_use]
    pub fn holds(&self) -> bool {
        self.sessions_missing == 0
            && self.sessions_stale == 0
            && self.conversations_missing == 0
            && self.conversations_stale == 0
            && self.cursors_missing == 0
    }
}

impl std::fmt::Display for LegacyParityReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "chat sessions: {} ({} missing, {} stale); adapter conversations: {} ({} missing, \
             {} stale); sync cursors: {} ({} missing, {} unnameable)",
            self.sessions,
            self.sessions_missing,
            self.sessions_stale,
            self.conversations,
            self.conversations_missing,
            self.conversations_stale,
            self.cursors,
            self.cursors_missing,
            self.cursors_unnameable
        )
    }
}

/// Whether the copy of `stored` is at least as new as the legacy row's
/// `legacy`. Both are chat timestamps in the canonical form
/// ([`crate::chat_history::format_chat_timestamp`]); a pair that does not
/// parse is compared as text, which orders that canonical form correctly.
fn copy_is_current(stored: Option<&str>, legacy: &str) -> bool {
    let Some(stored) = stored else {
        return false;
    };
    match (
        crate::chat_history::parse_chat_timestamp(stored),
        crate::chat_history::parse_chat_timestamp(legacy),
    ) {
        (Some(stored), Some(legacy)) => stored >= legacy,
        _ => stored >= legacy,
    }
}

/// Compare the legacy history of `daemon.sqlite` (`legacy`) with what
/// `history.sqlite` (`target`) holds (FHA-M2, the guard of
/// [`drop_legacy_history_tables_after_parity`]).
///
/// It reads the legacy tables' plaintext ids and times a page at a time and
/// looks each row up in `target`:
///
/// - a chat-session record by its id, current when the copy's `updated_at`
///   is not older than the legacy row's;
/// - an adapter conversation by its id, current when the copy's activity
///   (its last activity, [`super::adapter_store::activity_key`], the column
///   both stores keep) is not older than the legacy row's;
/// - a sync cursor by its source and partition, which must be present.
///
/// Nothing is written to either database.
///
/// # Errors
///
/// A database error from either store.
pub async fn legacy_history_parity(
    legacy: &EncryptedHistoryStore,
    target: &Fts5HistoryStore,
) -> HistoryResult<LegacyParityReport> {
    let mut conn = legacy.inner().pool().acquire().await?;
    parity_on(&mut conn, legacy, target).await
}

/// [`legacy_history_parity`], reading `daemon.sqlite` on `legacy_conn`, so a
/// caller that holds its write lock on that connection reads under it.
async fn parity_on(
    legacy_conn: &mut sqlx::AnyConnection,
    legacy: &EncryptedHistoryStore,
    target: &Fts5HistoryStore,
) -> HistoryResult<LegacyParityReport> {
    let mut report = LegacyParityReport::default();

    let mut after = String::new();
    loop {
        let rows = sqlx::query(
            "SELECT session_id, updated_at FROM chat_sessions WHERE session_id > ? \
             ORDER BY session_id LIMIT ?",
        )
        .bind(&after)
        .bind(PARITY_PAGE)
        .fetch_all(&mut *legacy_conn)
        .await?;
        let Some(last) = rows.last() else { break };
        after = last.try_get("session_id")?;
        for row in &rows {
            let id: String = row.try_get("session_id")?;
            let updated_at: String = row.try_get("updated_at")?;
            report.sessions += 1;
            let copy = sqlx::query("SELECT updated_at FROM chat_sessions WHERE session_id = ?")
                .bind(&id)
                .fetch_optional(target.pool())
                .await?;
            match copy {
                None => report.sessions_missing += 1,
                Some(copy) => {
                    let stored: Option<String> = copy.try_get("updated_at")?;
                    if !copy_is_current(stored.as_deref(), &updated_at) {
                        report.sessions_stale += 1;
                    }
                }
            }
        }
    }

    let mut after = String::new();
    loop {
        let rows = sqlx::query(
            "SELECT conversation_id, last_activity FROM history_conversations \
             WHERE conversation_id > ? ORDER BY conversation_id LIMIT ?",
        )
        .bind(&after)
        .bind(PARITY_PAGE)
        .fetch_all(&mut *legacy_conn)
        .await?;
        let Some(last) = rows.last() else { break };
        after = last.try_get("conversation_id")?;
        for row in &rows {
            let id: String = row.try_get("conversation_id")?;
            let activity: String = row.try_get("last_activity")?;
            report.conversations += 1;
            let copy = sqlx::query("SELECT activity FROM conversations WHERE id = ?")
                .bind(&id)
                .fetch_optional(target.pool())
                .await?;
            match copy {
                None => report.conversations_missing += 1,
                Some(copy) => {
                    let stored: Option<String> = copy.try_get("activity")?;
                    if !copy_is_current(stored.as_deref(), &activity) {
                        report.conversations_stale += 1;
                    }
                }
            }
        }
    }

    let (named, unnameable) = name_legacy_cursors(legacy_conn, legacy, target).await?;
    report.cursors_unnameable = unnameable;
    for (source, partition) in named {
        report.cursors += 1;
        if target.sync_cursor(&source, partition.as_deref()).await?.is_none() {
            report.cursors_missing += 1;
        }
    }
    Ok(report)
}

/// What [`drop_legacy_history_tables_after_parity`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyHistoryDrop {
    /// `history.sqlite` held every legacy row, and the legacy tables are
    /// dropped.
    Dropped(LegacyParityReport),
    /// It did not; nothing was dropped. The report says what is missing or
    /// stale.
    Refused(LegacyParityReport),
}

/// Drop the legacy history tables of `daemon.sqlite` (`legacy`) only when
/// `history.sqlite` (`target`) holds every legacy row
/// ([`legacy_history_parity`]); otherwise drop nothing (FHA-M2,
/// `milestones/2026-12-01-Hub-HA-On-PostgreSQL.milestones.org`).
///
/// The check and the drop run under one write transaction on
/// `daemon.sqlite` (`BEGIN IMMEDIATE`), so no legacy writer can add a row
/// between them, and the tables are dropped all together or not at all. It
/// does not `VACUUM`: the file keeps its size and SQLite reuses the freed
/// pages; returning them to the file system is [`vacuum_database`], a
/// deployment's planned step.
///
/// Each `DROP TABLE` holds the write lock until it finishes (over an hour for
/// tens of gigabytes), so call this only while the server is stopped
/// (`ah server maintenance drop-legacy-history`).
///
/// # Errors
///
/// A database error from either store; the transaction is rolled back and
/// nothing is dropped.
pub async fn drop_legacy_history_tables_after_parity(
    legacy: &EncryptedHistoryStore,
    target: &Fts5HistoryStore,
) -> HistoryResult<LegacyHistoryDrop> {
    let mut writer = legacy.inner().pool().acquire().await?;
    writer.execute("BEGIN IMMEDIATE").await?;
    let outcome = async {
        // Read under the write lock, on this connection: no writer can
        // change the legacy rows between the check and the drop.
        let report = parity_on(&mut writer, legacy, target).await?;
        if !report.holds() {
            return Ok(LegacyHistoryDrop::Refused(report));
        }
        for table in LEGACY_HISTORY_TABLES {
            writer.execute(format!("DROP TABLE IF EXISTS {table}").as_str()).await?;
        }
        Ok(LegacyHistoryDrop::Dropped(report))
    }
    .await;
    match outcome {
        Ok(LegacyHistoryDrop::Dropped(report)) => {
            writer.execute("COMMIT").await?;
            Ok(LegacyHistoryDrop::Dropped(report))
        }
        other => {
            // Nothing was written, or a failed drop is undone.
            if let Err(error) = writer.execute("ROLLBACK").await {
                tracing::warn!(error = %error, "rolling back the legacy history drop failed");
            }
            other
        }
    }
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

/// How long [`encrypt_sqlite_in_place`] waits for the exclusive lock: long
/// enough for connections a pool is closing as the daemon starts, short
/// enough not to delay a start that finds a recorder holding the file.
pub const EXCLUSIVITY_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// What [`encrypt_sqlite_in_place`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InPlaceEncryption {
    /// The file was plaintext and is now a SQLCipher file under the key.
    Encrypted,
    /// Another connection (another process, or a connection of this one) has
    /// the file open, so it was left exactly as it was: converting it would
    /// replace the file under that connection, whose later writes would go to
    /// the replaced inode and be lost (SDS3 decision 3b). The text says what
    /// SQLite reported.
    InUse(String),
}

/// Convert a plaintext SQLite database at `path` into a SQLCipher
/// page-encrypted database keyed with `key`, in place, **only when no other
/// connection has it open** (SDS3 decision 3b,
/// `specs/Encrypted-Chat-History-Database.md` § "Encrypting `daemon.sqlite`
/// (SDS3)").
///
/// Uses `sqlcipher_export` into an attached keyed database, the conversion
/// SDS2 proved (§ "SDS2 spike results"): a plaintext database cannot simply be
/// keyed (that fails with "file is not a database"), so its contents are
/// exported into a fresh keyed file, which then replaces the original.
///
/// The exclusivity check is SQLite's own lock, so it is the same on every
/// platform. The converting connection sets `PRAGMA locking_mode = EXCLUSIVE`
/// (<https://www.sqlite.org/pragma.html#pragma_locking_mode>) and takes the
/// write lock, waiting at most [`EXCLUSIVITY_WAIT`] for connections that are
/// closing. A connection to a WAL
/// database holds a shared lock on the file for as long as it is open, idle or
/// not (<https://www.sqlite.org/walformat.html>, "Locks"), so the lock is
/// granted only when no other connection exists; otherwise the outcome is
/// [`InPlaceEncryption::InUse`] and nothing changed. Once granted, exclusive
/// locking mode keeps the lock until the connection closes, so no connection
/// can start reading the old file during the conversion: one that opens it
/// meanwhile waits on the lock.
///
/// Such a waiter already holds the old file's descriptor, and the rename
/// would leave it reading and writing the replaced inode. So, still holding
/// the lock, the old inode's content is overwritten with a short marker that
/// is not a SQLite header before the lock is released: the waiter then fails
/// with "file is not a database" instead of writing where nothing reads. The
/// plaintext pages are gone from the replaced file too (the file system may
/// keep freed blocks; that is outside what a page-encrypted file can promise).
///
/// The database leaves WAL mode first (`journal_mode = DELETE`, which
/// checkpoints the WAL into the file), so the export sees every committed page
/// and closing the converting connection writes nothing back. The new file is
/// in rollback-journal mode; the keyed open that follows sets WAL again under
/// the migration lock, as it does for any file not in WAL mode.
///
/// A no-op flag is not offered: the caller decides when a database is still
/// plaintext ([`crate::sqlite_file_is_plaintext`]) and calls this once.
pub async fn encrypt_sqlite_in_place(
    path: &Path,
    key: &SymmetricKey,
) -> HistoryResult<InPlaceEncryption> {
    fn sql_error(context: &str, error: sqlx::Error) -> HistoryError {
        HistoryError::Index(format!("{context}: {error}"))
    }
    let encrypted_tmp = sidecar(path, ".sds3-enc.tmp");
    // A stale temp from an interrupted run would make ATTACH fail; remove it.
    let _ = std::fs::remove_file(&encrypted_tmp);

    // Only a WAL database shows an idle connection as a held lock; a
    // rollback-journal database holds no lock between transactions, so its
    // readers cannot be seen. Such a file is left for a later start, after an
    // ordinary open has put it in WAL mode (every `Database::open` does).
    if !sqlite_file_is_in_wal_mode(path)
        .map_err(|error| HistoryError::Index(format!("read the database header: {error}")))?
    {
        return Ok(InPlaceEncryption::InUse(
            "the database is not in WAL mode, so connections other than this one cannot be \
             detected"
                .to_string(),
        ));
    }

    let source_url = crate::connection::sqlite_url_from_path(path)
        .map_err(|error| HistoryError::Index(error.to_string()))?;
    let mut conn = sqlx::sqlite::SqliteConnectOptions::from_str(&source_url)
        .map_err(|error| HistoryError::Index(format!("invalid source URL: {error}")))?
        // The URL creates missing files (`mode=rwc`), which the attached
        // encrypted copy needs: ATTACH inherits the main database's open
        // flags. The plaintext file exists (its header was just read).
        // Set before the first read, so the connection never uses the shared
        // WAL index and its first lock is the exclusive one.
        .locking_mode(sqlx::sqlite::SqliteLockingMode::Exclusive)
        // The exclusivity check waits only for connections that are closing
        // (a pool this process dropped a moment ago); a holder is reported.
        .busy_timeout(EXCLUSIVITY_WAIT)
        .disable_statement_logging()
        .connect()
        .await
        .map_err(|error| sql_error("open plaintext database", error))?;

    if let Err(error) = conn.execute("BEGIN EXCLUSIVE").await {
        // SQLITE_BUSY (5) or SQLITE_LOCKED (6), extended codes included.
        let in_use = matches!(
            &error,
            sqlx::Error::Database(db)
                if db.code().and_then(|code| code.parse::<i32>().ok())
                    .is_some_and(|code| matches!(code & 0xff, 5 | 6))
        );
        let _ = conn.close().await;
        return if in_use {
            Ok(InPlaceEncryption::InUse(error.to_string()))
        } else {
            Err(sql_error("lock the plaintext database", error))
        };
    }
    // The lock stays after the commit (exclusive locking mode).
    conn.execute("COMMIT")
        .await
        .map_err(|error| sql_error("commit the exclusive lock", error))?;
    conn.execute("PRAGMA journal_mode = DELETE")
        .await
        .map_err(|error| sql_error("leave WAL mode", error))?;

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

    // Windows refuses to replace a file that is open, so there the converting
    // connection closes first; the exclusive lock was the check, and an open
    // by another process now makes the rename fail rather than lose writes.
    #[cfg(windows)]
    conn.close()
        .await
        .map_err(|error| sql_error("close plaintext database", error))?;

    // The old inode, kept open so it can be neutralized after the rename.
    #[cfg(not(windows))]
    let old_file = std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(|error| HistoryError::Index(format!("open the plaintext file: {error}")))?;

    // Replace the plaintext file with the encrypted one and drop the plaintext
    // journal sidecars, which belong to the old file.
    std::fs::rename(&encrypted_tmp, path)
        .map_err(|error| HistoryError::Index(format!("replace with encrypted file: {error}")))?;
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(sidecar(path, suffix));
    }

    #[cfg(not(windows))]
    {
        use std::io::Write as _;
        let mut old_file = old_file;
        old_file
            .set_len(0)
            .and_then(|()| old_file.write_all(REPLACED_FILE_MARKER))
            .and_then(|()| old_file.sync_all())
            .map_err(|error| {
                HistoryError::Index(format!("overwrite the replaced plaintext file: {error}"))
            })?;
        drop(old_file);
        conn.close()
            .await
            .map_err(|error| sql_error("close plaintext database", error))?;
    }
    Ok(InPlaceEncryption::Encrypted)
}

/// Whether the SQLite file at `path` is in WAL mode: its header's file format
/// write and read versions (bytes 18 and 19) are 2
/// (<https://www.sqlite.org/fileformat2.html#the_database_header>).
///
/// Read through SQLite's file layer, so it does not drop the locks this
/// process's connections hold on the file
/// ([`crate::connection::read_sqlite_file_prefix`]).
fn sqlite_file_is_in_wal_mode(path: &Path) -> std::io::Result<bool> {
    let mut header = [0u8; 20];
    if crate::connection::read_sqlite_file_prefix(path, &mut header)? < header.len() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            format!("{} is shorter than a SQLite header", path.display()),
        ));
    }
    Ok(header[18] == 2 && header[19] == 2)
}

/// What the replaced plaintext inode holds after [`encrypt_sqlite_in_place`]:
/// not a SQLite header, so a connection still holding that inode fails with
/// "file is not a database".
#[cfg(not(windows))]
const REPLACED_FILE_MARKER: &[u8] =
    b"agent-harbor: replaced by an encrypted copy of this database (SDS3)\n";
