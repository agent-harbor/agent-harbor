// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hardened opens of **foreign** SQLite databases.
//!
//! A foreign database is a file Agent Harbor did not create: a browser cookie
//! store (Chromium `Cookies`, Firefox `cookies.sqlite`), or the session store of
//! a third-party agent (OpenCode, Goose, Cursor, agy). Same-user malware can
//! write those files, and that attacker is in scope
//! (`specs/Encrypted-Chat-History-Database.md` §2.1). SQLite fixes defects in
//! its handling of corrupt b-trees and records in nearly every release, and the
//! SDS2 engine downgrade (SQLCipher 4.5.3 is SQLite 3.39.4) gives up about 16
//! months of those fixes. The spec therefore accepts the downgrade only if
//! every foreign open follows SQLite's guidance for untrusted database files
//! (<https://www.sqlite.org/security.html>, "Untrusted SQLite Database Files"),
//! which [`open_foreign_sqlite`] applies before the caller can run anything:
//!
//! - **Read-only** (`SQLITE_OPEN_READ_ONLY`), optionally **immutable**
//!   (`immutable=1`, <https://www.sqlite.org/uri.html#uriimmutable>) for a
//!   snapshot read that must not touch the `-wal`/`-shm` files, or
//!   **without side files** ([`ForeignOpenMode::NoSideFiles`]), for a
//!   third-party agent's session store that must be left exactly as it was
//!   found: no `-wal` or `-shm` file created, none written. `ATTACH` is
//!   disabled (`SQLITE_LIMIT_ATTACHED = 0`), so the connection cannot reach a
//!   second, writable file either.
//! - **`SQLITE_DBCONFIG_DEFENSIVE`** on
//!   (<https://www.sqlite.org/c3ref/c_dbconfig_defensive.html>): no
//!   `writable_schema`, no direct shadow-table writes, no `journal_mode=OFF`.
//! - **`PRAGMA trusted_schema = OFF`**
//!   (<https://www.sqlite.org/pragma.html#pragma_trusted_schema>): views,
//!   triggers, generated columns, CHECK constraints and index expressions
//!   that come from the file may not call functions or virtual tables that are
//!   not marked innocuous. An engine before SQLite 3.45 wrongly counts its own
//!   JSON functions among those, so on such an engine (the SQLCipher 4.5.3
//!   production links is SQLite 3.39.4) `json_extract` is replaced by an
//!   innocuous function that forwards to the built-in (`json_compat`): a store
//!   that indexes it, as ZCode's does, still opens.
//! - **`PRAGMA cell_size_check = ON`**
//!   (<https://www.sqlite.org/pragma.html#pragma_cell_size_check>): every
//!   b-tree page is checked for malformed cells as it is read.
//! - **`PRAGMA mmap_size = 0`**: no memory-mapped I/O over a file another
//!   process can rewrite underneath the mapping.
//! - **`PRAGMA quick_check`** before any query
//!   (<https://www.sqlite.org/pragma.html#pragma_quick_check>), unless the
//!   caller re-reads the same store in a polling loop (see
//!   [`IntegrityScan::PerPageChecksOnly`]), or reads only a few tables of a
//!   large store and bounds the scan to them
//!   ([`IntegrityScan::QuickCheckTables`]).
//!
//! Every setting is read back, so an engine that silently ignores one fails
//! the open instead of returning a weaker connection.
//!
//! [`open_foreign_sqlite_read_write`] is the same open for the few callers that
//! must **write** into a store Agent Harbor did not create: resuming a session
//! writes into the third-party agent's own store, and the cookie writer writes
//! into a browser profile. It applies every setting above except read-only,
//! including the blocked `ATTACH`, and always runs `quick_check` before it
//! returns, so no write reaches a file that failed the scan. `trusted_schema =
//! OFF` matters most here: a write fires the file's triggers, and a planted
//! trigger that calls a function that is not innocuous is refused instead of
//! run. It does not create a missing file.
//!
//! The spec's second condition, that no foreign database is opened in a
//! process holding the unlocked history key, is enforced by the tripwire in
//! [`isolation`].
//!
//! [`PrivateSnapshot`] covers code that cannot be routed through this crate
//! because a third-party library opens the file itself (`rookie`): the file is
//! copied into a private directory, the copy is validated with the hardened
//! open, and the library is handed the copy.

pub mod isolation;
mod json_compat;
#[cfg(feature = "test-support")]
pub mod test_support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::config::DbConfig;
use rusqlite::limits::Limit;
use rusqlite::{Connection, OpenFlags};

/// How the foreign file is opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ForeignOpenMode {
    /// Read-only, honouring the file's locks and its `-wal` file, so a store
    /// that another process (a running browser or agent) is writing is read
    /// consistently. This is the default.
    #[default]
    ReadOnly,
    /// Read-only with `immutable=1`: no locking and no `-wal`/`-shm` access,
    /// the file is read as a snapshot. Use it for a copy nothing else writes,
    /// or as a fallback when a live store cannot be opened read-only (its
    /// `-shm` file is not readable, for example). A concurrent writer can make
    /// an immutable read see an inconsistent file; the hardening still
    /// contains that, it only turns it into an error.
    Immutable,
    /// Read-only, and leaving the directory exactly as it was: no file is
    /// created beside the database and none is written. For a store a
    /// third-party agent owns (its session stores), which Agent Harbor must
    /// leave as it found it (`specs/Fleet-Session-Archive.md`, "read-only on
    /// native stores").
    ///
    /// [`ForeignOpenMode::ReadOnly`] does not give that. A read-only
    /// connection to a WAL-mode database creates the `-wal` and `-shm` files
    /// when they are missing, and writes the WAL index into an existing
    /// `-shm` (<https://www.sqlite.org/wal.html#readonly>). This mode picks
    /// the open by what is beside the file:
    ///
    /// - **A `-wal` file**: a writer is running, or one stopped without a
    ///   clean close. The file is opened read-only with `readonly_shm=1`
    ///   (<https://www.sqlite.org/uri.html#urireadonlyshm>), which reads the
    ///   WAL through the existing `-shm` without writing it (SQLite 3.22+
    ///   rebuilds a stale index in private memory). The read is current,
    ///   committed WAL frames included. When the `-shm` file is missing or
    ///   cannot be opened, the connection falls back to an immutable
    ///   snapshot of the main file. That snapshot misses the frames of that
    ///   `-wal`. A writer always has its `-shm`, so this case is a store whose
    ///   `-shm` was deleted.
    /// - **No `-wal` file, WAL-mode header** (bytes 18 and 19 are 2,
    ///   <https://www.sqlite.org/fileformat.html#file_format_version_numbers>):
    ///   no connection is open, because every connection to a WAL database
    ///   holds the `-wal` open. The main file is the whole database, read as
    ///   an immutable snapshot, which opens no side file.
    /// - **A rollback-journal database**: a plain read-only open, which
    ///   creates nothing and honours the locks of a concurrent writer.
    ///
    /// The `-wal` check and the open are not atomic. A writer that starts in
    /// between can make the immutable read see an inconsistent file, which
    /// the hardening turns into an error; the next read sees the writer's
    /// `-wal`.
    NoSideFiles,
}

/// The whole-file structural scan run before the connection is returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IntegrityScan {
    /// `PRAGMA quick_check`: every b-tree page and record header is verified,
    /// which costs a read of the whole file. This is the default.
    #[default]
    QuickCheck,
    /// `PRAGMA quick_check(<table>)` for each named table
    /// (<https://www.sqlite.org/pragma.html#pragma_quick_check>, SQLite
    /// 3.33+): every page of each table's b-tree, its indexes and its overflow
    /// chains is verified, and so are the schema table's b-tree and the
    /// freelist, which every statement on the connection depends on; the rest
    /// of the file is not read. Each table must also be a plain table readable
    /// under the hardening
    /// ([`require_readable_table`]), so a view or virtual table posing under
    /// the name cannot shrink the check to nothing. For a one-shot reader that
    /// queries only these tables of a store that is mostly something else
    /// (Cursor's credential rows in a `state.vscdb` dominated by chat state):
    /// the pages the reader parses are exactly the ones checked, and every
    /// other page stays unread, so the property the whole-file scan gives
    /// that reader is kept at a cost bounded by the tables' size.
    QuickCheckTables(&'static [&'static str]),
    /// [`Self::QuickCheck`], once per state of the file in this process: an
    /// open of a file that already passed the scan here, and whose main file
    /// and `-wal` have the same device, inode, length and modification time
    /// as when it passed, skips it. For a one-shot reader that opens the same
    /// store once per session it reads (a bulk import of a store holding
    /// thousands of sessions), where a whole-file scan per open costs
    /// O(sessions × file size). What the scan proves is kept for a file that
    /// has not changed; a write in place that preserves the length and the
    /// modification time (only something that sets the time back can) goes
    /// unscanned, and `cell_size_check` still validates each page read.
    QuickCheckOncePerFileState,
    /// No whole-file scan; `cell_size_check` still validates each page as it
    /// is read. Only for a reader that reopens the same store every few tens of
    /// milliseconds (a session watcher's poll loop), where an O(file size)
    /// scan per poll is not affordable. Every other setting still applies.
    PerPageChecksOnly,
}

/// Options for [`open_foreign_sqlite`]. The default is the strictest:
/// read-only and `quick_check`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ForeignOpenOptions {
    pub mode: ForeignOpenMode,
    pub integrity: IntegrityScan,
}

impl ForeignOpenOptions {
    /// Read-only with `quick_check` (the default).
    pub const fn new() -> Self {
        Self {
            mode: ForeignOpenMode::ReadOnly,
            integrity: IntegrityScan::QuickCheck,
        }
    }

    /// The same options, opened with `immutable=1`.
    pub const fn immutable(mut self) -> Self {
        self.mode = ForeignOpenMode::Immutable;
        self
    }

    /// The same options, creating and writing no file beside the database
    /// ([`ForeignOpenMode::NoSideFiles`]). Every reader of a third-party
    /// agent's session store opens it this way.
    pub const fn without_side_files(mut self) -> Self {
        self.mode = ForeignOpenMode::NoSideFiles;
        self
    }

    /// The same options, for a polling reader: no whole-file scan.
    pub const fn polling(mut self) -> Self {
        self.integrity = IntegrityScan::PerPageChecksOnly;
        self
    }

    /// The same options, scanning a file once per state of it in this
    /// process ([`IntegrityScan::QuickCheckOncePerFileState`]).
    pub const fn checked_once_while_unchanged(mut self) -> Self {
        self.integrity = IntegrityScan::QuickCheckOncePerFileState;
        self
    }

    /// The same options, with the scan bounded to `tables`, the only tables
    /// the reader queries ([`IntegrityScan::QuickCheckTables`]).
    pub const fn checking_tables(mut self, tables: &'static [&'static str]) -> Self {
        self.integrity = IntegrityScan::QuickCheckTables(tables);
        self
    }
}

/// Options for [`open_foreign_sqlite_read_write`]. There is no integrity
/// option: a read-write open always runs `quick_check` before it returns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ForeignWriteOptions {
    /// How long to wait for the store's owner to release a lock, applied
    /// before `quick_check` (which needs a shared lock) and kept on the
    /// returned connection. `None` keeps SQLite's default of not waiting.
    /// <https://www.sqlite.org/c3ref/busy_timeout.html>
    pub busy_timeout: Option<Duration>,
}

impl ForeignWriteOptions {
    /// No busy timeout (the default).
    pub const fn new() -> Self {
        Self { busy_timeout: None }
    }

    /// The same options, waiting up to `timeout` for a lock held by the
    /// store's owner (a running agent).
    pub const fn busy_timeout(mut self, timeout: Duration) -> Self {
        self.busy_timeout = Some(timeout);
        self
    }
}

/// The schema table, under the name every SQLite version resolves. The bounded
/// scan always checks it (see [`IntegrityScan::QuickCheckTables`]).
const SCHEMA_TABLE: &str = "sqlite_master";

/// Whether a hardened connection is read-only or read-write. `harden` checks
/// the connection reports exactly this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Access {
    ReadOnly,
    ReadWrite,
}

/// Why a foreign database was not opened.
#[derive(Debug, thiserror::Error)]
pub enum ForeignSqliteError {
    /// The process has declared that it holds the unlocked history key
    /// ([`isolation::declare_history_key_holder`]).
    #[error(
        "refusing to open foreign SQLite database {path}: this process holds the unlocked \
         history key"
    )]
    KeyHolderProcess { path: PathBuf },
    /// The process declared it must never parse a foreign database
    /// ([`isolation::require_isolation`]): the operation belongs in its helper.
    #[error(
        "refusing to open foreign SQLite database {path} in this process: it must not parse a \
         database Agent Harbor did not create, and the operation was not sent to its helper"
    )]
    IsolatedProcess { path: PathBuf },
    #[error("cannot resolve the path of foreign SQLite database {path}: {source}")]
    Path {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot open foreign SQLite database {path}: {source}")]
    Open {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
    #[error("cannot apply {setting} to foreign SQLite database {path}: {source}")]
    Harden {
        path: PathBuf,
        setting: &'static str,
        #[source]
        source: rusqlite::Error,
    },
    /// A hardening setting was accepted but reads back with the wrong value.
    #[error("{setting} did not take effect on foreign SQLite database {path}")]
    HardeningNotApplied {
        path: PathBuf,
        setting: &'static str,
    },
    /// `PRAGMA quick_check` reported a problem, or failed on a malformed file.
    #[error("foreign SQLite database {path} failed PRAGMA quick_check: {detail}")]
    IntegrityCheckFailed { path: PathBuf, detail: String },
    /// A validated snapshot lacks the table its reader needs, or the table is
    /// not a plain table.
    #[error("foreign SQLite database {path} has no table named {table}")]
    MissingTable { path: PathBuf, table: String },
    /// A validated snapshot's table cannot be read under the hardening (its
    /// schema uses a function or virtual table that is not innocuous, for
    /// example).
    #[error("foreign SQLite database {path}: table {table} cannot be read safely: {source}")]
    UnsafeTable {
        path: PathBuf,
        table: String,
        #[source]
        source: rusqlite::Error,
    },
    #[error("cannot make a private copy of foreign SQLite database {path}: {source}")]
    Copy {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Open the foreign database at `path` with the hardening described in the
/// crate documentation, and return the connection only once every setting is
/// in effect and the integrity scan (if requested) passed.
///
/// The connection cannot write: it is read-only, `ATTACH` is disabled, and
/// defensive mode is on. Callers must still use fixed SQL with bound
/// parameters; the hardening contains a hostile *file*, not hostile SQL.
pub fn open_foreign_sqlite(
    path: &Path,
    options: ForeignOpenOptions,
) -> Result<Connection, ForeignSqliteError> {
    let absolute = begin_foreign_open(path)?;
    let (connection, opened) = match options.mode {
        ForeignOpenMode::ReadOnly => (
            open_hardened_read_only(&absolute, ReadOnlyOpen::Plain)?,
            ReadOnlyOpen::Plain,
        ),
        ForeignOpenMode::Immutable => (
            open_hardened_read_only(&absolute, ReadOnlyOpen::Immutable)?,
            ReadOnlyOpen::Immutable,
        ),
        ForeignOpenMode::NoSideFiles => open_without_side_files(&absolute)?,
    };
    match options.integrity {
        // An empty list would check nothing; it falls back to the whole file
        // rather than silently becoming the polling setting.
        IntegrityScan::QuickCheck | IntegrityScan::QuickCheckTables(&[]) => {
            quick_check(&connection, &absolute, None)?;
        }
        IntegrityScan::QuickCheckOncePerFileState => {
            quick_check_once_per_file_state(&connection, &absolute)?;
        }
        IntegrityScan::QuickCheckTables(tables) => {
            // The schema table first. Every statement on this connection
            // parses `sqlite_schema`, and `quick_check(<table>)` checks only
            // the named table's b-trees: it skips the schema b-tree and the
            // freelist unless the schema table itself is the one named
            // (`sqlite3BtreeIntegrityCheck` checks the freelist only when
            // root page 1 is among the roots of a partial check). The legacy
            // name `sqlite_master` resolves on every SQLite version, where
            // `sqlite_schema` needs 3.33+.
            // https://www.sqlite.org/schematab.html
            quick_check(&connection, &absolute, Some(SCHEMA_TABLE))?;
            for table in tables {
                // The scan first: on a file that is not a database, or whose
                // schema is malformed, it fails as an integrity failure. A
                // view or virtual table under the name passes the scan
                // vacuously, so the kind check after it is what refuses one.
                quick_check(&connection, &absolute, Some(table))?;
                require_readable_table(&connection, &absolute, table)?;
            }
        }
        IntegrityScan::PerPageChecksOnly => {}
    }
    tracing::debug!(
        path = %absolute.display(),
        mode = ?options.mode,
        opened = ?opened,
        integrity = ?options.integrity,
        "opened foreign SQLite database with untrusted-file hardening"
    );
    Ok(connection)
}

/// How a read-only connection addresses the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadOnlyOpen {
    /// `SQLITE_OPEN_READ_ONLY` on the path.
    Plain,
    /// `file:…?mode=ro&readonly_shm=1`: the WAL is read through the `-shm`
    /// file, which is opened read-only and never created.
    ReadOnlyShm,
    /// `file:…?mode=ro&immutable=1`: no locks, no `-wal`, no `-shm`.
    Immutable,
}

/// Open `absolute` read-only as `how` says, and apply the hardening.
fn open_hardened_read_only(
    absolute: &Path,
    how: ReadOnlyOpen,
) -> Result<Connection, ForeignSqliteError> {
    let mut flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let connection = match how {
        ReadOnlyOpen::Plain => Connection::open_with_flags(absolute, flags),
        ReadOnlyOpen::ReadOnlyShm | ReadOnlyOpen::Immutable => {
            flags |= OpenFlags::SQLITE_OPEN_URI;
            let query = if how == ReadOnlyOpen::Immutable {
                "mode=ro&immutable=1"
            } else {
                "mode=ro&readonly_shm=1"
            };
            let uri = file_uri(absolute, query)?;
            Connection::open_with_flags(uri.as_str(), flags)
        }
    }
    .map_err(|source| ForeignSqliteError::Open {
        path: absolute.to_path_buf(),
        source,
    })?;
    harden(&connection, absolute, Access::ReadOnly)?;
    Ok(connection)
}

/// `<absolute><suffix>`: the `-wal` or `-shm` file beside a database.
fn side_file(absolute: &Path, suffix: &str) -> PathBuf {
    let mut name = absolute.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Whether the database header says WAL mode: the file format write and
/// read versions (bytes 18 and 19) are 2 in a WAL database and 1 in a
/// rollback-journal one
/// (<https://www.sqlite.org/fileformat.html#file_format_version_numbers>).
/// A file too short to have a header, or that cannot be read, is not.
fn has_wal_mode_header(absolute: &Path) -> bool {
    use std::io::Read as _;
    let mut header = [0u8; 20];
    std::fs::File::open(absolute)
        .and_then(|mut file| file.read_exact(&mut header))
        .is_ok_and(|()| header[18] == 2 || header[19] == 2)
}

/// The [`ForeignOpenMode::NoSideFiles`] open (its documentation gives the
/// rules), hardened, with the way it was opened.
fn open_without_side_files(
    absolute: &Path,
) -> Result<(Connection, ReadOnlyOpen), ForeignSqliteError> {
    // `symlink_metadata`: a dangling `-wal` symlink is still a `-wal` SQLite
    // would open (and refuse), so it must not select the snapshot.
    if std::fs::symlink_metadata(side_file(absolute, "-wal")).is_err() {
        let how = if has_wal_mode_header(absolute) {
            ReadOnlyOpen::Immutable
        } else {
            ReadOnlyOpen::Plain
        };
        return Ok((open_hardened_read_only(absolute, how)?, how));
    }
    let connection = open_hardened_read_only(absolute, ReadOnlyOpen::ReadOnlyShm)?;
    // SQLite opens the `-wal` and `-shm` at the first read, not at the open:
    // read the header's schema cookie, which takes a read transaction and
    // parses nothing, to learn whether the shared memory can be used.
    match connection.query_row("PRAGMA schema_version", [], |row| row.get::<_, i64>(0)) {
        Ok(_) => Ok((connection, ReadOnlyOpen::ReadOnlyShm)),
        // A missing `-shm` (`SQLITE_CANTOPEN`, since `readonly_shm` never
        // creates it), or one that cannot be used read-only
        // (`SQLITE_READONLY_*`).
        Err(error)
            if matches!(
                error.sqlite_error_code(),
                Some(rusqlite::ErrorCode::CannotOpen | rusqlite::ErrorCode::ReadOnly)
            ) =>
        {
            drop(connection);
            tracing::debug!(
                path = %absolute.display(),
                %error,
                "the -shm of a WAL database is unusable read-only; reading an immutable snapshot"
            );
            Ok((
                open_hardened_read_only(absolute, ReadOnlyOpen::Immutable)?,
                ReadOnlyOpen::Immutable,
            ))
        }
        Err(source) => Err(ForeignSqliteError::Open {
            path: absolute.to_path_buf(),
            source,
        }),
    }
}

/// Open the foreign database at `path` **read-write**, with every setting of
/// [`open_foreign_sqlite`] except read-only, and return the connection only
/// once the settings are in effect and `PRAGMA quick_check` passed. Nothing is
/// written before that: a file that fails the scan is left exactly as it was.
///
/// For a caller that must write into a store it did not create (a
/// third-party agent's session store, a browser profile's cookie store).
/// `ATTACH` is disabled, so a caller that combines two files reads one through
/// [`open_foreign_sqlite`] and writes the other through this connection with
/// bound parameters. `trusted_schema = OFF` refuses every trigger, view,
/// default or index expression in the file that calls a function or virtual
/// table that is not innocuous, so the file cannot turn the caller's `INSERT`
/// into a call of such a function. The file is opened as it is, honouring its
/// locks and its `-wal` file, so a store an agent is using in WAL mode is
/// written consistently with that agent; [`ForeignWriteOptions::busy_timeout`]
/// waits out the agent's lock. A missing file is an error, never created.
///
/// The process-isolation rule applies exactly as to a read-only open: a
/// process that holds the history key refuses, and a process that opens a
/// foreign database here can no longer become the key holder.
pub fn open_foreign_sqlite_read_write(
    path: &Path,
    options: ForeignWriteOptions,
) -> Result<Connection, ForeignSqliteError> {
    let absolute = begin_foreign_open(path)?;
    // No `SQLITE_OPEN_CREATE`: the caller writes into an existing store.
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let connection = Connection::open_with_flags(&absolute, flags).map_err(|source| {
        ForeignSqliteError::Open {
            path: absolute.clone(),
            source,
        }
    })?;
    if let Some(timeout) = options.busy_timeout {
        connection.busy_timeout(timeout).map_err(|source| ForeignSqliteError::Harden {
            path: absolute.clone(),
            setting: "busy_timeout",
            source,
        })?;
    }

    harden(&connection, &absolute, Access::ReadWrite)?;
    quick_check(&connection, &absolute, None)?;
    tracing::debug!(
        path = %absolute.display(),
        "opened foreign SQLite database read-write with untrusted-file hardening"
    );
    Ok(connection)
}

/// The steps every foreign open takes before it touches the file: record the
/// open with the isolation tripwire (refusing in a key-holding process), then
/// resolve the absolute path.
fn begin_foreign_open(path: &Path) -> Result<PathBuf, ForeignSqliteError> {
    isolation::enter_foreign_open(path)?;
    // An absolute path never begins with `file:`, so a build of SQLite with
    // URI filenames enabled by default cannot reinterpret a relative path as a
    // URI carrying its own `mode`/`vfs` parameters.
    absolute_path(path)
}

fn absolute_path(path: &Path) -> Result<PathBuf, ForeignSqliteError> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    std::env::current_dir()
        .map(|cwd| cwd.join(path))
        .map_err(|source| ForeignSqliteError::Path {
            path: path.to_path_buf(),
            source,
        })
}

/// `file:///…?<query>` for an absolute path
/// (<https://www.sqlite.org/uri.html>).
fn file_uri(absolute: &Path, query: &str) -> Result<url::Url, ForeignSqliteError> {
    let mut uri = url::Url::from_file_path(absolute).map_err(|()| ForeignSqliteError::Path {
        path: absolute.to_path_buf(),
        source: std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the path cannot be expressed as a file: URI",
        ),
    })?;
    uri.set_query(Some(query));
    Ok(uri)
}

/// Apply and verify every per-connection setting. Runs before any statement
/// that reads the file's content, so the schema is never used without them.
fn harden(connection: &Connection, path: &Path, access: Access) -> Result<(), ForeignSqliteError> {
    let harden_error = |setting: &'static str| {
        move |source: rusqlite::Error| ForeignSqliteError::Harden {
            path: path.to_path_buf(),
            setting,
            source,
        }
    };
    let not_applied = |setting: &'static str| ForeignSqliteError::HardeningNotApplied {
        path: path.to_path_buf(),
        setting,
    };

    // Before anything reads the schema: on an engine whose built-in JSON
    // functions `trusted_schema = OFF` wrongly refuses, a forwarding
    // `json_extract` (`json_compat`), so a store that indexes one opens.
    json_compat::register(connection).map_err(harden_error("json_extract override"))?;

    const DEFENSIVE: &str = "SQLITE_DBCONFIG_DEFENSIVE";
    connection
        .set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)
        .map_err(harden_error(DEFENSIVE))?;
    if !connection
        .db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE)
        .map_err(harden_error(DEFENSIVE))?
    {
        return Err(not_applied(DEFENSIVE));
    }

    // `sqlite3_limit` returns the previous value; read the new one back.
    connection.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0);
    if connection.limit(Limit::SQLITE_LIMIT_ATTACHED) != 0 {
        return Err(not_applied("SQLITE_LIMIT_ATTACHED = 0"));
    }

    for (pragma, value, setting) in [
        ("trusted_schema", 0_i64, "PRAGMA trusted_schema = OFF"),
        ("cell_size_check", 1, "PRAGMA cell_size_check = ON"),
        ("mmap_size", 0, "PRAGMA mmap_size = 0"),
    ] {
        // Some of these pragmas answer the assignment with the new value
        // (`mmap_size`) and some with nothing, so the statement is run as a
        // query and drained; `pragma_update` rejects the answering ones. The
        // names and values are constants, never input.
        connection
            .prepare(&format!("PRAGMA {pragma} = {value}"))
            .and_then(|mut statement| {
                let mut rows = statement.query([])?;
                while rows.next()?.is_some() {}
                Ok(())
            })
            .map_err(harden_error(setting))?;
        let actual: i64 = connection
            .pragma_query_value(None, pragma, |row| row.get(0))
            .map_err(harden_error(setting))?;
        if actual != value {
            return Err(not_applied(setting));
        }
    }

    // Belt and braces: the connection must report the access it was opened
    // for. A read-write open of a file the process may not write comes back
    // read-only; that is an error for the caller that meant to write.
    let setting = match access {
        Access::ReadOnly => "SQLITE_OPEN_READ_ONLY",
        Access::ReadWrite => "SQLITE_OPEN_READ_WRITE",
    };
    let read_only = connection
        .is_readonly(rusqlite::DatabaseName::Main)
        .map_err(harden_error(setting))?;
    if read_only != (access == Access::ReadOnly) {
        return Err(not_applied(setting));
    }
    Ok(())
}

/// Run `PRAGMA quick_check`, or `PRAGMA quick_check('<table>')` for one table
/// and its indexes, and accept only the single row `ok`.
///
/// A malformed file can make the pragma fail outright (`SQLITE_CORRUPT`,
/// `SQLITE_NOTADB`) instead of returning diagnostic rows; both are rejections.
/// Only the first diagnostic is kept: it names pages and structures, never row
/// content.
fn quick_check(
    connection: &Connection,
    path: &Path,
    table: Option<&str>,
) -> Result<(), ForeignSqliteError> {
    let failed = |detail: String| ForeignSqliteError::IntegrityCheckFailed {
        path: path.to_path_buf(),
        detail,
    };
    let mut statement = connection
        .prepare(&match table {
            // A string literal, quoted: the pragma takes the table name as
            // its argument. https://www.sqlite.org/pragma.html#syntax
            Some(table) => format!("PRAGMA quick_check('{}')", table.replace('\'', "''")),
            None => "PRAGMA quick_check".to_string(),
        })
        .map_err(|error| failed(error.to_string()))?;
    let mut rows = statement.query([]).map_err(|error| failed(error.to_string()))?;
    let first: String = match rows.next().map_err(|error| failed(error.to_string()))? {
        Some(row) => row.get(0).map_err(|error| failed(error.to_string()))?,
        None => return Err(failed("no result".to_string())),
    };
    if first != "ok" {
        return Err(failed(first));
    }
    Ok(())
}

/// The identity and state of a database file and its `-wal`: device, inode
/// (on Unix), length and modification time of each, `None` for a `-wal` that
/// is not there.
type FileStamp = [Option<(u64, u64, u64, Option<std::time::SystemTime>)>; 2];

fn file_stamp(absolute: &Path) -> Option<FileStamp> {
    let stamp = |path: &Path| {
        let metadata = std::fs::metadata(path).ok()?;
        #[cfg(unix)]
        let (device, inode) = {
            use std::os::unix::fs::MetadataExt as _;
            (metadata.dev(), metadata.ino())
        };
        #[cfg(not(unix))]
        let (device, inode) = (0, 0);
        Some((device, inode, metadata.len(), metadata.modified().ok()))
    };
    Some([Some(stamp(absolute)?), stamp(&side_file(absolute, "-wal"))])
}

/// The files that passed `quick_check` in this process, as they were then.
fn checked_files() -> &'static std::sync::Mutex<std::collections::HashMap<PathBuf, FileStamp>> {
    static CHECKED: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<PathBuf, FileStamp>>,
    > = std::sync::OnceLock::new();
    CHECKED.get_or_init(Default::default)
}

/// [`IntegrityScan::QuickCheckOncePerFileState`]: `quick_check` unless the
/// file passed it in this process and has not changed since. A pass is
/// remembered only when the file is the same after the scan as before it, so
/// a write during the scan is scanned again next time; a failure is never
/// remembered.
fn quick_check_once_per_file_state(
    connection: &Connection,
    absolute: &Path,
) -> Result<(), ForeignSqliteError> {
    let before = file_stamp(absolute);
    if let Some(before) = &before {
        let checked = checked_files().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if checked.get(absolute) == Some(before) {
            return Ok(());
        }
    }
    quick_check(connection, absolute, None)?;
    if let Some(before) = before {
        if file_stamp(absolute).as_ref() == Some(&before) {
            checked_files()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(absolute.to_path_buf(), before);
        }
    }
    Ok(())
}

/// A private, validated copy of a foreign database, for a third-party library
/// that opens the file itself and cannot be handed a hardened connection
/// (`rookie` opens `file:…?mode=ro&immutable=1` with no other setting).
///
/// [`PrivateSnapshot::validated_copy`] copies the main database file into a
/// fresh temporary directory (mode 0700 on Unix, removed on drop), opens the
/// copy with [`open_foreign_sqlite`] (immutable, `quick_check`), checks that
/// `table` is a plain table (not a view or a virtual table), and prepares `SELECT * FROM table` under
/// `trusted_schema = OFF`, so a generated column or other schema expression
/// that calls a function that is not innocuous is refused here instead of
/// running in the library's unhardened connection. Because the library reads
/// the private copy, not the original, a writer of the original cannot swap
/// the file between the validation and the read.
///
/// Only the main file is copied. That is what an `immutable=1` reader sees
/// anyway: it ignores the `-wal` file.
#[derive(Debug)]
pub struct PrivateSnapshot {
    // Held for its `Drop`, which deletes the copy.
    _dir: tempfile::TempDir,
    path: PathBuf,
}

impl PrivateSnapshot {
    /// Copy `source`, validate the copy, and require that it has the plain
    /// table `table`.
    pub fn validated_copy(source: &Path, table: &str) -> Result<Self, ForeignSqliteError> {
        let copy_error = |source_error: std::io::Error| ForeignSqliteError::Copy {
            path: source.to_path_buf(),
            source: source_error,
        };
        let mut builder = tempfile::Builder::new();
        builder.prefix("ah-foreign-sqlite-");
        // The copy holds the store's (possibly encrypted) cookies; only the
        // owner may enter the directory. `tempfile` creates directories with
        // the umask-derived mode unless told otherwise.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let dir = builder.tempdir().map_err(copy_error)?;
        let file_name = source.file_name().unwrap_or_else(|| std::ffi::OsStr::new("database"));
        let path = dir.path().join(file_name);
        std::fs::copy(source, &path).map_err(copy_error)?;

        let connection = open_foreign_sqlite(&path, ForeignOpenOptions::new().immutable())?;
        require_readable_table(&connection, &path, table)?;
        drop(connection);
        Ok(Self { _dir: dir, path })
    }

    /// The path of the validated copy, valid while `self` lives.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Require that `table` is a plain table (not a view, a virtual table or a
/// virtual table's shadow table) and that every one of its columns can be
/// read under the hardening.
///
/// `sqlite_schema` cannot tell a virtual table from a plain one: both have
/// `type = 'table'`. `pragma_table_list` (SQLite 3.37+,
/// <https://www.sqlite.org/pragma.html#pragma_table_list>) reports `table`,
/// `view`, `virtual` or `shadow`, so only a plain table passes. A virtual
/// table would run its module's code in the library's unhardened connection.
pub fn require_readable_table(
    connection: &Connection,
    path: &Path,
    table: &str,
) -> Result<(), ForeignSqliteError> {
    let kind: Option<String> = connection
        .query_row(
            "SELECT type FROM pragma_table_list WHERE schema = 'main' AND name = ?1",
            [table],
            |row| row.get(0),
        )
        .map(Some)
        .or_else(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })
        .map_err(|source| ForeignSqliteError::UnsafeTable {
            path: path.to_path_buf(),
            table: table.to_string(),
            source,
        })?;
    if kind.as_deref() != Some("table") {
        return Err(ForeignSqliteError::MissingTable {
            path: path.to_path_buf(),
            table: table.to_string(),
        });
    }
    // Preparing (not running) the statement is enough: SQLite refuses an
    // unsafe schema function while it compiles the expressions that use it.
    let quoted = format!("\"{}\"", table.replace('"', "\"\""));
    connection
        .prepare(&format!("SELECT * FROM {quoted}"))
        .map(drop)
        .map_err(|source| ForeignSqliteError::UnsafeTable {
            path: path.to_path_buf(),
            table: table.to_string(),
            source,
        })
}
