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
    CopyPacing, backup_before_migration, backup_path_for, copy_conversations_paced,
    remove_pre_migration_backup, verify_copy,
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
async fn sqlite_file(pool: &sqlx::AnyPool) -> ChatHistoryResult<Option<PathBuf>> {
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

/// The marker that records a completed copy: `<history.sqlite>.sds3-migrated`.
///
/// The online open never drops or `VACUUM`s `daemon.sqlite`: on a 44 GB
/// database one `DROP TABLE` held the write lock for over an hour (every
/// write failed after the busy timeout) and the `VACUUM` after it rewrites
/// the whole file. The legacy tables stay in place, and this marker is what
/// tells the next open the copy is done, since `has_legacy_history` would
/// otherwise stay true for ever and re-run the copy on every open.
fn migrated_marker_path(history: &Path) -> PathBuf {
    let mut name = history.as_os_str().to_os_string();
    name.push(".sds3-migrated");
    PathBuf::from(name)
}

/// Whether a completed copy is recorded for `history`. A marker without its
/// `history.sqlite` (the file was deleted) does not count: the legacy tables
/// are still there and are copied again.
fn migration_recorded(history: &Path) -> bool {
    history.exists() && migrated_marker_path(history).exists()
}

/// Whether the SDS3 migration recorded a completed copy for the
/// `daemon.sqlite` at `daemon`: its marker, and the `history.sqlite` beside
/// it. The offline `drop-legacy-history` step requires it.
#[must_use]
pub fn migration_recorded_beside(daemon: &Path) -> bool {
    migration_recorded(&history_database_path_beside(daemon))
}

/// Turn the SDS8 store `sync` into the store that serves the history (see
/// the module documentation), migrating what `daemon.sqlite` still holds on
/// the first open.
///
/// The migration takes `<history.sqlite>.migrate.lock`, so two processes
/// opening at once migrate once; it backs `daemon.sqlite` up first
/// ([`backup_before_migration`]), copies idempotently and resumably, records
/// the completed copy in a marker ([`migrated_marker_path`]), and removes the
/// backup once the copy verifies ([`remove_backup_once_verified`]). It does
/// not drop the legacy tables or `VACUUM` `daemon.sqlite` (that is an
/// explicit offline step, `drop_legacy_history_tables`): nothing reads the
/// tables any more.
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
    // Boxed, as each step is a large future (an open may migrate and rebuild).
    let backend = Box::pin(open_history_backend_unconfigured(sync)).await?;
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

async fn open_history_backend_unconfigured(
    sync: EncryptedChatHistoryStore,
) -> ChatHistoryResult<HistoryBackend> {
    let Some(daemon) = sqlite_file(sync.pool()).await? else {
        return Ok(HistoryBackend::Sealed(sync));
    };
    let history_path = history_database_path_beside(&daemon);
    let key = history_database_key(sync.keys().master_key());
    // A marker whose `history.sqlite` is gone (deleted to migrate again) is
    // stale: opening would create an empty file that the marker then vouches
    // for.
    if !history_path.exists() {
        let _ = std::fs::remove_file(migrated_marker_path(&history_path));
    }
    let cache_key = CacheKey::of(&history_path, &key);
    // The legacy check runs on every open until the completed copy is
    // recorded in the marker, so rows an older binary wrote before then are
    // taken over even when the store comes from the cache.
    let legacy = !migration_recorded(&history_path) && has_legacy_history(sync.pool()).await?;
    if let Some(cached) = cache_key.as_ref().and_then(cached_store) {
        if legacy {
            migrate_on_first_open(&sync, &cached, &daemon, &history_path).await?;
        }
        return Ok(HistoryBackend::Paged(cached.attach_sync_state(sync)?));
    }
    let started = std::time::Instant::now();
    let target = Fts5HistoryStore::open(&history_path, key.clone())
        .await
        .map_err(into_store_error)?;
    let opened = started.elapsed();
    if legacy {
        migrate_on_first_open(&sync, &target, &daemon, &history_path).await?;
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
    // Another process may have migrated while this one waited.
    let result = async {
        if migration_recorded(history) || !has_legacy_history(sync.pool()).await? {
            return Ok(());
        }
        let daemon_path = daemon.to_path_buf();
        let backup = tokio::task::spawn_blocking(move || backup_before_migration(&daemon_path))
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
        // No DROP and no VACUUM here: record that the copy is complete.
        match tokio::fs::write(migrated_marker_path(history), b"sds3 copy complete\n").await {
            // Only a recorded copy removes the backup: without the marker the
            // next open migrates again, and with the backup gone it would copy
            // the whole of `daemon.sqlite` into a new one, on every open until
            // the marker lands.
            Ok(()) => remove_backup_once_verified(sync, target, daemon).await,
            Err(error) => tracing::warn!(
                error = %error,
                backup = %backup.display(),
                "chat history: could not record the completed migration; the next open copies \
                 again, and the pre-migration backup is kept until then"
            ),
        }
        Ok(())
    }
    .await;
    drop(lock);
    result
}

/// Remove the pre-migration backup of `daemon` once `target` verifiably holds
/// every record the copy took over ([`verify_copy`]).
///
/// The backup is a complete copy of `daemon.sqlite`, plaintext while the
/// database is, and nothing else removes it: it outlived the migration and the
/// database's conversion to encryption at rest. Here it guards nothing the
/// live file does not hold: the online copy only reads `daemon.sqlite` and
/// drops nothing, so its legacy tables still hold every record. A copy that
/// is incomplete, or that cannot be checked, keeps the backup, the recovery
/// copy of what it did not take over. A failure here never fails the open,
/// which has already served its purpose; it is logged with the backup's path.
async fn remove_backup_once_verified(
    sync: &EncryptedChatHistoryStore,
    target: &Fts5HistoryStore,
    daemon: &Path,
) {
    let backup = backup_path_for(daemon);
    match verify_copy(&EncryptedHistoryStore::new(sync.clone()), target).await {
        Ok(verification) if verification.is_complete() => {
            let daemon_path = daemon.to_path_buf();
            match tokio::task::spawn_blocking(move || remove_pre_migration_backup(&daemon_path))
                .await
            {
                Ok(Ok(removed)) => tracing::info!(
                    removed = ?removed,
                    "chat history: the copy into history.sqlite verified; removed daemon.sqlite's \
                     pre-migration backup"
                ),
                Ok(Err(error)) => tracing::warn!(
                    error = %error,
                    backup = %backup.display(),
                    "chat history: could not remove daemon.sqlite's pre-migration backup, a copy \
                     of the database; delete it"
                ),
                Err(error) => tracing::warn!(
                    error = %error,
                    backup = %backup.display(),
                    "chat history: the removal of daemon.sqlite's pre-migration backup stopped; \
                     delete it"
                ),
            }
        }
        Ok(verification) => tracing::warn!(
            conversations_missing = verification.conversations_missing,
            sessions_missing = verification.sessions_missing,
            backup = %backup.display(),
            "chat history: history.sqlite lacks records daemon.sqlite holds; the pre-migration \
             backup is kept"
        ),
        Err(error) => tracing::warn!(
            error = %error,
            backup = %backup.display(),
            "chat history: could not verify the copy into history.sqlite; the pre-migration \
             backup is kept"
        ),
    }
}

fn into_store_error(error: super::HistoryError) -> ChatHistoryError {
    match error {
        super::HistoryError::Store(inner) => inner,
        other => ChatHistoryError::DatabaseOpen(other.to_string()),
    }
}
