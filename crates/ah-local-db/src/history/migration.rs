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
//!    a single row is dropped. The backup is a complete pre-migration snapshot,
//!    and the recovery copy for as long as the migration has not verified its
//!    copy: a failed or incomplete migration keeps it. Once the copy verifies
//!    ([`verify_copy`]), the backup and its sidecars are removed
//!    ([`remove_pre_migration_backup`]): it is a complete copy of
//!    `daemon.sqlite`, plaintext while the database is plaintext, and it would
//!    otherwise outlive the migration and the database's conversion to
//!    encryption at rest.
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

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_domain_types::conversation::ADAPTER_SOURCES;
use ah_vault_crypto::SymmetricKey;
use sqlx::{Executor as _, Row as _};

use super::fts_sessions::TOMBSTONE_BACKFILLED;
use super::fts_store::{Fts5HistoryStore, history_database_path_beside};
use super::{EncryptedHistoryStore, HistoryError, HistoryFilter, HistoryResult, HistoryStore as _};
use crate::chat_history::{ChatHistoryError, EncryptedChatHistoryStore};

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

/// The suffix of the pre-migration backup file. Every sandbox hides the
/// backup of the daemon database and its sidecars by their exact names
/// (`ah_domain_types::agent_harbor_state`, which owns the suffix; issue #71).
pub const BACKUP_SUFFIX: &str = ah_domain_types::agent_harbor_state::PRE_SDS3_BACKUP_SUFFIX;

/// What a migration did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MigrationReport {
    /// Conversations copied into the target by this run.
    pub copied: u64,
    /// Conversations already present in the target and skipped.
    pub skipped: u64,
    /// The backup file written before mutating, if any.
    pub backup_path: Option<PathBuf>,
    /// Whether that backup and its sidecars were removed, once the copy was
    /// verified ([`remove_pre_migration_backup`]).
    pub backup_removed: bool,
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
/// Each file is created readable by its owner only (`0600` on Unix, set as the
/// file is created): the backup is a complete copy of the database, plaintext
/// while the database is (issue #71). A sidecar left without its backup (a
/// removal or a copy that stopped partway) is removed first, so a new backup
/// never pairs with another snapshot's `-wal`.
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
        for suffix in BACKUP_SIDECAR_SUFFIXES {
            match std::fs::remove_file(sidecar(&backup, suffix)) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(HistoryError::Index(format!(
                        "backup copy failed: a stale sidecar of {}: {error}",
                        backup.display()
                    )));
                }
            }
        }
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

/// The SQLite sidecars a backup can have beside it: the `-wal`
/// [`backup_before_migration`] copies, and the `-shm` wal-index and the
/// `-journal` rollback journal that a connection opening the backup creates
/// (<https://www.sqlite.org/tempfiles.html>). Each can hold pages of the
/// database.
pub const BACKUP_SIDECAR_SUFFIXES: [&str; 3] =
    ah_domain_types::agent_harbor_state::SQLITE_COMPANION_SUFFIXES;

/// The `*.pre-sds3.bak` backup of `source` followed by its sidecars
/// ([`BACKUP_SIDECAR_SUFFIXES`]): every file [`remove_pre_migration_backup`]
/// removes.
#[must_use]
pub fn backup_files_for(source: &Path) -> Vec<PathBuf> {
    let backup = backup_path_for(source);
    let sidecars: Vec<PathBuf> =
        BACKUP_SIDECAR_SUFFIXES.iter().map(|suffix| sidecar(&backup, suffix)).collect();
    std::iter::once(backup).chain(sidecars).collect()
}

/// Remove the `*.pre-sds3.bak` backup of `source` and its sidecars
/// ([`backup_files_for`]), returning the files that were there and are now
/// removed. A file that does not exist is not an error, so removing twice is
/// harmless.
///
/// The backup is a complete copy of `daemon.sqlite` as it was before the
/// migration (the copy is byte for byte: plaintext pages while the database is
/// plaintext). Call this once the history it is the recovery copy of is
/// verifiably elsewhere: after [`verify_copy`] finds the copy complete, or once
/// the database it copies has been converted to encryption at rest
/// ([`crate::daemon_db_conversion::convert_database`]). A failed or incomplete
/// migration keeps it.
///
/// Each file that holds records is emptied before it is unlinked
/// ([`empty_before_removal`], best effort), so a process that still has it
/// open, which an unlink alone leaves reading every record, reads nothing
/// further (issue #71, fleet-review-1's Low).
///
/// # Errors
///
/// [`HistoryError::Index`] naming the first file that exists and could not be
/// removed; every other file is still removed.
pub fn remove_pre_migration_backup(source: &Path) -> HistoryResult<Vec<PathBuf>> {
    let mut removed = Vec::new();
    let mut failure: Option<String> = None;
    // SQLite's WAL index holds no record, and a process that has the backup
    // open as a database maps it: it is only unlinked.
    let wal_index = sidecar(&backup_path_for(source), "-shm");
    for file in backup_files_for(source) {
        if file != wal_index {
            empty_before_removal(&file);
        }
        match std::fs::remove_file(&file) {
            Ok(()) => removed.push(file),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                failure.get_or_insert_with(|| format!("{}: {error}", file.display()));
            }
        }
    }
    match failure {
        Some(reason) => Err(HistoryError::Index(format!(
            "the pre-migration backup was not removed: {reason}"
        ))),
        None => Ok(removed),
    }
}

/// Empty `file`, a file of the pre-migration backup about to be unlinked
/// ([`remove_pre_migration_backup`]), so that a process which still has it
/// open reads nothing further: an unlink removes the name, not the content
/// such a process reads. Best effort: a file that cannot be emptied is still
/// unlinked.
///
/// Only a regular file with no other link is emptied, and only if the file
/// opened is the one looked at (device and inode): a symbolic link, a FIFO or
/// another file put in its place is never emptied, and a hard link elsewhere,
/// another name for the same content, keeps it. The file is opened for
/// reading and writing: on Linux that does not wait for a reader, as a
/// write-only open of a FIFO swapped in meanwhile would (fifo(7)). Off Unix
/// the file is only unlinked.
fn empty_before_removal(file: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let Ok(looked_at) = std::fs::symlink_metadata(file) else {
            return;
        };
        if !looked_at.file_type().is_file() || looked_at.nlink() != 1 {
            return;
        }
        let Ok(opened) = std::fs::OpenOptions::new().read(true).write(true).open(file) else {
            return;
        };
        let same = opened.metadata().is_ok_and(|metadata| {
            metadata.dev() == looked_at.dev() && metadata.ino() == looked_at.ino()
        });
        if !same {
            return;
        }
        if let Err(error) = opened.set_len(0).and_then(|()| opened.sync_all()) {
            tracing::debug!(
                error = %error,
                file = %file.display(),
                "chat history: could not empty a file of the pre-migration backup before \
                 removing it"
            );
        }
    }
    #[cfg(not(unix))]
    {
        let _ = file;
    }
}

/// Make each existing file of the pre-migration backup of `source` readable by
/// its owner only (`0600`), returning the files whose mode this changed.
///
/// An older build wrote the backup with the default mode, readable by every
/// user under the usual umask. The daemon calls this when it opens
/// `daemon.sqlite` at start ([`crate::Database::open_daemon_database`]) and
/// the first history open calls it again before it checks the copy and
/// removes the backup (issue #71). A symbolic link is never followed or
/// changed. Off Unix it changes nothing: the file has its directory's access
/// control list, and every sandbox hides it by name.
///
/// # Errors
///
/// [`HistoryError::Index`] naming the first file that exists and could not be
/// tightened; every other file is still tightened.
pub fn tighten_pre_migration_backup(source: &Path) -> HistoryResult<Vec<PathBuf>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut tightened = Vec::new();
        let mut failure: Option<String> = None;
        for file in backup_files_for(source) {
            let metadata = match std::fs::symlink_metadata(&file) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    failure.get_or_insert_with(|| format!("{}: {error}", file.display()));
                    continue;
                }
            };
            if !metadata.file_type().is_file() || metadata.permissions().mode() & 0o777 == 0o600 {
                continue;
            }
            match std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)) {
                Ok(()) => tightened.push(file),
                Err(error) => {
                    failure.get_or_insert_with(|| format!("{}: {error}", file.display()));
                }
            }
        }
        match failure {
            Some(reason) => Err(HistoryError::Index(format!(
                "the pre-migration backup was not made owner-only: {reason}"
            ))),
            None => Ok(tightened),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = source;
        Ok(Vec::new())
    }
}

/// [`tighten_pre_migration_backup`], logging what it changed or why it could
/// not; it never fails its caller, an open that has its own work to do.
pub(crate) fn tighten_pre_migration_backup_logged(source: &Path) {
    match tighten_pre_migration_backup(source) {
        Ok(tightened) if tightened.is_empty() => {}
        Ok(tightened) => tracing::info!(
            files = ?tightened,
            "made the SDS3 pre-migration backup of the daemon database readable by its owner only"
        ),
        Err(error) => tracing::warn!(
            error = %error,
            "could not make the SDS3 pre-migration backup of the daemon database readable by its \
             owner only"
        ),
    }
}

/// The schema name a pre-migration backup is attached under while
/// [`BackupRecordIds::read`] reads it or [`restore_backup_only_records`]
/// restores from it.
const BACKUP_SCHEMA: &str = "ah_pre_sds3_backup";

/// The records a pre-migration backup holds, by id: what
/// [`BackupRecordIds::read`] reads of the file, which [`verify_backup_copied`]
/// checks, [`backfill_session_tombstones`] lists and
/// [`restore_backup_only_records`] restores from. They are read once per
/// check: the backup is a complete copy of `daemon.sqlite`, tens of gigabytes
/// on a hub.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackupRecordIds {
    /// Each adapter conversation's id, with its source.
    pub conversations: Vec<(String, String)>,
    /// Each chat-session record's id.
    pub sessions: Vec<String>,
}

impl BackupRecordIds {
    /// Read the ids the pre-migration backup at `backup` holds.
    ///
    /// The backup is attached on one connection of `daemon` (the pool over
    /// the `daemon.sqlite` it is a copy of), under that database's key first
    /// (a backup of an encrypted database is encrypted under the same key:
    /// SQLCipher's `ATTACH` without `KEY` uses the main database's), then as
    /// plaintext (a plaintext backup beside a database converted since,
    /// `KEY ''`; <https://www.zetetic.net/sqlcipher/sqlcipher-api/#attach>).
    /// Only the plaintext id columns are read
    /// (`history_conversations.conversation_id` and `source`,
    /// `chat_sessions.session_id`): nothing is decrypted and nothing is
    /// written. The connection detaches the backup before it returns to the
    /// pool, and is closed instead if it cannot.
    ///
    /// # Errors
    ///
    /// [`HistoryError::Index`] when the backup can be read neither way, and a
    /// database error.
    pub async fn read(daemon: &sqlx::AnyPool, backup: &Path) -> HistoryResult<Self> {
        let (conversations, sessions) = backup_record_ids(daemon, backup).await?;
        Ok(Self {
            conversations,
            sessions,
        })
    }
}

/// Check that `target` holds every record the pre-migration backup holds
/// (`backup`, as [`BackupRecordIds::read`] read it): each adapter
/// conversation and each chat-session record, by id, as [`verify_copy`]
/// checks those of the legacy tables (a chat-session record removed from
/// `target` on purpose is not missing, [`session_record_removed`]).
///
/// The backup is the file a verified check removes, so this checks the file
/// itself, not the legacy tables it was taken from: on a host where
/// `drop-legacy-history` has run, the tables are empty and the backup is the
/// only other copy of what the copy took over (issue #71). `daemon` is the
/// pool over the `daemon.sqlite` the backup is a copy of: its sync state
/// records the sessions merged into others.
///
/// # Errors
///
/// A database error of either store.
pub async fn verify_backup_copied(
    daemon: &sqlx::AnyPool,
    backup: &BackupRecordIds,
    target: &Fts5HistoryStore,
) -> HistoryResult<CopyVerification> {
    verify_backup_copied_excluding(daemon, backup, target, &SkippedRecords::default()).await
}

/// [`verify_backup_copied`], not counting the records the skip report lists
/// (`skipped`, [`SkippedRecords`]).
pub(crate) async fn verify_backup_copied_excluding(
    daemon: &sqlx::AnyPool,
    backup: &BackupRecordIds,
    target: &Fts5HistoryStore,
    skipped: &SkippedRecords,
) -> HistoryResult<CopyVerification> {
    let mut verification = CopyVerification::default();
    for (id, source) in &backup.conversations {
        if ADAPTER_SOURCES.contains(&source.as_str())
            && !skipped.conversations.contains(id)
            && !target.has_conversation(id).await?
        {
            verification.conversations_missing += 1;
        }
    }
    for id in &backup.sessions {
        if !skipped.sessions.contains(id)
            && !target.has_session_record(id).await?
            && !session_record_removed(daemon, target, id).await?
        {
            verification.sessions_missing += 1;
        }
    }
    Ok(verification)
}

/// Whether the chat-session record `id`, which `target` lacks, left it on
/// purpose (issue #71): a tombstone in `target` records its removal
/// ([`Fts5HistoryStore::has_session_tombstone`]: a session deleted since this
/// build, or one an older build deleted and `daemon.sqlite` records the
/// deletion of, [`backfill_session_tombstones`]), or the sync state in
/// `daemon` merged it into another session (an alias in
/// `chat_session_aliases`, which the merge writes as it removes the record).
/// The copy does not bring such a record back, and its check does not count
/// it as missing.
///
/// # Errors
///
/// A database error of either store.
pub async fn session_record_removed(
    daemon: &sqlx::AnyPool,
    target: &Fts5HistoryStore,
    id: &str,
) -> HistoryResult<bool> {
    if target.has_session_tombstone(id).await? {
        return Ok(true);
    }
    // The aliases are sync state that `daemon.sqlite`'s migrations create; a
    // database without the table has merged nothing.
    let aliases = sqlx::query(
        "SELECT 1 AS one FROM sqlite_master WHERE type = 'table' AND name = 'chat_session_aliases'",
    )
    .fetch_optional(daemon)
    .await?;
    if aliases.is_none() {
        return Ok(false);
    }
    Ok(
        sqlx::query("SELECT 1 AS one FROM chat_session_aliases WHERE old_session_id = ?")
            .bind(id)
            .fetch_optional(daemon)
            .await?
            .is_some(),
    )
}

/// The tables of `daemon.sqlite` that record a session's deletion, each keyed
/// by `session_id`: `session_deletions`, which a single-user server writes in
/// the transaction that deletes the session (since migration
/// `20261205000300`), and `direct_session_deletions`, which keeps a direct
/// session's deletion until its origin acknowledges it (since migration
/// `20261114000200`). See [`backfill_session_tombstones`].
const DELETION_RECORD_TABLES: [&str; 2] = ["session_deletions", "direct_session_deletions"];

/// A server's own record of session deletions beyond `daemon.sqlite`'s
/// tables ([`DELETION_RECORD_TABLES`]): whether the session with the given id
/// was deleted. The REST server's is the marker `deleted.json` that every
/// deletion through it has left in the session's recording directory since
/// 2026-11-11, on a server that keeps recordings (`recording_marked_deleted`
/// in `ah-rest-server`'s `session_deletion` module).
/// [`backfill_session_tombstones`] counts it as a deletion record
/// (landing-mgr's ruling of 2026-12-11, issue #71). It is called only for
/// sessions `history.sqlite` lacks, and should answer without waiting long:
/// the takeover calls it from an async task.
pub type DeletionCheck = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Which of [`DELETION_RECORD_TABLES`] the database behind `daemon` has: a
/// database its migrations have not reached yet lacks them, and records no
/// deletion.
async fn deletion_record_tables(daemon: &sqlx::AnyPool) -> HistoryResult<Vec<&'static str>> {
    let mut present = Vec::new();
    for table in DELETION_RECORD_TABLES {
        let found =
            sqlx::query("SELECT 1 AS one FROM sqlite_master WHERE type = 'table' AND name = ?")
                .bind(table)
                .fetch_optional(daemon)
                .await?;
        if found.is_some() {
            present.push(table);
        }
    }
    Ok(present)
}

/// Whether one of `tables` (the [`deletion_record_tables`] of `daemon`)
/// records the deletion of the session `id`.
async fn deletion_recorded(
    daemon: &sqlx::AnyPool,
    tables: &[&str],
    id: &str,
) -> HistoryResult<bool> {
    for table in tables {
        // `table` is one of the constant names above, never input.
        let found = sqlx::query(&format!(
            "SELECT 1 AS one FROM {table} WHERE session_id = ? LIMIT 1"
        ))
        .bind(id)
        .fetch_optional(daemon)
        .await?;
        if found.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Record a tombstone ([`TOMBSTONE_BACKFILLED`]) for each chat-session record
/// that the legacy tables of `legacy`'s database or the pre-migration
/// `backup` (as [`BackupRecordIds::read`] read it) list, that `target`
/// lacks, and whose deletion is recorded, unless its removal is accounted for
/// already ([`session_record_removed`]). A deletion is recorded by a row in
/// `legacy`'s `session_deletions` or `direct_session_deletions`, or by the
/// opener's own record, `deleted_elsewhere` ([`DeletionCheck`]: the server's
/// recording marker). Returns how many were added.
///
/// For a host an older build migrated (issue #71; landing-mgr's rulings of
/// 2026-12-11 on deleted sessions). That build removed a deleted session's
/// record from `history.sqlite` and recorded nothing there, so a record
/// `history.sqlite` lacks may be a deleted session or a record that build's
/// copy merely missed. Only a deletion record tells them apart: the record is
/// then taken as deleted, its tombstone keeps the copy from bringing it back,
/// and the check does not count it as missing. Every other record
/// `history.sqlite` lacks is copied ([`restore_backup_only_records`] and the
/// copy). A missing `sessions` row is not taken as a deletion record: a
/// session is indexed without one. Only chat-session records are backfilled:
/// nothing removes an adapter conversation from `history.sqlite`, so one
/// missing there is missing.
///
/// # Errors
///
/// A database error of either store.
pub async fn backfill_session_tombstones(
    legacy: &EncryptedChatHistoryStore,
    backup: Option<&BackupRecordIds>,
    target: &Fts5HistoryStore,
    deleted_elsewhere: Option<&DeletionCheck>,
) -> HistoryResult<u64> {
    let evidence = deletion_record_tables(legacy.pool()).await?;
    if evidence.is_empty() && deleted_elsewhere.is_none() {
        return Ok(0);
    }
    let mut listed = legacy.all_session_ids().await?;
    if let Some(backup) = backup {
        listed.extend(backup.sessions.iter().cloned());
    }
    listed.sort_unstable();
    listed.dedup();
    let mut deleted = Vec::new();
    for id in listed {
        if !target.has_session_record(&id).await?
            && !session_record_removed(legacy.pool(), target, &id).await?
            && (deletion_recorded(legacy.pool(), &evidence, &id).await?
                || deleted_elsewhere.is_some_and(|deleted| deleted(&id)))
        {
            deleted.push(id);
        }
    }
    Ok(target.record_session_tombstones(&deleted, TOMBSTONE_BACKFILLED).await?)
}

/// What [`restore_backup_only_records`] wrote back into `daemon.sqlite`'s
/// legacy tables.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RestoredRecords {
    /// Adapter conversations (`history_conversations` rows).
    pub conversations: u64,
    /// Chat-session records (`chat_sessions` rows).
    pub sessions: u64,
}

/// Write back into `daemon.sqlite`'s legacy tables (the database behind
/// `daemon`) each record that only the pre-migration backup at
/// `backup_path` still holds (`backup`, as [`BackupRecordIds::read`] read
/// it), so that the copy ([`copy_conversations_paced`]) takes it over and the
/// check then finds it in `target`. Returns how many were written back.
///
/// For a host an older build migrated (issue #71; landing-mgr's ruling of
/// 2026-12-11: records that build's copy merely missed are copied, and the
/// backup is never removed while a record exists only in it). Once
/// `drop-legacy-history` has run, such a record exists only in the backup,
/// and the copy reads the legacy tables only. A record only the backup holds
/// is one `target` lacks and the legacy tables lack: an adapter conversation,
/// or a chat-session record unless its removal is accounted for
/// ([`session_record_removed`], which counts the tombstones
/// [`backfill_session_tombstones`] wrote first).
///
/// Each row is copied as stored, by `INSERT … SELECT` of the columns both
/// tables have (a column `daemon.sqlite` has gained since keeps its default),
/// so nothing is decrypted here: the copy reads it through the SDS8 store, as
/// it reads every legacy record. The backup is a copy of the same database,
/// so the row is sealed under the keys the store holds, and the seals bind
/// the record's id and source, not the row. A row already there is left
/// alone. `pacing` paces the writes as it paces the copy's.
///
/// The backup is attached as [`BackupRecordIds::read`] attaches it, on one
/// connection of `daemon`, and detached before that connection returns to the
/// pool.
///
/// # Errors
///
/// A backup that can no longer be read, and a database error of either
/// store. The rows written back before the error stay; the next run skips
/// them.
pub async fn restore_backup_only_records(
    daemon: &sqlx::AnyPool,
    backup_path: &Path,
    backup: &BackupRecordIds,
    target: &Fts5HistoryStore,
    pacing: CopyPacing,
) -> HistoryResult<RestoredRecords> {
    let mut conversations = Vec::new();
    for (id, source) in &backup.conversations {
        if ADAPTER_SOURCES.contains(&source.as_str())
            && !target.has_conversation(id).await?
            && !legacy_row_exists(daemon, LegacyTable::CONVERSATIONS, id).await?
        {
            conversations.push(id.as_str());
        }
    }
    let mut sessions = Vec::new();
    for id in &backup.sessions {
        if !target.has_session_record(id).await?
            && !session_record_removed(daemon, target, id).await?
            && !legacy_row_exists(daemon, LegacyTable::SESSIONS, id).await?
        {
            sessions.push(id.as_str());
        }
    }
    if conversations.is_empty() && sessions.is_empty() {
        return Ok(RestoredRecords::default());
    }
    let mut connection = attach_backup(daemon, backup_path).await?;
    let restored = async {
        Ok::<_, HistoryError>(RestoredRecords {
            conversations: restore_rows(
                &mut connection,
                LegacyTable::CONVERSATIONS,
                &conversations,
                pacing,
            )
            .await?,
            sessions: restore_rows(&mut connection, LegacyTable::SESSIONS, &sessions, pacing)
                .await?,
        })
    }
    .await;
    detach_backup(connection).await;
    restored
}

/// A legacy table [`restore_backup_only_records`] writes back into, with its
/// key column.
#[derive(Debug, Clone, Copy)]
struct LegacyTable {
    name: &'static str,
    key: &'static str,
}

impl LegacyTable {
    const CONVERSATIONS: Self = Self {
        name: "history_conversations",
        key: "conversation_id",
    };
    const SESSIONS: Self = Self {
        name: "chat_sessions",
        key: "session_id",
    };
}

/// Whether `daemon.sqlite`'s legacy `table` holds the row `id`.
async fn legacy_row_exists(
    daemon: &sqlx::AnyPool,
    table: LegacyTable,
    id: &str,
) -> HistoryResult<bool> {
    let LegacyTable { name, key } = table;
    Ok(
        sqlx::query(&format!("SELECT 1 AS one FROM main.{name} WHERE {key} = ?"))
            .bind(id)
            .fetch_optional(daemon)
            .await?
            .is_some(),
    )
}

/// The names of the columns of `schema`.`table`, in their order.
async fn column_names(
    connection: &mut sqlx::AnyConnection,
    schema: &str,
    table: &str,
) -> HistoryResult<Vec<String>> {
    // Both names are constants of this module, never input.
    Ok(sqlx::query_scalar(&format!(
        "SELECT name FROM pragma_table_info('{table}', '{schema}') ORDER BY cid"
    ))
    .fetch_all(&mut *connection)
    .await?)
}

/// Copy the rows `ids` of `table` from the attached backup into
/// `daemon.sqlite`'s table on `connection` (see
/// [`restore_backup_only_records`]). Returns how many were written.
async fn restore_rows(
    connection: &mut sqlx::AnyConnection,
    table: LegacyTable,
    ids: &[&str],
    pacing: CopyPacing,
) -> HistoryResult<u64> {
    if ids.is_empty() {
        return Ok(0);
    }
    let LegacyTable { name, key } = table;
    let backup_columns = column_names(connection, BACKUP_SCHEMA, name).await?;
    let columns: Vec<String> = column_names(connection, "main", name)
        .await?
        .into_iter()
        .filter(|column| backup_columns.contains(column))
        .map(|column| format!("\"{}\"", column.replace('"', "\"\"")))
        .collect();
    let columns = columns.join(", ");
    // `ON CONFLICT … DO NOTHING` leaves a row the table has gained since the
    // ids were read, and, unlike `INSERT OR IGNORE`, still fails on any other
    // constraint, so no row is passed over silently. The `WHERE` also keeps
    // SQLite from reading `ON` as a join's.
    let insert = format!(
        "INSERT INTO main.{name} ({columns}) SELECT {columns} FROM {BACKUP_SCHEMA}.{name} \
         WHERE {key} = ? ON CONFLICT ({key}) DO NOTHING"
    );
    let mut restored = 0;
    for id in ids {
        let started = std::time::Instant::now();
        restored += sqlx::query(&insert).bind(*id).execute(&mut *connection).await?.rows_affected();
        pacing.pause_after(started.elapsed()).await;
    }
    Ok(restored)
}

/// Attach the pre-migration backup at `backup` under [`BACKUP_SCHEMA`] on one
/// connection of `daemon` (see [`BackupRecordIds::read`]), and return that
/// connection; hand it to [`detach_backup`] when done.
async fn attach_backup(
    daemon: &sqlx::AnyPool,
    backup: &Path,
) -> HistoryResult<sqlx::pool::PoolConnection<sqlx::Any>> {
    use sqlx::Connection as _;
    let name = backup
        .to_str()
        .ok_or_else(|| HistoryError::Index(format!("{} is not a UTF-8 path", backup.display())))?;
    // Spliced, not bound: ATTACH ... KEY takes no parameters.
    let quoted = name.replace('\'', "''");
    let detach = format!("DETACH DATABASE {BACKUP_SCHEMA}");
    let mut connection = daemon.acquire().await?;
    let mut refusal = String::new();
    for key in ["", " KEY ''"] {
        let attach = format!("ATTACH DATABASE '{quoted}' AS {BACKUP_SCHEMA}{key}");
        if let Err(error) = connection.execute(attach.as_str()).await {
            refusal = error.to_string();
            continue;
        }
        let readable = sqlx::query(&format!(
            "SELECT count(*) FROM {BACKUP_SCHEMA}.sqlite_master"
        ))
        .fetch_one(&mut *connection)
        .await;
        match readable {
            Ok(_) => return Ok(connection),
            Err(error) => {
                refusal = error.to_string();
                if connection.execute(detach.as_str()).await.is_err() {
                    let _ = connection.detach().close().await;
                    break;
                }
            }
        }
    }
    Err(HistoryError::Index(format!(
        "the pre-migration backup {} cannot be read: {refusal}",
        backup.display()
    )))
}

/// Detach the backup [`attach_backup`] attached from `connection`, which then
/// returns to the pool; a connection that cannot detach it is closed instead,
/// so no connection that still has the backup attached is handed out again.
async fn detach_backup(mut connection: sqlx::pool::PoolConnection<sqlx::Any>) {
    use sqlx::Connection as _;
    let detach = format!("DETACH DATABASE {BACKUP_SCHEMA}");
    if connection.execute(detach.as_str()).await.is_err() {
        let _ = connection.detach().close().await;
    }
}

/// The adapter conversation ids (with their sources) and the chat-session ids
/// the backup at `backup` holds, read on a connection of `daemon` (see
/// [`BackupRecordIds::read`]).
async fn backup_record_ids(
    daemon: &sqlx::AnyPool,
    backup: &Path,
) -> HistoryResult<(Vec<(String, String)>, Vec<String>)> {
    let mut connection = attach_backup(daemon, backup).await?;
    let read = async {
        let tables: Vec<String> = sqlx::query_scalar(&format!(
            "SELECT name FROM {BACKUP_SCHEMA}.sqlite_master WHERE type = 'table' \
             AND name IN ('history_conversations', 'chat_sessions')"
        ))
        .fetch_all(&mut *connection)
        .await?;
        let mut conversations = Vec::new();
        if tables.iter().any(|table| table == "history_conversations") {
            for row in sqlx::query(&format!(
                "SELECT conversation_id, source FROM {BACKUP_SCHEMA}.history_conversations"
            ))
            .fetch_all(&mut *connection)
            .await?
            {
                conversations.push((row.try_get("conversation_id")?, row.try_get("source")?));
            }
        }
        let sessions: Vec<String> = if tables.iter().any(|table| table == "chat_sessions") {
            sqlx::query_scalar(&format!(
                "SELECT session_id FROM {BACKUP_SCHEMA}.chat_sessions"
            ))
            .fetch_all(&mut *connection)
            .await?
        } else {
            Vec::new()
        };
        Ok::<_, sqlx::Error>((conversations, sessions))
    }
    .await;
    detach_backup(connection).await;
    Ok(read?)
}

/// What [`verify_copy`] found: the records of the legacy store that the target
/// does not hold.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CopyVerification {
    /// Adapter conversations of the legacy store missing from the target.
    pub conversations_missing: u64,
    /// Chat-session records of the legacy store missing from the target.
    pub sessions_missing: u64,
}

impl std::fmt::Display for CopyVerification {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} conversations and {} chat sessions",
            self.conversations_missing, self.sessions_missing
        )
    }
}

impl CopyVerification {
    /// Whether the target holds every record the copy takes over.
    #[must_use]
    pub const fn is_complete(&self) -> bool {
        self.conversations_missing == 0 && self.sessions_missing == 0
    }
}

/// Check that `target` holds every record [`copy_conversations`] takes over
/// from `legacy`: each adapter conversation and each chat-session record, by
/// id, listed afresh (so a record written while the copy ran counts too).
///
/// The copy can complete without taking every record over: a conversation the
/// listing names but whose transcript reads as absent is passed over, as is a
/// record an older binary writes after the listing. The backup is the recovery
/// copy of such a record, so it is removed only after this finds nothing
/// missing. A chat-session record removed from `target` on purpose is not
/// missing ([`session_record_removed`], issue #71). The sync cursors are not
/// checked: a cursor may be dropped ([`MigrationReport::cursors_dropped`]),
/// and its source then syncs again.
///
/// # Errors
///
/// A database error of either store.
pub async fn verify_copy(
    legacy: &EncryptedHistoryStore,
    target: &Fts5HistoryStore,
) -> HistoryResult<CopyVerification> {
    verify_copy_excluding(legacy, target, &SkippedRecords::default()).await
}

/// [`verify_copy`], not counting the records the skip report lists
/// (`skipped`, [`SkippedRecords`]).
pub(crate) async fn verify_copy_excluding(
    legacy: &EncryptedHistoryStore,
    target: &Fts5HistoryStore,
    skipped: &SkippedRecords,
) -> HistoryResult<CopyVerification> {
    let filter = HistoryFilter::of_sources(ADAPTER_SOURCES);
    let mut verification = CopyVerification::default();
    for id in legacy.conversation_ids(&filter).await? {
        if !skipped.conversations.contains(&id) && !target.has_conversation(&id).await? {
            verification.conversations_missing += 1;
        }
    }
    for id in legacy.inner().all_session_ids().await? {
        if !skipped.sessions.contains(&id)
            && !target.has_session_record(&id).await?
            && !session_record_removed(legacy.inner().pool(), target, &id).await?
        {
            verification.sessions_missing += 1;
        }
    }
    Ok(verification)
}

/// The skip report beside `history` (`<history.sqlite>.sds3-skipped`): the
/// records a takeover passed over because they cannot be read
/// ([`SkippedRecords`]).
#[must_use]
pub fn skipped_records_path(history: &Path) -> PathBuf {
    sidecar(history, ".sds3-skipped")
}

/// The legacy records a takeover of an older build's copy passed over because
/// their payload cannot be decrypted or decoded, which it does only when the
/// operator asks (issue #71, fleet-review-1's Low of 2026-12-11; the
/// `skip_unreadable_records` of the history open's takeover options). This is
/// what the skip report beside `history.sqlite` lists
/// ([`skipped_records_path`]).
///
/// The copy does not try a listed record again, and the check does not count
/// it as missing, so the copy can verify and the pre-migration backup go: a
/// record no key of the store opens would otherwise keep the takeover failing
/// at every start. The record is lost with the backup; the report stays, as
/// the record of what was given up.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkippedRecords {
    /// Adapter conversations, by id.
    pub conversations: BTreeSet<String>,
    /// Chat-session records, by id.
    pub sessions: BTreeSet<String>,
}

impl SkippedRecords {
    /// The start of a report line naming an adapter conversation.
    const CONVERSATION: &'static str = "conversation ";
    /// The start of a report line naming a chat-session record.
    const SESSION: &'static str = "session ";

    /// Whether no record is listed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.conversations.is_empty() && self.sessions.is_empty()
    }

    /// The skip report beside `history`; with no report, an empty one.
    ///
    /// # Errors
    ///
    /// [`HistoryError::Index`] when the report cannot be read, or holds a line
    /// that names neither kind of record.
    pub fn read_beside(history: &Path) -> HistoryResult<Self> {
        let path = skipped_records_path(history);
        let failed = |what: String| {
            HistoryError::Index(format!("the skip report {}: {what}", path.display()))
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => return Err(failed(error.to_string())),
        };
        let mut skipped = Self::default();
        for line in text.lines().filter(|line| !line.is_empty()) {
            if let Some(id) = line.strip_prefix(Self::CONVERSATION) {
                skipped.conversations.insert(id.to_string());
            } else if let Some(id) = line.strip_prefix(Self::SESSION) {
                skipped.sessions.insert(id.to_string());
            } else {
                return Err(failed(format!("a line names no record: {line:?}")));
            }
        }
        Ok(skipped)
    }

    /// Write the report beside `history`, one record per line, readable by its
    /// owner only, in place of any earlier report.
    ///
    /// # Errors
    ///
    /// [`HistoryError::Index`] when it cannot be written, or an id holds a
    /// line break (the report could not name it).
    pub fn write_beside(&self, history: &Path) -> HistoryResult<()> {
        let path = skipped_records_path(history);
        let mut text = String::new();
        for (kind, ids) in [
            (Self::CONVERSATION, &self.conversations),
            (Self::SESSION, &self.sessions),
        ] {
            for id in ids {
                if id.contains(['\n', '\r']) {
                    return Err(HistoryError::Index(format!(
                        "a record passed over has an id the skip report cannot name: {id:?}"
                    )));
                }
                text.push_str(kind);
                text.push_str(id);
                text.push('\n');
            }
        }
        replace_owner_only(&path, text.as_bytes()).map_err(|error| {
            HistoryError::Index(format!("the skip report {}: {error}", path.display()))
        })
    }
}

/// Whether `error` is a record's payload that cannot be read: a seal no key of
/// the store opens, a frame or a compressed payload that is not one, or a
/// payload that is not the record. A database or key error is not: passing
/// over a record for one would hide a failure the next start may not have.
fn record_unreadable(error: &HistoryError) -> bool {
    matches!(
        error,
        HistoryError::Store(
            ChatHistoryError::Crypto(_)
                | ChatHistoryError::Compression(_)
                | ChatHistoryError::InvalidFraming(_)
                | ChatHistoryError::Serde(_)
        )
    )
}

/// Replace `path` with `bytes`: written readable by its owner only to a
/// temporary file beside it, then renamed over it, so a reader never finds
/// half a file.
fn replace_owner_only(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temporary = sidecar(path, ".tmp");
    match std::fs::remove_file(&temporary) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut file = crate::connection::create_owner_only(&temporary)?;
    let written = std::io::Write::write_all(&mut file, bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = written.and_then(|()| std::fs::rename(&temporary, path)) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(())
}

/// The flag beside `history.sqlite` that says a takeover wrote records back
/// into the legacy tables of the `daemon.sqlite` beside it
/// ([`legacy_tables_refilled_beside`]): `<history.sqlite>.sds3-legacy-refilled`.
fn legacy_refill_flag_path(history: &Path) -> PathBuf {
    sidecar(history, ".sds3-legacy-refilled")
}

/// Whether a takeover of an older build's copy wrote records back into the
/// legacy tables of the `daemon.sqlite` at `daemon`
/// ([`restore_backup_only_records`]) since `drop-legacy-history` last dropped
/// them (issue #71, fleet-review-1's Low of 2026-12-11). On a host where that
/// step had run (the hub), the tables hold records again, which
/// `history.sqlite` holds as well once the copy is verified, so the step needs
/// to run again. [`drop_legacy_history_tables_only`] clears it.
#[must_use]
pub fn legacy_tables_refilled_beside(daemon: &Path) -> bool {
    std::fs::symlink_metadata(legacy_refill_flag_path(&history_database_path_beside(
        daemon,
    )))
    .is_ok()
}

/// Record that the takeover wrote `restored` back into the legacy tables of
/// the `daemon.sqlite` beside `history` ([`legacy_tables_refilled_beside`]).
pub(crate) fn flag_legacy_tables_refilled(
    history: &Path,
    restored: RestoredRecords,
) -> std::io::Result<()> {
    let text = format!(
        "the SDS3 takeover wrote {} conversations and {} chat-session records back into \
         daemon.sqlite's legacy tables; run drop-legacy-history again once the copy is verified\n",
        restored.conversations, restored.sessions
    );
    replace_owner_only(&legacy_refill_flag_path(history), text.as_bytes())
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

fn sidecar_of(path: &Path, suffix: &str) -> PathBuf {
    sidecar(path, suffix)
}

/// Copy `from` to the new file `to`, created readable by its owner only
/// ([`crate::connection::create_owner_only`]); a copy that fails partway is
/// removed.
fn copy_file(from: &Path, to: &Path) -> HistoryResult<()> {
    let failed =
        |error: std::io::Error| HistoryError::Index(format!("backup copy failed: {error}"));
    let mut output = crate::connection::create_owner_only(to).map_err(failed)?;
    let copied = std::fs::File::open(from)
        .and_then(|mut input| std::io::copy(&mut input, &mut output))
        .and_then(|_| output.sync_all());
    if let Err(error) = copied {
        drop(output);
        let _ = std::fs::remove_file(to);
        return Err(failed(error));
    }
    Ok(())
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
    copy_conversations_skipping(
        legacy,
        target,
        pacing,
        false,
        &mut SkippedRecords::default(),
        &mut None,
    )
    .await
}

/// [`copy_conversations_paced`], passing over each record `skipped` lists,
/// and, with `skip_unreadable`, each record whose payload cannot be read
/// ([`record_unreadable`]), which it adds to `skipped` instead of failing
/// ([`SkippedRecords`], issue #71). What it passed over before a failure stays
/// in `skipped`. A record it could not copy is named in `failed_on`
/// (`adapter conversation <id>` or `chat-session record <id>`), for the
/// takeover's error (fleet-review-1's Low of 2026-12-11).
pub(crate) async fn copy_conversations_skipping(
    legacy: &EncryptedHistoryStore,
    target: &Fts5HistoryStore,
    pacing: CopyPacing,
    skip_unreadable: bool,
    skipped: &mut SkippedRecords,
    failed_on: &mut Option<String>,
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
            if target.has_conversation(id).await? || skipped.conversations.contains(id) {
                report.skipped += 1;
                continue;
            }
            let transcript = match legacy.transcript(id, &filter).await {
                Ok(Some(transcript)) => transcript,
                Ok(None) => continue,
                Err(error) if skip_unreadable && record_unreadable(&error) => {
                    tracing::warn!(
                        conversation_id = %id,
                        error = %error,
                        "chat history: passed over an adapter conversation that cannot be read, \
                         as asked"
                    );
                    skipped.conversations.insert(id.clone());
                    continue;
                }
                Err(error) => {
                    *failed_on = Some(format!("adapter conversation {id}"));
                    return Err(error);
                }
            };
            let started = std::time::Instant::now();
            if let Err(error) = target.upsert_transcript(&transcript).await {
                *failed_on = Some(format!("adapter conversation {id}"));
                return Err(error);
            }
            report.copied += 1;
            pacing.pause_after(started.elapsed()).await;
        }
    }
    let (copied, dropped) = copy_sync_cursors(legacy, target).await?;
    report.cursors_copied = copied;
    report.cursors_dropped = dropped;
    let (copied, passed) = copy_session_records(
        legacy.inner(),
        target,
        pacing,
        skip_unreadable,
        skipped,
        failed_on,
    )
    .await?;
    report.sessions_copied = copied;
    report.sessions_skipped = passed;
    Ok(report)
}

/// Copy every chat-session record of the legacy `chat_sessions` into
/// `target`'s, skipping one already there, one removed from it on purpose
/// ([`session_record_removed`], issue #71) and one the skip report lists, and
/// with `skip_unreadable`, passing over one that cannot be read, which it adds
/// to `skipped` ([`copy_conversations_skipping`]); a record it could not
/// copy is named in `failed_on`. Returns how many were copied and skipped.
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
    skip_unreadable: bool,
    skipped: &mut SkippedRecords,
    failed_on: &mut Option<String>,
) -> HistoryResult<(u64, u64)> {
    let (mut copied, mut passed) = (0u64, 0u64);
    for id in legacy.all_session_ids().await? {
        if target.has_session_record(&id).await? || skipped.sessions.contains(&id) {
            passed += 1;
            continue;
        }
        // Issue #71: a record removed from `history.sqlite` on purpose stays
        // removed; the legacy table still holds it, since the online path
        // drops nothing there.
        if session_record_removed(legacy.pool(), target, &id).await? {
            passed += 1;
            continue;
        }
        let record = match legacy.session_record(&id).await.map_err(HistoryError::from) {
            Ok(Some(record)) => record,
            Ok(None) => continue,
            Err(error) if skip_unreadable && record_unreadable(&error) => {
                tracing::warn!(
                    session_id = %id,
                    error = %error,
                    "chat history: passed over a chat-session record that cannot be read, as asked"
                );
                skipped.sessions.insert(id);
                continue;
            }
            Err(error) => {
                *failed_on = Some(format!("chat-session record {id}"));
                return Err(error);
            }
        };
        let started = std::time::Instant::now();
        let put = match target.put_session_record(&record).await {
            Ok(put) => put,
            Err(error) => {
                *failed_on = Some(format!("chat-session record {id}"));
                return Err(error.into());
            }
        };
        if put {
            copied += 1;
            pacing.pause_after(started.elapsed()).await;
        } else {
            passed += 1;
        }
    }
    Ok((copied, passed))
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
///
/// Once the tables are dropped, it clears the flag that a takeover wrote
/// records back into them ([`legacy_tables_refilled_beside`], issue #71); a
/// flag it cannot clear is logged.
pub async fn drop_legacy_history_tables_only(pool: &sqlx::AnyPool) -> HistoryResult<()> {
    for table in LEGACY_HISTORY_TABLES {
        pool.execute(format!("DROP TABLE IF EXISTS {table}").as_str()).await?;
    }
    if let Some(daemon) = super::open::sqlite_file(pool).await? {
        let flag = legacy_refill_flag_path(&history_database_path_beside(&daemon));
        match std::fs::remove_file(&flag) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => tracing::warn!(
                error = %error,
                flag = %flag.display(),
                "chat history: dropped the legacy tables, but could not clear the flag that a \
                 takeover wrote records back into them"
            ),
        }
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
/// keeping a backup, idempotently and resumably, then, once the copy verifies
/// ([`verify_copy`]), dropping the legacy tables, vacuuming and removing the
/// backup ([`remove_pre_migration_backup`]).
///
/// Returns a report of what was copied. Safe to call repeatedly: a second call
/// finds the legacy tables empty (recreated empty on open) and changes no
/// record; it still backs the file up again (the first backup is gone),
/// vacuums, and removes that new backup.
///
/// # Errors
///
/// A failed backup, open or copy, and an incomplete copy, each before anything
/// is dropped and with the backup kept; a failed drop or `VACUUM`, with the
/// backup kept; and a backup that could not be removed after a completed
/// migration (the error names it).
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
    report.backup_path = Some(backup.clone());

    // Drop only what the target verifiably holds: an incomplete copy keeps the
    // legacy tables and the backup, its recovery copy.
    let verification = verify_copy(&legacy, &target).await?;
    if !verification.is_complete() {
        return Err(HistoryError::Index(format!(
            "the copy into {} is incomplete ({} conversations and {} chat sessions are missing); \
             the legacy tables were not dropped and the backup {} is kept",
            history_path.display(),
            verification.conversations_missing,
            verification.sessions_missing,
            backup.display()
        )));
    }

    // Everything the legacy store can still list is now in the target: drop and
    // vacuum. (If a new conversation were written concurrently it would be the
    // writer's responsibility to target `history.sqlite`; the daemon is
    // single-writer for its own database.)
    drop_legacy_history_tables(&legacy_store).await?;
    report.dropped = true;

    // The history is in the target, verified: the backup, a complete copy of
    // `daemon.sqlite` (plaintext while the database is), has served.
    remove_pre_migration_backup(daemon_path)?;
    report.backup_removed = true;
    Ok(report)
}
