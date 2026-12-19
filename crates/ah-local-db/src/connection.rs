// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Database connection management with sqlx.
//!
//! This module provides database connection pooling and configuration for both
//! SQLite and PostgreSQL backends. The backend is selected automatically based
//! on the database URL format.
//!
//! # PostgreSQL Production Configuration
//!
//! For production PostgreSQL deployments, this module supports:
//! - SSL/TLS encryption with configurable modes (prefer, require, verify-ca, verify-full)
//! - Connection pool tuning (min/max connections, timeouts)
//! - Statement timeout configuration
//! - Health check functionality for monitoring
//!
//! See `PostgresConfig` for production-specific settings.
//!
//! # Security Notes
//!
//! - In production mode (`require_ssl = true`), non-SSL connections are rejected
//! - SSL certificates can be verified via `SslMode::VerifyCa` or `SslMode::VerifyFull`
//! - Connection strings should never be logged with credentials included

use crate::migrations::{
    POSTGRES_MIGRATOR, SQLITE_MIGRATOR, SchemaGeneration, recreate_legacy_postgres_database,
    run_postgres_migrations, run_sqlite_migrations, sqlite_schema_generation,
};
use fs2::FileExt;
use sqlx::{
    Any, AnyPool, ConnectOptions, Connection, Transaction,
    any::{AnyConnectOptions, AnyPoolOptions, install_default_drivers},
    postgres::{PgConnectOptions, PgPool, PgPoolOptions, PgSslMode},
    sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions},
};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{Arc, Once, OnceLock};
use std::time::Duration;

// Ensure sqlx drivers are installed exactly once
static INSTALL_DRIVERS: Once = Once::new();

const SQLITE_MIGRATION_ACQUIRE_TIMEOUT_FLOOR_SECS: u64 = 240;
const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_secs(60);
/// Durability policy for every physical SQLite connection this crate opens.
///
/// `synchronous = FULL`, not `NORMAL`. A session supervision obligation that
/// this process has acknowledged must still be there after the *machine* dies,
/// not merely after this process exits. Under WAL, `NORMAL` does not fsync the
/// WAL on each commit, so an OS crash or power loss can lose transactions that
/// were already reported as committed — the documentation states this outright
/// ("a transaction committed in WAL mode with synchronous=NORMAL might roll
/// back following a power loss or system crash"). `FULL` syncs the WAL on every
/// commit, which is the guarantee the supervision ledger is built on. The cost
/// is one fsync per write transaction, paid by every SQLite user of this crate;
/// that is accepted deliberately, because a supervision obligation that can
/// vanish is worse than a slower one. Batch writes into fewer transactions
/// rather than relaxing this.
///
/// `fullfsync = ON` escalates those syncs to macOS `F_FULLFSYNC`, which asks the
/// drive to flush its own write cache rather than only the OS page cache. It is
/// effective on macOS/HFS+/APFS only; on Windows and Linux the pragma is
/// accepted and reads back as enabled but has no effect. It is set
/// unconditionally so the policy is one value everywhere and is readable as
/// such, instead of being platform-conditional configuration.
///
/// `wal_autocheckpoint = 4000` pages (about 16 MB of WAL at 4 KiB pages). The
/// automatic checkpoint runs inside whichever commit crosses the threshold, so
/// a low threshold put a checkpoint in a request every ~400 KB of WAL (Hub
/// Hot-Path Performance, audit row X3). A process that serves requests also
/// runs [`Database::spawn_wal_checkpointer`], which checkpoints passively off
/// the request path, and the threshold only bounds the WAL when that falls
/// behind. The migration keeper keeps 100 pages for its bulk rewrites.
///
/// `journal_mode` is deliberately absent: file databases inherit the persistent
/// WAL mode established once under the migration lock, and in-memory databases
/// must keep their native MEMORY journal.
///
/// <https://www.sqlite.org/pragma.html#pragma_synchronous>
/// <https://www.sqlite.org/pragma.html#pragma_fullfsync>
///
/// Public so a keyed pool (SDS3) and the SQLCipher spike suite
/// (`tests/sqlcipher_compat.rs`) apply exactly this sequence after the key,
/// instead of a copy that could drift. Each entry is `(name, statement)`.
pub const SQLITE_RUNTIME_CONNECTION_PRAGMAS: [(&str, &str); 4] = [
    ("busy_timeout", "PRAGMA busy_timeout = 60000"),
    ("synchronous", "PRAGMA synchronous = FULL"),
    ("fullfsync", "PRAGMA fullfsync = ON"),
    ("wal_autocheckpoint", "PRAGMA wal_autocheckpoint = 4000"),
];

/// Install sqlx::any drivers if not already installed.
///
/// This is required for sqlx::any to work properly. It installs all compiled-in
/// database drivers (SQLite and PostgreSQL in our case).
pub(crate) fn ensure_drivers_installed() {
    INSTALL_DRIVERS.call_once(|| {
        install_default_drivers();
    });
}

/// Serialize a native SQLite filename without interpreting path characters as
/// URI syntax. In particular, Windows' `\\?\` prefix and literal `%`/`#` are
/// path data, not a query, escape, or fragment. This performs no filesystem I/O.
/// Relative SQLite-special basenames are qualified with `./` so literal
/// `:memory:` and `file:...` names cannot select memory or a native SQLite URI.
/// See <https://www.sqlite.org/uri.html> and SQLx's SQLite connect options.
pub fn sqlite_url_from_path(path: &Path) -> crate::Result<String> {
    if path.as_os_str().is_empty() || path.to_str().is_none() {
        return Err(crate::Error::generic(
            "SQLite filename must be nonempty UTF-8",
        ));
    }
    let text = path.to_str().expect("UTF-8 checked above");
    let qualified;
    let filename = if text == ":memory:" || text.starts_with("file:") {
        qualified = Path::new(".").join(path);
        qualified.as_path()
    } else {
        path
    };
    Ok(SqliteConnectOptions::new()
        .filename(filename)
        .create_if_missing(true)
        .to_url_lossy()
        .to_string())
}

/// Open an existing SQLite database **read-only**, without migrating it.
///
/// For a reader that must not change a database another process owns: `ah
/// credentials status` reads the daemon's account limits store this way when
/// no daemon can be reached (`specs/Account-Limits-Dashboard.md` § CLI). The
/// file is opened with `SQLITE_OPEN_READONLY` (`mode=ro`,
/// <https://www.sqlite.org/uri.html#urimode>) and every connection also sets
/// `PRAGMA query_only` (<https://www.sqlite.org/pragma.html#pragma_query_only>),
/// so no statement can write. A missing file is an error, never created.
/// The schema is whatever the owner last migrated it to; callers read only
/// tables they know exist in it.
pub async fn open_sqlite_read_only(path: &Path) -> crate::Result<AnyPool> {
    open_sqlite_read_only_inner(path, 2, None).await
}

/// [`open_sqlite_read_only`] with at most `max_connections` connections: a
/// process that only follows another's rows (the session proxy reading the
/// cached limit windows, RA-M1b) holds one.
pub async fn open_sqlite_read_only_with_max(
    path: &Path,
    max_connections: u32,
) -> crate::Result<AnyPool> {
    // RA-M7b: such a process holds no descriptor on the file between reads.
    open_sqlite_read_only_inner(path, max_connections, Some(Duration::from_secs(5))).await
}

async fn open_sqlite_read_only_inner(
    path: &Path,
    max_connections: u32,
    idle_timeout: Option<Duration>,
) -> crate::Result<AnyPool> {
    if path.as_os_str().is_empty() || path.to_str().is_none() {
        return Err(crate::Error::generic(
            "SQLite filename must be nonempty UTF-8",
        ));
    }
    if !path.is_file() {
        return Err(crate::Error::generic(format!(
            "no SQLite database at {}",
            path.display()
        )));
    }
    // SDS3: the daemon key this process holds or loads for the file
    // (`crate::daemon_db_key::key_for_open`); an encrypted file it has no key
    // for is refused here, naming the file, before anything opens it.
    let key = crate::daemon_db_key::key_for_open_async(path).await?;
    ensure_drivers_installed();
    let url = SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .create_if_missing(false)
        .to_url_lossy()
        .to_string();
    let options = AnyConnectOptions::from_str(&url)
        .map_err(|error| crate::Error::generic(format!("invalid SQLite URL: {error}")))?
        .disable_statement_logging();
    let mut pool_options = AnyPoolOptions::new()
        .min_connections(0)
        .max_connections(max_connections)
        .acquire_timeout(db_acquire_timeout_or(SQLITE_READ_POOL_ACQUIRE_TIMEOUT));
    if let Some(idle) = idle_timeout {
        pool_options = pool_options.idle_timeout(idle);
    }
    pool_options
        .after_connect(move |conn, _meta| {
            let key = key.clone();
            Box::pin(async move {
                use sqlx::Executor as _;
                // `PRAGMA key` must be the first statement on the file (SDS3).
                if let Some(key) = &key {
                    crate::sqlcipher::key_daemon_connection(conn, key).await?;
                }
                // Wait out a writer's checkpoint rather than failing at once.
                conn.execute("PRAGMA busy_timeout = 5000").await?;
                conn.execute("PRAGMA query_only = ON").await?;
                Ok(())
            })
        })
        .connect_with(options)
        .await
        .map_err(|error| {
            crate::Error::generic(format!("open {} read-only: {error}", path.display()))
        })
}

/// Parse a SQLite URL into the connect options SQLx will open.
///
/// This is the single place a SQLite URL becomes `SqliteConnectOptions`: the
/// migration lock path, the in-memory decision, the migration pool and the
/// runtime pool's normalized URL all derive from its result, so they cannot
/// disagree about which file is opened.
///
/// On Windows, `sqlite:\\?\C:\...` (a native canonical path concatenated after
/// the scheme, as existing daemon callers do) is defined as a native filename:
/// its namespace `?` and any literal `%`/`#` are path data. Only a SUBSEQUENT
/// `?` starts ordinary SQLx query options.
fn sqlite_connect_options(url: &str) -> crate::Result<SqliteConnectOptions> {
    #[cfg(windows)]
    if let Some(native) = url.strip_prefix(r"sqlite:\\?\") {
        let (filename, query) =
            native.split_once('?').map_or((native, None), |(p, q)| (p, Some(q)));
        let path = PathBuf::from(format!(r"\\?\{filename}"));
        let encoded = sqlite_url_from_path(&path)?;
        let mut options_url = SqliteConnectOptions::from_str(&encoded)?.to_url_lossy();
        if let Some(query) = query {
            options_url.set_query(Some(query));
        }
        return SqliteConnectOptions::from_str(options_url.as_str()).map_err(Into::into);
    }
    SqliteConnectOptions::from_str(url).map_err(Into::into)
}

/// Decode SQLite's native `file:` layer, which remains inside SQLx's filename.
///
/// SQLx keeps a leading `file:` as part of the filename it hands to
/// `sqlite3_open_v2`, and the bundled SQLite is built with `SQLITE_USE_URI`,
/// so SQLite itself then parses that filename as a URI. Unlike a generic file
/// URL, `file:relative` stays relative. SQLite ignores fragments and applies
/// its own percent decoding after SQLx's URL decoding.
/// <https://www.sqlite.org/uri.html#the_uri_path>
fn sqlite_native_uri_options(
    options: &SqliteConnectOptions,
) -> crate::Result<Option<SqliteConnectOptions>> {
    let Some(uri) = options.get_filename().to_str().and_then(|name| name.strip_prefix("file:"))
    else {
        return Ok(None);
    };
    let uri = uri.split('#').next().unwrap_or_default();
    let mut path_and_query = uri.to_owned();
    if let Some(authority_path) = uri.strip_prefix("//") {
        let (authority, path) = authority_path.split_once('/').unwrap_or((authority_path, ""));
        if !authority.is_empty() && authority != "localhost" {
            return Err(crate::Error::generic(
                "SQLite file URI authority must be empty or localhost",
            ));
        }
        path_and_query = format!("/{path}");
    }
    Ok(Some(SqliteConnectOptions::from_str(&format!(
        "sqlite:{path_and_query}"
    ))?))
}

/// Match SQLite's Windows VFS after every URI layer has decoded its filename.
/// This is shared by ordinary SQLx URLs and SQLite's nested native file: URIs.
fn sqlite_storage_path(path: &Path) -> crate::Result<PathBuf> {
    #[cfg(windows)]
    {
        // SQLite's Windows VFS applies its drive-prefix rule to the DECODED
        // filename, after native URI parsing. An encoded colon/slash must not
        // leave our lock rooted at /C: while SQLite opens C: instead.
        let filename = path
            .to_str()
            .ok_or_else(|| crate::Error::generic("SQLite file URI filename must be UTF-8"))?;
        if filename.as_bytes().first() == Some(&b'/')
            && filename.as_bytes().get(1).is_some_and(u8::is_ascii_alphabetic)
            && filename.as_bytes().get(2) == Some(&b':')
        {
            if !matches!(filename.as_bytes().get(3), Some(b'/' | b'\\')) {
                return Err(crate::Error::generic(
                    "SQLite Windows drive URI must use an absolute /X:/ path",
                ));
            }
            return Ok(PathBuf::from(&filename[1..]));
        }
    }
    Ok(path.to_owned())
}

fn sqlite_options_are_memory(options: &SqliteConnectOptions) -> crate::Result<bool> {
    let is_memory = |options: &SqliteConnectOptions| {
        options
            .to_url_lossy()
            .query_pairs()
            .any(|(key, value)| key == "mode" && value == "memory")
    };
    Ok(is_memory(options) || sqlite_native_uri_options(options)?.as_ref().is_some_and(is_memory))
}

/// The file behind a SQLite URL, or `None` for in-memory databases.
///
/// Derived from [`sqlite_connect_options`] rather than by hand, so `sqlite:`
/// and `sqlite://` forms, percent-encoded paths (which
/// [`sqlite_url_from_path`] produces) and nested native `file:` URIs all
/// resolve to the same file SQLite will open. This path is what the migration
/// lock is derived from and what a legacy database deletion removes, so it
/// must never name a different file than the one being opened. An
/// unparseable URL is an error, never a silent "no file" that would skip the
/// migration lock.
fn sqlite_file_path_from_url(url: &str) -> crate::Result<Option<PathBuf>> {
    if !url.starts_with("sqlite:") {
        return Ok(None);
    }
    let options = sqlite_connect_options(url)?;
    if sqlite_options_are_memory(&options)? || options.get_filename().as_os_str().is_empty() {
        return Ok(None);
    }
    Ok(Some(sqlite_storage_path(
        sqlite_native_uri_options(&options)?.as_ref().unwrap_or(&options).get_filename(),
    )?))
}

/// The file behind a SQLite URL or a bare path, or `None` for an in-memory
/// database, a PostgreSQL URL or an unparseable URL. The same resolution
/// [`Database::open`] uses, for callers that need the file of a URL they
/// hand on (the daemon key handoff, `crate::daemon_db_key`).
pub fn sqlite_file_of_url(url: &str) -> Option<PathBuf> {
    if url.starts_with("postgres:") || url.starts_with("postgresql:") {
        return None;
    }
    let url = if url.starts_with("sqlite:") {
        url.to_string()
    } else {
        sqlite_url_from_path(Path::new(url)).ok()?
    };
    sqlite_file_path_from_url(&url).ok().flatten()
}

fn sqlite_url_is_memory(url: &str) -> crate::Result<bool> {
    if !url.starts_with("sqlite:") {
        return Ok(false);
    }
    sqlite_options_are_memory(&sqlite_connect_options(url)?)
}

fn unique_sqlite_memory_url() -> String {
    format!(
        "sqlite:file:ah-memory-{}?mode=memory&cache=shared",
        uuid::Uuid::new_v4().as_simple()
    )
}

fn sqlite_migration_acquire_timeout(config: &PoolConfig) -> Duration {
    Duration::from_secs(config.connect_timeout.max(SQLITE_MIGRATION_ACQUIRE_TIMEOUT_FLOOR_SECS))
}

fn sqlite_migration_lock_path(db_path: &Path) -> PathBuf {
    let file_name = db_path.file_name().and_then(|name| name.to_str()).unwrap_or("state.db");
    db_path.with_file_name(format!("{file_name}.migrate.lock"))
}

/// How long a SQLite open waits for another process's migration of the same
/// file: the `flock` on the `<db>.migrate.lock` sibling, which every open
/// holds for its whole migration (connect, legacy check, WAL setup,
/// migrations, runtime pool). A holder stuck behind a busy database keeps it
/// for minutes (`busy_timeout` is 60 s per statement).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationLockWait {
    /// Until the holder releases it, as a daemon starting up must.
    Indefinitely,
    /// The whole open takes at most this long: the wait for the lock (an
    /// error then names its holder) and everything after it, so a migration
    /// stalled on a busy database ends too. For a caller that can go on
    /// without the database, such as an agent launch registering its session
    /// row. An open cut short releases its lock at once, possibly before the
    /// SQLite statement in flight has finished; each migration is its own
    /// transaction, so the next opener sees it either applied or not.
    AtMost(Duration),
}

/// The `PRAGMA busy_timeout` statement for a pool whose statements wait at most
/// `wait` on a lock another connection holds. At least one millisecond:
/// SQLite reads zero as "do not wait", which is a different bound.
/// <https://www.sqlite.org/pragma.html#pragma_busy_timeout>
fn sqlite_busy_timeout_statement(wait: Duration) -> String {
    format!("PRAGMA busy_timeout = {}", wait.as_millis().max(1))
}

/// Whether `message` (an error rendered with `{}` or `{:#}`) says SQLite gave
/// up waiting for a lock: `SQLITE_BUSY` (code 5, "database is locked") or
/// `SQLITE_LOCKED` (code 6, "database table is locked").
/// <https://www.sqlite.org/rescode.html#busy>
#[must_use]
pub fn is_lock_timeout_message(message: &str) -> bool {
    message.contains("database is locked") || message.contains("database table is locked")
}

/// After this long a waiter logs who holds the migration lock.
const MIGRATION_LOCK_REPORT_AFTER: Duration = Duration::from_secs(2);
/// And repeats it this often while it keeps waiting.
const MIGRATION_LOCK_REPORT_EVERY: Duration = Duration::from_secs(30);
/// How often a waiter retries the lock. Short, because a blocked `flock` of
/// an older build is woken the moment the lock is released.
const MIGRATION_LOCK_POLL: Duration = Duration::from_millis(25);

/// The first 200 bytes of a `/proc/<pid>/cmdline`, as text with the argument
/// separators as spaces. The raw bytes are cut, not the decoded text: a cut
/// inside a multi-byte character would panic the very open this diagnoses.
///
/// Gated because its only production caller is the `#[cfg(target_os = "linux")]`
/// arm of `migration_lock_holder` -- `/proc/locks` and `/proc/<pid>/cmdline`
/// exist nowhere else -- so on any other platform this function is dead and
/// `-D warnings` turns that into `error: could not compile ah-local-db`, which
/// fails the workspace clippy hook and so blocks EVERY commit from a macOS
/// worktree, whatever it touched. `test` is in the list because the body is
/// platform-neutral byte handling and its test is worth running everywhere.
#[cfg(any(target_os = "linux", test))]
fn command_line_summary(mut bytes: Vec<u8>) -> String {
    bytes.truncate(200);
    String::from_utf8_lossy(&bytes).replace('\0', " ").trim_end().to_string()
}

/// The process holding the `flock` on `lock_file`, as `pid N (command line)`,
/// read from `/proc/locks` (no privileges needed); `None` where that cannot be
/// told (not Linux, a holder in another PID namespace, a race with its exit).
fn migration_lock_holder(lock_file: &std::fs::File) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let inode = lock_file.metadata().ok()?.ino();
        let locks = std::fs::read_to_string("/proc/locks").ok()?;
        // `1: FLOCK  ADVISORY  WRITE 4242 00:1f:2336127 0 EOF`; a waiter's line
        // has `->` after the ordinal and is skipped.
        let pid = locks.lines().find_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let holder = fields.get(1) == Some(&"FLOCK");
            let on_this_file = fields
                .get(5)
                .and_then(|id| id.rsplit(':').next())
                .is_some_and(|ino| ino.parse::<u64>().ok() == Some(inode));
            (holder && on_this_file).then(|| fields.get(4).copied()).flatten()
        })?;
        let pid: u32 = pid.parse().ok().filter(|pid| *pid != 0)?;
        let command = std::fs::read(format!("/proc/{pid}/cmdline"))
            .map(command_line_summary)
            .unwrap_or_default();
        Some(format!("pid {pid} ({command})"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = lock_file;
        None
    }
}

/// Take the migration lock of the SQLite file behind `url`, giving up at
/// `deadline` when there is one.
async fn acquire_sqlite_migration_lock(
    url: &str,
    deadline: Option<tokio::time::Instant>,
) -> crate::Result<Option<std::fs::File>> {
    let Some(db_path) = sqlite_file_path_from_url(url)? else {
        return Ok(None);
    };
    let lock_path = sqlite_migration_lock_path(&db_path);
    let open_path = lock_path.clone();
    let file = tokio::task::spawn_blocking(move || -> crate::Result<std::fs::File> {
        if let Some(parent) = open_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    crate::Error::generic(format!(
                        "Failed to create SQLite migration lock directory {}: {}",
                        parent.display(),
                        e
                    ))
                })?;
            }
        }
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&open_path)
            .map_err(|e| {
                crate::Error::generic(format!(
                    "Failed to open SQLite migration lock {}: {}",
                    open_path.display(),
                    e
                ))
            })
    })
    .await
    .map_err(|e| crate::Error::generic(format!("SQLite migration lock task failed: {e}")))??;

    // A non-blocking attempt in a loop rather than one blocking `flock`: the
    // wait must be visible (a launch that blocked here showed a blank pane
    // and logged nothing for minutes) and, for callers that ask, bounded.
    let started = std::time::Instant::now();
    let mut next_report = MIGRATION_LOCK_REPORT_AFTER;
    loop {
        match file.try_lock_exclusive() {
            Ok(()) => {
                if started.elapsed() >= MIGRATION_LOCK_REPORT_AFTER {
                    tracing::info!(
                        lock = %lock_path.display(),
                        waited_ms = started.elapsed().as_millis() as u64,
                        "took the database migration lock"
                    );
                }
                return Ok(Some(file));
            }
            // The exact OS error fs2 reports for a held lock (EWOULDBLOCK on
            // Unix, ERROR_LOCK_VIOLATION on Windows), not merely its kind:
            // any other error must fail the open, not be retried forever.
            Err(e) if e.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {}
            Err(e) => {
                return Err(crate::Error::generic(format!(
                    "Failed to lock SQLite migration lock {}: {}",
                    lock_path.display(),
                    e
                )));
            }
        }
        let waited = started.elapsed();
        if let Some(deadline) = deadline {
            if tokio::time::Instant::now() >= deadline {
                let holder =
                    migration_lock_holder(&file).unwrap_or_else(|| "another process".to_string());
                return Err(crate::Error::generic(format!(
                    "the database migration lock {} is held by {holder}; gave up waiting for \
                     it after {}s (that process is migrating or opening {})",
                    lock_path.display(),
                    waited.as_secs(),
                    db_path.display()
                )));
            }
        }
        if waited >= next_report {
            let holder =
                migration_lock_holder(&file).unwrap_or_else(|| "another process".to_string());
            tracing::warn!(
                lock = %lock_path.display(),
                waited_secs = waited.as_secs(),
                %holder,
                "waiting for the database migration lock, held by {holder}"
            );
            next_report = waited + MIGRATION_LOCK_REPORT_EVERY;
        }
        tokio::time::sleep(MIGRATION_LOCK_POLL).await;
    }
}

/// How long the read-only currency check may wait on SQLite. Readers of a
/// WAL database do not wait for writers, so this only bounds the rare cases
/// that do block (a checkpoint, a file mid-recovery); the locked path follows.
const SQLITE_CURRENCY_CHECK_BUSY_TIMEOUT: Duration = Duration::from_secs(2);

/// The SQLCipher key of a keyed database (`daemon.sqlite` under SDS3), shared
/// by every pool and connection the open path builds.
type DatabaseKey = Arc<ah_vault_crypto::SymmetricKey>;

/// The first 16 bytes of every plaintext SQLite database file
/// (<https://www.sqlite.org/fileformat.html#the_database_header>). A
/// SQLCipher file starts with its random salt instead.
const SQLITE_PLAINTEXT_HEADER: &[u8; 16] = b"SQLite format 3\0";

/// Whether `path` is a plaintext SQLite database: a file whose header is the
/// plain SQLite magic. A missing or empty file is not (a keyed open creates it
/// encrypted), and neither is a SQLCipher file.
///
/// Safe to call while this process has the database open: the header is read
/// through SQLite's own file layer ([`read_sqlite_file_prefix`]).
pub fn sqlite_file_is_plaintext(path: &Path) -> std::io::Result<bool> {
    let mut header = [0u8; 16];
    let read = match read_sqlite_file_prefix(path, &mut header) {
        Ok(read) => read,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    Ok(read == header.len() && &header == SQLITE_PLAINTEXT_HEADER)
}

/// Read the first `buffer.len()` bytes of the SQLite database file at `path`
/// without disturbing the locks this process's connections hold on it, and
/// return how many were read: `buffer.len()`, or fewer when the file is
/// shorter. A missing file is [`std::io::ErrorKind::NotFound`].
///
/// SQLite's locks on Unix are POSIX advisory (`fcntl`) locks. They belong to
/// the process and the file, not to a descriptor, so closing *any* descriptor
/// of the file drops every lock the process holds on it
/// (<https://www.sqlite.org/howtocorrupt.html>, § 2.2). Reading the header
/// with `std::fs::File` and closing it again therefore silently released the
/// shared lock that every connection to a WAL database holds for as long as it
/// is open. Another process closing its last connection then took the
/// exclusive lock, judged itself the last user and deleted `-wal` and `-shm`
/// under this process's connections, which went on to read a stale snapshot,
/// fail with `SQLITE_IOERR_SHORT_READ`, or checkpoint a second log into the
/// file and corrupt it (issue
/// `2026-11-21-a-test-daemons-database-reads-fail-with-sqlite-short-read-and-its-session-list-can-panic`).
/// The daemon opens its `daemon.sqlite` many times in one process, and each
/// open looks at the header first ([`crate::daemon_db_key::key_for_open`]).
///
/// The read therefore goes through SQLite's default VFS
/// (<https://www.sqlite.org/c3ref/vfs.html>, <https://www.sqlite.org/c3ref/io_methods.html>).
/// Its Unix implementation tracks every descriptor of a file in the process
/// and, when one is closed while locks are held, keeps it open until the
/// last lock is released (`unixClose`, "If there are outstanding locks, do
/// not actually close the file just yet"), which is exactly what a plain
/// `close` cannot do. Windows locks belong to the handle that took them, so
/// there a plain read is already harmless and is what is used.
pub(crate) fn read_sqlite_file_prefix(path: &Path, buffer: &mut [u8]) -> std::io::Result<usize> {
    // Not opened by SQLite at all: the error a plain open would report.
    let length = std::fs::metadata(path)?.len();
    let wanted = buffer.len().min(usize::try_from(length).unwrap_or(usize::MAX));
    if wanted == 0 {
        return Ok(0);
    }
    #[cfg(unix)]
    {
        read_through_sqlite_vfs(path, &mut buffer[..wanted])?;
    }
    #[cfg(not(unix))]
    {
        use std::io::Read as _;
        std::fs::File::open(path)?.read_exact(&mut buffer[..wanted])?;
    }
    Ok(wanted)
}

/// Read exactly `buffer.len()` bytes from the start of `path` through SQLite's
/// default VFS ([`read_sqlite_file_prefix`] says why).
#[cfg(unix)]
fn read_through_sqlite_vfs(path: &Path, buffer: &mut [u8]) -> std::io::Result<()> {
    let amount = std::os::raw::c_int::try_from(buffer.len())
        .map_err(|_| std::io::Error::other("SQLite header read is too large"))?;
    with_sqlite_vfs_main_file(path, |file, methods| {
        // SAFETY: `file` is open with `methods`; `buffer` holds `amount`
        // writable bytes.
        let Some(read) = (unsafe { (*methods).xRead }) else {
            return Err(std::io::Error::other("the SQLite VFS cannot read files"));
        };
        match unsafe { read(file, buffer.as_mut_ptr().cast(), amount, 0) } {
            libsqlite3_sys::SQLITE_OK => Ok(()),
            // Fewer bytes than the length just read: the file shrank.
            libsqlite3_sys::SQLITE_IOERR_SHORT_READ => Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!("{} is shorter than its header", path.display()),
            )),
            code => Err(sqlite_vfs_error(path, "read", code)),
        }
    })
}

/// Copy the SQLite database file `from` (the main file only, not its `-wal`
/// or `-shm`) to a new file `to`, and return the bytes copied, without
/// dropping the locks this process's connections hold on `from`: on Unix it
/// is read through SQLite's default VFS, for the reason
/// [`read_sqlite_file_prefix`] gives (`std::fs::copy` opens and closes the
/// source). `to` must not exist.
pub(crate) fn copy_sqlite_main_file(from: &Path, to: &Path) -> std::io::Result<u64> {
    #[cfg(unix)]
    {
        use std::io::Write as _;
        let mut output = std::fs::OpenOptions::new().write(true).create_new(true).open(to)?;
        let copied = with_sqlite_vfs_main_file(from, |file, methods| {
            // SAFETY: `file` is open with `methods`.
            let (Some(size_of), Some(read)) = (unsafe { ((*methods).xFileSize, (*methods).xRead) })
            else {
                return Err(std::io::Error::other("the SQLite VFS cannot read files"));
            };
            let mut size: libsqlite3_sys::sqlite3_int64 = 0;
            // SAFETY: `size` is a valid out-pointer.
            match unsafe { size_of(file, &mut size) } {
                libsqlite3_sys::SQLITE_OK => {}
                code => return Err(sqlite_vfs_error(from, "size", code)),
            }
            let size = u64::try_from(size).unwrap_or(0);
            let mut chunk = vec![0u8; 1 << 16];
            let mut offset = 0u64;
            while offset < size {
                let amount =
                    usize::try_from((size - offset).min(chunk.len() as u64)).unwrap_or(chunk.len());
                let start = libsqlite3_sys::sqlite3_int64::try_from(offset)
                    .map_err(|_| std::io::Error::other("SQLite file offset overflows"))?;
                // SAFETY: `chunk` holds at least `amount` writable bytes, and
                // `amount` fits a `c_int` (at most 64 KiB).
                let rc = unsafe { read(file, chunk.as_mut_ptr().cast(), amount as _, start) };
                match rc {
                    libsqlite3_sys::SQLITE_OK => {}
                    libsqlite3_sys::SQLITE_IOERR_SHORT_READ => {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            format!("{} shrank while it was copied", from.display()),
                        ));
                    }
                    code => return Err(sqlite_vfs_error(from, "read", code)),
                }
                output.write_all(&chunk[..amount])?;
                offset += amount as u64;
            }
            Ok(offset)
        })
        .and_then(|copied| output.sync_all().map(|()| copied));
        if copied.is_err() {
            // No half-written copy is left to pass for a complete one.
            drop(output);
            let _ = std::fs::remove_file(to);
        }
        copied
    }
    #[cfg(not(unix))]
    {
        // Windows locks belong to the handle that took them
        // ([`read_sqlite_file_prefix`]).
        if to.exists() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("{} already exists", to.display()),
            ));
        }
        std::fs::copy(from, to)
    }
}

#[cfg(unix)]
fn sqlite_vfs_error(path: &Path, what: &str, code: std::os::raw::c_int) -> std::io::Error {
    std::io::Error::other(format!(
        "SQLite could not {what} {}: error code {code}",
        path.display()
    ))
}

/// Open `path` through SQLite's default VFS as a read-only main database
/// file, run `use_file` on it, and close it through the VFS, which keeps the
/// descriptor open while this process holds locks on the file
/// ([`read_sqlite_file_prefix`]). No lock is taken: the file object is used
/// for reads only.
#[cfg(unix)]
fn with_sqlite_vfs_main_file<R>(
    path: &Path,
    use_file: impl FnOnce(
        *mut libsqlite3_sys::sqlite3_file,
        *const libsqlite3_sys::sqlite3_io_methods,
    ) -> std::io::Result<R>,
) -> std::io::Result<R> {
    use libsqlite3_sys as ffi;
    use std::os::unix::ffi::OsStrExt as _;

    let sqlite_error = |what: &str, code: std::os::raw::c_int| sqlite_vfs_error(path, what, code);
    // A NUL inside the path cannot name a file.
    let bytes = path.as_os_str().as_bytes();
    if bytes.contains(&0) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "a SQLite path cannot contain NUL",
        ));
    }
    let mut given = Vec::with_capacity(bytes.len() + 1);
    given.extend_from_slice(bytes);
    given.push(0);

    // SAFETY: `sqlite3_vfs_find(NULL)` returns the default VFS (it initializes
    // the library itself) or NULL; the VFS is static for the process.
    let vfs = unsafe { ffi::sqlite3_vfs_find(std::ptr::null()) };
    if vfs.is_null() {
        return Err(std::io::Error::other("SQLite has no default VFS"));
    }
    // SAFETY: `vfs` is non-null and points to a registered VFS.
    let (size, max_pathname, full_pathname, open) = unsafe {
        (
            (*vfs).szOsFile,
            (*vfs).mxPathname,
            (*vfs).xFullPathname,
            (*vfs).xOpen,
        )
    };
    let full_pathname = full_pathname
        .ok_or_else(|| std::io::Error::other("the SQLite VFS cannot resolve paths"))?;
    let open = open.ok_or_else(|| std::io::Error::other("the SQLite VFS cannot open files"))?;

    // SQLite never hands `xOpen` a main database's name as the caller spelled
    // it: the pager passes what `xFullPathname` makes of it (`sqlite3PagerOpen`),
    // an absolute path with symbolic links resolved, and the Unix `xOpen`
    // relies on that (it opens with `O_NOFOLLOW` and asserts an absolute
    // path). So resolve the name the same way; a `daemon.sqlite` reached
    // through a symbolic link then reads the file SQLite's connections lock
    // instead of failing to open. `SQLITE_OK_SYMLINK` is success with links
    // followed (<https://www.sqlite.org/rescode.html#ok_symlink>).
    let capacity = usize::try_from(max_pathname).unwrap_or(0).saturating_add(1);
    let capacity_arg = std::os::raw::c_int::try_from(capacity)
        .map_err(|_| std::io::Error::other("the SQLite VFS path limit is too large"))?;
    // Room for the URI parameter list's terminating NULs after the name.
    let mut name = vec![0u8; capacity + 4];
    // SAFETY: `given` is NUL-terminated; `name` has `capacity` writable bytes.
    let rc = unsafe {
        full_pathname(
            vfs,
            given.as_ptr().cast(),
            capacity_arg,
            name.as_mut_ptr().cast(),
        )
    };
    if rc != ffi::SQLITE_OK && rc != ffi::SQLITE_OK_SYMLINK {
        return Err(sqlite_error("resolve", rc));
    }
    // A main-database filename may be followed by URI parameters, which SQLite
    // reads up to an empty key (<https://www.sqlite.org/c3ref/create_filename.html>);
    // the NULs after the name say there are none.
    let length = name[..capacity].iter().position(|byte| *byte == 0).unwrap_or(capacity);
    name.truncate(length);
    name.extend_from_slice(&[0, 0, 0, 0]);

    // The VFS's file object: `szOsFile` bytes, which begin with a
    // `sqlite3_file`. `u64` words give it the alignment SQLite's structs need.
    let words = usize::try_from(size).unwrap_or(0).div_ceil(8).max(1);
    let mut storage = vec![0u64; words];
    let file = storage.as_mut_ptr().cast::<ffi::sqlite3_file>();
    let mut out_flags: std::os::raw::c_int = 0;
    // SAFETY: `name` is NUL-terminated (with an empty URI parameter list) and
    // outlives the file object; `file` points to `szOsFile` zeroed, aligned
    // bytes; a read-only main-database open writes nothing to the file.
    let rc = unsafe {
        open(
            vfs,
            name.as_ptr().cast(),
            file,
            ffi::SQLITE_OPEN_READONLY | ffi::SQLITE_OPEN_MAIN_DB,
            &mut out_flags,
        )
    };
    // SAFETY: xOpen sets `pMethods` to a valid method table or NULL, whether
    // or not it succeeded (<https://www.sqlite.org/c3ref/io_methods.html>).
    let methods = unsafe { (*file).pMethods };
    let result = if rc & 0xff == ffi::SQLITE_CANTOPEN && matches!(path.try_exists(), Ok(false)) {
        // Removed since the length was read: the error a plain open reports,
        // which callers take for "no database yet".
        Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("{} no longer exists", path.display()),
        ))
    } else if rc != ffi::SQLITE_OK {
        Err(sqlite_error("open", rc))
    } else if methods.is_null() {
        Err(std::io::Error::other("the SQLite VFS opened no file"))
    } else {
        use_file(file, methods)
    };
    if !methods.is_null() {
        // SAFETY: an opened file is closed exactly once, through its own
        // method table. `unixClose` keeps the descriptor open while this
        // process holds locks on the file, so no lock is dropped.
        if let Some(close) = unsafe { (*methods).xClose } {
            unsafe { close(file) };
        }
    }
    drop(storage);
    result
}

/// `options` keyed with `key`, when there is one.
fn with_database_key(
    options: SqliteConnectOptions,
    key: Option<&DatabaseKey>,
) -> SqliteConnectOptions {
    match key {
        Some(key) => crate::sqlcipher::daemon_keyed_sqlite_connect_options(options, key),
        None => options,
    }
}

/// Refuse a keyed open of the SQLite file behind `url` when it is an existing
/// plaintext file ([`sqlite_file_is_plaintext`]; a missing or empty file is
/// new and is created encrypted under the key). No open converts an existing
/// file (SDS-AREQ14); the gated step is
/// [`crate::daemon_db_conversion::convert_database`].
///
/// # Errors
///
/// [`crate::Error::PlaintextNotConverted`] for such a file, before anything
/// touches it; an error when its header cannot be read.
fn refuse_existing_plaintext_file(url: &str) -> crate::Result<()> {
    let Some(path) = sqlite_file_path_from_url(url)? else {
        return Ok(());
    };
    let plaintext = sqlite_file_is_plaintext(&path).map_err(|error| {
        crate::Error::generic(format!(
            "cannot read the header of {}: {error}",
            path.display()
        ))
    })?;
    if plaintext {
        return Err(crate::Error::PlaintextNotConverted { path });
    }
    Ok(())
}

/// Whether the SQLite file behind `url` exists, is in WAL mode and is already
/// at this build's schema ([`ah_db_migrations::sqlite_migrations_are_current`]),
/// judged through one read-only connection without the migration lock. Every
/// doubt answers `false`: the caller then takes the lock and the full path,
/// which creates, recreates, migrates or reports as before.
///
/// Under a key, a still-plaintext file is not current (the keyed open refuses
/// it, [`crate::Error::PlaintextNotConverted`]).
async fn sqlite_file_is_current(url: &str, key: Option<&DatabaseKey>) -> bool {
    let Ok(Some(path)) = sqlite_file_path_from_url(url) else {
        return false;
    };
    if !path.is_file() {
        return false;
    }
    let Ok(options) = sqlite_connect_options(url) else {
        return false;
    };
    // A plaintext file under a key is not current: the keyed open refuses it.
    if key.is_some() && sqlite_file_is_plaintext(&path).unwrap_or(true) {
        return false;
    }
    let options = with_database_key(
        options
            .read_only(true)
            .create_if_missing(false)
            .busy_timeout(SQLITE_CURRENCY_CHECK_BUSY_TIMEOUT),
        key,
    );
    let Ok(mut connection) = sqlx::ConnectOptions::connect(&options).await else {
        return false;
    };
    let check = async {
        let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(&mut connection)
            .await
            .ok()?;
        if !journal_mode.eq_ignore_ascii_case("wal") {
            return Some(false);
        }
        let current = ah_db_migrations::sqlite_migrations_are_current(
            &mut connection,
            &SQLITE_MIGRATOR,
            &crate::migrations::MIGRATION_CONFIG,
        )
        .await
        .ok()?;
        if current && deferred_migrations::test_extra_migration_enabled() {
            return deferred_migrations::test_extra_migration_applied(&mut connection).await;
        }
        Some(current)
    }
    .await
    .unwrap_or(false);
    let _ = sqlx::Connection::close(connection).await;
    check
}

/// Put a file-backed database into WAL mode while the caller holds the
/// process-wide migration lock.
///
/// WAL is persistent in the database header. Reading the current mode first is
/// important: assigning `journal_mode = WAL`, even when WAL is already active,
/// can ask SQLite for an exclusive transition lock that its busy handler cannot
/// wait on. Normal opens therefore take only the read-only inspection path.
async fn ensure_sqlite_file_uses_wal(pool: &SqlitePool) -> crate::Result<()> {
    let current_mode: String =
        sqlx::query_scalar("PRAGMA journal_mode").fetch_one(pool).await.map_err(|e| {
            crate::Error::generic(format!(
                "Failed to inspect SQLite journal mode before migrations: {e}"
            ))
        })?;

    if !sqlite_journal_mode_requires_wal_transition(&current_mode) {
        return Ok(());
    }

    let applied_mode: String = sqlx::query_scalar("PRAGMA journal_mode = WAL")
        .fetch_one(pool)
        .await
        .map_err(|e| {
            crate::Error::generic(format!(
                "Failed to transition SQLite journal mode from {current_mode:?} to WAL under the migration lock: {e}"
            ))
        })?;

    if !applied_mode.eq_ignore_ascii_case("wal") {
        return Err(crate::Error::generic(format!(
            "SQLite refused the WAL journal-mode transition under the migration lock: previous mode {current_mode:?}, resulting mode {applied_mode:?}"
        )));
    }

    Ok(())
}

fn sqlite_journal_mode_requires_wal_transition(current_mode: &str) -> bool {
    !current_mode.eq_ignore_ascii_case("wal")
}

/// The connect options every SQLite migration connection is established with.
///
/// File databases are transitioned to WAL explicitly by the caller, after
/// connecting without a journal-mode assignment. WAL is persistent, so an
/// existing WAL database must not re-request that lock-taking transition on
/// each open. In-memory SQLite keeps its native MEMORY journal mode.
///
/// - `busy_timeout(60s)` lets a contending writer wait for an active write
///   transaction to drain instead of failing immediately with SQLITE_BUSY
///   (errno 5, the "database is locked" surface). This is installed by
///   SQLite before SQLx executes connection PRAGMAs.
///
/// - `wal_autocheckpoint(100)` (pages) bounds WAL growth during migrations.
///   One hundred default-sized pages is roughly 400 KiB: frequent enough to
///   avoid a large migration WAL, without paying a checkpoint cost for every
///   statement.
///
/// - `synchronous = FULL` and `fullfsync = ON` are the same durability policy
///   the runtime pool applies; see `SQLITE_RUNTIME_CONNECTION_PRAGMAS`.
///   Migrations are the one place that rewrites schema, so a torn upgrade is
///   the worst thing a crash here can leave behind; the policy must not start
///   only once migrations are done. `busy_timeout` stays the native builder
///   call so SQLite installs the busy handler before SQLx executes any of
///   these PRAGMAs.
fn sqlite_migration_connect_options(url: &str) -> crate::Result<SqliteConnectOptions> {
    Ok(sqlite_connect_options(url)
        .map_err(|e| crate::Error::generic(format!("Invalid SQLite URL: {}", e)))?
        .create_if_missing(true)
        .busy_timeout(SQLITE_BUSY_TIMEOUT)
        .pragma("synchronous", "FULL")
        .pragma("fullfsync", "ON")
        .pragma("wal_autocheckpoint", "100"))
}

/// Migrations held back until an in-place hand-over commits
/// (`specs/Daemon-Hot-Upgrades.md` § "In-place hand-over (macOS)", step 6,
/// "The database"; DBISO-AREQ1).
///
/// The image an in-place exec starts as the new build may still be replaced
/// by the previous build until it commits; a migration it applied before that
/// would leave the previous build a database it refuses. So such an image
/// calls [`defer`] first: every open then leaves the schema as it finds it
/// (it still opens the file, converts a plaintext file under the daemon key
/// and sets WAL, none of which the previous build refuses) and records what it
/// owes. At the commit point the image calls [`apply`], which runs them.
pub mod deferred_migrations {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use sqlx::postgres::PgConnectOptions;

    use super::{DatabaseKey, PoolConfig};

    static DEFERRING: AtomicBool = AtomicBool::new(false);
    static TEST_EXTRA_MIGRATION: AtomicBool = AtomicBool::new(false);

    /// The table the test-only extra migration creates
    /// ([`enable_test_extra_migration`]).
    pub const TEST_EXTRA_MIGRATION_TABLE: &str = "ah_test_exec_handover_extra_migration";

    enum Owed {
        Sqlite {
            url: String,
            config: PoolConfig,
            key: Option<DatabaseKey>,
        },
        Postgres {
            options: Box<PgConnectOptions>,
            connect_timeout: Duration,
        },
    }

    static OWED: Mutex<Vec<Owed>> = Mutex::new(Vec::new());

    /// Hold back every migration of this process until [`apply`].
    pub fn defer() {
        DEFERRING.store(true, Ordering::SeqCst);
    }

    /// Whether migrations are held back now.
    pub fn deferring() -> bool {
        DEFERRING.load(Ordering::SeqCst)
    }

    /// Test hook: make every SQLite database of this process owe one more
    /// migration, which creates [`TEST_EXTRA_MIGRATION_TABLE`], as a build
    /// that adds a migration does. Only a test of the in-place hand-over turns
    /// it on, and only in the image started as the new build.
    pub fn enable_test_extra_migration() {
        TEST_EXTRA_MIGRATION.store(true, Ordering::SeqCst);
    }

    pub(super) fn test_extra_migration_enabled() -> bool {
        TEST_EXTRA_MIGRATION.load(Ordering::SeqCst)
    }

    pub(super) async fn test_extra_migration_applied(
        connection: &mut sqlx::SqliteConnection,
    ) -> Option<bool> {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?",
        )
        .bind(TEST_EXTRA_MIGRATION_TABLE)
        .fetch_one(connection)
        .await
        .ok()?;
        Some(count > 0)
    }

    pub(super) async fn apply_test_extra_migration(
        connection: &mut sqlx::SqliteConnection,
    ) -> crate::Result<()> {
        if !test_extra_migration_enabled() {
            return Ok(());
        }
        sqlx::query(&format!(
            "CREATE TABLE IF NOT EXISTS {TEST_EXTRA_MIGRATION_TABLE} (applied_at INTEGER)"
        ))
        .execute(connection)
        .await
        .map_err(|e| crate::Error::generic(format!("the test extra migration failed: {e}")))?;
        Ok(())
    }

    static TEST_HOLD_FILE: Mutex<Option<std::path::PathBuf>> = Mutex::new(None);

    /// Test hook: while `path` exists, every open of this process holds back
    /// the migrations it finds pending, as an image that [`defer`]s does;
    /// [`apply`] still applies what is owed. A test of the in-place hand-over
    /// turns it on to stand in for a previous build that does not know a
    /// newer build's migrations (`ah_server::exec_handover::TEST_HOLD_MIGRATIONS_ENV`).
    pub fn hold_while_file_exists(path: std::path::PathBuf) {
        *TEST_HOLD_FILE.lock().unwrap_or_else(|p| p.into_inner()) = Some(path);
    }

    fn test_hold_active() -> bool {
        TEST_HOLD_FILE
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .is_some_and(|path| path.exists())
    }

    /// Record the migrations of the SQLite file at `url` as owed when they
    /// are held back; `false` (migrate now) otherwise.
    pub(super) fn defer_sqlite(url: &str, config: &PoolConfig, key: Option<&DatabaseKey>) -> bool {
        if !deferring() && !test_hold_active() {
            return false;
        }
        let mut owed = OWED.lock().unwrap_or_else(|p| p.into_inner());
        if !owed.iter().any(|o| matches!(o, Owed::Sqlite { url: u, .. } if u == url)) {
            owed.push(Owed::Sqlite {
                url: url.to_string(),
                config: config.clone(),
                key: key.cloned(),
            });
        }
        true
    }

    /// [`defer_sqlite`] for a PostgreSQL database.
    pub(super) fn defer_postgres(options: &PgConnectOptions, connect_timeout: Duration) -> bool {
        if !deferring() {
            return false;
        }
        OWED.lock().unwrap_or_else(|p| p.into_inner()).push(Owed::Postgres {
            options: Box::new(options.clone()),
            connect_timeout,
        });
        true
    }

    /// Stop holding migrations back, and run every one owed, each under its
    /// database's migration lock as an open does.
    ///
    /// # Errors
    /// A migration fails.
    pub async fn apply() -> crate::Result<()> {
        DEFERRING.store(false, Ordering::SeqCst);
        let owed = std::mem::take(&mut *OWED.lock().unwrap_or_else(|p| p.into_inner()));
        for owed in owed {
            match owed {
                Owed::Sqlite { url, config, key } => {
                    let _lock = super::acquire_sqlite_migration_lock(&url, None).await?;
                    let pool =
                        super::connect_sqlite_migration_pool(&url, &config, key.as_ref()).await?;
                    {
                        let mut connection = pool.acquire().await.map_err(|e| {
                            crate::Error::generic(format!(
                                "Failed to acquire SQLite migration connection: {e}"
                            ))
                        })?;
                        super::run_sqlite_migrations(&mut connection, &super::SQLITE_MIGRATOR)
                            .await?;
                        apply_test_extra_migration(&mut connection).await?;
                    }
                    pool.close().await;
                }
                Owed::Postgres {
                    options,
                    connect_timeout,
                } => super::recreate_and_migrate_postgres(*options, connect_timeout).await?,
            }
        }
        Ok(())
    }
}

/// Open the single-connection pool the SQLite open path migrates through.
async fn connect_sqlite_migration_pool(
    migration_url: &str,
    config: &PoolConfig,
    key: Option<&DatabaseKey>,
) -> crate::Result<SqlitePool> {
    let sqlite_options = with_database_key(sqlite_migration_connect_options(migration_url)?, key);

    // Keep a 240s floor above sqlx's default 30s budget when pre-establishing
    // `min_connections`, and honor a larger caller-provided
    // `PoolConfig.connect_timeout`. Under `just test-rust` parallel load the
    // first SQLite open can stall on disk-saturated fsyncs from sibling test
    // daemons; too-small budgets surface as "pool timed out while waiting for
    // an open connection" before the WAL header can be written.
    SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .acquire_timeout(sqlite_migration_acquire_timeout(config))
        .connect_with(sqlite_options)
        .await
        .map_err(|e| {
            crate::Error::generic(format!(
                "Failed to connect SQLite pool for migrations: {}",
                e
            ))
        })
}

/// Detect a legacy SQLite database behind `pool` and, for file databases,
/// delete and recreate it.
///
/// Returns the pool to continue with: the original one when nothing had to be
/// done, or a fresh pool over the recreated file. In-memory databases cannot be
/// legacy in practice (nothing but this process ever wrote them); if one is,
/// there is no file to recreate, so it is refused instead of guessed at.
async fn recreate_legacy_sqlite_database(
    pool: SqlitePool,
    migration_url: &str,
    is_in_memory: bool,
    config: &PoolConfig,
    key: Option<&DatabaseKey>,
) -> crate::Result<SqlitePool> {
    let generation = {
        let mut connection = pool.acquire().await.map_err(|e| {
            crate::Error::generic(format!(
                "Failed to acquire SQLite connection for schema inspection: {e}"
            ))
        })?;
        sqlite_schema_generation(&mut connection).await?
    };
    let SchemaGeneration::Legacy(evidence) = generation else {
        return Ok(pool);
    };
    if is_in_memory {
        return Err(crate::Error::migration(format!(
            "in-memory SQLite database is a legacy database ({evidence}) and cannot be recreated"
        )));
    }
    let db_path = sqlite_file_path_from_url(migration_url)?.ok_or_else(|| {
        crate::Error::generic(format!(
            "cannot resolve the SQLite file behind {migration_url} to recreate it"
        ))
    })?;
    // Every connection must be closed before the file is unlinked, otherwise
    // SQLite keeps writing into the orphaned inode and the WAL siblings would
    // be recreated behind our back. The deletion runs with the migration lock
    // held; the `.migrate.lock` sibling itself is never deleted (see the
    // helper's documentation), because it is the very file whose `flock`
    // serializes concurrent openers, this deletion included.
    pool.close().await;
    ah_db_migrations::delete_legacy_sqlite_database(&db_path, &evidence)?;
    connect_sqlite_migration_pool(migration_url, config, key).await
}

/// Migrate an already-open PostgreSQL database through the complete current
/// migration set, under SQLx's PostgreSQL migration advisory lock.
///
/// Hosted production callers must invoke this only from the dedicated
/// migration process (`ah-migrate`). The caller owns the pool lifetime: keeping
/// pool construction outside this function lets a one-shot migrator close and
/// verify its privileged sessions on success and every failure without ever
/// passing a connection URL here.
///
/// A legacy database (see [`crate::migrations::SchemaGeneration::Legacy`]) is
/// refused by this function: dropping and recreating it needs a maintenance
/// connection and no open sessions, which is why the open paths run
/// [`crate::migrations::recreate_legacy_postgres_database`] *before* building
/// the pool they pass here.
///
/// After the migrations, still under the lock, it runs the PostgreSQL data
/// steps: data conversions that do not belong in the migration chain because
/// they lift FORCE row-level security, which the `dev` range check refuses in
/// a migration (docs/Database-Migrations.md, "Data steps on PostgreSQL").
/// Each is idempotent. Running them here, rather than in each caller, means
/// no caller can return a migrated database whose conversion has not run:
/// `ah-migrate`'s product phase and the open paths all come through here.
/// Today there is one, [`crate::RecordingGenerations::backfill_postgres`]
/// (Fleet-Session-Archive.md §3 "Session properties").
pub async fn migrate_postgres_to_current(pool: &PgPool) -> crate::Result<()> {
    use sqlx::migrate::Migrate;

    let mut connection = pool.acquire().await.map_err(|error| {
        crate::Error::migration(format!(
            "failed to acquire PostgreSQL migration connection: {error}"
        ))
    })?;
    Migrate::lock(&mut *connection).await.map_err(|error| {
        crate::Error::migration(format!(
            "failed to acquire PostgreSQL migration advisory lock: {error}"
        ))
    })?;

    let migration_result = match run_postgres_migrations(&mut connection, &POSTGRES_MIGRATOR).await
    {
        Ok(()) => run_postgres_data_steps(&mut connection).await,
        Err(error) => Err(error),
    };

    let unlock_result = Migrate::unlock(&mut *connection).await.map_err(|error| {
        crate::Error::migration(format!(
            "failed to release PostgreSQL migration advisory lock: {error}"
        ))
    });
    match (migration_result, unlock_result) {
        (Err(migration_error), Ok(())) => Err(migration_error),
        (Ok(()), Err(unlock_error)) => Err(unlock_error),
        (Err(migration_error), Err(unlock_error)) => Err(crate::Error::migration(format!(
            "{migration_error}; additionally, {unlock_error}"
        ))),
        (Ok(()), Ok(())) => Ok(()),
    }
}

/// The PostgreSQL data steps, in order, on the migration connection (see
/// [`migrate_postgres_to_current`]). Each step logs what it changed, so an
/// operator can see from `ah-migrate`'s log that a conversion ran and how
/// many rows it touched; a failure names the step.
async fn run_postgres_data_steps(connection: &mut sqlx::PgConnection) -> crate::Result<()> {
    let converted =
        crate::RecordingGenerations::backfill_postgres(connection)
            .await
            .map_err(|error| {
                crate::Error::migration(format!(
                    "PostgreSQL data step recording_generation_backfill failed: {error}"
                ))
            })?;
    // A run that converts nothing (every run after the first) is not worth
    // an operator's attention on the open paths, which run it on every open.
    if converted > 0 {
        tracing::info!(
            component = "ah-local-db",
            operation = "postgres_data_step",
            step = "recording_generation_backfill",
            converted,
            "converted sessions marked imported to the recording generation property"
        );
    } else {
        tracing::debug!(
            component = "ah-local-db",
            operation = "postgres_data_step",
            step = "recording_generation_backfill",
            "no session left to convert to the recording generation property"
        );
    }
    Ok(())
}

/// Recreate a legacy PostgreSQL database behind `options` if there is one, then
/// migrate it to the current schema through a throwaway single-connection pool.
///
/// This is the sequence every PostgreSQL open path in this crate follows; it
/// exists so `open` and `open_postgres` cannot drift apart on the one step that
/// destroys data.
async fn recreate_and_migrate_postgres(
    options: PgConnectOptions,
    connect_timeout: Duration,
) -> crate::Result<()> {
    recreate_legacy_postgres_database(&options).await?;
    let pg_pool = PgPoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .acquire_timeout(connect_timeout)
        .connect_with(options)
        .await
        .map_err(|e| {
            crate::Error::generic(format!(
                "Failed to connect PostgreSQL pool for migrations: {}",
                e
            ))
        })?;
    let result = migrate_postgres_to_current(&pg_pool).await;
    pg_pool.close().await;
    result
}

/// Read-routing consistency requirement (Durable-Execution-State-and-HA §4,
/// the "Read routing policy" M8 deliverable).
///
/// The shared HA Postgres has a single **writer/primary** and zero or more
/// **read replicas** that may lag behind it. A read that requires the freshest
/// authoritative state MUST go to the primary; only reads the spec explicitly
/// declares stale-tolerant may be served from a replica.
///
/// This enum is the in-code statement of that requirement. Every store read
/// declares the consistency it needs, and [`Database::reader_pool`] enforces
/// it: a [`ReadConsistency::Strong`] read is ALWAYS routed to the writer pool —
/// it can never silently land on a replica — while a
/// [`ReadConsistency::StaleTolerant`] read may use the replica reader pool when
/// one is configured (falling back to the writer when none is).
///
/// Per §4 the strong-read set is: **authorization, membership, shard
/// ownership, lease/operation state, and anything read-after-write**. The
/// stale-tolerant set is **history/analytics** views only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReadConsistency {
    /// Must observe the latest committed write. Routed to the writer/primary,
    /// never a replica. The default — a read is strong unless it explicitly
    /// opts into staleness, so a new read can never accidentally weaken
    /// consistency by omission.
    #[default]
    Strong,
    /// Explicitly tolerates replica lag (history/analytics). May be served
    /// from a configured read replica; falls back to the primary when no
    /// replica endpoint is configured.
    StaleTolerant,
}

impl ReadConsistency {
    /// Human-readable label for logs/metrics.
    pub fn as_str(self) -> &'static str {
        match self {
            ReadConsistency::Strong => "strong",
            ReadConsistency::StaleTolerant => "stale-tolerant",
        }
    }
}

/// A store type that declares the [`ReadConsistency`] its reads require, so the
/// read-routing policy is enforced in code rather than by convention.
///
/// The owning [`Database`] routes a store's pool with [`Database::store_pool`]
/// according to this constant: a `READ_CONSISTENCY = Strong` store can never be
/// handed a replica pool, while a `StaleTolerant` store may be. The constant is
/// the single source of truth for which plane a store reads from, and it is
/// asserted by the read-routing verification test.
pub trait RoutedReads {
    /// The consistency this store's reads require.
    const READ_CONSISTENCY: ReadConsistency;
}

/// Database backend type detected from URL
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatabaseBackend {
    /// SQLite backend (for development and single-user deployments)
    Sqlite,
    /// PostgreSQL backend (for production multi-tenant deployments)
    Postgres,
}

impl DatabaseBackend {
    /// Detect backend type from database URL
    ///
    /// # Examples
    ///
    /// ```
    /// # use ah_local_db::connection::DatabaseBackend;
    /// assert_eq!(DatabaseBackend::from_url("sqlite::memory:"), Some(DatabaseBackend::Sqlite));
    /// assert_eq!(DatabaseBackend::from_url("sqlite:./db.sqlite"), Some(DatabaseBackend::Sqlite));
    /// assert_eq!(DatabaseBackend::from_url("postgres://localhost/db"), Some(DatabaseBackend::Postgres));
    /// assert_eq!(DatabaseBackend::from_url("postgresql://localhost/db"), Some(DatabaseBackend::Postgres));
    /// assert_eq!(DatabaseBackend::from_url("invalid://"), None);
    /// ```
    pub fn from_url(url: &str) -> Option<Self> {
        if url.starts_with("sqlite:") {
            Some(Self::Sqlite)
        } else if url.starts_with("postgres:") || url.starts_with("postgresql:") {
            Some(Self::Postgres)
        } else {
            None
        }
    }
}

/// SSL mode for PostgreSQL connections.
///
/// These modes correspond to PostgreSQL's libpq SSL mode settings.
/// See: https://www.postgresql.org/docs/current/libpq-ssl.html#LIBPQ-SSL-PROTECTION
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SslMode {
    /// Don't use SSL (only for development/testing)
    Disable,
    /// Try SSL first, fall back to non-SSL if unavailable
    #[default]
    Prefer,
    /// Require SSL but don't verify the server certificate
    Require,
    /// Require SSL and verify the server certificate against a CA
    VerifyCa,
    /// Require SSL, verify CA, and verify the server hostname matches the certificate
    VerifyFull,
}

impl SslMode {
    /// Convert to sqlx's PgSslMode
    fn to_pg_ssl_mode(self) -> PgSslMode {
        match self {
            SslMode::Disable => PgSslMode::Disable,
            SslMode::Prefer => PgSslMode::Prefer,
            SslMode::Require => PgSslMode::Require,
            SslMode::VerifyCa => PgSslMode::VerifyCa,
            SslMode::VerifyFull => PgSslMode::VerifyFull,
        }
    }

    /// Parse SSL mode from string (for environment variable configuration)
    ///
    /// # Examples
    ///
    /// ```
    /// # use ah_local_db::connection::SslMode;
    /// assert_eq!(SslMode::parse("require"), Some(SslMode::Require));
    /// assert_eq!(SslMode::parse("VERIFY-FULL"), Some(SslMode::VerifyFull));
    /// assert_eq!(SslMode::parse("invalid"), None);
    /// ```
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_lowercase().replace('_', "-").as_str() {
            "disable" | "disabled" => Some(Self::Disable),
            "prefer" => Some(Self::Prefer),
            "require" | "required" => Some(Self::Require),
            "verify-ca" | "verifyca" => Some(Self::VerifyCa),
            "verify-full" | "verifyfull" => Some(Self::VerifyFull),
            _ => None,
        }
    }
}

/// PostgreSQL-specific configuration for production deployments.
///
/// This configuration extends the base `PoolConfig` with PostgreSQL-specific
/// settings for SSL, statement timeouts, and other production requirements.
///
/// # Example
///
/// ```rust,no_run
/// # use ah_local_db::connection::{PostgresConfig, SslMode};
/// let config = PostgresConfig::production()
///     .with_ssl_mode(SslMode::VerifyFull)
///     .with_ssl_root_cert("/etc/ssl/certs/ca-bundle.crt")
///     .with_statement_timeout(30);
/// ```
#[derive(Debug, Clone)]
pub struct PostgresConfig {
    /// Base pool configuration (inherited)
    pub pool: PoolConfig,
    /// SSL mode for the connection
    pub ssl_mode: SslMode,
    /// Path to the SSL root certificate file (for VerifyCa/VerifyFull modes)
    pub ssl_root_cert: Option<String>,
    /// Statement timeout in seconds (0 = no timeout)
    pub statement_timeout: u64,
    /// Idle in transaction session timeout in seconds (0 = no timeout)
    pub idle_in_transaction_timeout: u64,
    /// Whether to require SSL connections (fails if SSL unavailable)
    /// This is a higher-level check than ssl_mode - if true, connection will
    /// be rejected if SSL negotiation fails even with Prefer mode
    pub require_ssl: bool,
    /// Application name to report to PostgreSQL (useful for monitoring)
    pub application_name: Option<String>,
}

impl Default for PostgresConfig {
    fn default() -> Self {
        Self {
            pool: PoolConfig::default(),
            ssl_mode: SslMode::Prefer,
            ssl_root_cert: None,
            statement_timeout: 30,
            idle_in_transaction_timeout: 60,
            require_ssl: false,
            application_name: Some("agent-harbor".to_string()),
        }
    }
}

impl PostgresConfig {
    /// Create a production-ready PostgreSQL configuration.
    ///
    /// This configuration:
    /// - Requires SSL connections
    /// - Uses larger connection pool (20-50 connections per M6 spec)
    /// - Sets appropriate timeouts
    pub fn production() -> Self {
        Self {
            pool: PoolConfig {
                min_connections: 5,
                max_connections: 50,
                connect_timeout: 10,
                max_lifetime: Some(1800), // 30 minutes
                idle_timeout: Some(600),  // 10 minutes
            },
            ssl_mode: SslMode::Require,
            ssl_root_cert: None,
            statement_timeout: 30,
            idle_in_transaction_timeout: 60,
            require_ssl: true,
            application_name: Some("agent-harbor".to_string()),
        }
    }

    /// Create a development PostgreSQL configuration.
    ///
    /// This configuration is suitable for local development:
    /// - SSL preferred but not required
    /// - Smaller connection pool
    /// - Shorter timeouts for faster feedback
    pub fn development() -> Self {
        Self {
            pool: PoolConfig {
                min_connections: 1,
                max_connections: 10,
                connect_timeout: 5,
                max_lifetime: Some(300), // 5 minutes
                idle_timeout: Some(60),  // 1 minute
            },
            ssl_mode: SslMode::Prefer,
            ssl_root_cert: None,
            statement_timeout: 30,
            idle_in_transaction_timeout: 60,
            require_ssl: false,
            application_name: Some("agent-harbor-dev".to_string()),
        }
    }

    /// Set the SSL mode for the connection.
    pub fn with_ssl_mode(mut self, mode: SslMode) -> Self {
        self.ssl_mode = mode;
        self
    }

    /// Set the path to the SSL root certificate file.
    pub fn with_ssl_root_cert(mut self, path: impl Into<String>) -> Self {
        self.ssl_root_cert = Some(path.into());
        self
    }

    /// Set the statement timeout in seconds.
    pub fn with_statement_timeout(mut self, seconds: u64) -> Self {
        self.statement_timeout = seconds;
        self
    }

    /// Set whether SSL is strictly required.
    pub fn with_require_ssl(mut self, require: bool) -> Self {
        self.require_ssl = require;
        self
    }

    /// Set the application name reported to PostgreSQL.
    pub fn with_application_name(mut self, name: impl Into<String>) -> Self {
        self.application_name = Some(name.into());
        self
    }

    /// Validate the PostgreSQL configuration.
    pub fn validate(&self) -> crate::Result<()> {
        // Validate base pool config first
        self.pool.validate()?;

        // Check SSL configuration consistency
        if self.require_ssl && self.ssl_mode == SslMode::Disable {
            return Err(crate::Error::generic(
                "require_ssl is true but ssl_mode is Disable - configuration conflict",
            ));
        }

        // VerifyCa and VerifyFull modes should have a root cert specified
        if matches!(self.ssl_mode, SslMode::VerifyCa | SslMode::VerifyFull)
            && self.ssl_root_cert.is_none()
        {
            // This is a warning, not an error - system certs may be used
            tracing::warn!(
                "SSL mode {:?} specified without ssl_root_cert - using system certificates",
                self.ssl_mode
            );
        }

        Ok(())
    }
}

/// The environment variable that overrides how long a database pool waits
/// for a connection (sqlx's `acquire_timeout`) in every pool that does not
/// choose its own: the pools built from [`PoolConfig::default()`] (the
/// daemon's own database, the REST server's, and every other opener that
/// takes the defaults), their read pools ([`Database::read_pool`]) and
/// [`open_sqlite_read_only`]. A whole number of seconds.
///
/// A recorder or tracer slows a daemon by one to two orders of magnitude, and
/// the defaults (30 s, 10 s for the read pools) then end its startup with
/// "pool timed out while waiting for an open connection". A harness that runs
/// `ah` that way raises the wait here; a spawned daemon, and every `ah` it
/// starts, inherits it.
pub const DB_ACQUIRE_TIMEOUT_ENV: &str = "AH_DB_ACQUIRE_TIMEOUT_SECS";

/// The longest [`DB_ACQUIRE_TIMEOUT_ENV`] accepts: one year. Longer values
/// are refused rather than clamped. Nobody means them, and sqlx computes the
/// deadline as `Instant::now() + acquire_timeout`, which overflows (and
/// panics) for values near `u64::MAX` seconds.
pub const MAX_DB_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// A [`DB_ACQUIRE_TIMEOUT_ENV`] value that was set but cannot be used. Its
/// message names the variable, the value, why it was refused, and that the
/// defaults are used instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidDbAcquireTimeout {
    raw: String,
    problem: String,
}

impl std::fmt::Display for InvalidDbAcquireTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{DB_ACQUIRE_TIMEOUT_ENV}={:?} is not a usable database pool acquire timeout ({}); \
             using the defaults (30s for a pool built from the default configuration, 10s for \
             the read pools). Write a whole number of seconds from 1 to {}",
            self.raw,
            self.problem,
            MAX_DB_ACQUIRE_TIMEOUT.as_secs()
        )
    }
}

impl std::error::Error for InvalidDbAcquireTimeout {}

/// The acquire timeout [`DB_ACQUIRE_TIMEOUT_ENV`] sets, or `None` when it is
/// unset (then every pool keeps its own default).
///
/// The variable is read once per process, so every pool in it uses the same
/// value. A value that is set but unusable ([`InvalidDbAcquireTimeout`]) is an
/// error: it is printed on stderr (whatever the log level, and before a
/// tracing subscriber may exist) and logged, and the defaults apply.
pub fn db_acquire_timeout_override() -> Option<Duration> {
    static OVERRIDE: std::sync::OnceLock<Option<Duration>> = std::sync::OnceLock::new();
    *OVERRIDE.get_or_init(
        || match resolve_db_acquire_timeout(|name| std::env::var(name).ok()) {
            Ok(timeout) => timeout,
            Err(invalid) => {
                tracing::error!(name = DB_ACQUIRE_TIMEOUT_ENV, "{invalid}");
                // Not `eprintln!` (disallowed by clippy.toml); a failed write to
                // stderr has nowhere better to go.
                let _ = std::io::Write::write_all(
                    &mut std::io::stderr().lock(),
                    format!("ah: error: {invalid}\n").as_bytes(),
                );
                None
            }
        },
    )
}

/// The acquire timeout of a pool whose default is `default`:
/// [`db_acquire_timeout_override`] when it is set, otherwise `default`.
pub fn db_acquire_timeout_or(default: Duration) -> Duration {
    db_acquire_timeout_override().unwrap_or(default)
}

/// [`db_acquire_timeout_override`] for an environment given as `lookup`
/// (which receives the variable name). Unset or blank is `None`; a set value
/// must be a whole number of seconds from 1 to [`MAX_DB_ACQUIRE_TIMEOUT`].
fn resolve_db_acquire_timeout(
    lookup: impl FnOnce(&str) -> Option<String>,
) -> Result<Option<Duration>, InvalidDbAcquireTimeout> {
    let Some(raw) = lookup(DB_ACQUIRE_TIMEOUT_ENV).filter(|raw| !raw.trim().is_empty()) else {
        return Ok(None);
    };
    let invalid = |problem: &str| InvalidDbAcquireTimeout {
        raw: raw.clone(),
        problem: problem.to_string(),
    };
    // Only ASCII digits: `u64::from_str` would also take a leading `+`.
    let digits = raw.trim();
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid("it is not a whole number of seconds"));
    }
    let seconds = match digits.parse::<u64>() {
        Ok(seconds) => seconds,
        Err(_) => return Err(invalid("it is longer than one year")),
    };
    let timeout = Duration::from_secs(seconds);
    if timeout.is_zero() {
        return Err(invalid(
            "zero would make every wait for a database connection fail at once",
        ));
    }
    if timeout > MAX_DB_ACQUIRE_TIMEOUT {
        return Err(invalid("it is longer than one year"));
    }
    Ok(Some(timeout))
}

/// Database connection pool configuration
#[derive(Debug, Clone)]
pub struct PoolConfig {
    /// Minimum number of connections in the pool
    pub min_connections: u32,
    /// Maximum number of connections in the pool
    pub max_connections: u32,
    /// Connection timeout in seconds: how long the pool waits for a free
    /// connection (sqlx's `acquire_timeout`).
    pub connect_timeout: u64,
    /// Maximum lifetime of a connection in seconds
    pub max_lifetime: Option<u64>,
    /// Idle timeout in seconds
    pub idle_timeout: Option<u64>,
}

/// [`PoolConfig::connect_timeout`] of [`PoolConfig::default()`] unless
/// [`DB_ACQUIRE_TIMEOUT_ENV`] overrides it.
const DEFAULT_POOL_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(30);

impl Default for PoolConfig {
    /// One minimum and ten maximum connections, a 30 s connect (acquire)
    /// timeout unless [`DB_ACQUIRE_TIMEOUT_ENV`] sets another, a 30 min
    /// lifetime and a 10 min idle timeout.
    fn default() -> Self {
        Self {
            min_connections: 1,
            max_connections: 10,
            connect_timeout: db_acquire_timeout_or(DEFAULT_POOL_ACQUIRE_TIMEOUT).as_secs(),
            max_lifetime: Some(1800), // 30 minutes
            idle_timeout: Some(600),  // 10 minutes
        }
    }
}

impl PoolConfig {
    /// Validate the pool configuration
    ///
    /// Returns an error if:
    /// - min_connections > max_connections
    /// - max_connections is 0
    /// - connect_timeout is 0
    pub fn validate(&self) -> crate::Result<()> {
        if self.max_connections == 0 {
            return Err(crate::Error::generic(
                "max_connections must be greater than 0",
            ));
        }
        if self.min_connections > self.max_connections {
            return Err(crate::Error::generic(
                "min_connections cannot exceed max_connections",
            ));
        }
        if self.connect_timeout == 0 {
            return Err(crate::Error::generic(
                "connect_timeout must be greater than 0",
            ));
        }
        Ok(())
    }
}

/// Database connection wrapper with connection pooling support.
///
/// This replaces the old rusqlite-based Database struct with sqlx's async
/// connection pooling. The backend (SQLite or PostgreSQL) is determined
/// automatically from the database URL.
/// Establishes the authenticated organization context on a caller-owned
/// transaction.
///
/// The persistence crate deliberately does not know how PostgreSQL proves an
/// organization context. Hosted serving supplies an implementation backed by
/// the platform's process-memory signer; local SQLite does not need one. The
/// transaction is opened here first so every query in a logical store operation
/// shares one transaction-local context and the provider cannot substitute a
/// different pool or credential.
#[async_trait::async_trait]
pub trait TenantTransactionContext: std::fmt::Debug + Send + Sync {
    async fn establish(
        &self,
        tx: &mut Transaction<'_, Any>,
        org_id: &str,
    ) -> std::result::Result<(), sqlx::Error>;

    /// Establish the authenticated member (a platform user id) on a
    /// transaction [`Self::establish`] already signed for the member's
    /// organization: the context of [`Database::begin_tenant_member_tx`],
    /// which the relations with an owner policy require (the chat history's
    /// sync state, FSA12).
    ///
    /// The default refuses, so a provider that only signs organizations can
    /// never open a member transaction that silently sees no member's rows,
    /// or, worse, one a policy cannot tell apart from another member's.
    async fn establish_member(
        &self,
        _tx: &mut Transaction<'_, Any>,
        _user_id: &str,
    ) -> std::result::Result<(), sqlx::Error> {
        Err(sqlx::Error::Protocol(
            "this tenant transaction context cannot sign a member".to_string(),
        ))
    }

    /// Whether `user_id` holds an active membership of the active
    /// organization `org_id`, checked inside the transaction both were
    /// signed in ([`Database::begin_tenant_member_tx`]). Access tokens outlive
    /// membership changes, so the check runs on every member transaction, as
    /// the hosted vault's `begin_vault_tx` does.
    ///
    /// The default answers yes: a provider without memberships (the
    /// single-owner PostgreSQL mode) has nothing to revoke. The hosted
    /// multi-tenant provider overrides it.
    async fn active_member(
        &self,
        _tx: &mut Transaction<'_, Any>,
        _org_id: &str,
        _user_id: &str,
    ) -> std::result::Result<bool, sqlx::Error> {
        Ok(true)
    }
}

/// The org-context provider of the single-owner PostgreSQL mode
/// ([`Database::open_single_owner_postgres`]): it establishes nothing.
///
/// The hosted provider signs an org id into a transaction-local setting that
/// row-level-security policies read. A single-owner database has no such
/// policies (its schema is created by the plain migration set, and
/// [`ensure_no_hosted_security_layer`] refuses one that has them), so there is
/// no context to establish and the owner's transactions see every row. The type
/// carries no state on purpose: nothing in it can be configured into a
/// multi-tenant authority by accident.
#[derive(Debug, Clone, Copy, Default)]
pub struct SingleOwnerTenantContext;

#[async_trait::async_trait]
impl TenantTransactionContext for SingleOwnerTenantContext {
    async fn establish(
        &self,
        _tx: &mut Transaction<'_, Any>,
        _org_id: &str,
    ) -> std::result::Result<(), sqlx::Error> {
        Ok(())
    }

    /// Nothing to establish, as for the organization: a single-owner
    /// database has no row-level security policies.
    async fn establish_member(
        &self,
        _tx: &mut Transaction<'_, Any>,
        _user_id: &str,
    ) -> std::result::Result<(), sqlx::Error> {
        Ok(())
    }
}

/// Refuse a PostgreSQL database that carries the hosted multi-tenant security
/// layer: the `ah_security` schema (signed org context) or any row-level
/// security policy in the connection's current schema.
///
/// Run before the single-owner open migrates anything, over a throwaway
/// connection, so a refused database is left untouched. A database that does
/// not exist yet fails here with the connection error, which names it.
async fn ensure_no_hosted_security_layer(options: &PgConnectOptions) -> crate::Result<()> {
    use sqlx::Row;
    let mut connection = options.clone().connect().await.map_err(|e| {
        crate::Error::generic(format!(
            "single-owner PostgreSQL mode could not connect to the hub database: {e}"
        ))
    })?;
    let row = sqlx::query(
        "SELECT \
           EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = 'ah_security') AS has_security, \
           (SELECT count(*) FROM pg_policies WHERE schemaname = current_schema()) AS policies",
    )
    .fetch_one(&mut connection)
    .await
    .map_err(|e| {
        crate::Error::generic(format!(
            "single-owner PostgreSQL mode could not inspect the hub database: {e}"
        ))
    })?;
    let has_security: bool = row.get("has_security");
    let policies: i64 = row.get("policies");
    let _ = connection.close().await;
    if has_security || policies > 0 {
        return Err(crate::Error::generic(
            "refusing to open a hosted multi-tenant PostgreSQL database in single-owner mode: it \
             carries the signed-org-context security layer (the ah_security schema or \
             row-level-security policies). Point the hub at an empty database of its own",
        ));
    }
    Ok(())
}

/// A `sqlx` pool log level (a `log::LevelFilter`) by name. `log` is not a
/// dependency of this crate, whose dependency list the platform workspace's
/// lock also records, so the type is inferred from the setter it is passed to.
fn sqlx_level<L: std::str::FromStr>(name: &str) -> L
where
    L::Err: std::fmt::Debug,
{
    name.parse().expect("a valid log level name")
}

/// Connections in [`Database::read_pool`] of a SQLite file database. A few
/// suffice: its reads are point lookups that take milliseconds.
const SQLITE_READ_POOL_CONNECTIONS: u32 = 4;

/// How long a read through [`Database::read_pool`] (and through
/// [`open_sqlite_read_only`]) waits for a connection, unless
/// [`DB_ACQUIRE_TIMEOUT_ENV`] sets another.
const SQLITE_READ_POOL_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);

/// The read pool of a SQLite file database ([`Database::read_pool`]): lazily
/// connected, each connection under the runtime pragmas and `query_only`.
fn sqlite_read_only_pool(connect_options: AnyConnectOptions, key: Option<DatabaseKey>) -> AnyPool {
    use sqlx::Executor;
    let options = AnyPoolOptions::new()
        .min_connections(0)
        .max_connections(SQLITE_READ_POOL_CONNECTIONS)
        .acquire_timeout(db_acquire_timeout_or(SQLITE_READ_POOL_ACQUIRE_TIMEOUT))
        // HHP-M1: acquisitions reported at DEBUG, and slow ones (over the
        // read pool's 1 s, `crate::db_status::Pool::slow_acquire_threshold`)
        // at WARN with that threshold, mark this pool's acquisitions as the
        // read pool's (`ah_logging::hub_perf::pool_of_acquire`).
        .acquire_time_level(sqlx_level("debug"))
        .idle_timeout(Duration::from_secs(600));
    crate::db_status::observed(options, crate::db_status::Pool::Read)
        .after_connect(move |conn, _meta| {
            let key = key.clone();
            Box::pin(async move {
                // `PRAGMA key` must be the first statement on the file.
                if let Some(key) = &key {
                    crate::sqlcipher::key_daemon_connection(conn, key).await?;
                }
                for (name, statement) in SQLITE_RUNTIME_CONNECTION_PRAGMAS {
                    conn.execute(statement).await.map_err(|error| {
                        sqlx::Error::Protocol(format!(
                            "failed to configure SQLite read connection {name}: {error}"
                        ))
                    })?;
                }
                // <https://www.sqlite.org/pragma.html#pragma_query_only>
                conn.execute("PRAGMA query_only = ON").await?;
                Ok(())
            })
        })
        .connect_lazy_with(connect_options)
}

/// How [`Database::open_daemon_database`] opened `daemon.sqlite`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonDatabaseKeying {
    /// Under the daemon key: the file was encrypted, or new and created
    /// encrypted.
    Keyed,
    /// Without a key: the existing file is plaintext, and no start converts
    /// it (SDS-AREQ14); the text says why and how it is converted.
    LeftPlaintext(String),
}

#[derive(Debug, Clone)]
pub struct Database {
    pool: AnyPool,
    backend: DatabaseBackend,
    /// Optional read-replica pool (the reader endpoint). When present,
    /// [`ReadConsistency::StaleTolerant`] reads are routed here; strong reads
    /// always use `pool` (the writer/primary). `None` means "no replica
    /// configured" and every read falls back to the primary — the safe
    /// default that can never serve a stale strong read.
    reader_pool: Option<AnyPool>,
    /// Read-only connections of a SQLite file database that no writer ever
    /// holds ([`Database::read_pool`]); `None` on PostgreSQL and in-memory
    /// SQLite, whose reads use `pool`.
    sqlite_read_pool: Option<AnyPool>,
    /// The connect options and the SQLCipher key (SDS3) of a SQLite file
    /// database, for [`Database::side_read_connection`]; `None` otherwise.
    /// Boxed: `Database` is held by value in large types (a
    /// `StartingPointStore` in `HostFsMetadata`), and the connect options would
    /// otherwise grow every one of them (clippy::large_enum_variant).
    sqlite_side: Option<Box<(AnyConnectOptions, Option<DatabaseKey>)>>,
    /// Explicit hosted request-context establisher. PostgreSQL tenant stores
    /// fail closed when this is absent; it is never inferred from environment,
    /// process globals, connection role, or owner credentials.
    tenant_transaction_context: Option<Arc<dyn TenantTransactionContext>>,
    /// Set only by [`Database::open_single_owner_postgres`]: the database was
    /// opened in the explicitly selected single-owner PostgreSQL deployment
    /// mode (specs/One-Click-Cloud-Launchers.md § Single-owner PostgreSQL).
    single_owner_postgres: bool,
    /// Optional SQLite pool kept alive for shared memory databases.
    /// This is necessary because SQLite's shared memory mode only works
    /// while at least one connection remains open.
    _sqlite_pool_keeper: Option<SqlitePool>,
    /// Change notification for the account limits tables, shared by the
    /// clones of this handle (`crate::account_limit_changes`).
    account_limit_changes: Arc<crate::account_limit_changes::AccountLimitChanges>,
    /// The group committer of recording high-water marks, started on first
    /// use and shared by the clones of this handle
    /// ([`Database::bump_acknowledged_seq_grouped`]).
    hwm_committer: Arc<OnceLock<crate::group_commit::HwmCommitter>>,
    /// State a higher layer keeps once per database, shared by the clones of
    /// this handle ([`Database::extension`]).
    extensions: Arc<std::sync::Mutex<DatabaseExtensions>>,
}

/// [`Database::extension`]'s values, one per type.
type DatabaseExtensions =
    std::collections::HashMap<std::any::TypeId, Arc<dyn std::any::Any + Send + Sync>>;

impl Database {
    /// Get the default agent-harbor base directory based on AH_HOME environment variable or platform defaults.
    ///
    /// This returns the base directory where agent-harbor stores its data files.
    /// Priority order (per State-Persistence.md):
    /// 1. AH_HOME environment variable (custom)
    /// 2. Platform-specific defaults:
    ///    - Linux: `${XDG_STATE_HOME:-~/.local/state}/agent-harbor/`
    ///    - macOS: `~/Library/Application Support/agent-harbor/`
    ///    - Windows: `%LOCALAPPDATA%\agent-harbor/`
    ///
    /// In dev mode (`AH_DEV_MODE=1`), appends a worktree-specific suffix to ensure
    /// database isolation between worktrees. This prevents schema migration conflicts
    /// when multiple worktrees have different database versions.
    pub fn default_base_dir() -> crate::Result<PathBuf> {
        // One resolver, shared with every other store under the same base
        // (the crash-recovery leases and the recorders' control sockets under
        // `run/`): `ah_domain_types::ah_state_base_dir` honours `AH_HOME`
        // verbatim and otherwise applies the platform default with the
        // dev-mode worktree suffix.
        ah_domain_types::ah_state_base_dir().ok_or_else(|| {
            crate::Error::Generic(
                "no home directory to resolve the agent-harbor state directory under; set \
                 AH_HOME"
                    .to_string(),
            )
        })
    }

    /// Get the default database path based on AH_HOME environment variable or platform defaults.
    ///
    /// Priority order (per State-Persistence.md):
    /// 1. AH_HOME environment variable (custom)
    /// 2. Platform-specific defaults:
    ///    - Linux: `${XDG_STATE_HOME:-~/.local/state}/agent-harbor/state.db`
    ///    - macOS: `~/Library/Application Support/agent-harbor/state.db`
    ///    - Windows: `%LOCALAPPDATA%\agent-harbor\state.db`
    pub fn default_path() -> crate::Result<PathBuf> {
        Ok(Self::default_base_dir()?.join("state.db"))
    }

    /// Get the unified daemon/server database path.
    ///
    /// Resource lifecycles that are reconciled by the daemon must use this
    /// database rather than [`Self::default_path`]. Otherwise a CLI process can
    /// durably record an allocation in `state.db` while the daemon scans
    /// `daemon.sqlite`, making the write-ahead record invisible to recovery.
    ///
    /// `ah_domain_types::agent_harbor_state::daemon_database_dir` mirrors this
    /// resolution for the sandbox, which protects the step-up factor file kept
    /// beside the database; change the two together.
    pub fn default_daemon_path() -> crate::Result<PathBuf> {
        if let Ok(path) = std::env::var("AH_DAEMON_DB_PATH") {
            return Ok(PathBuf::from(path));
        }
        if let Ok(ah_home) = std::env::var("AH_HOME") {
            return Ok(PathBuf::from(ah_home).join("daemon.sqlite"));
        }

        let base = daemon_data_dir();
        let app_dir = base.join("agent-harbor");
        let app_dir = match ah_domain_types::get_worktree_suffix() {
            Some(suffix) => app_dir.join(suffix),
            None => app_dir,
        };
        Ok(app_dir.join("daemon.sqlite"))
    }

    /// Open the database at the default path with default pool configuration.
    pub async fn open_default() -> crate::Result<Self> {
        let path = Self::default_path()?;
        let url = format!("sqlite:{}", path.display());
        Self::open(&url, &PoolConfig::default()).await
    }

    /// Open the unified daemon/server database with default pool settings.
    pub async fn open_daemon_default() -> crate::Result<Self> {
        let path = Self::default_daemon_path()?;
        let url = format!("sqlite:{}", path.display());
        Self::open(&url, &PoolConfig::default()).await
    }

    /// Open a known native SQLite filename, preserving literal URI characters.
    /// URL/configuration callers should continue using [`Self::open`] instead.
    pub async fn open_sqlite_path(path: &Path, config: &PoolConfig) -> crate::Result<Self> {
        Self::open(&sqlite_url_from_path(path)?, config).await
    }

    /// [`Self::open_sqlite_path`] for a SQLCipher database keyed with `key`
    /// (SDS3: `daemon.sqlite` under the daemon key).
    ///
    /// Every connection of every pool the open builds (the currency probe,
    /// the migration pool, the runtime pool, the read pool) is keyed before it
    /// runs anything else, with statement logging off
    /// ([`crate::sqlcipher::key_daemon_connection`]). A new file is created
    /// encrypted. A wrong key fails the open
    /// ("file is not a database"); so does opening an encrypted file without
    /// one.
    ///
    /// An existing plaintext file is refused with
    /// [`crate::Error::PlaintextNotConverted`] and left as it is: no open
    /// converts one (SDS-AREQ14).
    pub async fn open_sqlite_path_keyed(
        path: &Path,
        config: &PoolConfig,
        key: ah_vault_crypto::SymmetricKey,
    ) -> crate::Result<Self> {
        Self::open_until(
            &sqlite_url_from_path(path)?,
            config,
            None,
            None,
            Some(Arc::new(key)),
        )
        .await
    }

    /// Open the daemon's own `daemon.sqlite` at `path` under the daemon key
    /// (SDS3).
    ///
    /// An encrypted or new file is opened keyed. An existing plaintext file
    /// is opened as it is, without the key, and the reason is logged and
    /// returned ([`DaemonDatabaseKeying::LeftPlaintext`]): no start converts
    /// an existing file, on any platform (SDS-AREQ14). It is converted only
    /// by the gated, operator-run step
    /// ([`crate::daemon_db_conversion::convert_database`], `ah server
    /// encrypt-database`).
    pub async fn open_daemon_database(
        path: &Path,
        config: &PoolConfig,
        key: ah_vault_crypto::SymmetricKey,
    ) -> crate::Result<(Self, DaemonDatabaseKeying)> {
        match Self::open_sqlite_path_keyed(path, config, key).await {
            Ok(database) => Ok((database, DaemonDatabaseKeying::Keyed)),
            Err(error @ crate::Error::PlaintextNotConverted { .. }) => {
                let reason = error.to_string();
                tracing::warn!(
                    path = %path.display(),
                    %reason,
                    "daemon.sqlite stays plaintext (SDS-AREQ14)"
                );
                let database = Self::open_sqlite_path(path, config).await?;
                Ok((database, DaemonDatabaseKeying::LeftPlaintext(reason)))
            }
            Err(error) => Err(error),
        }
    }

    /// [`Self::open_sqlite_path`], waiting for another process's migration
    /// of the file only as `wait` allows ([`MigrationLockWait`]).
    pub async fn open_sqlite_path_with_migration_lock_wait(
        path: &Path,
        config: &PoolConfig,
        wait: MigrationLockWait,
    ) -> crate::Result<Self> {
        Self::open_with_migration_lock_wait(&sqlite_url_from_path(path)?, config, wait).await
    }

    /// Open a new database connection with the specified URL and pool configuration.
    ///
    /// The database backend (SQLite or PostgreSQL) is automatically detected from the URL:
    /// - SQLite: `sqlite:./path/to/db.sqlite` or `sqlite::memory:`
    /// - PostgreSQL: `postgres://user:pass@host/db` or `postgresql://user:pass@host/db`
    ///
    /// If the path doesn't exist (for SQLite), the database will be created.
    ///
    /// Waits for another process's migration of the same SQLite file as long
    /// as it takes, logging who holds it
    /// ([`Self::open_with_migration_lock_wait`] bounds that).
    pub fn open(
        url: &str,
        config: &PoolConfig,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::Result<Self>> + Send + 'static>>
    {
        Self::open_with_migration_lock_wait(url, config, MigrationLockWait::Indefinitely)
    }

    /// [`Self::open`], waiting for another process's migration of the same
    /// SQLite file only as `wait` allows ([`MigrationLockWait`]).
    pub fn open_with_migration_lock_wait(
        url: &str,
        config: &PoolConfig,
        wait: MigrationLockWait,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::Result<Self>> + Send + 'static>>
    {
        let MigrationLockWait::AtMost(bound) = wait else {
            return Self::open_until(url, config, None, None, None);
        };
        // One deadline for the lock and the rest of the open. The lock gives
        // up at it with the holder named; the timer, a moment later, ends an
        // open that got the lock but stalled after it.
        let deadline = tokio::time::Instant::now() + bound;
        let open = Self::open_until(url, config, Some(deadline), Some(bound), None);
        let target = url.to_string();
        Box::pin(async move {
            match tokio::time::timeout_at(deadline + Duration::from_millis(250), open).await {
                Ok(result) => result,
                Err(_) => Err(crate::Error::generic(format!(
                    "opening {target} took longer than {}s (the database is busy, or its \
                     migration is slow); gave up",
                    bound.as_secs()
                ))),
            }
        })
    }

    /// [`Self::open`], giving up the wait for the migration lock at
    /// `deadline` when there is one.
    ///
    /// `write_wait` is how long a statement of the opened pool waits on a lock
    /// another connection holds before it fails: the pool's `busy_timeout`.
    /// `None` keeps the runtime default
    /// ([`SQLITE_RUNTIME_CONNECTION_PRAGMAS`], 60 s).
    fn open_until(
        url: &str,
        config: &PoolConfig,
        deadline: Option<tokio::time::Instant>,
        write_wait: Option<Duration>,
        key: Option<DatabaseKey>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = crate::Result<Self>> + Send + 'static>>
    {
        let url = url.to_string();
        let config = config.clone();
        Box::pin(async move {
            let url = url.as_str();
            let config = &config;
            // Ensure sqlx::any drivers are installed
            ensure_drivers_installed();

            // Validate configuration
            config.validate()?;

            // Detect backend
            let backend = DatabaseBackend::from_url(url).ok_or_else(|| {
                crate::Error::generic(format!("Unsupported database URL: {}", url))
            })?;

            let anonymous_memory = backend == DatabaseBackend::Sqlite && url.ends_with(":memory:");
            // Normalize a SQLite URL once, through `sqlite_connect_options`,
            // before ANY path mutation or pool construction. The directory
            // creation, the migration lock, the migration pool and the runtime
            // AnyPool below all consume this one normalized URL, so no
            // independent parse can select a different file.
            let normalized_url = if backend == DatabaseBackend::Sqlite {
                sqlite_connect_options(url)?.to_url_lossy().to_string()
            } else {
                url.to_owned()
            };
            let url = normalized_url.as_str();

            // For SQLite file paths, ensure parent directory exists
            if backend == DatabaseBackend::Sqlite {
                if let Some(path) = sqlite_file_path_from_url(url)? {
                    if let Some(parent) =
                        path.parent().filter(|parent| !parent.as_os_str().is_empty())
                    {
                        std::fs::create_dir_all(parent).map_err(|e| {
                            crate::Error::generic(format!(
                                "Failed to create database directory {}: {}",
                                parent.display(),
                                e
                            ))
                        })?;
                    }
                }
            }

            // For SQLite, we need to run migrations on a SQLite-specific pool first,
            // then open the AnyPool connection. The migration runner needs a
            // concrete `SqliteConnection`, which an `AnyPool` cannot provide.
            //
            // For in-memory databases, we use SQLite's shared memory mode to ensure
            // the database persists across connections. The format is:
            // "sqlite:file::memory:?mode=memory&cache=shared"
            let is_in_memory = backend == DatabaseBackend::Sqlite && sqlite_url_is_memory(url)?;
            if key.is_some() && (backend != DatabaseBackend::Sqlite || is_in_memory) {
                return Err(crate::Error::generic(
                    "a database key applies to a SQLite file database only",
                ));
            }

            // SDS3: an open of a daemon database is keyed with the daemon key
            // this process holds, was handed, or loads now, whichever opener
            // asks (`crate::daemon_db_key::key_for_open`). Such a key never
            // converts a plaintext file: only a key passed explicitly (the
            // daemon's start-time open) does. An encrypted file this process
            // has no key for fails here, naming the file, before anything
            // touches it.
            let mut key = key;
            if key.is_none() && backend == DatabaseBackend::Sqlite && !is_in_memory {
                if let Some(path) = sqlite_file_path_from_url(url)? {
                    key = crate::daemon_db_key::key_for_open_async(&path).await?;
                }
            }
            // SDS-AREQ14: no open converts an existing plaintext file, the
            // daemon's start-time open included. A key passed explicitly for
            // one is refused before anything touches the file; the file is
            // converted only by the gated step
            // (`crate::daemon_db_conversion::convert_database`). A missing or
            // empty file is new and is created encrypted.
            if key.is_some() {
                refuse_existing_plaintext_file(url)?;
            }

            let migration_url = if backend == DatabaseBackend::Sqlite {
                if is_in_memory {
                    // Use one named shared-memory database per open. A stable
                    // `file::memory:?cache=shared` name makes every in-process
                    // test database share the same cache; a unique name still lets
                    // the migration pool and runtime AnyPool share this database
                    // without leaking rows across independent server instances.
                    if anonymous_memory {
                        unique_sqlite_memory_url()
                    } else {
                        url.to_string()
                    }
                } else {
                    url.to_string()
                }
            } else {
                url.to_string()
            };

            // Nearly every open finds the file already migrated by this build.
            // It then needs neither the migration lock nor the migration pool:
            // a read-only look decides that, and only an open with work to do
            // (a new or legacy file, pending migrations, a journal mode to set)
            // queues behind other openers. Holding the lock for no-op opens let
            // one opener stuck behind a busy database block every launch
            // (issue `2026-11-03-an-ah-agent-launch-hangs-blank-after-its-daemon-is-replaced`).
            let already_current = backend == DatabaseBackend::Sqlite
                && !is_in_memory
                && sqlite_file_is_current(&migration_url, key.as_ref()).await;
            // Only an existing file's migrations can be held back: a new file
            // is no build's state yet, and needs its schema to be used at all.
            let file_existed = backend == DatabaseBackend::Sqlite
                && !is_in_memory
                && sqlite_file_path_from_url(&migration_url)
                    .ok()
                    .flatten()
                    .is_some_and(|path| path.is_file());

            let _sqlite_migration_lock =
                if backend == DatabaseBackend::Sqlite && !is_in_memory && !already_current {
                    acquire_sqlite_migration_lock(&migration_url, deadline).await?
                } else {
                    None
                };

            let sqlite_pool_keeper = if already_current {
                None
            } else if backend == DatabaseBackend::Sqlite {
                // Migrations run on a SQLite-specific pool first because the
                // migration runner needs a concrete `SqliteConnection`; the
                // runtime `AnyPool` is opened afterwards on the same file.
                let sqlite_pool =
                    connect_sqlite_migration_pool(&migration_url, config, key.as_ref()).await?;

                // A database migrated by the retired incremental chain is
                // deleted and recreated here, while the migration lock is held
                // and before WAL setup touches the file. This is the only
                // destructive step in the open path; see
                // `docs/Database-Migrations.md`.
                let sqlite_pool = recreate_legacy_sqlite_database(
                    sqlite_pool,
                    &migration_url,
                    is_in_memory,
                    config,
                    key.as_ref(),
                )
                .await?;

                if !is_in_memory {
                    ensure_sqlite_file_uses_wal(&sqlite_pool).await?;
                }

                // An image started by an in-place hand-over migrates only
                // once the hand-over is committed (`deferred_migrations`).
                if file_existed
                    && deferred_migrations::defer_sqlite(&migration_url, config, key.as_ref())
                {
                    tracing::info!(
                        url = %migration_url,
                        "the migrations of this database are deferred until the in-place \
                         hand-over commits"
                    );
                } else {
                    let mut connection = sqlite_pool.acquire().await.map_err(|e| {
                        crate::Error::generic(format!(
                            "Failed to acquire SQLite migration connection: {e}"
                        ))
                    })?;
                    run_sqlite_migrations(&mut connection, &SQLITE_MIGRATOR).await?;
                    deferred_migrations::apply_test_extra_migration(&mut connection).await?;
                }

                // For in-memory databases, keep the pool alive to maintain the shared memory database
                // For file-based databases, we can close it
                if is_in_memory {
                    Some(sqlite_pool)
                } else {
                    sqlite_pool.close().await;
                    None
                }
            } else {
                // PostgreSQL: the migration runner needs a concrete
                // `PgConnection`, so the PostgreSQL-flavoured migration set runs
                // on a throwaway `PgPool` first, exactly as `open_postgres`
                // does. The default `./migrations` set is the SQLite dialect
                // (`INTEGER PRIMARY KEY AUTOINCREMENT`, which PostgreSQL
                // rejects); the portable set lives in `./migrations/postgres`.
                let pg_options = PgConnectOptions::from_str(url)
                    .map_err(|e| crate::Error::generic(format!("Invalid PostgreSQL URL: {}", e)))?;
                let connect_timeout = Duration::from_secs(config.connect_timeout);
                if !deferred_migrations::defer_postgres(&pg_options, connect_timeout) {
                    recreate_and_migrate_postgres(pg_options, connect_timeout).await?;
                }
                None
            };

            // Now create the AnyPool connection
            // Use the same migration URL to ensure we connect to the same database
            let final_url = if backend == DatabaseBackend::Sqlite {
                &migration_url
            } else {
                url
            };

            let mut connect_options = AnyConnectOptions::from_str(final_url)
                .map_err(|e| crate::Error::generic(format!("Invalid database URL: {}", e)))?;

            // Disable statement logging for better performance
            connect_options = connect_options.disable_statement_logging();

            // Configure pool
            let mut pool_options = AnyPoolOptions::new()
                .min_connections(config.min_connections)
                .max_connections(config.max_connections)
                .acquire_timeout(Duration::from_secs(config.connect_timeout))
                // HHP-M1: report every acquisition at TRACE, which marks this
                // pool's acquisitions as the main pool's
                // (`ah_logging::hub_perf::pool_of_acquire`); nothing logs them
                // unless the subscriber's metrics layer or `RUST_LOG` asks.
                .acquire_time_level(sqlx_level("trace"));

            if let Some(max_lifetime) = config.max_lifetime {
                pool_options = pool_options.max_lifetime(Duration::from_secs(max_lifetime));
            }

            if let Some(idle_timeout) = config.idle_timeout {
                pool_options = pool_options.idle_timeout(Duration::from_secs(idle_timeout));
            }

            // SQLite per-connection PRAGMA hook.
            //
            // `busy_timeout`, `synchronous`, `fullfsync` and `wal_autocheckpoint`
            // are per-connection settings, so the durability policy has to be
            // reapplied on every physical connection the pool establishes — the
            // migration keeper's copy does not carry over, and a connection
            // opened later to satisfy `min_connections`/growth would otherwise
            // run on SQLite's defaults. WAL itself is deliberately absent here:
            // file databases inherit the persistent mode established under the
            // migration lock, while in-memory databases retain MEMORY mode.
            //
            // The earlier attempt to set this via URL query string
            // (`?_busy_timeout=5000&_journal_mode=WAL`, commit 8fbc74d0d) was
            // rejected by `AnyConnectOptions::from_str`'s strict allowlist —
            // sqlx::any does not forward SQLite-specific query params to
            // `SqliteConnectOptions` — and had to be reverted (745dbf6aa).
            // The correct mechanism, called out in that revert as a follow-up, is
            // the `after_connect` hook. Raw SQL is required because SQLx's Any
            // connection options do not expose SQLite-specific structured options.
            //
            // `wal_autocheckpoint` must also be set here, on the *runtime* pool —
            // not only on the migration keeper above. For on-disk databases the
            // keeper is closed right after migrations, so the keeper's
            // `wal_autocheckpoint(100)` no longer applies once requests start; the
            // AnyPool connections that actually serve traffic would otherwise use
            // SQLite's default 1,000-page threshold, allowing the WAL to grow much
            // larger during sustained writes.
            if backend == DatabaseBackend::Sqlite {
                use sqlx::Executor;
                let busy_override = write_wait.map(sqlite_busy_timeout_statement);
                let hook_key = key.clone();
                pool_options = pool_options.after_connect(move |conn, _meta| {
                    let busy_override = busy_override.clone();
                    let hook_key = hook_key.clone();
                    Box::pin(async move {
                        // `PRAGMA key` must be the first statement on the file
                        // (SDS3; `crate::sqlcipher`).
                        if let Some(key) = &hook_key {
                            crate::sqlcipher::key_daemon_connection(conn, key).await?;
                        }
                        // Install the busy handler first so any subsequent pragma
                        // that touches database state observes the production
                        // contention budget.
                        for (name, statement) in SQLITE_RUNTIME_CONNECTION_PRAGMAS {
                            // A bounded open bounds the pool's statements too:
                            // the open's bound would otherwise cover only the
                            // open, and the first write after it could wait the
                            // full 60 s on a lock a viewer holds.
                            let statement = match (name, busy_override.as_deref()) {
                                ("busy_timeout", Some(bounded)) => bounded,
                                _ => statement,
                            };
                            conn.execute(statement).await.map_err(|error| {
                                sqlx::Error::Protocol(format!(
                                    "failed to configure SQLite runtime {name}: {error}"
                                ))
                            })?;
                        }
                        Ok(())
                    })
                });
                // The page-cache readings of the main pool's connections, and
                // its slow-acquire threshold (`crate::db_status`).
                pool_options =
                    crate::db_status::observed(pool_options, crate::db_status::Pool::Main);
            }

            // The read pool of a SQLite file database (see `Database::read_pool`),
            // on the same URL; opened lazily, so a process that never reads
            // through it opens no extra connection.
            let sqlite_read_pool = if backend == DatabaseBackend::Sqlite && !is_in_memory {
                Some(sqlite_read_only_pool(connect_options.clone(), key.clone()))
            } else {
                None
            };
            let sqlite_side = sqlite_read_pool
                .is_some()
                .then(|| Box::new((connect_options.clone(), key.clone())));

            // Create pool
            let pool = pool_options.connect_with(connect_options).await.map_err(|e| {
                crate::Error::generic(format!("Failed to connect to database: {}", e))
            })?;

            Ok(Self {
                pool,
                backend,
                reader_pool: None,
                sqlite_read_pool,
                sqlite_side,
                tenant_transaction_context: None,
                single_owner_postgres: false,
                _sqlite_pool_keeper: sqlite_pool_keeper,
                account_limit_changes: Default::default(),
                extensions: Default::default(),
                hwm_committer: Default::default(),
            })
        })
    }

    /// Connect to an already-migrated PostgreSQL database without attempting
    /// schema changes.
    ///
    /// Dedicated gateway/worker processes use a least-privilege runtime role;
    /// they must never require the migration-capable credential held by the HTTP
    /// boot path. Startup therefore verifies connectivity to the existing schema
    /// but leaves migration ownership entirely with the designated migrator.
    pub async fn connect_existing_postgres(url: &str, config: &PoolConfig) -> crate::Result<Self> {
        ensure_drivers_installed();
        config.validate()?;
        let backend = DatabaseBackend::from_url(url)
            .ok_or_else(|| crate::Error::generic(format!("Unsupported database URL: {url}")))?;
        if backend != DatabaseBackend::Postgres {
            return Err(crate::Error::generic(
                "connect_existing_postgres requires a PostgreSQL URL",
            ));
        }

        let connect_options = AnyConnectOptions::from_str(url)
            .map_err(|error| crate::Error::generic(format!("Invalid PostgreSQL URL: {error}")))?
            .disable_statement_logging();
        let mut pool_options = AnyPoolOptions::new()
            .min_connections(config.min_connections)
            .max_connections(config.max_connections)
            .acquire_timeout(Duration::from_secs(config.connect_timeout))
            // HHP-M1: timed as the main pool (see `Database::connect`).
            .acquire_time_level(sqlx_level("trace"));
        if let Some(max_lifetime) = config.max_lifetime {
            pool_options = pool_options.max_lifetime(Duration::from_secs(max_lifetime));
        }
        if let Some(idle_timeout) = config.idle_timeout {
            pool_options = pool_options.idle_timeout(Duration::from_secs(idle_timeout));
        }
        let pool = pool_options.connect_with(connect_options).await.map_err(|error| {
            crate::Error::generic(format!(
                "Failed to connect to existing PostgreSQL database: {error}"
            ))
        })?;
        sqlx::query("SELECT 1").execute(&pool).await.map_err(|error| {
            crate::Error::generic(format!("PostgreSQL readiness failed: {error}"))
        })?;
        // The runtime role must never serve traffic against a database the
        // migrator has not recreated yet: its schema is the retired chain's,
        // not the one this binary was compiled against.
        let generation = {
            let mut probe = PgConnectOptions::from_str(url)
                .map_err(|error| crate::Error::generic(format!("Invalid PostgreSQL URL: {error}")))?
                .disable_statement_logging()
                .connect()
                .await
                .map_err(|error| {
                    crate::Error::generic(format!(
                        "Failed to connect to existing PostgreSQL database: {error}"
                    ))
                })?;
            let generation = crate::migrations::postgres_schema_generation(&mut probe).await;
            let _ = probe.close().await;
            generation?
        };
        if let SchemaGeneration::Legacy(evidence) = generation {
            pool.close().await;
            return Err(crate::Error::migration(format!(
                "existing PostgreSQL database is a legacy database ({evidence}); run the \
                 migrator so it is recreated from the genesis migration before serving from it"
            )));
        }

        Ok(Self {
            pool,
            backend,
            reader_pool: None,
            sqlite_read_pool: None,
            sqlite_side: None,
            tenant_transaction_context: None,
            single_owner_postgres: false,
            _sqlite_pool_keeper: None,
            account_limit_changes: Default::default(),
            extensions: Default::default(),
            hwm_committer: Default::default(),
        })
    }

    /// Open an in-memory SQLite database for testing.
    ///
    /// Uses a single pooled connection. An in-memory SQLite DB lives entirely
    /// in the `cache=shared` region, reached over the pool's connections; with
    /// more than one connection, back-to-back queries can land on *different*
    /// connections whose shared-cache table locks race, so a query may observe
    /// a stale view (e.g. a row this process just revoked still appears active)
    /// or hit a transient lock. The on-disk `wal_autocheckpoint` mitigation
    /// does not help here because `:memory:` silently uses the MEMORY journal,
    /// not WAL. Single-threaded callers only trip this when the host is heavily
    /// loaded and the pool spreads work across connections — which is exactly
    /// why such tests pass in isolation but flake under full-suite load. One
    /// connection serializes all access to the single shared in-memory DB,
    /// which is correct and what an in-memory test database wants (it gains
    /// nothing from pool concurrency).
    pub async fn open_in_memory() -> crate::Result<Self> {
        let config = PoolConfig {
            min_connections: 1,
            max_connections: 1,
            ..PoolConfig::default()
        };
        Self::open("sqlite::memory:", &config).await
    }

    /// Get a reference to the underlying connection pool.
    ///
    /// This is the **writer/primary** pool. Strong reads and all writes use it.
    /// Stale-tolerant history/analytics reads should instead route through
    /// [`Database::reader_pool`] so they can use a replica when one is
    /// configured.
    pub fn pool(&self) -> &AnyPool {
        &self.pool
    }

    /// The pool for short reads that must answer while the database is busy
    /// writing: authentication and token introspection
    /// (`specs/REST-Service/API.md` § "Remote LLM Proxy"; Fleet-Session-Archive
    /// FSA13).
    ///
    /// On a SQLite file database these are connections of their own, under
    /// `PRAGMA query_only`, that no writer ever holds. SQLite allows one
    /// writer at a time; a writer that waits for another (up to
    /// `busy_timeout`) keeps its pooled connection meanwhile, so a long write
    /// transaction can leave [`Database::pool`] with no idle connection, and
    /// every read through it then waits as well. Under WAL a reader on its
    /// own connection never waits for a writer
    /// (<https://www.sqlite.org/wal.html#concurrency>), and a read transaction
    /// sees every transaction committed before it began, so a read here is as
    /// fresh as one through the writer pool: it is a strong read.
    ///
    /// Nothing written through this pool succeeds (`query_only`). On
    /// PostgreSQL, whose readers never wait for writers' row locks, and on an
    /// in-memory SQLite database, it is [`Database::pool`].
    pub fn read_pool(&self) -> &AnyPool {
        self.sqlite_read_pool.as_ref().unwrap_or(&self.pool)
    }

    /// A new read-only connection to this SQLite file database outside its
    /// pools, for a watcher that polls on its own (the REST server's
    /// `PRAGMA data_version` probes): one connection, opened lazily, under
    /// the same key and pragmas as [`Self::read_pool`]'s (`PRAGMA key` first
    /// on a SQLCipher file, SDS3), `query_only`, with its statements not
    /// logged. `None` on PostgreSQL and on an in-memory database, which have
    /// no file another connection could change.
    ///
    /// Built from the database URL alone, such a connection opened an
    /// encrypted `daemon.sqlite` unkeyed and every read failed with
    /// `SQLITE_NOTADB` ("file is not a database", production 0.6.18 HF9).
    pub fn side_read_connection(&self) -> Option<AnyPool> {
        use sqlx::ConnectOptions as _;
        use sqlx::Executor as _;
        let (options, key) = *self.sqlite_side.clone()?;
        let pool_options = AnyPoolOptions::new()
            .min_connections(0)
            .max_connections(1)
            .acquire_timeout(db_acquire_timeout_or(SQLITE_READ_POOL_ACQUIRE_TIMEOUT))
            .idle_timeout(None)
            .max_lifetime(None);
        Some(
            crate::db_status::observed(pool_options, crate::db_status::Pool::Side)
                .after_connect(move |conn, _meta| {
                    let key = key.clone();
                    Box::pin(async move {
                        if let Some(key) = &key {
                            crate::sqlcipher::key_daemon_connection(conn, key).await?;
                        }
                        for (name, statement) in SQLITE_RUNTIME_CONNECTION_PRAGMAS {
                            conn.execute(statement).await.map_err(|error| {
                                sqlx::Error::Protocol(format!(
                                    "failed to configure SQLite side connection {name}: {error}"
                                ))
                            })?;
                        }
                        conn.execute("PRAGMA query_only = ON").await?;
                        Ok(())
                    })
                })
                .connect_lazy_with(options.disable_statement_logging()),
        )
    }

    /// Raise `session_id`'s recording high-water mark to `seq` (never lower
    /// it), creating its `recordings_index` row at `events_ahr_path` if it
    /// has none, and return once that is durable, committed together with
    /// the bumps of every other append that arrived meanwhile (HHP-M5,
    /// `crate::group_commit`). Must be called within a Tokio runtime; the
    /// committer starts on the first call. When the committer's task is gone
    /// (the runtime it started on has ended) the bump is committed alone.
    pub async fn bump_acknowledged_seq_grouped(
        &self,
        session_id: &str,
        events_ahr_path: &str,
        seq: i64,
    ) -> crate::Result<()> {
        let committer = self
            .hwm_committer
            .get_or_init(|| crate::group_commit::HwmCommitter::spawn(self.pool.clone()));
        match committer.bump(session_id, events_ahr_path, seq).await {
            Some(result) => result,
            None => {
                let store = crate::models::RecordingsIndexStore::new(&self.pool);
                store.ensure_row(session_id, events_ahr_path).await?;
                store.bump_acknowledged_seq(session_id, seq).await
            }
        }
    }

    /// The transactions the high-water-mark group committer has committed:
    /// 0 before its first use.
    pub fn hwm_group_commits(&self) -> u64 {
        self.hwm_committer.get().map_or(0, crate::group_commit::HwmCommitter::commits)
    }

    /// Where the high-water-mark group commits so far spent their time
    /// (acquiring a connection, waiting for SQLite's write lock in their
    /// statements, committing): what separates waiting for another writer
    /// from the fsync itself (HHP-M5).
    pub fn hwm_commit_breakdown(&self) -> crate::group_commit::CommitBreakdown {
        self.hwm_committer
            .get()
            .map(crate::group_commit::HwmCommitter::breakdown)
            .unwrap_or_default()
    }

    /// Start a task that runs `PRAGMA wal_checkpoint(PASSIVE)` every
    /// `interval` on a SQLite file database, so the WAL is copied back into
    /// the database off the request path instead of inside whichever commit
    /// crosses `wal_autocheckpoint` (HHP-M5, audit row X3). A passive
    /// checkpoint never waits for readers or writers. `None` on PostgreSQL
    /// and in-memory SQLite, which have no WAL file. The task ends when the
    /// pool closes; checkpoints slower than a second are logged.
    pub fn spawn_wal_checkpointer(
        &self,
        interval: Duration,
    ) -> Option<tokio::task::JoinHandle<()>> {
        if self.backend != DatabaseBackend::Sqlite || self.sqlite_read_pool.is_none() {
            return None;
        }
        let pool = self.pool.clone();
        Some(tokio::spawn(async move {
            let mut ticks = tokio::time::interval(interval);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticks.tick().await;
            loop {
                ticks.tick().await;
                if pool.is_closed() {
                    return;
                }
                let started = std::time::Instant::now();
                let outcome = sqlx::query("PRAGMA wal_checkpoint(PASSIVE)").execute(&pool).await;
                let elapsed = started.elapsed();
                // Recorded as `ah_hub_db_checkpoint_duration_seconds` by the
                // subscriber's metrics layer (`crate::group_commit`).
                tracing::trace!(
                    target: crate::PERF_TARGET,
                    event = crate::group_commit::DB_CHECKPOINT_EVENT,
                    pool = crate::group_commit::MAIN_POOL,
                    mode = "passive",
                    elapsed_secs = elapsed.as_secs_f64(),
                    ok = outcome.is_ok(),
                    "SQLite WAL checkpoint"
                );
                match outcome {
                    Ok(_) if elapsed >= Duration::from_secs(1) => tracing::info!(
                        elapsed_ms = elapsed.as_millis() as u64,
                        "SQLite passive WAL checkpoint was slow"
                    ),
                    Ok(_) => {}
                    Err(error) => tracing::debug!(%error, "SQLite passive WAL checkpoint failed"),
                }
            }
        }))
    }

    /// The account limits tables' change notification of this database
    /// (`specs/Account-Limits-Dashboard.md` § REST API, "Change detection for
    /// SSE"). Writers in this process announce through it
    /// ([`crate::AccountLimitStore::for_database`]).
    pub fn account_limit_changes(&self) -> &Arc<crate::AccountLimitChanges> {
        &self.account_limit_changes
    }

    /// This database's one value of `T`, made with `T::default()` on first
    /// use and shared by every clone of this handle: state a higher layer
    /// keeps per database, such as an in-memory view of some of its tables
    /// (the REST server's view of the account limits, Hub Hot-Path
    /// Performance R4), without a field in each of its owners.
    pub fn extension<T>(&self) -> Arc<T>
    where
        T: std::any::Any + Send + Sync + Default,
    {
        let mut extensions =
            self.extensions.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let value = extensions
            .entry(std::any::TypeId::of::<T>())
            .or_insert_with(|| Arc::new(T::default()) as Arc<dyn std::any::Any + Send + Sync>)
            .clone();
        drop(extensions);
        match value.downcast::<T>() {
            Ok(value) => value,
            // Keyed by `T`'s type id: the entry is a `T`.
            Err(_) => unreachable!("a database extension of another type under T's type id"),
        }
    }

    /// Subscribe to every change of the account limits tables: this
    /// process's notifying writes at once, and any other connection's or
    /// process's within about a second, through a watcher that runs while
    /// anyone subscribes.
    pub fn watch_account_limit_changes(
        &self,
    ) -> tokio::sync::broadcast::Receiver<crate::AccountLimitChange> {
        self.account_limit_changes.watch(&self.pool, self.backend)
    }

    /// Attach a read-replica (reader endpoint) pool to this `Database`.
    ///
    /// Once set, [`ReadConsistency::StaleTolerant`] reads route to this pool
    /// while [`ReadConsistency::Strong`] reads (authz, membership, shard
    /// ownership, lease/operation state, read-after-write) keep using the
    /// primary. Consumes + returns `self` for builder-style wiring. When this
    /// is never called, every read transparently falls back to the primary —
    /// the safe default.
    pub fn with_reader_pool(mut self, reader: AnyPool) -> Self {
        self.reader_pool = Some(reader);
        self
    }

    /// Attach the only authority allowed to establish PostgreSQL request org
    /// context. Hosted serving wires this from typed platform state.
    pub fn with_tenant_transaction_context(
        mut self,
        context: Arc<dyn TenantTransactionContext>,
    ) -> Self {
        self.tenant_transaction_context = Some(context);
        self
    }

    /// Open the hub's own database on PostgreSQL in the explicitly selected
    /// **single-owner PostgreSQL** deployment mode.
    ///
    /// The mode exists for the OSS fleet hub whose `database.backend` is
    /// `postgresql`: one owner principal, the connection's own role, no JWT
    /// tenancy and no row-level security. It is never inferred from a URL:
    /// [`Database::open`] on a PostgreSQL URL keeps its multi-tenant meaning,
    /// and the only way into this mode is to call this function, which the hub
    /// does when its configuration selects it (`AH_HUB_POSTGRES_URL`).
    ///
    /// What it does, in order:
    ///
    /// 1. refuses a URL that is not a PostgreSQL URL;
    /// 2. refuses a database that carries the hosted multi-tenant security
    ///    layer ([`ensure_no_hosted_security_layer`]): serving it without an
    ///    org context would see no rows, or, as the table owner, would bypass
    ///    isolation the hosted plane relies on;
    /// 3. migrates the database to the current schema exactly as
    ///    [`Database::open`] does (the PostgreSQL migration set, under the
    ///    SQLx advisory lock, so concurrent opens serialize and a re-open of a
    ///    current database is a no-op);
    /// 4. attaches [`SingleOwnerTenantContext`], which establishes no org
    ///    context, so tenant-store transactions run as the owner.
    ///
    /// Every failure is returned, never swallowed: a hub that cannot reach or
    /// prepare its database must not start serving from an empty one.
    pub async fn open_single_owner_postgres(url: &str, config: &PoolConfig) -> crate::Result<Self> {
        match DatabaseBackend::from_url(url) {
            Some(DatabaseBackend::Postgres) => {}
            _ => {
                return Err(crate::Error::generic(
                    "single-owner PostgreSQL mode requires a PostgreSQL URL (postgres:// or postgresql://)",
                ));
            }
        }
        ensure_drivers_installed();
        let options = PgConnectOptions::from_str(url)
            .map_err(|e| crate::Error::generic(format!("Invalid PostgreSQL URL: {e}")))?;
        ensure_no_hosted_security_layer(&options).await?;
        let mut db = Self::open(url, config).await?;
        db.tenant_transaction_context = Some(Arc::new(SingleOwnerTenantContext));
        db.single_owner_postgres = true;
        Ok(db)
    }

    /// Whether this handle was opened by [`Database::open_single_owner_postgres`].
    pub fn is_single_owner_postgres(&self) -> bool {
        self.single_owner_postgres
    }

    /// Whether hosted request org-context authority is attached.
    pub fn has_tenant_transaction_context(&self) -> bool {
        self.tenant_transaction_context.is_some()
    }

    /// Begin one logical tenant-store operation and establish its authenticated
    /// org context before returning the transaction to the store.
    ///
    /// PostgreSQL always requires an explicit provider and fails closed when it
    /// is absent. SQLite remains the explicit local/single-user compatibility
    /// path and simply receives a normal transaction.
    pub async fn begin_tenant_tx(&self, org_id: &str) -> crate::Result<Transaction<'_, Any>> {
        self.begin_tenant_tx_on(&self.pool, org_id).await
    }

    /// [`Self::begin_tenant_tx`] on [`Self::read_pool`]: one logical tenant
    /// read that must answer while the database is busy writing, such as the
    /// session lookups of the remote proxy's usage post
    /// (`specs/REST-Service/API.md` `POST /api/v1/llm-proxy/usage`). On a
    /// SQLite file nothing written in it succeeds (`query_only`); elsewhere
    /// it is [`Self::begin_tenant_tx`].
    pub async fn begin_tenant_read_tx(&self, org_id: &str) -> crate::Result<Transaction<'_, Any>> {
        self.begin_tenant_tx_on(self.read_pool(), org_id).await
    }

    async fn begin_tenant_tx_on<'p>(
        &self,
        pool: &'p AnyPool,
        org_id: &str,
    ) -> crate::Result<Transaction<'p, Any>> {
        let mut tx = pool.begin().await?;
        match (&self.backend, &self.tenant_transaction_context) {
            (DatabaseBackend::Postgres, Some(context)) => {
                context.establish(&mut tx, org_id).await?;
            }
            (DatabaseBackend::Postgres, None) => {
                return Err(crate::Error::generic(
                    "PostgreSQL tenant transaction refused: no explicit org-context provider",
                ));
            }
            (DatabaseBackend::Sqlite, Some(context)) => {
                context.establish(&mut tx, org_id).await?;
            }
            (DatabaseBackend::Sqlite, None) => {}
        }
        Ok(tx)
    }

    /// Begin a transaction signed for the organization `org_id` and its
    /// member `user_id` (a platform user id), as the hosted vault signs its
    /// requests (`begin_vault_tx` in `platform/crates/ah-vault-sync`). The
    /// relations whose rows each belong to one member carry, besides the
    /// forced tenant floor, a RESTRICTIVE owner policy on the member
    /// (`owner_user_id = current_user_id()`, the chat history's sync state,
    /// FSA12), so on hosted PostgreSQL every statement of the transaction
    /// reaches only that member's rows in that organization.
    ///
    /// The provider establishes the organization first, then the member. As
    /// in [`Self::begin_tenant_tx`], PostgreSQL requires an explicit provider
    /// and fails closed without one; SQLite without a provider receives a
    /// plain transaction, and the store's own predicates are the isolation
    /// there.
    ///
    /// The membership itself is the request's: the tenant middleware resolved
    /// the organization and the user from the credential before a store opens
    /// this transaction.
    pub async fn begin_tenant_member_tx(
        &self,
        org_id: &str,
        user_id: &str,
    ) -> crate::Result<Transaction<'_, Any>> {
        let mut tx = self.pool.begin().await?;
        match (&self.backend, &self.tenant_transaction_context) {
            (_, Some(context)) => {
                context.establish(&mut tx, org_id).await?;
                context.establish_member(&mut tx, user_id).await?;
                // A revoked or suspended membership ends access even while the
                // caller's token is still valid; dropping `tx` rolls it back.
                if !context.active_member(&mut tx, org_id, user_id).await? {
                    return Err(crate::Error::MembershipInactive);
                }
            }
            (DatabaseBackend::Postgres, None) => {
                return Err(crate::Error::generic(
                    "PostgreSQL tenant member transaction refused: no explicit org-context \
                     provider",
                ));
            }
            (DatabaseBackend::Sqlite, None) => {}
        }
        Ok(tx)
    }

    /// Whether a replica reader endpoint is configured.
    pub fn has_reader(&self) -> bool {
        self.reader_pool.is_some()
    }

    /// Route a read to the correct pool for its required consistency
    /// (Durable-Execution-State-and-HA §4 read-routing policy).
    ///
    /// - [`ReadConsistency::Strong`] → **always** the writer/primary pool. A
    ///   strong read can NEVER be served from a replica, so there is no path by
    ///   which an authz/membership/shard-ownership/lease-state/read-after-write
    ///   read silently observes a lagging replica.
    /// - [`ReadConsistency::StaleTolerant`] → the replica reader pool when one
    ///   is configured, otherwise the primary (safe fallback).
    ///
    /// Stores call this with the consistency each read requires, so the routing
    /// policy is enforced in code rather than relying on convention.
    pub fn reader_pool(&self, consistency: ReadConsistency) -> &AnyPool {
        match consistency {
            // Strong reads are pinned to the primary — the load-bearing
            // invariant of the read-routing policy.
            ReadConsistency::Strong => &self.pool,
            ReadConsistency::StaleTolerant => self.reader_pool.as_ref().unwrap_or(&self.pool),
        }
    }

    /// Route the connection pool for a store `S` according to its declared
    /// [`RoutedReads::READ_CONSISTENCY`]. This is how callers obtain the
    /// correct pool to build a store from: a strong-read store
    /// (authz/membership/shard ownership/lease/operation state) always gets
    /// the primary; a stale-tolerant store may get the replica reader.
    ///
    /// Because the consistency is a type-level constant, the routing decision
    /// is fixed by the store type and cannot be overridden at the call site —
    /// you cannot accidentally route an authorization read at a replica.
    pub fn store_pool<S: RoutedReads>(&self) -> &AnyPool {
        self.reader_pool(S::READ_CONSISTENCY)
    }

    /// Get the database backend type.
    pub fn backend(&self) -> DatabaseBackend {
        self.backend
    }

    /// The file the SQLite `main` database of this handle lives in, or `None`
    /// when the handle is not a file another process could open (PostgreSQL,
    /// or an in-memory SQLite database).
    ///
    /// The answer comes from SQLite itself (`PRAGMA database_list`,
    /// <https://www.sqlite.org/pragma.html#pragma_database_list>), not from the
    /// configuration the handle was built from, so it is the file this handle
    /// really reads and writes. A launch uses it to hand a child process the
    /// ledger its obligation was committed to
    /// (`specs/Agent-Session-Supervision.md` section 3.1, rule 7).
    pub async fn sqlite_file_path(&self) -> crate::Result<Option<PathBuf>> {
        if self.backend != DatabaseBackend::Sqlite {
            return Ok(None);
        }
        let rows = sqlx::query_as::<_, (i64, String, String)>("PRAGMA database_list")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows
            .into_iter()
            .find(|(_, name, _)| name == "main")
            .map(|(_, _, file)| file)
            .filter(|file| !file.is_empty())
            .map(PathBuf::from))
    }

    /// Close the database connection pool.
    pub async fn close(self) {
        if let Some(read_pool) = &self.sqlite_read_pool {
            read_pool.close().await;
        }
        self.pool.close().await;
    }

    /// Open a PostgreSQL database connection with production-ready configuration.
    ///
    /// This method provides enhanced PostgreSQL support with:
    /// - SSL/TLS configuration
    /// - Statement timeouts
    /// - Optimized pool settings for production
    ///
    /// # Arguments
    ///
    /// * `url` - PostgreSQL connection URL (postgres:// or postgresql://)
    /// * `config` - PostgreSQL-specific configuration
    ///
    /// # Example
    ///
    /// ```rust,no_run
    /// # use ah_local_db::connection::{Database, PostgresConfig, SslMode};
    /// # async fn example() -> ah_local_db::Result<()> {
    /// let config = PostgresConfig::production()
    ///     .with_ssl_mode(SslMode::VerifyFull);
    /// let db = Database::open_postgres("postgres://localhost/mydb", &config).await?;
    /// # Ok(())
    /// # }
    /// ```
    pub async fn open_postgres(url: &str, config: &PostgresConfig) -> crate::Result<Self> {
        // Ensure sqlx::any drivers are installed
        ensure_drivers_installed();

        // Validate configuration
        config.validate()?;

        // Verify this is a PostgreSQL URL
        let backend = DatabaseBackend::from_url(url)
            .ok_or_else(|| crate::Error::generic(format!("Unsupported database URL: {}", url)))?;

        if backend != DatabaseBackend::Postgres {
            return Err(crate::Error::generic(
                "open_postgres requires a PostgreSQL URL (postgres:// or postgresql://)",
            ));
        }

        // Parse the base URL and apply PostgreSQL-specific options
        let pg_options = PgConnectOptions::from_str(url)
            .map_err(|e| crate::Error::generic(format!("Invalid PostgreSQL URL: {}", e)))?
            .ssl_mode(config.ssl_mode.to_pg_ssl_mode())
            .statement_cache_capacity(100);

        // Apply SSL root certificate if specified
        let pg_options = if let Some(ref cert_path) = config.ssl_root_cert {
            pg_options.ssl_root_cert(cert_path)
        } else {
            pg_options
        };

        // Apply application name if specified
        let pg_options = if let Some(ref app_name) = config.application_name {
            pg_options.application_name(app_name)
        } else {
            pg_options
        };

        // Disable statement logging for better performance
        let pg_options = pg_options.disable_statement_logging();

        // Verify the connection policy on one throwaway connection before
        // anything destructive can happen: a legacy database is dropped and
        // recreated below, and that must never run over a connection that
        // violates `require_ssl`.
        let mut probe = pg_options.connect().await.map_err(|e| {
            crate::Error::generic(format!("Failed to connect to PostgreSQL: {}", e))
        })?;

        // If require_ssl is set, verify SSL is actually being used
        if config.require_ssl {
            let ssl_in_use: bool = sqlx::query_scalar("SELECT ssl_is_used()")
                .fetch_one(&mut probe)
                .await
                .map_err(|e| crate::Error::generic(format!("Failed to check SSL status: {}", e)))?;

            if !ssl_in_use {
                let _ = probe.close().await;
                return Err(crate::Error::generic(
                    "SSL is required but connection is not using SSL",
                ));
            }
        }

        // Set statement timeout if configured (in milliseconds)
        if config.statement_timeout > 0 {
            let timeout_ms = config.statement_timeout * 1000;
            sqlx::query(&format!("SET statement_timeout = {}", timeout_ms))
                .execute(&mut probe)
                .await
                .map_err(|e| {
                    crate::Error::generic(format!("Failed to set statement_timeout: {}", e))
                })?;
        }

        // Set idle in transaction timeout if configured
        if config.idle_in_transaction_timeout > 0 {
            let timeout_ms = config.idle_in_transaction_timeout * 1000;
            sqlx::query(&format!(
                "SET idle_in_transaction_session_timeout = {}",
                timeout_ms
            ))
            .execute(&mut probe)
            .await
            .map_err(|e| {
                crate::Error::generic(format!(
                    "Failed to set idle_in_transaction_session_timeout: {}",
                    e
                ))
            })?;
        }
        probe.close().await.map_err(|e| {
            crate::Error::generic(format!(
                "Failed to close PostgreSQL probe connection: {}",
                e
            ))
        })?;

        // Run PostgreSQL migrations.
        //
        // The default `./migrations` set is the SQLite dialect: its genesis
        // uses `INTEGER PRIMARY KEY AUTOINCREMENT`, which PostgreSQL rejects
        // (`syntax error at or near "AUTOINCREMENT"`). The PostgreSQL-flavoured
        // set lives in `./migrations/postgres` and carries the durable-HA
        // tables (instance_leases, server_nodes, shards, operations,
        // executor_accepted_epochs, executor_gateways, commands,
        // executor_command_journal, session_events, session_event_cursors)
        // plus the vault/device/pkce schema, all in portable TEXT/INTEGER
        // types so the `Any`-driver stores bind identically across both
        // backends. A legacy database is dropped and recreated first.
        recreate_and_migrate_postgres(pg_options, Duration::from_secs(config.pool.connect_timeout))
            .await?;

        // Reopen as AnyPool
        let mut connect_options = AnyConnectOptions::from_str(url)
            .map_err(|e| crate::Error::generic(format!("Invalid database URL: {}", e)))?;
        connect_options = connect_options.disable_statement_logging();

        let mut pool_options = AnyPoolOptions::new()
            .min_connections(config.pool.min_connections)
            .max_connections(config.pool.max_connections)
            .acquire_timeout(Duration::from_secs(config.pool.connect_timeout))
            // HHP-M1: timed as the main pool (see `Database::connect`).
            .acquire_time_level(sqlx_level("trace"));

        if let Some(max_lifetime) = config.pool.max_lifetime {
            pool_options = pool_options.max_lifetime(Duration::from_secs(max_lifetime));
        }

        if let Some(idle_timeout) = config.pool.idle_timeout {
            pool_options = pool_options.idle_timeout(Duration::from_secs(idle_timeout));
        }

        let pool = pool_options
            .connect_with(connect_options)
            .await
            .map_err(|e| crate::Error::generic(format!("Failed to connect to database: {}", e)))?;

        Ok(Self {
            pool,
            backend,
            reader_pool: None,
            sqlite_read_pool: None,
            sqlite_side: None,
            tenant_transaction_context: None,
            single_owner_postgres: false,
            _sqlite_pool_keeper: None,
            account_limit_changes: Default::default(),
            extensions: Default::default(),
            hwm_committer: Default::default(),
        })
    }

    /// Perform a health check on the database connection.
    ///
    /// This method checks:
    /// - Connection pool is operational
    /// - Database can be queried
    /// - Returns pool statistics
    ///
    /// Use this for /healthz/db endpoints in production deployments.
    ///
    /// # Returns
    ///
    /// Returns a `HealthCheckResult` with pool statistics and connection status.
    pub async fn health_check(&self) -> crate::Result<HealthCheckResult> {
        let start = std::time::Instant::now();

        // Execute a simple query to verify the connection is working
        let query_result = match self.backend {
            DatabaseBackend::Sqlite => sqlx::query("SELECT 1").execute(self.pool()).await,
            DatabaseBackend::Postgres => sqlx::query("SELECT 1").execute(self.pool()).await,
        };

        let latency = start.elapsed();

        match query_result {
            Ok(_) => {
                // Get pool statistics
                let pool_size = self.pool.size();
                let idle_connections = self.pool.num_idle() as u32;

                Ok(HealthCheckResult {
                    healthy: true,
                    backend: self.backend,
                    latency,
                    pool_size,
                    idle_connections,
                    error: None,
                })
            }
            Err(e) => Ok(HealthCheckResult {
                healthy: false,
                backend: self.backend,
                latency,
                pool_size: self.pool.size(),
                idle_connections: self.pool.num_idle() as u32,
                error: Some(format!("Health check query failed: {}", e)),
            }),
        }
    }

    /// Get current connection pool statistics.
    ///
    /// Useful for monitoring and debugging connection pool behavior.
    pub fn pool_stats(&self) -> PoolStats {
        PoolStats {
            size: self.pool.size(),
            idle: self.pool.num_idle() as u32,
            backend: self.backend,
        }
    }
}

/// The per-user directory under which the daemon database's
/// `agent-harbor/` directory lives, from the process environment.
fn daemon_data_dir() -> PathBuf {
    daemon_data_dir_with(|key| std::env::var_os(key))
}

/// [`daemon_data_dir`] from an injected environment.
#[cfg(target_os = "windows")]
fn daemon_data_dir_with(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> PathBuf {
    env("APPDATA")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// [`daemon_data_dir`] from an injected environment.
#[cfg(target_os = "macos")]
fn daemon_data_dir_with(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> PathBuf {
    env("HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Library")
        .join("Application Support")
}

/// [`daemon_data_dir`] from an injected environment.
#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn daemon_data_dir_with(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> PathBuf {
    env("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            env("HOME")
                .filter(|path| !path.is_empty())
                .map(PathBuf::from)
                .map(|home| home.join(".local").join("share"))
        })
        .unwrap_or_else(|| PathBuf::from(".").join(".local").join("share"))
}

/// The directory the user's own daemon keeps `daemon.sqlite` in when neither
/// `AH_DAEMON_DB_PATH` nor `AH_HOME` is set and no worktree suffix applies
/// ([`Database::default_daemon_path`]), resolved from an injected environment.
/// The test-harness guard on a daemon's state
/// (`ah_server::primary_state_guard`) treats it as the primary's.
pub fn primary_daemon_dir_with(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> PathBuf {
    daemon_data_dir_with(env).join("agent-harbor")
}

/// Result of a database health check.
///
/// This struct provides detailed information about the database connection status,
/// suitable for returning from health check endpoints.
#[derive(Debug, Clone)]
pub struct HealthCheckResult {
    /// Whether the database is healthy and responsive
    pub healthy: bool,
    /// The database backend type
    pub backend: DatabaseBackend,
    /// Time taken to execute the health check query
    pub latency: Duration,
    /// Total number of connections in the pool
    pub pool_size: u32,
    /// Number of idle (available) connections
    pub idle_connections: u32,
    /// Error message if the health check failed
    pub error: Option<String>,
}

impl HealthCheckResult {
    /// Check if the database is healthy.
    pub fn is_healthy(&self) -> bool {
        self.healthy
    }

    /// Get the latency as milliseconds for metrics reporting.
    pub fn latency_ms(&self) -> u64 {
        self.latency.as_millis() as u64
    }
}

/// Connection pool statistics.
#[derive(Debug, Clone)]
pub struct PoolStats {
    /// Total number of connections in the pool
    pub size: u32,
    /// Number of idle (available) connections
    pub idle: u32,
    /// The database backend type
    pub backend: DatabaseBackend,
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;
    use std::io::Write;
    use std::path::PathBuf;
    use std::time::Instant;

    struct TestLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join("ah-local-db-test-logs");
            std::fs::create_dir_all(&dir).expect("create test log directory");
            let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
            let file = std::fs::File::create(&path).expect("create test log file");
            Self { path, file }
        }

        fn record(&mut self, message: impl AsRef<str>) {
            writeln!(self.file, "{}", message.as_ref()).expect("write test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    #[test]
    fn test_sqlite_native_relative_special_names_remain_filenames() {
        let mut log = TestLog::new("sqlite-relative-native-special-names");
        log.record("starting no-I/O native basename versus SQLite sentinel regression");
        let result = (|| -> anyhow::Result<()> {
            for native in [
                ":memory:",
                "file:literal%20name#part",
                "file:relative?mode=memory",
            ] {
                let expected = Path::new(".").join(native);
                let url = sqlite_url_from_path(Path::new(native))?;
                let actual = sqlite_file_path_from_url(&url)?;
                log.record(format!("native={native:?}; url={url}; decoded={actual:?}"));
                anyhow::ensure!(
                    !sqlite_url_is_memory(&url)?,
                    "literal basename selected memory"
                );
                anyhow::ensure!(
                    actual == Some(expected.clone()),
                    "native basename interpreted as SQLite URI"
                );
                let options = sqlite_connect_options(&url)?;
                anyhow::ensure!(
                    options.get_filename() == expected,
                    "runtime filename differs from native lock path"
                );
                anyhow::ensure!(
                    sqlite_url_from_path(&expected)? == url,
                    "explicit qualification changed native filename semantics"
                );
            }
            let ordinary = sqlite_url_from_path(Path::new("ordinary.db"))?;
            anyhow::ensure!(
                sqlite_file_path_from_url(&ordinary)? == Some(PathBuf::from("ordinary.db")),
                "ordinary relative filename changed"
            );
            anyhow::ensure!(
                sqlite_url_is_memory("sqlite::memory:")?,
                "explicit URI memory semantics changed"
            );
            Ok(())
        })();
        log.record(format!("result={result:#?}"));
        result.expect("native special basename identity failed; inspect unique log");
    }

    /// A canonical Windows filename is not a URL: its namespace question mark
    /// and percent characters must remain path data for every pool and lock.
    /// This pure boundary check precedes any database/directory mutation.
    #[cfg(windows)]
    #[test]
    fn test_sqlite_canonical_filename_url_keeps_lock_and_runtime_identity() {
        let mut log = TestLog::new("canonical-sqlite-url-identity");
        log.record("starting raw/encoded canonical SQLite identity regression");
        let result = (|| -> anyhow::Result<()> {
            let directory = tempfile::tempdir()?;
            let base = directory.path().canonicalize()?;
            let plain = base.join("state.sqlite");
            let encoded = base.join("percent%20literal # & space").join("state.sqlite");
            for (expected, url) in [
                (plain.clone(), format!("sqlite:{}", plain.display())),
                (
                    encoded.clone(),
                    format!("sqlite:{}?cache=shared", encoded.display()),
                ),
                (
                    encoded.clone(),
                    SqliteConnectOptions::new()
                        .filename(&encoded)
                        .create_if_missing(true)
                        .to_url_lossy()
                        .to_string(),
                ),
            ] {
                let actual = sqlite_file_path_from_url(&url)?;
                log.record(format!(
                    "url={url}; expected={expected:?}; actual={actual:?}"
                ));
                anyhow::ensure!(
                    actual.as_ref() == Some(&expected),
                    "migration file identity differs from intended canonical filename"
                );
                let lock = sqlite_migration_lock_path(actual.as_ref().unwrap());
                let normalized = sqlite_connect_options(&url)?.to_url_lossy();
                let runtime = SqliteConnectOptions::from_str(normalized.as_str())?;
                anyhow::ensure!(
                    runtime.get_filename() == expected,
                    "runtime pool filename differs from lock/migration filename"
                );
                anyhow::ensure!(
                    lock == expected.with_file_name("state.sqlite.migrate.lock"),
                    "migration lock selected a different directory"
                );
            }
            Ok(())
        })();
        log.record(format!("result={result:#?}"));
        result.expect("canonical SQLite identity failed; inspect unique log");
    }

    /// Standard URI queries and percent encoding use SQLx's parser, not the
    /// native-Windows compatibility rule. This test mutates no filesystem.
    #[test]
    fn test_sqlite_uri_memory_queries_and_encoded_names_agree() {
        let mut log = TestLog::new("sqlite-uri-query-identity");
        log.record("starting SQLite memory/query/encoding regression");
        let result = (|| -> anyhow::Result<()> {
            for url in [
                "sqlite::memory:",
                "sqlite://:memory:",
                "sqlite:file::memory:?cache=shared",
                "sqlite:file:unique?mode=memory&cache=shared",
                "sqlite://unique?%6dode=memory&cache=private",
            ] {
                log.record(format!("memory URI={url}"));
                anyhow::ensure!(
                    sqlite_url_is_memory(url)? && sqlite_file_path_from_url(url)?.is_none(),
                    "memory URI acquired a file identity: {url}"
                );
            }
            for (url, expected) in [
                (
                    "sqlite:relative%20name%2520%23.db?mode=rwc&cache=private",
                    "relative name%20#.db",
                ),
                ("sqlite://relative.db?cache=shared", "relative.db"),
                ("sqlite:file:relative.db?mode=rwc", "relative.db"),
                (
                    "sqlite:file:relative%252520literal%2523.db?mode=rwc",
                    "relative%20literal#.db",
                ),
                (
                    "sqlite:file:relative.db%23ignored-fragment?mode=rwc",
                    "relative.db",
                ),
            ] {
                let actual = sqlite_file_path_from_url(url)?;
                log.record(format!("file URI={url}; filename={actual:?}"));
                anyhow::ensure!(
                    actual == Some(PathBuf::from(expected)) && !sqlite_url_is_memory(url)?,
                    "file query/encoding identity mismatch"
                );
            }
            anyhow::ensure!(
                sqlite_file_path_from_url("sqlite:relative.db?unknown=value").is_err(),
                "invalid query silently bypassed migration locking"
            );
            #[cfg(windows)]
            {
                anyhow::ensure!(
                    sqlite_file_path_from_url("sqlite:file:///C:/owned%2520path/state.db")?
                        == Some(PathBuf::from("C:/owned path/state.db")),
                    "SQLite Windows drive URI selected a relative path"
                );
                let encoded_drive = "sqlite:file:///C%253A/owned%2520path/state.db";
                let actual = sqlite_file_path_from_url(encoded_drive)?;
                log.record(format!(
                    "encoded drive URI={encoded_drive}; filename={actual:?}"
                ));
                anyhow::ensure!(
                    actual == Some(PathBuf::from("C:/owned path/state.db")),
                    "encoded Windows drive lock differs from SQLite runtime path"
                );
                for url in [
                    "sqlite:///C:/owned%20path/state.db",
                    "sqlite:///C%3A/owned%20path/state.db",
                ] {
                    let actual = sqlite_file_path_from_url(url)?;
                    log.record(format!("ordinary drive URI={url}; filename={actual:?}"));
                    anyhow::ensure!(
                        actual == Some(PathBuf::from("C:/owned path/state.db")),
                        "ordinary SQLx drive URI differs from SQLite VFS filename"
                    );
                }
                for malformed in [
                    "sqlite:file:///C:relative.db",
                    "sqlite:file:///C:",
                    "sqlite:file:///C%253Arelative.db",
                    "sqlite:file:///C%253A",
                    "sqlite:///C%3Arelative.db",
                ] {
                    log.record(format!("rejecting ambiguous drive URI={malformed}"));
                    anyhow::ensure!(
                        sqlite_file_path_from_url(malformed).is_err(),
                        "malformed drive URI became a drive-relative lock path"
                    );
                }
            }
            Ok(())
        })();
        log.record(format!("result={result:#?}"));
        result.expect("SQLite URI identity failed; inspect unique log");
    }

    /// Actual migrations, AnyPool writes and reopen must share exactly the
    /// native filename and adjacent lock, including URI-significant characters.
    #[tokio::test]
    async fn test_sqlite_native_filename_persists_at_exact_path_across_reopen() {
        let mut log = TestLog::new("sqlite-native-file-persistence");
        log.record("starting native SQLite migration/runtime/reopen regression");
        let result = async {
            let directory = tempfile::tempdir()?;
            let root = directory.path().canonicalize()?;
            let parent = root.join("percent%20literal # & space");
            let path = parent.join("state.sqlite");
            let typed = sqlite_url_from_path(&path)?;
            #[cfg(windows)]
            let first = format!("sqlite:{}?cache=shared", path.display());
            #[cfg(not(windows))]
            let first = typed.clone();
            log.record(format!("intended={path:?}; first={first}; reopen={typed}"));
            let db = Database::open(&first, &PoolConfig::default()).await?;
            let write = async {
                anyhow::ensure!(
                    path.is_file(),
                    "migration created a different database filename"
                );
                anyhow::ensure!(
                    parent.join("state.sqlite.migrate.lock").is_file(),
                    "migration lock was not adjacent to exact database"
                );
                let (_, _, actual): (i64, String, String) =
                    sqlx::query_as("PRAGMA database_list").fetch_one(db.pool()).await?;
                log.record(format!("runtime database_list filename={actual:?}"));
                anyhow::ensure!(
                    Path::new(&actual).canonicalize()? == path.canonicalize()?,
                    "runtime pool opened a different file"
                );
                sqlx::query("CREATE TABLE native_path_probe (value INTEGER NOT NULL)")
                    .execute(db.pool())
                    .await?;
                sqlx::query("INSERT INTO native_path_probe VALUES (731)")
                    .execute(db.pool())
                    .await?;
                anyhow::Ok(())
            }
            .await;
            db.close().await;
            write?;
            // Known filename callers need the same identity even without the
            // Win32 verbatim prefix; ordinary URLs must not be guessed raw.
            #[cfg(windows)]
            let ordinary_path = PathBuf::from(
                path.to_str()
                    .context("UTF-8 fixture path")?
                    .strip_prefix(r"\\?\")
                    .context("canonical Win32 fixture prefix")?,
            );
            #[cfg(not(windows))]
            let ordinary_path = path.clone();
            let ordinary =
                Database::open_sqlite_path(&ordinary_path, &PoolConfig::default()).await?;
            let ordinary_value =
                sqlx::query_scalar::<_, i64>("SELECT value FROM native_path_probe")
                    .fetch_one(ordinary.pool())
                    .await;
            ordinary.close().await;
            anyhow::ensure!(
                ordinary_value? == 731,
                "native non-verbatim filename changed database"
            );
            log.record(format!(
                "native non-verbatim reopen persisted value: {ordinary_path:?}"
            ));
            // A nested SQLite file: URI incurs SQLx decoding followed by the
            // SQLite URI layer. Both must still select the same literal '%20'.
            let encoded_filename = typed
                .strip_prefix("sqlite://")
                .context("SQLx serialized URL prefix")?
                .split('?')
                .next()
                .unwrap();
            let native_uri = SqliteConnectOptions::new()
                .filename(format!("file:{encoded_filename}"))
                .create_if_missing(true)
                .to_url_lossy()
                .to_string();
            let reopen_urls = vec![(typed.clone(), path.clone()), (native_uri, path.clone())];
            #[cfg(windows)]
            let reopen_urls = {
                let mut reopen_urls = reopen_urls;
                let uri_path = ordinary_path
                    .to_str()
                    .context("UTF-8 ordinary fixture path")?
                    .replace('\\', "/");
                let encoded = sqlite_url_from_path(Path::new(&uri_path))?;
                let encoded = encoded
                    .strip_prefix("sqlite://")
                    .context("SQLx serialized drive URI")?
                    .split('?')
                    .next()
                    .unwrap();
                reopen_urls.push((
                    SqliteConnectOptions::new()
                        .filename(format!("file:///{encoded}"))
                        .create_if_missing(true)
                        .to_url_lossy()
                        .to_string(),
                    PathBuf::from(&uri_path),
                ));
                reopen_urls.push((
                    format!("sqlite:///{encoded}?mode=rwc"),
                    PathBuf::from(&uri_path),
                ));
                reopen_urls
            };
            for (url, expected_path) in &reopen_urls {
                let actual = sqlite_file_path_from_url(url)?.context("reopen file identity")?;
                anyhow::ensure!(
                    &actual == expected_path,
                    "reopen decoded a different exact filename"
                );
                anyhow::ensure!(
                    actual.canonicalize()? == path.canonicalize()?,
                    "reopen lock selected a different filename"
                );
                let lock = sqlite_migration_lock_path(&sqlite_file_path_from_url(url)?.unwrap());
                anyhow::ensure!(
                    lock.canonicalize()?
                        == parent.join("state.sqlite.migrate.lock").canonicalize()?,
                    "reopen selected a different on-disk lock"
                );
                let reopened = Database::open(url, &PoolConfig::default()).await?;
                let value = sqlx::query_scalar::<_, i64>("SELECT value FROM native_path_probe")
                    .fetch_one(reopened.pool())
                    .await;
                reopened.close().await;
                anyhow::ensure!(
                    value? == 731,
                    "reopened URL did not preserve data from native-path pool"
                );
                log.record(format!("reopen persisted exact value: {url}"));
            }
            let roots = std::fs::read_dir(&root)?.collect::<std::io::Result<Vec<_>>>()?;
            anyhow::ensure!(
                roots.len() == 1 && roots[0].path() == parent,
                "URL text created a second filesystem namespace"
            );
            anyhow::Ok(())
        }
        .await;
        log.record(format!("result={result:#?}"));
        result.expect("native SQLite persistence failed; inspect unique log");
    }

    /// `sqlite_file_path` names the file a handle really reads and writes, and
    /// nothing for a handle no other process can open (in-memory SQLite).
    #[tokio::test]
    async fn test_sqlite_file_path_names_the_open_file_and_nothing_for_memory() {
        let directory = tempfile::tempdir().expect("tempdir");
        let root = directory.path().canonicalize().expect("canonical tempdir");
        let path = root.join("ledger.sqlite");
        let db = Database::open_sqlite_path(&path, &PoolConfig::default())
            .await
            .expect("open a file database");
        assert_eq!(db.sqlite_file_path().await.expect("file path"), Some(path));
        let memory = Database::open_in_memory().await.expect("open in memory");
        assert_eq!(memory.sqlite_file_path().await.expect("memory path"), None);
    }

    /// `open_sqlite_read_only` (Account Limits AL4's offline reader) opens the
    /// named file itself, even with URL-significant characters in its name,
    /// reads it, refuses every write, and never creates a missing file.
    #[cfg(unix)]
    #[tokio::test]
    async fn test_sqlite_read_only_open_reads_the_file_and_refuses_writes() {
        let directory = tempfile::tempdir().expect("tempdir");
        let root = directory.path().canonicalize().expect("canonical tempdir");
        let path = root.join("state\tread #1 ?.sqlite");
        let db = Database::open_sqlite_path(&path, &PoolConfig::default())
            .await
            .expect("create and migrate");
        sqlx::query("CREATE TABLE al4_probe (value TEXT)")
            .execute(db.pool())
            .await
            .expect("create a probe table");
        sqlx::query("INSERT INTO al4_probe (value) VALUES ('stored')")
            .execute(db.pool())
            .await
            .expect("insert a probe row");

        let reader = open_sqlite_read_only(&path).await.expect("open read-only");
        let (_, _, opened) = sqlx::query_as::<_, (i64, String, String)>("PRAGMA database_list")
            .fetch_one(&reader)
            .await
            .expect("database_list");
        assert_eq!(Path::new(&opened), path, "the reader opened the named file");
        let (value,) = sqlx::query_as::<_, (String,)>("SELECT value FROM al4_probe")
            .fetch_one(&reader)
            .await
            .expect("read the probe row");
        assert_eq!(value, "stored");
        assert!(
            sqlx::query("INSERT INTO al4_probe (value) VALUES ('written')")
                .execute(&reader)
                .await
                .is_err(),
            "a read-only reader refuses writes"
        );
        reader.close().await;
        db.close().await;

        let missing = root.join("absent.sqlite");
        assert!(open_sqlite_read_only(&missing).await.is_err());
        assert!(!missing.exists(), "a missing database is not created");
    }

    /// `AnyConnectOptions::from_str` runs the URL through the WHATWG URL
    /// parser, which silently drops ASCII tab/newline before SQLx sees the
    /// filename; SQLx's own SQLite parser (used for the lock and migration
    /// pool) keeps them. A raw `sqlite:` URL naming such a legal Unix filename
    /// therefore parses on both paths yet names two different files, so the
    /// runtime pool must be built from the normalized URL, never the raw one.
    #[cfg(unix)]
    #[tokio::test]
    async fn test_sqlite_runtime_pool_opens_migrated_file_when_url_parsers_disagree() {
        let mut log = TestLog::new("sqlite-runtime-url-parser-identity");
        let result = async {
            let directory = tempfile::tempdir()?;
            let root = directory.path().canonicalize()?;
            let path = root.join("state\tprobe.sqlite");
            let url = format!("sqlite:{}?mode=rwc", path.display());
            log.record(format!("intended={path:?}; url={url:?}"));
            let db = Database::open(&url, &PoolConfig::default()).await?;
            let listed = sqlx::query_as::<_, (i64, String, String)>("PRAGMA database_list")
                .fetch_one(db.pool())
                .await;
            db.close().await;
            let (_, _, actual) = listed?;
            log.record(format!("runtime database_list filename={actual:?}"));
            anyhow::ensure!(
                Path::new(&actual) == path,
                "runtime pool opened a different file than the migrated one"
            );
            anyhow::ensure!(
                root.join("state\tprobe.sqlite.migrate.lock").is_file(),
                "migration lock was not adjacent to the runtime database"
            );
            anyhow::ensure!(
                !root.join("stateprobe.sqlite").exists(),
                "a URL parser created a tab-stripped sibling database"
            );
            anyhow::Ok(())
        }
        .await;
        log.record(format!("result={result:#?}"));
        result.expect("runtime/lock SQLite identity failed; inspect unique log");
    }

    #[derive(Debug, PartialEq, Eq)]
    struct RuntimeSqlitePragmas {
        journal_mode: String,
        synchronous: i64,
        fullfsync: i64,
        busy_timeout: i64,
        wal_autocheckpoint: i64,
    }

    async fn read_runtime_sqlite_pragmas(
        connection: &mut sqlx::AnyConnection,
    ) -> RuntimeSqlitePragmas {
        RuntimeSqlitePragmas {
            journal_mode: sqlx::query_scalar("PRAGMA journal_mode")
                .fetch_one(&mut *connection)
                .await
                .expect("read runtime journal mode"),
            synchronous: sqlx::query_scalar("PRAGMA synchronous")
                .fetch_one(&mut *connection)
                .await
                .expect("read runtime synchronous setting"),
            fullfsync: sqlx::query_scalar("PRAGMA fullfsync")
                .fetch_one(&mut *connection)
                .await
                .expect("read runtime fullfsync setting"),
            busy_timeout: sqlx::query_scalar("PRAGMA busy_timeout")
                .fetch_one(&mut *connection)
                .await
                .expect("read runtime busy timeout"),
            wal_autocheckpoint: sqlx::query_scalar("PRAGMA wal_autocheckpoint")
                .fetch_one(&mut *connection)
                .await
                .expect("read runtime WAL autocheckpoint"),
        }
    }

    /// The runtime pool's `wal_autocheckpoint` (`SQLITE_RUNTIME_CONNECTION_PRAGMAS`).
    const RUNTIME_WAL_AUTOCHECKPOINT_PAGES: i64 = 4000;
    /// The migration connections' `wal_autocheckpoint`
    /// (`sqlite_migration_connect_options`).
    const MIGRATION_WAL_AUTOCHECKPOINT_PAGES: i64 = 100;

    fn assert_runtime_sqlite_pragmas(actual: &RuntimeSqlitePragmas, expected_journal_mode: &str) {
        assert_durable_sqlite_pragmas(
            actual,
            expected_journal_mode,
            RUNTIME_WAL_AUTOCHECKPOINT_PAGES,
        );
    }

    /// The durability policy every SQLite connection carries, with the
    /// `wal_autocheckpoint` of its kind of connection: the runtime pool's is
    /// raised for HHP-M5, while migrations keep a small WAL.
    fn assert_durable_sqlite_pragmas(
        actual: &RuntimeSqlitePragmas,
        expected_journal_mode: &str,
        expected_wal_autocheckpoint: i64,
    ) {
        assert_eq!(
            actual.journal_mode.to_ascii_lowercase(),
            expected_journal_mode,
            "runtime connection must inherit the expected journal mode"
        );
        assert_eq!(actual.synchronous, 2, "synchronous must be FULL");
        assert_eq!(
            actual.fullfsync, 1,
            "fullfsync must be requested (policy, not a hardware guarantee off macOS)"
        );
        assert_eq!(
            actual.busy_timeout, 60_000,
            "busy timeout must be 60 seconds"
        );
        assert_eq!(
            actual.wal_autocheckpoint, expected_wal_autocheckpoint,
            "WAL autocheckpoint must be {expected_wal_autocheckpoint} pages"
        );
    }

    #[test]
    fn test_database_url_parsing() {
        // Test SQLite URL detection
        assert_eq!(
            DatabaseBackend::from_url("sqlite::memory:"),
            Some(DatabaseBackend::Sqlite)
        );
        assert_eq!(
            DatabaseBackend::from_url("sqlite:./db.sqlite"),
            Some(DatabaseBackend::Sqlite)
        );
        assert_eq!(
            DatabaseBackend::from_url("sqlite:/absolute/path/db.sqlite"),
            Some(DatabaseBackend::Sqlite)
        );

        // Test PostgreSQL URL detection
        assert_eq!(
            DatabaseBackend::from_url("postgres://localhost/db"),
            Some(DatabaseBackend::Postgres)
        );
        assert_eq!(
            DatabaseBackend::from_url("postgresql://user:pass@host:5432/db"),
            Some(DatabaseBackend::Postgres)
        );

        // Test invalid URLs
        assert_eq!(DatabaseBackend::from_url("invalid://"), None);
        assert_eq!(DatabaseBackend::from_url("mysql://localhost/db"), None);
        assert_eq!(DatabaseBackend::from_url(""), None);
    }

    #[test]
    fn test_pool_config_validation() {
        // Valid configuration
        let config = PoolConfig::default();
        assert!(config.validate().is_ok());

        // Invalid: max_connections is 0
        let config = PoolConfig {
            max_connections: 0,
            ..Default::default()
        };
        assert!(config.validate().is_err());

        // Invalid: min_connections > max_connections
        let config = PoolConfig {
            min_connections: 10,
            max_connections: 5,
            ..Default::default()
        };
        assert!(config.validate().is_err());

        // Invalid: connect_timeout is 0
        let config = PoolConfig {
            connect_timeout: 0,
            ..Default::default()
        };
        assert!(config.validate().is_err());

        // Valid: min_connections == max_connections
        let config = PoolConfig {
            min_connections: 5,
            max_connections: 5,
            ..Default::default()
        };
        assert!(config.validate().is_ok());
    }

    #[test]
    fn sqlite_migration_acquire_timeout_honors_larger_pool_budget() {
        let default_timeout = sqlite_migration_acquire_timeout(&PoolConfig::default());
        assert_eq!(
            default_timeout,
            Duration::from_secs(SQLITE_MIGRATION_ACQUIRE_TIMEOUT_FLOOR_SECS),
            "default SQLite migration startup keeps the full-suite 240s floor"
        );

        let configured_timeout = sqlite_migration_acquire_timeout(&PoolConfig {
            connect_timeout: 240,
            ..PoolConfig::default()
        });
        assert_eq!(
            configured_timeout,
            Duration::from_secs(240),
            "larger caller startup budgets must apply to the migration pool, \
             not only the final AnyPool"
        );
    }

    #[test]
    fn test_backend_detection_from_url() {
        // This is the same as test_database_url_parsing but with a different name
        // to match the test name in the status file
        assert_eq!(
            DatabaseBackend::from_url("sqlite::memory:"),
            Some(DatabaseBackend::Sqlite)
        );
        assert_eq!(
            DatabaseBackend::from_url("postgres://localhost/db"),
            Some(DatabaseBackend::Postgres)
        );
    }

    #[tokio::test]
    async fn test_open_in_memory() {
        let db = Database::open_in_memory().await.unwrap();
        assert_eq!(db.backend(), DatabaseBackend::Sqlite);

        // Verify migrations ran by checking if tables exist
        let result: Result<(i64,), sqlx::Error> = sqlx::query_as(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='tasks'",
        )
        .fetch_one(db.pool())
        .await;

        match result {
            Ok((count,)) => {
                assert_eq!(count, 1, "tasks table should exist after migrations");
            }
            Err(e) => {
                panic!("Failed to query sqlite_master: {}", e);
            }
        }

        db.close().await;
    }

    #[tokio::test]
    async fn concurrent_file_backed_sqlite_opens_serialize_migrations() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db_path = dir.path().join("concurrent.sqlite");
        let db_url = format!("sqlite:{}", db_path.display());
        let first_config = PoolConfig::default();
        let second_config = PoolConfig::default();

        let (first, second) = tokio::join!(
            Database::open(&db_url, &first_config),
            Database::open(&db_url, &second_config)
        );
        let first = first.expect("first concurrent open should migrate");
        let second = second.expect("second concurrent open should wait for migrations");

        for db in [&first, &second] {
            let task_table_count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='tasks'",
            )
            .fetch_one(db.pool())
            .await
            .expect("query migrated schema");
            assert_eq!(task_table_count, 1, "tasks table should exist");
        }

        first.close().await;
        second.close().await;
    }

    /// Runtime connections must configure only per-connection settings, with
    /// the busy handler installed before settings that may inspect DB state.
    ///
    /// @tag database
    /// @tag regression
    #[test]
    fn runtime_sqlite_pragmas_exclude_journal_mode_transitions() {
        let mut log = TestLog::new("runtime-sqlite-pragmas");
        log.record(format!(
            "configured pragmas: {SQLITE_RUNTIME_CONNECTION_PRAGMAS:?}"
        ));

        assert_eq!(
            SQLITE_RUNTIME_CONNECTION_PRAGMAS,
            [
                ("busy_timeout", "PRAGMA busy_timeout = 60000"),
                ("synchronous", "PRAGMA synchronous = FULL"),
                ("fullfsync", "PRAGMA fullfsync = ON"),
                ("wal_autocheckpoint", "PRAGMA wal_autocheckpoint = 4000"),
            ],
            "runtime SQLite configuration must stay ordered and must not reassert persistent WAL mode"
        );
    }

    /// Persistent WAL databases take the inspection-only migration path. This
    /// decision is the lowest-level regression guard for avoiding a redundant
    /// lock-taking `journal_mode` assignment on every open.
    ///
    /// @tag database
    /// @tag regression
    #[test]
    fn existing_wal_mode_does_not_require_a_transition() {
        let mut log = TestLog::new("existing-wal-transition-decision");

        for existing_wal in ["wal", "WAL", "Wal"] {
            let requires_transition = sqlite_journal_mode_requires_wal_transition(existing_wal);
            log.record(format!(
                "current_mode={existing_wal:?} requires_transition={requires_transition}"
            ));
            assert!(
                !requires_transition,
                "existing WAL mode {existing_wal:?} must use the inspection-only path"
            );
        }

        for legacy_mode in ["delete", "truncate", "persist", "memory", "off"] {
            let requires_transition = sqlite_journal_mode_requires_wal_transition(legacy_mode);
            log.record(format!(
                "current_mode={legacy_mode:?} requires_transition={requires_transition}"
            ));
            assert!(
                requires_transition,
                "legacy file journal mode {legacy_mode:?} must be transitioned to WAL"
            );
        }
    }

    /// A newly created file DB is transitioned to WAL once, and every runtime
    /// pool connection receives the required per-connection settings.
    ///
    /// @tag database
    /// @tag regression
    #[tokio::test]
    async fn fresh_file_database_initializes_wal_and_runtime_pragmas() {
        let mut log = TestLog::new("fresh-file-wal-runtime-pragmas");
        let dir = tempfile::tempdir().expect("temp dir");
        let db_path = dir.path().join("fresh.sqlite");
        let db_url = format!("sqlite:{}", db_path.display());
        let config = PoolConfig {
            min_connections: 2,
            max_connections: 2,
            ..PoolConfig::default()
        };

        let db = Database::open(&db_url, &config).await.expect("open fresh database");
        let mut first = db.pool().acquire().await.expect("acquire first runtime connection");
        let mut second = db.pool().acquire().await.expect("acquire second runtime connection");
        let first_pragmas = read_runtime_sqlite_pragmas(&mut first).await;
        let second_pragmas = read_runtime_sqlite_pragmas(&mut second).await;
        log.record(format!("first runtime connection: {first_pragmas:?}"));
        log.record(format!("second runtime connection: {second_pragmas:?}"));

        assert_runtime_sqlite_pragmas(&first_pragmas, "wal");
        assert_runtime_sqlite_pragmas(&second_pragmas, "wal");

        drop(second);
        drop(first);
        db.close().await;
    }

    /// Close an actual physical connection while holding its peer, then verify
    /// the replacement and a reopened pool. This checks connection policy and
    /// persisted commits, not the storage device's behavior during a power cut.
    ///
    /// @tag database
    /// @tag regression
    #[tokio::test]
    async fn test_sqlite_replacement_and_reopen_preserve_durable_policy() {
        let mut log = TestLog::new("sqlite-durable-replacement-reopen");
        let result: anyhow::Result<()> =
            async {
                let dir = tempfile::tempdir()?;
                let path = dir.path().join("durable.sqlite");
                let config = PoolConfig {
                    min_connections: 2,
                    max_connections: 2,
                    ..PoolConfig::default()
                };
                let db = Database::open_sqlite_path(&path, &config).await?;
                let mut old = db.pool().acquire().await?;
                let mut held_peer = db.pool().acquire().await?;
                sqlx::query("CREATE TEMP TABLE physical_connection_marker (value INTEGER)")
                    .execute(&mut *old)
                    .await?;
                let peer_marker: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sqlite_temp_master WHERE name='physical_connection_marker'",
            ).fetch_one(&mut *held_peer).await?;
                anyhow::ensure!(
                    peer_marker == 0,
                    "simultaneously held peer must be a distinct physical connection"
                );
                sqlx::query("CREATE TABLE durable_policy_marker (value INTEGER NOT NULL)")
                    .execute(&mut *old)
                    .await?;
                let mut transaction = old.begin().await?;
                sqlx::query("INSERT INTO durable_policy_marker VALUES (731)")
                    .execute(&mut *transaction)
                    .await?;
                transaction.commit().await?;
                // A returned/reused old connection would retain both this TEMP
                // marker and the explicitly weakened, fixture-only settings.
                sqlx::query("PRAGMA synchronous = OFF").execute(&mut *old).await?;
                sqlx::query("PRAGMA fullfsync = OFF").execute(&mut *old).await?;
                old.close().await?;
                log.record("old physical connection explicitly closed; peer remains acquired");
                let mut replacement = db.pool().acquire().await?;
                let marker: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sqlite_temp_master WHERE name='physical_connection_marker'",
            ).fetch_one(&mut *replacement).await?;
                anyhow::ensure!(
                    marker == 0,
                    "replacement must not reuse the closed physical connection"
                );
                let pragmas = read_runtime_sqlite_pragmas(&mut replacement).await;
                log.record(format!("replacement={pragmas:?}"));
                assert_runtime_sqlite_pragmas(&pragmas, "wal");
                drop(replacement);
                drop(held_peer);
                db.close().await;
                let reopened = Database::open_sqlite_path(&path, &config).await?;
                let mut first = reopened.pool().acquire().await?;
                let mut second = reopened.pool().acquire().await?;
                for connection in [&mut first, &mut second] {
                    let pragmas = read_runtime_sqlite_pragmas(connection).await;
                    log.record(format!("reopened={pragmas:?}"));
                    assert_runtime_sqlite_pragmas(&pragmas, "wal");
                    let value: i64 = sqlx::query_scalar("SELECT value FROM durable_policy_marker")
                        .fetch_one(&mut **connection)
                        .await?;
                    anyhow::ensure!(
                        value == 731,
                        "committed marker must survive pool closure/reopen"
                    );
                }
                drop(first);
                drop(second);
                reopened.close().await;
                Ok(())
            }
            .await;
        log.record(format!("result={result:#?}"));
        result.expect("SQLite replacement/reopen failed; inspect unique log");
    }

    /// Exercise the exact options builder used by the production migration
    /// pool, before and after real migrations, on file and memory databases.
    ///
    /// @tag database
    /// @tag regression
    #[tokio::test]
    async fn test_sqlite_migration_connections_apply_durable_policy() {
        let mut log = TestLog::new("sqlite-durable-migration-connections");
        let result: anyhow::Result<()> = async {
            let dir = tempfile::tempdir()?;
            let file_url = sqlite_url_from_path(&dir.path().join("migration.sqlite"))?;
            for (url, mode) in [(file_url, "wal"), (unique_sqlite_memory_url(), "memory")] {
                let _lock = acquire_sqlite_migration_lock(&url, None).await?;
                let pool = SqlitePoolOptions::new()
                    .max_connections(1)
                    .connect_with(sqlite_migration_connect_options(&url)?)
                    .await?;
                if mode == "wal" {
                    ensure_sqlite_file_uses_wal(&pool).await?;
                }
                for phase in ["before", "after"] {
                    if phase == "after" {
                        let mut connection = pool.acquire().await?;
                        run_sqlite_migrations(&mut connection, &SQLITE_MIGRATOR).await?;
                    }
                    let mut connection = pool.acquire().await?;
                    let pragmas = RuntimeSqlitePragmas {
                        journal_mode: sqlx::query_scalar("PRAGMA journal_mode")
                            .fetch_one(&mut *connection)
                            .await?,
                        synchronous: sqlx::query_scalar("PRAGMA synchronous")
                            .fetch_one(&mut *connection)
                            .await?,
                        fullfsync: sqlx::query_scalar("PRAGMA fullfsync")
                            .fetch_one(&mut *connection)
                            .await?,
                        busy_timeout: sqlx::query_scalar("PRAGMA busy_timeout")
                            .fetch_one(&mut *connection)
                            .await?,
                        wal_autocheckpoint: sqlx::query_scalar("PRAGMA wal_autocheckpoint")
                            .fetch_one(&mut *connection)
                            .await?,
                    };
                    log.record(format!("{mode} {phase} real migrations: {pragmas:?}"));
                    assert_durable_sqlite_pragmas(
                        &pragmas,
                        mode,
                        MIGRATION_WAL_AUTOCHECKPOINT_PAGES,
                    );
                    if phase == "after" {
                        let count: i64 = sqlx::query_scalar(&format!(
                            "SELECT COUNT(*) FROM {} WHERE success = TRUE",
                            crate::migrations::SCHEMA_MIGRATIONS_TABLE
                        ))
                        .fetch_one(&mut *connection)
                        .await?;
                        anyhow::ensure!(count > 0, "real migrations must have committed");
                    }
                }
                pool.close().await;
            }
            Ok(())
        }
        .await;
        log.record(format!("result={result:#?}"));
        result.expect("SQLite migration policy failed; inspect unique log");
    }

    /// Hold `<db>.migrate.lock` the way another process migrating `db` does:
    /// a separate open file description, so it conflicts with this process's
    /// own opens too.
    fn hold_migration_lock(db: &Path) -> std::fs::File {
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(sqlite_migration_lock_path(db))
            .expect("open the migration lock");
        lock.lock_exclusive().expect("hold the migration lock");
        lock
    }

    /// Migrations held back for an in-place hand-over
    /// ([`deferred_migrations`]): while deferring, an open of an existing
    /// file that owes a migration (here the test-only extra one) leaves its
    /// schema as it was; [`deferred_migrations::apply`] runs it. A new file is
    /// migrated at once, deferring or not. This test changes the process-wide
    /// state, which nextest gives each test a process of its own for.
    ///
    /// @tag database
    #[tokio::test]
    async fn deferred_migrations_leave_an_existing_schema_until_applied() {
        let mut log = TestLog::new("sqlite-deferred-migrations");
        let dir = tempfile::tempdir().expect("temp dir");
        let db = dir.path().join("daemon.sqlite");
        Database::open_sqlite_path(&db, &PoolConfig::default())
            .await
            .expect("create and migrate the database")
            .close()
            .await;
        let has_extra = |path: std::path::PathBuf| async move {
            let options = sqlite_connect_options(&sqlite_url_from_path(&path).unwrap())
                .unwrap()
                .read_only(true);
            let mut connection = sqlx::ConnectOptions::connect(&options).await.unwrap();
            let applied = deferred_migrations::test_extra_migration_applied(&mut connection)
                .await
                .unwrap();
            let _ = sqlx::Connection::close(connection).await;
            applied
        };
        deferred_migrations::enable_test_extra_migration();
        deferred_migrations::defer();
        let fresh = dir.path().join("fresh.sqlite");
        for path in [&db, &fresh] {
            Database::open_sqlite_path(path, &PoolConfig::default())
                .await
                .expect("open while deferring")
                .close()
                .await;
        }
        let before = (has_extra(db.clone()).await, has_extra(fresh.clone()).await);
        deferred_migrations::apply().await.expect("apply the deferred migrations");
        let after = has_extra(db.clone()).await;
        log.record(format!(
            "existing/fresh before apply: {before:?}; existing after: {after}"
        ));
        assert_eq!(
            before,
            (false, true),
            "an existing file keeps its schema while deferring; a new file is migrated"
        );
        assert!(after, "apply runs the held-back migration");
        assert!(!deferred_migrations::deferring());
    }

    /// An open of a file this build already migrated takes no migration lock,
    /// so another process holding it (stuck behind a busy database, on the
    /// fleet) delays nobody. Before, every open queued behind it without a
    /// bound and without a word
    /// (issue `2026-11-03-an-ah-agent-launch-hangs-blank-after-its-daemon-is-replaced`).
    ///
    /// @tag database
    /// @tag regression
    #[tokio::test]
    async fn an_open_of_a_current_database_does_not_wait_for_the_migration_lock() {
        let mut log = TestLog::new("sqlite-current-open-skips-migration-lock");
        let dir = tempfile::tempdir().expect("temp dir");
        let db = dir.path().join("daemon.sqlite");
        Database::open_sqlite_path(&db, &PoolConfig::default())
            .await
            .expect("create and migrate the database")
            .close()
            .await;
        let _lock = hold_migration_lock(&db);
        let started = std::time::Instant::now();
        let opened = tokio::time::timeout(
            Duration::from_secs(20),
            Database::open_sqlite_path(&db, &PoolConfig::default()),
        )
        .await;
        log.record(format!("open took {:?}: {opened:?}", started.elapsed()));
        // The lock is never released during the test, so an open that waited
        // for it would run into the timeout: completing at all is the proof.
        let db = opened
            .expect("the open of a current database waited for the migration lock")
            .expect("open the current database");
        db.close().await;
    }

    /// An open with work to do (here: a new file) still waits for the lock,
    /// and under `MigrationLockWait::AtMost` gives up with an error that names
    /// the holder instead of waiting in silence.
    ///
    /// @tag database
    /// @tag regression
    #[tokio::test]
    async fn a_bounded_open_with_work_to_do_names_the_lock_holder() {
        let mut log = TestLog::new("sqlite-bounded-open-names-holder");
        let dir = tempfile::tempdir().expect("temp dir");
        let db = dir.path().join("daemon.sqlite");
        let _lock = hold_migration_lock(&db);
        let started = std::time::Instant::now();
        let opened = Database::open_sqlite_path_with_migration_lock_wait(
            &db,
            &PoolConfig::default(),
            MigrationLockWait::AtMost(Duration::from_secs(1)),
        )
        .await;
        let waited = started.elapsed();
        log.record(format!("open took {waited:?}: {:?}", opened.as_ref().err()));
        let Err(error) = opened else {
            panic!("the open must give up while another process holds the lock");
        };
        let error = format!("{error:#}");
        assert!(
            waited >= Duration::from_secs(1) && waited < Duration::from_secs(5),
            "gave up after {waited:?}"
        );
        assert!(error.contains("migration lock"), "{error}");
        #[cfg(target_os = "linux")]
        assert!(
            error.contains(&format!("pid {}", std::process::id())),
            "the error does not name the holder: {error}"
        );
    }

    /// A holder's command line is cut to 200 bytes before it is decoded, so a
    /// cut inside a multi-byte character cannot panic the open reporting it:
    /// `ah claude "<a prompt with an em dash around byte 200>"` holding the
    /// lock must not crash the launch waiting for it.
    #[test]
    fn a_holder_command_line_cut_inside_a_multibyte_character_is_described() {
        // "ah\0claude\0" then em dashes (3 bytes each): byte 200 falls inside one.
        let mut cmdline = b"ah\0claude\0".to_vec();
        cmdline.extend("\u{2014}".repeat(80).into_bytes());
        let summary = command_line_summary(cmdline);
        assert!(summary.starts_with("ah claude \u{2014}"), "{summary}");
        assert!(summary.len() <= 200 + 3, "{} bytes", summary.len());
    }

    /// The holder named is this process when it holds the lock.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_lock_holder_is_named_from_proc_locks() {
        let dir = tempfile::tempdir().expect("temp dir");
        let lock = hold_migration_lock(&dir.path().join("daemon.sqlite"));
        let holder = migration_lock_holder(&lock).expect("name this process as the holder");
        assert!(
            holder.starts_with(&format!("pid {} (", std::process::id())),
            "{holder}"
        );
    }

    /// A pre-existing rollback-journal DB is upgraded to persistent WAL mode
    /// before migrations run, without losing its existing contents.
    ///
    /// @tag database
    /// @tag regression
    #[tokio::test]
    async fn legacy_delete_journal_database_transitions_to_wal() {
        let mut log = TestLog::new("legacy-delete-to-wal");
        let dir = tempfile::tempdir().expect("temp dir");
        let db_path = dir.path().join("legacy.sqlite");
        let db_url = format!("sqlite:{}", db_path.display());
        let legacy_options = SqliteConnectOptions::from_str(&db_url)
            .expect("parse legacy database URL")
            .create_if_missing(true);
        let legacy_pool = SqlitePoolOptions::new()
            .min_connections(1)
            .max_connections(1)
            .connect_with(legacy_options)
            .await
            .expect("create legacy database");
        let legacy_mode: String = sqlx::query_scalar("PRAGMA journal_mode = DELETE")
            .fetch_one(&legacy_pool)
            .await
            .expect("force legacy rollback journal mode");
        assert_eq!(legacy_mode.to_ascii_lowercase(), "delete");
        sqlx::query("CREATE TABLE legacy_marker (value TEXT NOT NULL)")
            .execute(&legacy_pool)
            .await
            .expect("create legacy marker table");
        sqlx::query("INSERT INTO legacy_marker (value) VALUES ('preserved')")
            .execute(&legacy_pool)
            .await
            .expect("insert legacy marker");
        legacy_pool.close().await;
        log.record("legacy database created in DELETE mode");

        let db = Database::open(&db_url, &PoolConfig::default())
            .await
            .expect("open and migrate legacy database");
        let mut connection = db.pool().acquire().await.expect("acquire runtime connection");
        let pragmas = read_runtime_sqlite_pragmas(&mut connection).await;
        let marker: String = sqlx::query_scalar("SELECT value FROM legacy_marker")
            .fetch_one(&mut *connection)
            .await
            .expect("read preserved legacy marker");
        log.record(format!("migrated runtime connection: {pragmas:?}"));

        assert_runtime_sqlite_pragmas(&pragmas, "wal");
        assert_eq!(
            marker, "preserved",
            "legacy contents must survive WAL initialization"
        );

        drop(connection);
        db.close().await;
    }

    /// Existing WAL databases must reopen within a bounded interval while a
    /// long-lived runtime pool connection has an active read snapshot. The
    /// transition-decision unit test above guards the exact no-assignment rule;
    /// this test verifies that rule remains correctly wired through
    /// `Database::open`, migrations, migration-pool teardown, and AnyPool setup.
    ///
    /// @tag database
    /// @tag regression
    #[tokio::test]
    async fn existing_wal_database_open_is_bounded_with_active_reader() {
        const OPEN_BOUND: Duration = Duration::from_secs(5);

        let mut log = TestLog::new("existing-wal-open-active-reader");
        let dir = tempfile::tempdir().expect("temp dir");
        let db_path = dir.path().join("active-reader.sqlite");
        let db_url = format!("sqlite:{}", db_path.display());
        let config = PoolConfig {
            min_connections: 1,
            max_connections: 1,
            ..PoolConfig::default()
        };

        let first = Database::open(&db_url, &config).await.expect("open first database");
        sqlx::query("CREATE TABLE contention_probe (id INTEGER PRIMARY KEY)")
            .execute(first.pool())
            .await
            .expect("create contention probe table");
        sqlx::query("INSERT INTO contention_probe (id) VALUES (1)")
            .execute(first.pool())
            .await
            .expect("seed contention probe table");

        let mut reader = first.pool().acquire().await.expect("acquire active reader");
        sqlx::query("BEGIN DEFERRED")
            .execute(&mut *reader)
            .await
            .expect("begin active read transaction");
        let observed: i64 = sqlx::query_scalar("SELECT id FROM contention_probe WHERE id = 1")
            .fetch_one(&mut *reader)
            .await
            .expect("establish read snapshot");
        assert_eq!(observed, 1, "reader must hold the seeded snapshot");
        log.record("active read snapshot established");

        let started = Instant::now();
        let second = tokio::time::timeout(OPEN_BOUND, Database::open(&db_url, &config))
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "opening an existing WAL database exceeded {OPEN_BOUND:?} with an active reader"
                )
            })
            .expect("existing WAL database should reopen while the reader remains active");
        let elapsed = started.elapsed();
        log.record(format!("second open completed in {elapsed:?}"));
        assert!(
            elapsed < OPEN_BOUND,
            "second open took {elapsed:?}, expected less than {OPEN_BOUND:?}"
        );

        sqlx::query("ROLLBACK")
            .execute(&mut *reader)
            .await
            .expect("release active read transaction");
        drop(reader);
        second.close().await;
        first.close().await;
    }

    /// Named in-memory databases retain SQLite's MEMORY journal while still
    /// receiving all safe per-connection runtime settings.
    ///
    /// @tag database
    /// @tag regression
    #[tokio::test]
    async fn in_memory_database_preserves_memory_journal_runtime_pragmas() {
        let mut log = TestLog::new("memory-journal-runtime-pragmas");
        let db = Database::open_in_memory().await.expect("open in-memory database");
        let mut connection = db.pool().acquire().await.expect("acquire runtime connection");
        let pragmas = read_runtime_sqlite_pragmas(&mut connection).await;
        log.record(format!("in-memory runtime connection: {pragmas:?}"));

        assert_runtime_sqlite_pragmas(&pragmas, "memory");

        drop(connection);
        db.close().await;
    }

    #[tokio::test]
    async fn open_in_memory_uses_isolated_named_shared_cache() {
        let first = Database::open_in_memory().await.expect("open first memory db");
        let second = Database::open_in_memory().await.expect("open second memory db");

        sqlx::query("CREATE TABLE memory_isolation_marker (id INTEGER PRIMARY KEY)")
            .execute(first.pool())
            .await
            .expect("create marker table in first db");
        sqlx::query("INSERT INTO memory_isolation_marker (id) VALUES (1)")
            .execute(first.pool())
            .await
            .expect("insert marker in first db");

        let missing_in_second =
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM memory_isolation_marker")
                .fetch_one(second.pool())
                .await
                .expect_err("second memory db must not share the first db's schema");

        assert!(
            missing_in_second.to_string().contains("no such table")
                || missing_in_second.to_string().contains("no such table: memory_isolation_marker"),
            "unexpected query error: {missing_in_second}"
        );

        first.close().await;
        second.close().await;
    }

    #[test]
    fn sqlite_file_path_resolves_every_url_form_to_the_same_file() {
        let path = std::path::Path::new("/tmp/ah space/daemon.sqlite");
        let from_path = sqlite_url_from_path(path).expect("url from path");
        assert!(from_path.starts_with("sqlite://"), "{from_path}");
        let resolve = |url: &str| sqlite_file_path_from_url(url).expect("parse SQLite URL");
        assert_eq!(
            resolve(&from_path).as_deref(),
            Some(path),
            "percent-encoded sqlite:// URL must resolve to the original path"
        );
        assert_eq!(
            resolve("sqlite:/tmp/ah space/daemon.sqlite").as_deref(),
            Some(path)
        );
        // SQLx keeps a literal `file:` prefix inside the filename it passes to
        // `sqlite3_open_v2`, but the bundled SQLite is built with
        // `SQLITE_USE_URI`, so SQLite opens the URI-decoded file. The lock
        // path must name that same file, not a `file:`-prefixed sibling.
        assert_eq!(
            resolve("sqlite:file:/tmp/ah space/daemon.sqlite").as_deref(),
            Some(path),
            "a native file: URI must resolve to the file SQLite actually opens"
        );
        assert_eq!(resolve("sqlite::memory:"), None);
        assert_eq!(resolve("sqlite://:memory:"), None);
        assert_eq!(
            resolve("sqlite:file:ah-memory-1?mode=memory&cache=shared"),
            None
        );
        assert!(sqlite_url_is_memory("sqlite://:memory:").expect("parse memory URL"));
        assert!(!sqlite_url_is_memory(&from_path).expect("parse file URL"));
    }

    #[test]
    fn test_ssl_mode_parse() {
        // Test valid SSL mode parsing
        assert_eq!(SslMode::parse("disable"), Some(SslMode::Disable));
        assert_eq!(SslMode::parse("disabled"), Some(SslMode::Disable));
        assert_eq!(SslMode::parse("prefer"), Some(SslMode::Prefer));
        assert_eq!(SslMode::parse("require"), Some(SslMode::Require));
        assert_eq!(SslMode::parse("required"), Some(SslMode::Require));
        assert_eq!(SslMode::parse("verify-ca"), Some(SslMode::VerifyCa));
        assert_eq!(SslMode::parse("verifyca"), Some(SslMode::VerifyCa));
        assert_eq!(SslMode::parse("verify_ca"), Some(SslMode::VerifyCa));
        assert_eq!(SslMode::parse("verify-full"), Some(SslMode::VerifyFull));
        assert_eq!(SslMode::parse("verifyfull"), Some(SslMode::VerifyFull));

        // Test case insensitivity
        assert_eq!(SslMode::parse("REQUIRE"), Some(SslMode::Require));
        assert_eq!(SslMode::parse("Verify-Full"), Some(SslMode::VerifyFull));

        // Test invalid values
        assert_eq!(SslMode::parse("invalid"), None);
        assert_eq!(SslMode::parse(""), None);
    }

    #[test]
    fn test_postgres_config_defaults() {
        let config = PostgresConfig::default();
        assert_eq!(config.ssl_mode, SslMode::Prefer);
        assert!(!config.require_ssl);
        assert_eq!(config.statement_timeout, 30);
        assert_eq!(config.idle_in_transaction_timeout, 60);
        assert!(config.application_name.is_some());
    }

    #[test]
    fn test_postgres_config_production() {
        let config = PostgresConfig::production();
        assert_eq!(config.ssl_mode, SslMode::Require);
        assert!(config.require_ssl);
        assert_eq!(config.pool.min_connections, 5);
        assert_eq!(config.pool.max_connections, 50);
    }

    #[test]
    fn test_postgres_config_development() {
        let config = PostgresConfig::development();
        assert_eq!(config.ssl_mode, SslMode::Prefer);
        assert!(!config.require_ssl);
        assert_eq!(config.pool.min_connections, 1);
        assert_eq!(config.pool.max_connections, 10);
    }

    #[test]
    fn test_postgres_config_builder() {
        let config = PostgresConfig::default()
            .with_ssl_mode(SslMode::VerifyFull)
            .with_ssl_root_cert("/path/to/cert.pem")
            .with_statement_timeout(60)
            .with_require_ssl(true)
            .with_application_name("my-app");

        assert_eq!(config.ssl_mode, SslMode::VerifyFull);
        assert_eq!(config.ssl_root_cert, Some("/path/to/cert.pem".to_string()));
        assert_eq!(config.statement_timeout, 60);
        assert!(config.require_ssl);
        assert_eq!(config.application_name, Some("my-app".to_string()));
    }

    #[test]
    fn test_postgres_config_validation() {
        // Valid configuration
        let config = PostgresConfig::default();
        assert!(config.validate().is_ok());

        // Invalid: require_ssl with ssl_mode = Disable
        let config = PostgresConfig {
            require_ssl: true,
            ssl_mode: SslMode::Disable,
            ..Default::default()
        };
        assert!(config.validate().is_err());

        // Valid: require_ssl with ssl_mode = Require
        let config = PostgresConfig {
            require_ssl: true,
            ssl_mode: SslMode::Require,
            ..Default::default()
        };
        assert!(config.validate().is_ok());
    }

    #[tokio::test]
    async fn test_health_check_sqlite() {
        let db = Database::open_in_memory().await.unwrap();

        let health = db.health_check().await.unwrap();
        assert!(health.is_healthy());
        assert_eq!(health.backend, DatabaseBackend::Sqlite);
        assert!(health.error.is_none());
        assert!(health.pool_size > 0);

        db.close().await;
    }

    #[tokio::test]
    async fn test_pool_stats() {
        let db = Database::open_in_memory().await.unwrap();

        let stats = db.pool_stats();
        assert_eq!(stats.backend, DatabaseBackend::Sqlite);
        assert!(stats.size > 0);

        db.close().await;
    }

    #[test]
    fn test_health_check_result_methods() {
        let result = HealthCheckResult {
            healthy: true,
            backend: DatabaseBackend::Postgres,
            latency: Duration::from_millis(15),
            pool_size: 10,
            idle_connections: 5,
            error: None,
        };

        assert!(result.is_healthy());
        assert_eq!(result.latency_ms(), 15);

        let unhealthy_result = HealthCheckResult {
            healthy: false,
            backend: DatabaseBackend::Sqlite,
            latency: Duration::from_millis(100),
            pool_size: 1,
            idle_connections: 0,
            error: Some("Connection failed".to_string()),
        };

        assert!(!unhealthy_result.is_healthy());
    }

    /// FSA13 (`Database::read_pool`): on a SQLite file, a read through the
    /// read pool answers while a write transaction holds SQLite's writer and
    /// every connection of the shared pool is taken, sees exactly what was
    /// committed, and cannot write.
    #[tokio::test]
    async fn the_read_pool_answers_while_writers_hold_the_shared_pool() {
        let dir = tempfile::tempdir().expect("dir");
        let url = sqlite_url_from_path(&dir.path().join("read-pool.sqlite")).expect("url");
        let db = Database::open(&url, &PoolConfig::default()).await.expect("db");
        sqlx::query("CREATE TABLE fsa13_rows (value INTEGER NOT NULL)")
            .execute(db.pool())
            .await
            .expect("table");
        sqlx::query("INSERT INTO fsa13_rows (value) VALUES (1)")
            .execute(db.pool())
            .await
            .expect("committed row");
        // A writer mid-transaction, and every other connection of the shared
        // pool taken, as by writers waiting for it.
        let mut writer = db.pool().begin().await.expect("writer");
        sqlx::query("INSERT INTO fsa13_rows (value) VALUES (2)")
            .execute(writer.as_mut())
            .await
            .expect("uncommitted row");
        let mut held = Vec::new();
        while let Ok(connection) =
            tokio::time::timeout(Duration::from_millis(200), db.pool().acquire()).await
        {
            held.push(connection.expect("connection"));
        }
        assert_eq!(
            held.len() + 1,
            PoolConfig::default().max_connections as usize,
            "the shared pool is exhausted"
        );
        let started = Instant::now();
        let sum: i64 = tokio::time::timeout(
            Duration::from_secs(5),
            sqlx::query_scalar("SELECT sum(value) FROM fsa13_rows").fetch_one(db.read_pool()),
        )
        .await
        .expect("the read pool never waits for the shared pool")
        .expect("read");
        assert_eq!(sum, 1, "the committed row, not the uncommitted one");
        assert!(started.elapsed() < Duration::from_secs(5));
        let refused = sqlx::query("INSERT INTO fsa13_rows (value) VALUES (3)")
            .execute(db.read_pool())
            .await;
        assert!(refused.is_err(), "the read pool cannot write");
        writer.commit().await.expect("commit");
        let sum: i64 = sqlx::query_scalar("SELECT sum(value) FROM fsa13_rows")
            .fetch_one(db.read_pool())
            .await
            .expect("read after commit");
        assert_eq!(sum, 3, "a read after the commit sees it");
        drop(held);
        db.close().await;
    }

    /// The header read goes through SQLite's VFS, which opens a main database
    /// with `O_NOFOLLOW` and so must be given the resolved path, as SQLite's
    /// pager gives it. A plaintext database reached through a symbolic link is
    /// read (a plain `std::fs::File` followed the link, and so must this); a
    /// missing, empty or short file is not plaintext and is no error.
    #[cfg(unix)]
    #[test]
    fn the_header_read_follows_links_and_takes_short_files_for_not_plaintext() {
        let directory = tempfile::tempdir().expect("tempdir");
        let real = directory.path().join("real.sqlite");
        rusqlite::Connection::open(&real)
            .and_then(|connection| connection.execute_batch("CREATE TABLE t (x INTEGER);"))
            .expect("create a plaintext database");
        let link = directory.path().join("link.sqlite");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        assert!(sqlite_file_is_plaintext(&real).expect("direct header"));
        assert!(sqlite_file_is_plaintext(&link).expect("header through a symlink"));

        let missing = directory.path().join("missing.sqlite");
        assert!(!sqlite_file_is_plaintext(&missing).expect("missing file"));
        let empty = directory.path().join("empty.sqlite");
        std::fs::write(&empty, b"").expect("empty file");
        assert!(!sqlite_file_is_plaintext(&empty).expect("empty file"));
        let short = directory.path().join("short.sqlite");
        std::fs::write(&short, b"SQLite").expect("short file");
        assert!(!sqlite_file_is_plaintext(&short).expect("short file"));
        let mut prefix = [0u8; 16];
        assert_eq!(
            read_sqlite_file_prefix(&short, &mut prefix).expect("short prefix"),
            6
        );
        assert_eq!(&prefix[..6], b"SQLite");
    }

    /// Marks a process started by
    /// [`db_acquire_timeout_env_reaches_the_daemon_startup_pools`] as its
    /// child: the probe below runs only then. Its value is the directory the
    /// probe opens its database in.
    const ACQUIRE_TIMEOUT_PROBE_DIR_ENV: &str = "AH_LOCAL_DB_TEST_ACQUIRE_TIMEOUT_PROBE_DIR";
    /// The acquire timeouts, as `<main>,<read>` whole seconds, the probe
    /// expects: `<main>` of the pools built from `PoolConfig::default()`,
    /// `<read>` of their read pools and of the read-only reader.
    const ACQUIRE_TIMEOUT_PROBE_EXPECT_ENV: &str = "AH_LOCAL_DB_TEST_ACQUIRE_TIMEOUT_PROBE_EXPECT";

    /// The child half of
    /// [`db_acquire_timeout_env_reaches_the_daemon_startup_pools`]. The
    /// override is read once per process, so it is checked in a process of its
    /// own whose environment carries it. In an ordinary test run (no marker)
    /// it does nothing.
    #[tokio::test]
    async fn db_acquire_timeout_probe_child() {
        let Some(dir) = std::env::var_os(ACQUIRE_TIMEOUT_PROBE_DIR_ENV) else {
            return;
        };
        let expect = std::env::var(ACQUIRE_TIMEOUT_PROBE_EXPECT_ENV).expect("expectations");
        let (main_secs, read_secs) = expect.split_once(',').expect("<main>,<read>");
        let expected_main = Duration::from_secs(main_secs.parse().expect("whole seconds"));
        let expected_read = Duration::from_secs(read_secs.parse().expect("whole seconds"));
        let path = PathBuf::from(dir).join("daemon.sqlite");
        let config = PoolConfig::default();
        // The daemon's own pools take `PoolConfig::default()` with a smaller
        // connection count (`HubDatabase::pool_config`).
        let hub_config = PoolConfig {
            max_connections: 4,
            ..PoolConfig::default()
        };
        let db = Database::open_sqlite_path(&path, &hub_config).await.expect("open");
        let main = db.pool().options().get_acquire_timeout();
        let read = db.read_pool().options().get_acquire_timeout();
        let reader = open_sqlite_read_only(&path).await.expect("open read-only");
        let offline = reader.options().get_acquire_timeout();
        // The parent records the child's stdout in its log (`println!` is
        // disallowed by clippy.toml).
        writeln!(
            std::io::stdout().lock(),
            "PoolConfig::default().connect_timeout = {}s; main pool {main:?}, read pool \
             {read:?}, read-only reader {offline:?}",
            config.connect_timeout
        )
        .expect("write to stdout");
        reader.close().await;
        db.close().await;
        assert_eq!(
            Duration::from_secs(config.connect_timeout),
            expected_main,
            "PoolConfig::default"
        );
        assert_eq!(main, expected_main, "the main pool");
        assert_eq!(read, expected_read, "the read pool");
        assert_eq!(offline, expected_read, "open_sqlite_read_only");
    }

    /// Run [`db_acquire_timeout_probe_child`] in a child process whose
    /// environment holds `AH_DB_ACQUIRE_TIMEOUT_SECS` as `value` (or not at
    /// all), expecting the acquire timeouts `(main, read)` in seconds. Returns
    /// the child's stderr.
    fn run_acquire_timeout_probe(
        log: &mut TestLog,
        value: Option<&str>,
        (main_secs, read_secs): (u64, u64),
    ) -> String {
        let dir = tempfile::tempdir().expect("tempdir");
        let test_name = format!(
            "{}::db_acquire_timeout_probe_child",
            module_path!().trim_start_matches("ah_local_db::")
        );
        let mut command = std::process::Command::new(std::env::current_exe().expect("test exe"));
        command
            .args([
                test_name.as_str(),
                "--exact",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(ACQUIRE_TIMEOUT_PROBE_DIR_ENV, dir.path())
            .env(
                ACQUIRE_TIMEOUT_PROBE_EXPECT_ENV,
                format!("{main_secs},{read_secs}"),
            );
        match value {
            Some(value) => command.env("AH_DB_ACQUIRE_TIMEOUT_SECS", value),
            None => command.env_remove("AH_DB_ACQUIRE_TIMEOUT_SECS"),
        };
        let output = ah_process_output::ReliableOutput::reliable_output(&mut command)
            .expect("run the probe child");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        log.record(format!(
            "AH_DB_ACQUIRE_TIMEOUT_SECS={value:?}, expecting main {main_secs}s, read \
             {read_secs}s: {}\n--- stdout\n{stdout}\n--- stderr\n{stderr}",
            output.status
        ));
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "the probe with AH_DB_ACQUIRE_TIMEOUT_SECS={value:?} expected main {main_secs}s, \
             read {read_secs}s (log: {})",
            log.path.display()
        );
        stderr
    }

    /// `AH_DB_ACQUIRE_TIMEOUT_SECS` reaches the pools a daemon opens while it
    /// starts: the pools built from `PoolConfig::default()` (the daemon's own
    /// database), their read pools, and the read-only reader. Unset, the
    /// defaults (30 s and 10 s) stay. A value that cannot be used is an error
    /// on stderr naming the variable and the value, and the defaults apply.
    #[test]
    fn db_acquire_timeout_env_reaches_the_daemon_startup_pools() {
        let mut log = TestLog::new("db_acquire_timeout_env_reaches_the_daemon_startup_pools");
        let raised = run_acquire_timeout_probe(&mut log, Some("7200"), (7200, 7200));
        assert!(!raised.contains("error"), "{raised}");
        let unset = run_acquire_timeout_probe(&mut log, None, (30, 10));
        assert!(!unset.contains("error"), "{unset}");
        for value in ["0", "2h", "-5", "1.5"] {
            let stderr = run_acquire_timeout_probe(&mut log, Some(value), (30, 10));
            assert!(
                stderr.contains("AH_DB_ACQUIRE_TIMEOUT_SECS") && stderr.contains(value),
                "{value:?} is refused with an error naming the variable and the value (log: {})",
                log.path.display()
            );
        }
    }

    /// Resolve the override from a fake environment holding `value` under
    /// exactly the name `AH_DB_ACQUIRE_TIMEOUT_SECS`, so a renamed or
    /// misspelled variable makes the lookup miss and the tests fail.
    fn resolve_acquire_timeout_with(
        value: &str,
    ) -> std::result::Result<Option<Duration>, InvalidDbAcquireTimeout> {
        let value = value.to_string();
        resolve_db_acquire_timeout(move |name| {
            (name == "AH_DB_ACQUIRE_TIMEOUT_SECS").then_some(value)
        })
    }

    /// `AH_DB_ACQUIRE_TIMEOUT_SECS` is a whole number of seconds from 1 to
    /// one year; unset or blank keeps every pool's default.
    #[test]
    fn db_acquire_timeout_override_parses_whole_seconds() {
        let mut log = TestLog::new("db_acquire_timeout_override_parses_whole_seconds");
        assert_eq!(resolve_db_acquire_timeout(|_| None), Ok(None));
        for (raw, expected) in [
            ("", None),
            ("   ", None),
            ("1", Some(Duration::from_secs(1))),
            ("7200", Some(Duration::from_secs(7200))),
            (" 600 ", Some(Duration::from_secs(600))),
            ("31536000", Some(MAX_DB_ACQUIRE_TIMEOUT)),
        ] {
            let resolved = resolve_acquire_timeout_with(raw);
            log.record(format!("{raw:?} -> {resolved:?}"));
            assert_eq!(
                resolved,
                Ok(expected),
                "{raw:?} (log: {})",
                log.path.display()
            );
        }
    }

    /// A value the operator set but that cannot be used is an error naming
    /// the variable and the value, not a quiet fallback: zero (every wait
    /// would fail at once), anything but a whole number of seconds, and
    /// anything past one year (which also keeps `Instant + timeout` from
    /// overflowing inside sqlx).
    #[test]
    fn an_unusable_db_acquire_timeout_is_an_error_naming_the_variable() {
        let mut log =
            TestLog::new("an_unusable_db_acquire_timeout_is_an_error_naming_the_variable");
        for raw in [
            "0",
            "00",
            "2h",
            "30s",
            "1.5",
            "-5",
            "+5",
            "ten",
            "31536001",
            "18446744073709551616",
        ] {
            let resolved = resolve_acquire_timeout_with(raw);
            log.record(format!("{raw:?} -> {resolved:?}"));
            let error = resolved.expect_err(raw);
            let message = error.to_string();
            assert!(
                message.starts_with(&format!(
                    "AH_DB_ACQUIRE_TIMEOUT_SECS={raw:?} is not a usable"
                )),
                "{message} (log: {})",
                log.path.display()
            );
        }
    }

    /// Unset, `PoolConfig::default()` keeps its 30 s (tests never set the
    /// variable; the probe child covers a set one).
    #[test]
    fn pool_config_default_keeps_thirty_seconds_without_the_override() {
        if std::env::var_os(DB_ACQUIRE_TIMEOUT_ENV).is_some() {
            return;
        }
        assert_eq!(PoolConfig::default().connect_timeout, 30);
        assert_eq!(SQLITE_READ_POOL_ACQUIRE_TIMEOUT, Duration::from_secs(10));
    }

    /// SQLite's global memory statistics are off (`SQLITE_DEFAULT_MEMSTATUS=0`,
    /// set through `LIBSQLITE3_FLAGS` in `.cargo/config.toml` and the Nix
    /// Rust builder). With them on, every `sqlite3_malloc` and `sqlite3_free`
    /// takes the global `SQLITE_MUTEX_STATIC_MEM`: 39% of a recorded daemon's
    /// atomic operations and a contention point natively. Nothing in Agent
    /// Harbor reads the statistics (`sqlite3_memory_used`, the heap limits).
    ///
    /// The compile options are written to the test log (and to the file
    /// `AH_SQLITE_COMPILE_OPTIONS_OUT` names), so a build's options can be
    /// compared with another's.
    #[tokio::test]
    async fn sqlite_is_built_without_global_memory_statistics() {
        let mut log = TestLog::new("sqlite_is_built_without_global_memory_statistics");
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .expect("open an in-memory database");
        sqlx::query("CREATE TABLE t (id INTEGER PRIMARY KEY, body TEXT)")
            .execute(&pool)
            .await
            .expect("create a table");
        for index in 0..200 {
            sqlx::query("INSERT INTO t (body) VALUES (?)")
                .bind("x".repeat(index * 10))
                .execute(&pool)
                .await
                .expect("insert a row");
        }
        let options: Vec<String> = sqlx::query_scalar("PRAGMA compile_options")
            .fetch_all(&pool)
            .await
            .expect("read the compile options");
        let listing = options.join("\n");
        writeln!(log.file, "{listing}").expect("write the compile options to the test log");
        if let Ok(out) = std::env::var("AH_SQLITE_COMPILE_OPTIONS_OUT") {
            std::fs::write(&out, format!("{listing}\n")).expect("write the compile options");
        }
        // SAFETY: sqlite3_memory_used reads a counter; it has no preconditions.
        let used = unsafe { libsqlite3_sys::sqlite3_memory_used() };
        writeln!(log.file, "sqlite3_memory_used={used}").expect("write to the test log");
        pool.close().await;

        assert!(
            options.iter().any(|option| option == "DEFAULT_MEMSTATUS=0"),
            "SQLite must be built with SQLITE_DEFAULT_MEMSTATUS=0; compile options: {options:?} \
             (log: {})",
            log.path.display()
        );
        assert_eq!(
            used,
            0,
            "with the memory statistics off, sqlite3_memory_used stays 0 after queries (log: {})",
            log.path.display()
        );
    }
}
