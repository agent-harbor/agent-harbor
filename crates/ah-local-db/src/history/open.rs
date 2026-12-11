// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which store serves the history, and the migration on its first open (SDS3
//! cutover step 3; `specs/Encrypted-Chat-History-Database.md` § "Page-level
//! encryption of the history database (SDS2, SDS3)", "The cutover").
//!
//! [`open_history_backend`] is the one place a daemon, a server or the CLI
//! turns the chat history's SDS8 store (over `daemon.sqlite`, which keeps the
//! sync state) into the store its readers use:
//!
//! - over a SQLite **file**, the page-encrypted `history.sqlite` beside it
//!   ([`Fts5HistoryStore`], keyed from the history master key), with the
//!   SDS8 store attached as its sync state; on the first open after an
//!   upgrade the history still in `daemon.sqlite` is migrated into it first
//!   (decision (4) of 2026-11-17: on the first history open, not at daemon
//!   start, so a keychain prompt never blocks startup);
//! - over an in-memory SQLite database (tests), the SDS8 store itself,
//!   unchanged.
//!
//! Over PostgreSQL the history is the content store of FSA12
//! ([`PgContentStore`], [`HistoryBackend::Content`]), which a server opens
//! itself for the request's tenant and member: it needs the database handle
//! that signs each transaction, and no SDS8 store opens over PostgreSQL
//! (`EncryptedChatHistoryStore::open_for_session_index` refuses it).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use fs2::FileExt as _;
use sqlx::Row as _;

use super::fts_store::{Fts5HistoryStore, history_database_key, history_database_path_beside};
use super::migration::{
    BackupRecordIds, CopyPacing, CopyVerification, DeletionCheck, RestoredRecords, SkippedRecords,
    backfill_session_tombstones, backup_before_migration, backup_files_for, backup_path_for,
    copy_conversations_paced, copy_conversations_skipping, flag_legacy_tables_refilled,
    remove_pre_migration_backup, restore_backup_only_records, skipped_records_path,
    tighten_pre_migration_backup_logged, verify_backup_copied_excluding, verify_copy_excluding,
};
use super::pg_session_index::PgSessionIndex;
use super::pg_store::PgContentStore;
use super::sessions::{ChatSessionStore, SessionIndexStore};
use super::{EncryptedHistoryStore, HistoryStore};
use crate::chat_history::{ChatHistoryError, ChatHistoryResult, EncryptedChatHistoryStore};

/// The store that serves the history (see the module documentation).
#[derive(Clone)]
pub enum HistoryBackend {
    /// The SDS8 store over an in-memory SQLite database.
    Sealed(EncryptedChatHistoryStore),
    /// The SDS3 store over `history.sqlite`, its sync state in
    /// `daemon.sqlite`.
    Paged(Fts5HistoryStore),
    /// The PostgreSQL content store of one tenant and member (FSA12).
    Content(PgContentStore),
}

impl std::fmt::Debug for HistoryBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sealed(_) => f.write_str("HistoryBackend::Sealed"),
            Self::Paged(_) => f.write_str("HistoryBackend::Paged"),
            Self::Content(_) => f.write_str("HistoryBackend::Content"),
        }
    }
}

impl HistoryBackend {
    /// The chat-session seam.
    pub fn sessions(&self) -> &dyn ChatSessionStore {
        match self {
            Self::Sealed(store) => store,
            Self::Paged(store) => store,
            Self::Content(store) => store,
        }
    }

    /// The chat-session seam, owned.
    pub fn into_sessions(self) -> Box<dyn ChatSessionStore> {
        match self {
            Self::Sealed(store) => Box::new(store),
            Self::Paged(store) => Box::new(store),
            Self::Content(store) => Box::new(store),
        }
    }

    /// The conversation-model seam (`/api/v1/history/*`, the adapters).
    pub fn history(&self) -> Box<dyn HistoryStore> {
        match self {
            Self::Sealed(store) => Box::new(EncryptedHistoryStore::new(store.clone())),
            Self::Paged(store) => Box::new(store.clone()),
            Self::Content(store) => Box::new(store.clone()),
        }
    }

    /// The coding-session index. Over PostgreSQL it lives on the content
    /// store's relation ([`PgSessionIndex`]).
    pub fn into_index(self) -> Arc<dyn SessionIndexStore> {
        self.into_index_with(None)
    }

    /// [`Self::into_index`] for a server configured with `index_features`:
    /// over PostgreSQL the index writes and searches with them (the default
    /// ones when `None`); `history.sqlite` was built with them when it was
    /// opened ([`open_history_backend_with`]).
    pub fn into_index_with(
        self,
        index_features: Option<super::HistoryIndexFeatures>,
    ) -> Arc<dyn SessionIndexStore> {
        match self {
            Self::Sealed(store) => Arc::new(store),
            Self::Paged(store) => Arc::new(store),
            Self::Content(_) => Arc::new(PgSessionIndex::with_features(
                index_features.unwrap_or_default(),
            )),
        }
    }
}

/// The SQLite file `pool` is on, or `None` for PostgreSQL or an in-memory
/// database.
pub(super) async fn sqlite_file(pool: &sqlx::AnyPool) -> ChatHistoryResult<Option<PathBuf>> {
    if crate::db_time::backend_is_postgres(pool).await? {
        return Ok(None);
    }
    let row = sqlx::query("SELECT file FROM pragma_database_list WHERE name = 'main'")
        .fetch_optional(pool)
        .await?;
    let file: Option<String> = match row {
        Some(row) => row.try_get("file")?,
        None => None,
    };
    Ok(file.filter(|file| !file.is_empty()).map(PathBuf::from))
}

/// Whether `daemon.sqlite` still holds history the SDS3 store has not taken
/// over: a chat-session record, an adapter conversation or a sync cursor.
async fn has_legacy_history(pool: &sqlx::AnyPool) -> ChatHistoryResult<bool> {
    let row = sqlx::query(
        "SELECT (EXISTS (SELECT 1 FROM chat_sessions) \
             OR EXISTS (SELECT 1 FROM history_conversations) \
             OR EXISTS (SELECT 1 FROM history_sync_cursors)) AS pending",
    )
    .fetch_one(pool)
    .await?;
    Ok(row.try_get::<i64, _>("pending")? != 0)
}

/// The lock file that serializes the migration between processes.
fn migration_lock_path(history: &Path) -> PathBuf {
    let mut name = history.as_os_str().to_os_string();
    name.push(".migrate.lock");
    PathBuf::from(name)
}

/// The marker that records the copy: `<history.sqlite>.sds3-migrated`.
///
/// The online open never drops or `VACUUM`s `daemon.sqlite`: on a 44 GB
/// database one `DROP TABLE` held the write lock for over an hour (every
/// write failed after the busy timeout) and the `VACUUM` after it rewrites
/// the whole file. The legacy tables stay in place, and this marker is what
/// tells the next open the copy is done, since `has_legacy_history` would
/// otherwise stay true for ever and re-run the copy on every open.
///
/// It also records what the check of the copy found ([`MigrationRecord`],
/// issue #71): [`MARKER_VERIFIED`], or [`MARKER_UNVERIFIED`] and what is
/// missing. An older build wrote `sds3 copy complete` and checked nothing.
fn migrated_marker_path(history: &Path) -> PathBuf {
    let mut name = history.as_os_str().to_os_string();
    name.push(".sds3-migrated");
    PathBuf::from(name)
}

/// The marker's content once the check found the copy complete.
pub const MARKER_VERIFIED: &str = "sds3 copy verified\n";

/// The start of the marker's content when the check found records missing,
/// or could not run; what follows says which.
pub const MARKER_UNVERIFIED: &str = "sds3 copy unverified";

/// What the SDS3 migration recorded of its copy of the chat history beside a
/// `daemon.sqlite` (issue #71).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MigrationRecord {
    /// No copy is recorded: no marker, or a marker without its
    /// `history.sqlite` (deleted to migrate again), which does not count.
    None,
    /// The copy was checked: `history.sqlite` holds every adapter
    /// conversation and chat-session record that `daemon.sqlite`'s legacy
    /// tables list and that the pre-migration backup holds.
    Verified,
    /// The copy was checked, and records are missing from `history.sqlite`
    /// (or the check could not run); the text says which.
    Unverified(String),
    /// A copy nothing checked: the marker an older build wrote (`sds3 copy
    /// complete`), or a marker that cannot be read.
    Unchecked,
}

impl MigrationRecord {
    /// Whether the copy is verified: the one record that the steps which
    /// remove what the copy took over (`drop-legacy-history`, which drops
    /// the legacy tables, and `encrypt-database`, which removes the backup)
    /// accept.
    #[must_use]
    pub const fn is_verified(&self) -> bool {
        matches!(self, Self::Verified)
    }
}

impl std::fmt::Display for MigrationRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None => f.write_str("no copy is recorded"),
            Self::Verified => f.write_str("the copy is verified"),
            Self::Unverified(what) => write!(f, "the copy is unverified: {what}"),
            Self::Unchecked => f.write_str("an older build recorded a copy it did not check"),
        }
    }
}

/// What the marker beside `history` records ([`MigrationRecord`]). A marker
/// without its `history.sqlite` (the file was deleted) does not count: the
/// legacy tables are still there and are copied again.
fn migration_record(history: &Path) -> MigrationRecord {
    if !history.exists() {
        return MigrationRecord::None;
    }
    match std::fs::read(migrated_marker_path(history)) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => MigrationRecord::None,
        Err(_) => MigrationRecord::Unchecked,
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            if text.trim_end() == MARKER_VERIFIED.trim_end() {
                MigrationRecord::Verified
            } else if let Some(what) = text.strip_prefix(MARKER_UNVERIFIED) {
                MigrationRecord::Unverified(what.trim_start_matches(':').trim().to_string())
            } else {
                MigrationRecord::Unchecked
            }
        }
    }
}

/// What the SDS3 migration recorded of its copy for the `daemon.sqlite` at
/// `daemon`: its marker, and the `history.sqlite` beside it
/// ([`MigrationRecord`]).
#[must_use]
pub fn migration_record_beside(daemon: &Path) -> MigrationRecord {
    migration_record(&history_database_path_beside(daemon))
}

/// Whether the SDS3 migration recorded a VERIFIED copy for the
/// `daemon.sqlite` at `daemon` ([`MigrationRecord::Verified`]). The offline
/// `drop-legacy-history` step requires it: a copy recorded unverified, or
/// one an older build recorded without checking it, may lack a record that
/// the legacy tables hold (issue #71).
#[must_use]
pub fn migration_recorded_beside(daemon: &Path) -> bool {
    migration_record_beside(daemon).is_verified()
}

/// A set of `history.sqlite` files, kept for the life of this process
/// ([`CHECKED_THIS_PROCESS`], [`DEFERRED_THIS_PROCESS`]).
struct ProcessHistories(std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<PathBuf>>>);

impl ProcessHistories {
    const fn new() -> Self {
        Self(std::sync::OnceLock::new())
    }

    fn set(&self) -> std::sync::MutexGuard<'_, std::collections::HashSet<PathBuf>> {
        self.0
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn holds(&self, history: &Path) -> bool {
        self.set().contains(history)
    }

    fn mark(&self, history: &Path, held: bool) {
        let mut set = self.set();
        if held {
            set.insert(history.to_path_buf());
        } else {
            set.remove(history);
        }
    }
}

/// The `history.sqlite` files this process has checked
/// ([`migrate_on_first_open`]): the check runs once per process start, so a
/// copy recorded unverified, or a backup that could not be removed, is not
/// checked again on every open (a server opens the history on every
/// request). A `history.sqlite` that is deleted leaves the set
/// ([`open_history_backend`]), so its replacement is migrated and checked.
static CHECKED_THIS_PROCESS: ProcessHistories = ProcessHistories::new();

/// The `history.sqlite` files whose older build's copy an open of this
/// process checked without taking it over, and left for an open that takes
/// it over ([`TakeoverOptions`], issue #71): an open that cannot take it over
/// does not check it again, and one that can still takes it over.
static DEFERRED_THIS_PROCESS: ProcessHistories = ProcessHistories::new();

fn checked_here(history: &Path) -> bool {
    CHECKED_THIS_PROCESS.holds(history)
}

fn mark_checked_here(history: &Path, checked: bool) {
    CHECKED_THIS_PROCESS.mark(history, checked);
    if !checked {
        DEFERRED_THIS_PROCESS.mark(history, false);
    }
}

/// Forget that this process checked the copy beside the `daemon.sqlite` at
/// `daemon` ([`CHECKED_THIS_PROCESS`], [`DEFERRED_THIS_PROCESS`]), as the
/// next process start does: the next history open checks the copy again. For
/// tests that stand for two starts of the server within one process.
#[doc(hidden)]
pub fn forget_this_process_check_for_tests(daemon: &Path) {
    mark_checked_here(&history_database_path_beside(daemon), false);
    // The open keys the set by the path SQLite reports, which may have its
    // symbolic links resolved.
    if let Ok(resolved) = std::fs::canonicalize(daemon) {
        mark_checked_here(&history_database_path_beside(&resolved), false);
    }
}

/// Whether any file of the pre-migration backup of `daemon` is there.
fn pre_migration_backup_present(daemon: &Path) -> bool {
    backup_files_for(daemon)
        .iter()
        .any(|file| std::fs::symlink_metadata(file).is_ok())
}

/// Whether this open has work for [`migrate_on_first_open`].
///
/// - Legacy history that no copy has taken over (no marker): on every open,
///   as before issue #71, so rows an older binary writes are taken over at
///   the next open.
/// - A copy recorded unverified, or by an older build that checked nothing,
///   and a pre-migration backup still beside `daemon`: once per process start
///   ([`CHECKED_THIS_PROCESS`]), since a server opens the history on every
///   request. An older build's copy that an open which cannot take it over
///   left ([`DEFERRED_THIS_PROCESS`]) is still work for one that can
///   (`taking_over`).
async fn migration_pending(
    pool: &sqlx::AnyPool,
    daemon: &Path,
    history: &Path,
    taking_over: bool,
) -> ChatHistoryResult<bool> {
    let record = migration_record(history);
    if record == MigrationRecord::None && has_legacy_history(pool).await? {
        return Ok(true);
    }
    if checked_here(history) || (!taking_over && DEFERRED_THIS_PROCESS.holds(history)) {
        return Ok(false);
    }
    Ok(match record {
        MigrationRecord::Verified | MigrationRecord::None => pre_migration_backup_present(daemon),
        MigrationRecord::Unverified(_) | MigrationRecord::Unchecked => true,
    })
}

/// Turn the SDS8 store `sync` into the store that serves the history (see
/// the module documentation), migrating what `daemon.sqlite` still holds on
/// the first open.
///
/// The migration takes `<history.sqlite>.migrate.lock`, so two processes
/// opening at once migrate once; it backs `daemon.sqlite` up first
/// ([`backup_before_migration`], owner-only), copies idempotently and
/// resumably, checks the copy against both the legacy tables and the backup
/// ([`check_copy`]), and records the result in a marker
/// ([`migrated_marker_path`], [`MigrationRecord`]). Only a verified copy
/// removes the backup; an unverified one keeps it. It does not drop the
/// legacy tables or `VACUUM` `daemon.sqlite` (that is an explicit offline
/// step, `drop_legacy_history_tables`): nothing reads the tables any more.
///
/// Issue #71: a host an older build migrated has that build's marker, which
/// vouches for a copy nothing checked, and its plaintext backup. This open
/// only checks such a copy, once per process start: a complete one is
/// recorded verified and the backup removed; an incomplete one is left as it
/// is (its marker, and the backup) for an open that can take it over
/// ([`open_history_backend_with_options`] with [`TakeoverOptions`]), since
/// only the opener knows of the deletions `daemon.sqlite` does not record. A
/// copy this build recorded is not copied again: one recorded unverified is
/// checked again at the next start.
///
/// # Errors
///
/// The database error, a failed copy or backup, or a `history.sqlite` that
/// cannot be opened under the history key.
pub async fn open_history_backend(
    sync: EncryptedChatHistoryStore,
) -> ChatHistoryResult<HistoryBackend> {
    open_history_backend_with(sync, None).await
}

/// How an open takes over the copy an older build recorded on the host
/// (issue #71; landing-mgr's rulings of 2026-12-11): [`HistoryOpenOptions`].
///
/// The takeover runs at the first such open of each process start, legacy
/// tables present or dropped: the sessions whose deletion is recorded are
/// recorded as removed ([`backfill_session_tombstones`]: a row in
/// `session_deletions` or `direct_session_deletions`, or
/// [`Self::deleted_elsewhere`]), the records only the pre-migration backup
/// still holds are written back into the legacy tables
/// ([`restore_backup_only_records`]), the copy takes over every record
/// `history.sqlite` lacks, and the copy is checked as this build's own copy
/// is. If any of that fails, the older build's marker and the backup are
/// kept, and the next start tries again. A session that build deleted with no
/// record of the deletion anywhere is taken as one its copy missed, and
/// comes back.
#[derive(Clone, Default)]
pub struct TakeoverOptions {
    /// The opener's own record of session deletions ([`DeletionCheck`]): the
    /// REST server's recording marker, `deleted.json`, when it keeps
    /// recordings. `None` for an opener that keeps no such record (a server
    /// without a recordings directory): only `daemon.sqlite`'s rows count.
    pub deleted_elsewhere: Option<DeletionCheck>,
    /// Pass over a record whose payload cannot be decrypted or decoded, and
    /// list it in the skip report beside `history.sqlite`
    /// ([`SkippedRecords`], [`skipped_records_path`]), instead of failing the
    /// takeover at every start; the check does not count a listed record, so
    /// the copy can verify and the backup go, and the record is lost with it.
    /// The operator's way out of a record no key opens (fleet-review-1's Low
    /// of 2026-12-11); off by default.
    pub skip_unreadable_records: bool,
}

impl std::fmt::Debug for TakeoverOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TakeoverOptions")
            .field(
                "deleted_elsewhere",
                &self.deleted_elsewhere.as_ref().map(|_| "a deletion check"),
            )
            .field("skip_unreadable_records", &self.skip_unreadable_records)
            .finish()
    }
}

/// What [`open_history_backend_with_options`] does beyond opening the store.
#[derive(Debug, Clone, Default)]
pub struct HistoryOpenOptions {
    /// The server's `[history] index-features`, as
    /// [`open_history_backend_with`] takes them.
    pub index_features: Option<super::HistoryIndexFeatures>,
    /// Take over the copy an older build recorded ([`TakeoverOptions`]).
    /// `None`, as [`open_history_backend`] opens: such a copy is only
    /// checked, and left as it is when it is incomplete.
    pub take_over: Option<TakeoverOptions>,
}

/// [`open_history_backend_with`], and, with [`HistoryOpenOptions::take_over`],
/// the takeover of a copy an older build recorded ([`TakeoverOptions`]). The
/// server opens the history this way, with what it knows of the deletions.
///
/// # Errors
///
/// As [`open_history_backend_with`].
pub async fn open_history_backend_with_options(
    sync: EncryptedChatHistoryStore,
    options: HistoryOpenOptions,
) -> ChatHistoryResult<HistoryBackend> {
    let HistoryOpenOptions {
        index_features,
        take_over,
    } = options;
    // Boxed, as each step is a large future (an open may migrate and rebuild).
    let backend = Box::pin(open_history_backend_unconfigured(sync, take_over.as_ref())).await?;
    if let (HistoryBackend::Paged(store), Some(wanted)) = (&backend, index_features) {
        if store.index_features() != wanted {
            let report = Box::pin(store.apply_index_features(wanted)).await?;
            tracing::info!(
                features = %wanted.to_canonical(),
                records = report.records,
                segments = report.segments,
                "history.sqlite: rebuilt the index tables for the configured index features"
            );
        }
    }
    Ok(backend)
}

/// [`open_history_backend`] for a server configured with `index_features`
/// (`[history] index-features`): a `history.sqlite` built with other
/// features has its affected index tables rebuilt before it is returned
/// ([`Fts5HistoryStore::apply_index_features`]); `None` keeps the features
/// the store was built with. The other stores ignore it: the SDS8 store
/// keeps no index (SDS30), and the PostgreSQL index's features are the
/// database's (`super::pg_session_index`).
///
/// # Errors
///
/// As [`open_history_backend`], and a failed rebuild.
pub async fn open_history_backend_with(
    sync: EncryptedChatHistoryStore,
    index_features: Option<super::HistoryIndexFeatures>,
) -> ChatHistoryResult<HistoryBackend> {
    open_history_backend_with_options(
        sync,
        HistoryOpenOptions {
            index_features,
            take_over: None,
        },
    )
    .await
}

async fn open_history_backend_unconfigured(
    sync: EncryptedChatHistoryStore,
    take_over: Option<&TakeoverOptions>,
) -> ChatHistoryResult<HistoryBackend> {
    let Some(daemon) = sqlite_file(sync.pool()).await? else {
        return Ok(HistoryBackend::Sealed(sync));
    };
    let history_path = history_database_path_beside(&daemon);
    let key = history_database_key(sync.keys().master_key());
    // A marker whose `history.sqlite` is gone (deleted to migrate again) is
    // stale: opening would create an empty file that the marker then vouches
    // for. The skip report of that copy goes with it.
    if !history_path.exists() {
        let _ = std::fs::remove_file(migrated_marker_path(&history_path));
        let _ = std::fs::remove_file(skipped_records_path(&history_path));
        mark_checked_here(&history_path, false);
    }
    // Issue #71: the pre-migration backup is its owner's alone before
    // anything reads it (the daemon's start does the same).
    tighten_pre_migration_backup_logged(&daemon);
    let cache_key = CacheKey::of(&history_path, &key);
    // The legacy check runs on every open until a copy is recorded in the
    // marker, so rows an older binary wrote before then are taken over even
    // when the store comes from the cache; a copy recorded unverified, one an
    // older build recorded (taken over first, by an open that can), and a
    // backup still there are checked once per process start.
    let legacy =
        migration_pending(sync.pool(), &daemon, &history_path, take_over.is_some()).await?;
    if let Some(cached) = cache_key.as_ref().and_then(cached_store) {
        if legacy {
            migrate_on_first_open(&sync, &cached, &daemon, &history_path, take_over).await?;
        }
        return Ok(HistoryBackend::Paged(cached.attach_sync_state(sync)?));
    }
    let started = std::time::Instant::now();
    let target = Fts5HistoryStore::open(&history_path, key.clone())
        .await
        .map_err(into_store_error)?;
    let opened = started.elapsed();
    if legacy {
        migrate_on_first_open(&sync, &target, &daemon, &history_path, take_over).await?;
    }
    let migrated = started.elapsed();
    let store = target.with_sync_state(sync).await?;
    tracing::debug!(
        open_ms = u64::try_from(opened.as_millis()).unwrap_or(u64::MAX),
        migrate_ms = u64::try_from((migrated - opened).as_millis()).unwrap_or(u64::MAX),
        attach_ms = u64::try_from((started.elapsed() - migrated).as_millis()).unwrap_or(u64::MAX),
        "opened history.sqlite"
    );
    // Keyed by the file as it is now (it may have been created just now).
    if let Some(cache_key) = CacheKey::of(&history_path, &key) {
        remember(cache_key, store.without_sync_state());
    }
    Ok(HistoryBackend::Paged(store))
}

/// What identifies an opened `history.sqlite` in the per-process cache: the
/// file (its path, and its device and inode, so a file replaced or deleted
/// since is opened again) and a digest of the key it was opened under (so a
/// store is never reused under another master key).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    path: PathBuf,
    device: u64,
    inode: u64,
    key_digest: [u8; 32],
}

impl CacheKey {
    /// The key of `history` as it is on disk now; `None` when it does not
    /// exist (or, off Unix, ever: the cache is then not used).
    fn of(history: &Path, key: &crate::SymmetricKey) -> Option<Self> {
        #[cfg(unix)]
        {
            use sha2::Digest as _;
            use std::os::unix::fs::MetadataExt as _;
            let meta = std::fs::metadata(history).ok()?;
            Some(Self {
                path: history.to_path_buf(),
                device: meta.dev(),
                inode: meta.ino(),
                key_digest: sha2::Sha256::digest(key.as_bytes()).into(),
            })
        }
        #[cfg(not(unix))]
        {
            let _ = (history, key);
            None
        }
    }
}

/// The opened stores of this process (see [`open_history_backend`]): opening
/// `history.sqlite` builds a keyed pool and runs the open-time steps, which a
/// server would otherwise repeat on every request and a command on every
/// open. A cached store keeps no sync state; each open attaches its own.
fn cache() -> &'static std::sync::Mutex<std::collections::HashMap<CacheKey, Fts5HistoryStore>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<CacheKey, Fts5HistoryStore>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

fn cached_store(key: &CacheKey) -> Option<Fts5HistoryStore> {
    cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(key)
        .cloned()
}

fn remember(key: CacheKey, store: Fts5HistoryStore) {
    cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(key, store);
}

async fn migrate_on_first_open(
    sync: &EncryptedChatHistoryStore,
    target: &Fts5HistoryStore,
    daemon: &Path,
    history: &Path,
    take_over: Option<&TakeoverOptions>,
) -> ChatHistoryResult<()> {
    let lock_path = migration_lock_path(history);
    let lock = tokio::task::spawn_blocking(move || -> std::io::Result<std::fs::File> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)?;
        file.lock_exclusive()?;
        Ok(file)
    })
    .await
    .map_err(|error| ChatHistoryError::DatabaseOpen(format!("the migration lock: {error}")))?
    .map_err(|error| ChatHistoryError::DatabaseOpen(format!("the migration lock: {error}")))?;
    let result = Box::pin(copy_and_check(sync, target, daemon, history, take_over)).await;
    drop(lock);
    // A failed copy is tried again at the next open; a finished check is not
    // repeated before the next process start, and a deferred one only by an
    // open that takes the copy over.
    match result {
        Ok(CheckOutcome::Done) => mark_checked_here(history, true),
        Ok(CheckOutcome::Deferred) => DEFERRED_THIS_PROCESS.mark(history, true),
        Err(error) => return Err(error),
    }
    Ok(())
}

/// What [`copy_and_check`] left to the rest of this process start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckOutcome {
    /// Nothing: the check ran, whatever it found ([`CHECKED_THIS_PROCESS`]).
    Done,
    /// An older build's copy that this open could only check, and did not
    /// find complete: left for an open that takes it over
    /// ([`DEFERRED_THIS_PROCESS`]).
    Deferred,
}

/// The migration's work, under its lock: copy what `daemon.sqlite` holds
/// while no copy is recorded, take over a copy an older build recorded (with
/// `take_over`), check the copy ([`check_copy`]), record the result in the
/// marker, and remove the pre-migration backup once the copy is verified.
///
/// A marker is written only for a copy: this open's, or one an earlier open
/// (or an older build) recorded. A backup found with nothing migrated (no
/// legacy history and no marker) is checked and removed the same way, and no
/// marker then vouches for a copy that never ran. A failure to record, check
/// or remove never fails the open, which has served its purpose; it keeps
/// the backup, and is logged with the backup's path. When the takeover or
/// the check of an older build's copy fails, its marker is kept as well, so
/// the next start takes the copy over again (issue #71); so is an older
/// build's copy that an open without `take_over` does not find complete.
async fn copy_and_check(
    sync: &EncryptedChatHistoryStore,
    target: &Fts5HistoryStore,
    daemon: &Path,
    history: &Path,
    take_over: Option<&TakeoverOptions>,
) -> ChatHistoryResult<CheckOutcome> {
    // Another process may have migrated or checked while this one waited.
    let record = migration_record(history);
    // Copy everything only while no copy is recorded (issue #71). Once this
    // build has recorded a copy, the store has served: a copy again would
    // take a new plaintext backup. An older build's copy is taken over
    // instead (`check_copy`), without a new backup.
    let copy = record == MigrationRecord::None && has_legacy_history(sync.pool()).await?;
    let backup = backup_path_for(daemon);
    if !copy
        && matches!(record, MigrationRecord::Verified | MigrationRecord::None)
        && !pre_migration_backup_present(daemon)
    {
        return Ok(CheckOutcome::Done);
    }
    if copy {
        let daemon_path = daemon.to_path_buf();
        tokio::task::spawn_blocking(move || backup_before_migration(&daemon_path))
            .await
            .map_err(|error| ChatHistoryError::DatabaseOpen(error.to_string()))?
            .map_err(into_store_error)?;
        let report = copy_conversations_paced(
            &EncryptedHistoryStore::new(sync.clone()),
            target,
            CopyPacing::BACKGROUND,
        )
        .await
        .map_err(into_store_error)?;
        tracing::info!(
            sessions = report.sessions_copied,
            conversations = report.copied,
            cursors = report.cursors_copied,
            cursors_dropped = report.cursors_dropped,
            backup = %backup.display(),
            "chat history: migrated daemon.sqlite's history into history.sqlite"
        );
    }
    let recorded = copy || record != MigrationRecord::None;
    // An older build's marker: that build's copy may have missed records, and
    // it removed deleted sessions' records without recording it, so the
    // check first takes the copy over, when this open can: only the opener
    // knows of the deletions `daemon.sqlite` does not record.
    let older = record == MigrationRecord::Unchecked;
    let taking_over = take_over.filter(|_| older);
    match check_copy(sync, target, daemon, history, taking_over).await {
        Ok(check) if check.is_complete() => {
            if recorded {
                // Only a recorded copy removes the backup: without the marker
                // the next start migrates again, and with the backup gone it
                // would copy the whole of `daemon.sqlite` into a new one.
                if let Err(error) =
                    tokio::fs::write(migrated_marker_path(history), MARKER_VERIFIED).await
                {
                    tracing::warn!(
                        error = %error,
                        backup = %backup.display(),
                        "chat history: could not record the verified migration; a later open \
                         or start checks again, and the pre-migration backup is kept until then"
                    );
                    return Ok(CheckOutcome::Done);
                }
            }
            remove_backup_logged(daemon).await;
        }
        // An older build's copy that this open could only check, and did not
        // find complete: copying here could bring back a session that build
        // deleted, whose deletion only the opener records (landing-mgr's
        // ruling of 2026-12-11). Its marker and the backup stay for an open
        // that takes it over.
        outcome if older && taking_over.is_none() => {
            let what = match outcome {
                Ok(check) => check.to_string(),
                Err(reason) => format!("the check could not run: {reason}"),
            };
            tracing::warn!(
                missing = %what,
                backup = %backup.display(),
                "chat history: the copy an older build recorded is not complete, and this open \
                 cannot take it over; its marker and the pre-migration backup are kept for the \
                 server's open, which takes it over"
            );
            return Ok(CheckOutcome::Deferred);
        }
        // The takeover or the check of an older build's copy failed (the
        // backup cannot be read, a record cannot be copied, a database
        // error). Its marker stays, so the next start takes the copy over
        // again; recording the failure would leave the copy to the
        // unverified path, which copies nothing.
        Err(reason) if older => tracing::warn!(
            reason = %reason,
            backup = %backup.display(),
            "chat history: could not take over and check the copy an older build recorded; its \
             marker and the pre-migration backup are kept, drop-legacy-history and \
             encrypt-database refuse, and the next start tries again. A record the reason names \
             as one that could not be copied because it cannot be read fails every start: an \
             open told to pass such records over (skip_unreadable_records) lists them in \
             history.sqlite.sds3-skipped, and they are lost with the backup \
             (Encrypted-Chat-History-Database.md, issue #71)"
        ),
        outcome => {
            let what = match outcome {
                Ok(check) => check.to_string(),
                Err(reason) => format!("the check could not run: {reason}"),
            };
            if recorded {
                let marker = format!("{MARKER_UNVERIFIED}: {what}\n");
                if let Err(error) = tokio::fs::write(migrated_marker_path(history), marker).await {
                    tracing::warn!(
                        error = %error,
                        "chat history: could not record the unverified migration"
                    );
                }
            }
            tracing::warn!(
                missing = %what,
                backup = %backup.display(),
                "chat history: the copy into history.sqlite is not verified; the pre-migration \
                 backup is kept, and drop-legacy-history and encrypt-database refuse until a \
                 later start verifies the copy. Sessions deleted or merged away on purpose do not \
                 count as missing. What is missing does not arrive by itself: if daemon.sqlite's \
                 legacy tables still hold it, delete the marker (history.sqlite.sds3-migrated) \
                 and the next start copies it and checks again; if only the backup holds it, \
                 delete the backup to accept its loss (Encrypted-Chat-History-Database.md, \
                 issue #71)"
            );
        }
    }
    Ok(CheckOutcome::Done)
}

/// What [`check_copy`] found missing from `history.sqlite`.
#[derive(Debug, Default)]
struct CopyCheck {
    /// The records `daemon.sqlite`'s legacy tables list
    /// ([`verify_copy`](super::migration::verify_copy)).
    legacy: CopyVerification,
    /// The records the pre-migration backup holds
    /// ([`verify_backup_copied`](super::migration::verify_backup_copied)).
    backup: CopyVerification,
}

impl CopyCheck {
    fn is_complete(&self) -> bool {
        self.legacy.is_complete() && self.backup.is_complete()
    }
}

impl std::fmt::Display for CopyCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "history.sqlite lacks {} of daemon.sqlite and {} of its pre-migration backup",
            self.legacy, self.backup
        )
    }
}

/// Check the copy into `target`: every record `daemon.sqlite`'s legacy tables
/// list ([`verify_copy`](super::migration::verify_copy)) and every record its
/// pre-migration backup holds
/// ([`verify_backup_copied`](super::migration::verify_backup_copied)), if the
/// backup is there. A chat-session record removed from `target` on purpose is
/// not missing
/// ([`session_record_removed`](super::migration::session_record_removed)).
///
/// The backup is checked as well as the tables because it is what a verified
/// check removes, and the tables may no longer hold what it holds: on a host
/// where `drop-legacy-history` has run, they are empty, and the backup is the
/// only other copy of what the copy took over (issue #71). A record the skip
/// report beside `history` lists ([`SkippedRecords`]) is not counted.
///
/// With `take_over` (a copy an older build recorded, and an open that can
/// take it over), the copy is first taken over ([`take_over_older_copy`]).
async fn check_copy(
    sync: &EncryptedChatHistoryStore,
    target: &Fts5HistoryStore,
    daemon: &Path,
    history: &Path,
    take_over: Option<&TakeoverOptions>,
) -> Result<CopyCheck, String> {
    // The backup's ids are read once, for the takeover and the check: on a
    // hub the backup is tens of gigabytes.
    let backup_path = backup_path_for(daemon);
    let backup = if backup_path.exists() {
        Some(
            BackupRecordIds::read(sync.pool(), &backup_path)
                .await
                .map_err(|error| error.to_string())?,
        )
    } else {
        None
    };
    if let Some(options) = take_over {
        take_over_older_copy(
            sync,
            target,
            history,
            &backup_path,
            backup.as_ref(),
            options,
        )
        .await
        .map_err(|error| error.to_string())?;
    }
    let skipped = SkippedRecords::read_beside(history).map_err(|error| error.to_string())?;
    let legacy = verify_copy_excluding(&EncryptedHistoryStore::new(sync.clone()), target, &skipped)
        .await
        .map_err(|error| error.to_string())?;
    let backup = match &backup {
        Some(backup) => verify_backup_copied_excluding(sync.pool(), backup, target, &skipped)
            .await
            .map_err(|error| error.to_string())?,
        None => CopyVerification::default(),
    };
    Ok(CopyCheck { legacy, backup })
}

/// Take over the copy an older build recorded (issue #71; landing-mgr's
/// rulings of 2026-12-11), before it is checked: that build's copy may have
/// missed records, which are copied now, and it removed deleted sessions'
/// records from `history.sqlite` without recording it.
///
/// 1. The sessions whose deletion is recorded (in `daemon.sqlite`, or by the
///    opener: [`TakeoverOptions::deleted_elsewhere`]) are recorded as removed
///    ([`backfill_session_tombstones`]); nothing else is taken as deleted.
/// 2. The records only the pre-migration backup at `backup_path` still holds
///    (`backup`) are written back into `daemon.sqlite`'s legacy tables
///    ([`restore_backup_only_records`]). When any are, a flag beside
///    `history` says that `drop-legacy-history` must run again
///    ([`legacy_tables_refilled_beside`](super::migration::legacy_tables_refilled_beside)):
///    on a host where it had run, the
///    tables hold records again.
/// 3. The copy takes over every record of the legacy tables that
///    `history.sqlite` lacks and whose removal is not accounted for, as this
///    build's own copy does, paced the same way. It takes no new backup: the
///    older build's is still there if anything needs one, and the copy only
///    reads `daemon.sqlite`. With [`TakeoverOptions::skip_unreadable_records`]
///    it passes over a record that cannot be read and lists it in the skip
///    report beside `history` ([`SkippedRecords`]).
///
/// Every step is idempotent, so a takeover that stops partway is run again
/// whole at the next start.
async fn take_over_older_copy(
    sync: &EncryptedChatHistoryStore,
    target: &Fts5HistoryStore,
    history: &Path,
    backup_path: &Path,
    backup: Option<&BackupRecordIds>,
    options: &TakeoverOptions,
) -> super::HistoryResult<()> {
    let tombstoned =
        backfill_session_tombstones(sync, backup, target, options.deleted_elsewhere.as_ref())
            .await?;
    let restored = match backup {
        Some(ids) => {
            restore_backup_only_records(
                sync.pool(),
                backup_path,
                ids,
                target,
                CopyPacing::BACKGROUND,
            )
            .await?
        }
        None => RestoredRecords::default(),
    };
    if restored != RestoredRecords::default() {
        match flag_legacy_tables_refilled(history, restored) {
            Ok(()) => tracing::warn!(
                conversations = restored.conversations,
                sessions = restored.sessions,
                "chat history: wrote records only the pre-migration backup held back into \
                 daemon.sqlite's legacy tables; once the copy is verified, run \
                 drop-legacy-history again to drop them"
            ),
            Err(error) => tracing::warn!(
                error = %error,
                conversations = restored.conversations,
                sessions = restored.sessions,
                "chat history: wrote records only the pre-migration backup held back into \
                 daemon.sqlite's legacy tables, and could not record that drop-legacy-history \
                 must run again"
            ),
        }
    }
    let mut skipped = SkippedRecords::read_beside(history)?;
    let listed = skipped.clone();
    let mut failed_on = None;
    let copied = copy_conversations_skipping(
        &EncryptedHistoryStore::new(sync.clone()),
        target,
        CopyPacing::BACKGROUND,
        options.skip_unreadable_records,
        &mut skipped,
        &mut failed_on,
    )
    .await;
    // What the copy passed over is reported even when it then failed.
    if skipped != listed {
        skipped.write_beside(history)?;
        tracing::warn!(
            conversations = ?skipped.conversations,
            sessions = ?skipped.sessions,
            report = %skipped_records_path(history).display(),
            "chat history: passed over records that cannot be read, as asked; they are lost with \
             the pre-migration backup"
        );
    }
    // The record the copy stopped at is named, so that the operator can act on
    // it (fleet-review-1's Low of 2026-12-11).
    let report = copied.map_err(|error| match failed_on {
        Some(record) => {
            super::HistoryError::Index(format!("{record} could not be copied: {error}"))
        }
        None => error,
    })?;
    tracing::info!(
        deleted_sessions = tombstoned,
        restored_sessions = restored.sessions,
        restored_conversations = restored.conversations,
        sessions = report.sessions_copied,
        conversations = report.copied,
        cursors = report.cursors_copied,
        backup = %backup_path.display(),
        "chat history: took over the copy an older build recorded: recorded the sessions whose \
         deletion is recorded, wrote the records only the pre-migration backup held back into \
         daemon.sqlite, and copied what history.sqlite lacked"
    );
    Ok(())
}

/// Remove the pre-migration backup of `daemon` and its sidecars once the copy
/// is verified, logging what was removed, or why it was not.
///
/// The backup is a complete copy of `daemon.sqlite`, plaintext while the
/// database is, and it outlived the migration and the database's conversion
/// to encryption at rest. Once `history.sqlite` holds every record of both
/// `daemon.sqlite` and the backup, it guards nothing.
async fn remove_backup_logged(daemon: &Path) {
    let backup = backup_path_for(daemon);
    let daemon_path = daemon.to_path_buf();
    match tokio::task::spawn_blocking(move || remove_pre_migration_backup(&daemon_path)).await {
        Ok(Ok(removed)) if removed.is_empty() => {}
        Ok(Ok(removed)) => tracing::info!(
            removed = ?removed,
            "chat history: history.sqlite holds every record of daemon.sqlite and of its \
             pre-migration backup; removed the backup"
        ),
        Ok(Err(error)) => tracing::warn!(
            error = %error,
            backup = %backup.display(),
            "chat history: could not remove daemon.sqlite's pre-migration backup, a copy of the \
             database; the next start tries again"
        ),
        Err(error) => tracing::warn!(
            error = %error,
            backup = %backup.display(),
            "chat history: the removal of daemon.sqlite's pre-migration backup stopped; the next \
             start tries again"
        ),
    }
}

fn into_store_error(error: super::HistoryError) -> ChatHistoryError {
    match error {
        super::HistoryError::Store(inner) => inner,
        other => ChatHistoryError::DatabaseOpen(other.to_string()),
    }
}
