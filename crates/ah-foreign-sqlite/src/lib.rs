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
//!   snapshot read that must not touch the `-wal`/`-shm` files. `ATTACH` is
//!   disabled (`SQLITE_LIMIT_ATTACHED = 0`), so the connection cannot reach a
//!   second, writable file either.
//! - **`SQLITE_DBCONFIG_DEFENSIVE`** on
//!   (<https://www.sqlite.org/c3ref/c_dbconfig_defensive.html>): no
//!   `writable_schema`, no direct shadow-table writes, no `journal_mode=OFF`.
//! - **`PRAGMA trusted_schema = OFF`**
//!   (<https://www.sqlite.org/pragma.html#pragma_trusted_schema>): views,
//!   triggers, generated columns, CHECK constraints and index expressions
//!   that come from the file may not call functions or virtual tables that are
//!   not marked innocuous.
//! - **`PRAGMA cell_size_check = ON`**
//!   (<https://www.sqlite.org/pragma.html#pragma_cell_size_check>): every
//!   b-tree page is checked for malformed cells as it is read.
//! - **`PRAGMA mmap_size = 0`**: no memory-mapped I/O over a file another
//!   process can rewrite underneath the mapping.
//! - **`PRAGMA quick_check`** before any query
//!   (<https://www.sqlite.org/pragma.html#pragma_quick_check>), unless the
//!   caller re-reads the same store in a polling loop (see
//!   [`IntegrityScan::PerPageChecksOnly`]).
//!
//! Every setting is read back, so an engine that silently ignores one fails
//! the open instead of returning a weaker connection.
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

use std::path::{Path, PathBuf};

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
}

/// The whole-file structural scan run before the connection is returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IntegrityScan {
    /// `PRAGMA quick_check`: every b-tree page and record header is verified,
    /// which costs a read of the whole file. This is the default.
    #[default]
    QuickCheck,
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

    /// The same options, for a polling reader: no whole-file scan.
    pub const fn polling(mut self) -> Self {
        self.integrity = IntegrityScan::PerPageChecksOnly;
        self
    }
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
    isolation::enter_foreign_open(path)?;

    // An absolute path never begins with `file:`, so a build of SQLite with
    // URI filenames enabled by default cannot reinterpret a relative path as a
    // URI carrying its own `mode`/`vfs` parameters.
    let absolute = absolute_path(path)?;
    let mut flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let connection = match options.mode {
        ForeignOpenMode::ReadOnly => Connection::open_with_flags(&absolute, flags),
        ForeignOpenMode::Immutable => {
            flags |= OpenFlags::SQLITE_OPEN_URI;
            let uri = immutable_uri(&absolute)?;
            Connection::open_with_flags(uri.as_str(), flags)
        }
    }
    .map_err(|source| ForeignSqliteError::Open {
        path: absolute.clone(),
        source,
    })?;

    harden(&connection, &absolute)?;
    if options.integrity == IntegrityScan::QuickCheck {
        quick_check(&connection, &absolute)?;
    }
    tracing::debug!(
        path = %absolute.display(),
        mode = ?options.mode,
        integrity = ?options.integrity,
        "opened foreign SQLite database with untrusted-file hardening"
    );
    Ok(connection)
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

/// `file:///…?mode=ro&immutable=1` for an absolute path
/// (<https://www.sqlite.org/uri.html>).
fn immutable_uri(absolute: &Path) -> Result<url::Url, ForeignSqliteError> {
    let mut uri = url::Url::from_file_path(absolute).map_err(|()| ForeignSqliteError::Path {
        path: absolute.to_path_buf(),
        source: std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the path cannot be expressed as a file: URI",
        ),
    })?;
    uri.set_query(Some("mode=ro&immutable=1"));
    Ok(uri)
}

/// Apply and verify every per-connection setting. Runs before any statement
/// that reads the file's content, so the schema is never used without them.
fn harden(connection: &Connection, path: &Path) -> Result<(), ForeignSqliteError> {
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

    // Belt and braces: the connection must report itself read-only.
    let read_only = connection
        .is_readonly(rusqlite::DatabaseName::Main)
        .map_err(harden_error("SQLITE_OPEN_READ_ONLY"))?;
    if !read_only {
        return Err(not_applied("SQLITE_OPEN_READ_ONLY"));
    }
    Ok(())
}

/// Run `PRAGMA quick_check` and accept only the single row `ok`.
///
/// A malformed file can make the pragma fail outright (`SQLITE_CORRUPT`,
/// `SQLITE_NOTADB`) instead of returning diagnostic rows; both are rejections.
/// Only the first diagnostic is kept: it names pages and structures, never row
/// content.
fn quick_check(connection: &Connection, path: &Path) -> Result<(), ForeignSqliteError> {
    let failed = |detail: String| ForeignSqliteError::IntegrityCheckFailed {
        path: path.to_path_buf(),
        detail,
    };
    let mut statement = connection
        .prepare("PRAGMA quick_check")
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
