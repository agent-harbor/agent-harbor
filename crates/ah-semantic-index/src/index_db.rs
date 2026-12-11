// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where a repository's index database is, and how it is found, opened and
//! removed without leaving the repository's state directory
//! (`specs/Semantic-Index.md` § Configuration).
//!
//! The index is a file `ah search` creates and writes, and that
//! `ah search reindex --rebuild` deletes. Where the repository decides its
//! place — the default `.ah/semantic-index.db`, or a `db-path` its own
//! configuration sets, which
//! `ah_config_types::semantic_index::resolve_semantic_index` has already
//! confined by its text to a relative path inside `.ah/` — the checkout's
//! content decides what that path reaches: a cloned repository can commit
//! `.ah`, a directory under it or the database itself as a symbolic link to
//! anywhere. So every access to such a database ([`IndexLocation::StateDir`])
//! is made relative to directories opened one component at a time from the
//! repository root, each without following a link, and a link, or anything
//! but a directory on the way and a regular file at the end, is refused:
//!
//! - removing it (`--rebuild`) deletes the entry of the directory it was
//!   reached through (`unlinkat(2)`), never what a link names;
//! - opening it first creates it in that directory (`O_CREAT | O_NOFOLLOW`)
//!   when it does not exist, refuses a link where SQLite puts its `-wal`,
//!   `-shm` or `-journal` file, removes a `-journal` file, and then gives
//!   SQLite, which opens files by name, the canonical name with
//!   `SQLITE_OPEN_NOFOLLOW`, under which SQLite checks every component of the
//!   name and refuses one that has become a link since
//!   (<https://www.sqlite.org/c3ref/open.html>);
//! - reading it ([`IndexDb::open_read_only`]) is what a process that does
//!   not own the index runs: the daemon's query ([`crate::query_index`]),
//!   from a workspace an agent can write, whose request names the index by
//!   its joined path ([`IndexDb::from_joined_path`]). It creates, writes and
//!   removes nothing: a link where SQLite puts a side file is refused, and so
//!   is a `-journal`, which is neither removed nor played back; SQLite then
//!   reads the database `mode=ro` under the same canonical name, without
//!   switching it to WAL or giving it a table, and without creating, writing
//!   or removing a file beside it
//!   ([`SqliteSemanticIndex::open_read_only`]).
//!
//! The rollback journal is removed because SQLite plays back a journal it
//! finds beside a database before it reads the database, and a journal can
//! name a "super-journal" anywhere, which SQLite then deletes
//! (<https://www.sqlite.org/fileformat2.html#the_rollback_journal>,
//! `pager_delsuper` in `sqlite3.c`): a checkout that commits a database with
//! such a journal beside it could make `ah search` delete any file the user
//! can write. The index keeps its transactions in its write-ahead log, so a
//! journal beside it is the checkout's, or one left while a new index was
//! switched to WAL (or on a file system without WAL); dropping that one costs
//! at most a rebuild, and an `ah search` switching the same new index at that
//! moment fails once.
//!
//! What remains is a link swapped in between SQLite's own check and its
//! `open(2)`, which needs a process racing the search; a cloned repository's
//! content is not one. On platforms without the descriptor-relative calls
//! (Windows) each name is checked without following a link just before it is
//! used, which refuses the links a checkout contains but not a racing swap.
//!
//! A path a trusted scope (user, system, managed or the command line) names
//! ([`IndexLocation::AsConfigured`]) is the user's own choice and is used as
//! written, links followed.

use crate::sqlite_backend::ReadOnlyOpen;
use crate::{Result, SemanticIndexError, SqliteSemanticIndex};
use ah_config_types::semantic_index::{STATE_DIR, state_dir_db_path};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

/// The files SQLite keeps beside a database, named after it
/// (<https://www.sqlite.org/tempfiles.html>).
const SIDE_FILE_SUFFIXES: [&str; 3] = [WAL_SUFFIX, "-shm", JOURNAL_SUFFIX];

/// The suffix of the write-ahead log.
const WAL_SUFFIX: &str = "-wal";

/// The suffix of the rollback journal, which is removed before SQLite opens
/// a database inside the state directory, and refused by a read (see the
/// module documentation).
const JOURNAL_SUFFIX: &str = "-journal";

/// The regular files SQLite keeps beside a database that are there.
#[derive(Debug, Clone, Copy, Default)]
struct SideFiles {
    wal: bool,
    journal: bool,
}

/// What the start of a database file says about how to read it.
#[derive(Debug, Clone, Copy)]
struct Header {
    /// The file's length.
    len: u64,
    /// Whether the header says WAL mode: the file format write and read
    /// versions (bytes 18 and 19) are 2 in a WAL database and 1 in a
    /// rollback-journal one
    /// (<https://www.sqlite.org/fileformat.html#file_format_version_numbers>).
    wal_mode: bool,
}

impl Header {
    /// The header of the open `file`, refusing anything but a regular file.
    fn read(file: std::fs::File) -> std::io::Result<Self> {
        use std::io::Read as _;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                "it is not a regular file",
            ));
        }
        let mut start = Vec::with_capacity(20);
        (&file).take(20).read_to_end(&mut start)?;
        Ok(Self {
            len: metadata.len(),
            wal_mode: start.len() == 20 && (start[18] == 2 || start[19] == 2),
        })
    }

    /// How SQLite is to read the database, `wal` telling whether a `-wal` is
    /// beside it ([`ReadOnlyOpen`] says why).
    fn read_only_open(self, wal: bool) -> ReadOnlyOpen {
        if self.len == 0 {
            ReadOnlyOpen::Immutable
        } else if wal {
            ReadOnlyOpen::ReadOnlyShm
        } else if self.wal_mode {
            ReadOnlyOpen::Immutable
        } else {
            ReadOnlyOpen::Plain
        }
    }
}

/// A file inside the repository's state directory: its components below the
/// repository root, `.ah` first and the file name last.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateDirPath(Vec<String>);

impl StateDirPath {
    /// The file `value`, relative to the repository root, names inside the
    /// state directory.
    ///
    /// # Errors
    ///
    /// `value` names no file inside it
    /// ([`ah_config_types::semantic_index::state_dir_db_path`]).
    pub fn new(value: &str) -> std::result::Result<Self, String> {
        state_dir_db_path(value).map(Self)
    }

    /// The components, `.ah` first and the file name last.
    pub fn components(&self) -> &[String] {
        &self.0
    }

    /// The path relative to the repository root.
    pub fn relative_path(&self) -> PathBuf {
        self.0.iter().collect()
    }
}

/// Where a repository's index database is, and whether the repository
/// decided it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexLocation {
    /// Inside the repository's state directory: the default, or the value of
    /// a repository's own (untrusted) layer. Reached without following a
    /// link.
    StateDir(StateDirPath),
    /// What a trusted scope named: absolute, or relative to the repository
    /// root. Used as written.
    AsConfigured(PathBuf),
}

impl Default for IndexLocation {
    /// [`crate::settings::DEFAULT_DB_PATH`], inside the state directory.
    fn default() -> Self {
        Self::StateDir(
            StateDirPath::new(crate::settings::DEFAULT_DB_PATH)
                .expect("the default index is inside the state directory"),
        )
    }
}

impl IndexLocation {
    /// The path as configured: relative to the repository root, unless a
    /// trusted scope named an absolute one.
    pub fn configured_path(&self) -> PathBuf {
        match self {
            Self::StateDir(path) => path.relative_path(),
            Self::AsConfigured(path) => path.clone(),
        }
    }
}

/// One index database, located: what `ah search` finds, opens and removes.
#[derive(Debug, Clone)]
pub struct IndexDb {
    /// The database's path, as shown; what SQLite opens for one used as
    /// written.
    path: PathBuf,
    /// For a database inside a repository's state directory, how it is
    /// reached; `None` for one used as written.
    confined: Option<Confined>,
}

/// A database reached from the repository root without following a link.
#[derive(Debug, Clone)]
struct Confined {
    /// The repository root, the one path followed as given.
    root: PathBuf,
    /// The directories from the root to the database, `.ah` first.
    dirs: Vec<String>,
    /// The database's file name.
    name: String,
}

/// What is at one name in a directory, the name itself not followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Dir,
    File,
    Link,
    Other,
}

impl Kind {
    fn describe(self) -> &'static str {
        match self {
            Self::Dir => "a directory",
            Self::File => "a regular file",
            Self::Link => "a symbolic link",
            Self::Other => "neither a directory nor a regular file",
        }
    }
}

impl IndexDb {
    /// The database at `path`, used as written: the user cache's index of a
    /// workspace repository, or a path a trusted scope named.
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            confined: None,
        }
    }

    /// The database `location` names for the repository at `root`.
    pub fn locate(root: &Path, location: &IndexLocation) -> Self {
        match location {
            IndexLocation::AsConfigured(path) => Self::at(root.join(path)),
            IndexLocation::StateDir(path) => {
                let (name, dirs) = path
                    .components()
                    .split_last()
                    .expect("a state directory path names a file inside the directory");
                Self {
                    path: root.join(path.relative_path()),
                    confined: Some(Confined {
                        root: root.to_path_buf(),
                        dirs: dirs.to_vec(),
                        name: name.clone(),
                    }),
                }
            }
        }
    }

    /// The database a caller names by its joined path, `<root>/.ah/…`, as
    /// the request of [`crate::query_index`] does
    /// (`<workspace>/.ah/semantic-index.db`): inside the state directory of
    /// the repository at `<root>`, the part of `db_path` before its last
    /// `.ah`. The root is the caller's and is followed as given; the rest is
    /// reached as [`IndexDb::locate`] reaches [`IndexLocation::StateDir`],
    /// without following a link.
    ///
    /// # Errors
    ///
    /// `db_path` has no `.ah`, has a `..` (which could step out of a state
    /// directory that is a link, back to wherever its target's parent is),
    /// or names no file inside the state directory
    /// ([`StateDirPath::new`]).
    pub fn from_joined_path(db_path: &Path) -> Result<Self> {
        let refuse = |why: &str| {
            SemanticIndexError::Other(format!(
                "refusing the semantic index {}: {why}",
                db_path.display()
            ))
        };
        let components: Vec<Component<'_>> = db_path.components().collect();
        if components.contains(&Component::ParentDir) {
            return Err(refuse(
                "a `..` in its path could leave the workspace through a link",
            ));
        }
        let Some(at) = components.iter().rposition(|c| c.as_os_str() == STATE_DIR) else {
            return Err(refuse(&format!(
                "it is not inside a workspace's state directory `{STATE_DIR}/`"
            )));
        };
        let root: PathBuf = if at == 0 {
            PathBuf::from(".")
        } else {
            components[..at].iter().collect()
        };
        let inside = components[at..]
            .iter()
            .map(|c| c.as_os_str().to_str())
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| refuse("a name in it is not UTF-8"))?;
        let path = StateDirPath::new(&inside.join("/")).map_err(|why| refuse(&why))?;
        Ok(Self::locate(&root, &IndexLocation::StateDir(path)))
    }

    /// The database's path, for messages.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the database is reached without following a link, inside the
    /// repository's state directory.
    pub fn is_confined(&self) -> bool {
        self.confined.is_some()
    }

    /// Whether the database exists.
    ///
    /// # Errors
    ///
    /// For a database inside the state directory: a link, or something other
    /// than a directory, on the way, or something other than a regular file
    /// at its name; or a directory cannot be read.
    pub fn exists(&self) -> Result<bool> {
        let Some(confined) = &self.confined else {
            return Ok(self.path.exists());
        };
        let Some(dir) = confined.walk(&self.path, false)? else {
            return Ok(false);
        };
        confined.check_database(&self.path, &dir)
    }

    /// Remove the database (`ah search reindex --rebuild`), returning whether
    /// there was one. For a database inside the state directory, the entry of
    /// the directory it is reached through is removed, and nothing a link
    /// names.
    ///
    /// # Errors
    ///
    /// As [`IndexDb::exists`], or the file cannot be removed.
    pub fn remove(&self) -> Result<bool> {
        let Some(confined) = &self.confined else {
            if !self.path.exists() {
                return Ok(false);
            }
            std::fs::remove_file(&self.path)?;
            return Ok(true);
        };
        let Some(dir) = confined.walk(&self.path, false)? else {
            return Ok(false);
        };
        if !confined.check_database(&self.path, &dir)? {
            return Ok(false);
        }
        dir.remove_file(&confined.name)?;
        Ok(true)
    }

    /// Open the index, creating the database and the directories on the way
    /// when they do not exist. Inside the state directory, a rollback journal
    /// beside the database is removed first (see the module documentation).
    ///
    /// # Errors
    ///
    /// As [`IndexDb::exists`], also for a link where SQLite keeps a side file
    /// (`-wal`, `-shm`, `-journal`), or the database cannot be created or
    /// opened ([`SqliteSemanticIndex::open`]).
    pub async fn open(&self) -> Result<SqliteSemanticIndex> {
        let Some(confined) = &self.confined else {
            if let Some(parent) = self.path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            return SqliteSemanticIndex::open(&self.path).await;
        };
        let name = confined.prepare(&self.path)?;
        SqliteSemanticIndex::open_no_follow(&name).await
    }

    /// Open the index for reading only: what a process that does not own the
    /// index runs, such as the daemon's [`crate::query_index`] of a workspace
    /// an agent can write. Nothing is created, written or removed. Inside
    /// the state directory the database is found as [`IndexDb::exists`]
    /// finds it, and a link where SQLite keeps a side file is refused. A
    /// rollback journal beside the database, wherever it is, is refused
    /// too: it is neither removed nor played back (see the module
    /// documentation). SQLite then reads the database `mode=ro`, without
    /// switching it to WAL or giving it a table, and without creating,
    /// writing or removing a file beside it
    /// ([`SqliteSemanticIndex::open_read_only`]).
    ///
    /// # Errors
    ///
    /// As [`IndexDb::exists`]; [`SemanticIndexError::IndexNotFound`] when
    /// there is no database; a link where SQLite keeps a side file, or a
    /// rollback journal beside the database; or the database cannot be read,
    /// or its schema is not [`crate::SCHEMA_VERSION`].
    pub async fn open_read_only(&self) -> Result<SqliteSemanticIndex> {
        let (name, how) = match &self.confined {
            Some(confined) => confined.inspect(&self.path)?,
            None => inspect_as_written(&self.path)?,
        };
        SqliteSemanticIndex::open_read_only(&name, how, self.confined.is_some()).await
    }
}

/// [`IndexDb::open_read_only`]'s checks of a database used as written,
/// links followed: the name SQLite is to open and how.
fn inspect_as_written(path: &Path) -> Result<(PathBuf, ReadOnlyOpen)> {
    let file = match open_regular(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Err(SemanticIndexError::IndexNotFound(
                path.display().to_string(),
            ));
        }
        Err(e) => return Err(e.into()),
    };
    // `symlink_metadata`: a dangling link is still a name SQLite would use.
    let beside = |suffix: &str| {
        let mut name = path.as_os_str().to_os_string();
        name.push(suffix);
        let name = PathBuf::from(name);
        std::fs::symlink_metadata(&name).is_ok().then_some(name)
    };
    if let Some(journal) = beside(JOURNAL_SUFFIX) {
        return Err(journal_refusal(path, &journal));
    }
    let header = Header::read(file).map_err(|e| {
        SemanticIndexError::Other(format!(
            "refusing the semantic index {}: {e}",
            path.display()
        ))
    })?;
    Ok((
        std::path::absolute(path)?,
        header.read_only_open(beside(WAL_SUFFIX).is_some()),
    ))
}

/// `path` opened for reading, links followed; on Unix without blocking on a
/// FIFO, which [`Header::read`] then refuses.
fn open_regular(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NONBLOCK);
    }
    options.open(path)
}

impl Confined {
    /// The directory holding the database, reached from the root through
    /// [`Confined::dirs`] without following a link. A missing directory is
    /// made when `create`, and otherwise means there is no database
    /// (`Ok(None)`).
    fn walk(&self, shown: &Path, create: bool) -> Result<Option<sys::Dir>> {
        let mut dir = sys::Dir::open_root(&self.root)?;
        let mut reached = PathBuf::new();
        for name in &self.dirs {
            reached.push(name);
            match dir.kind(name)? {
                Some(Kind::Dir) => {}
                None if create => match dir.make_dir(name) {
                    // A directory made meanwhile is checked by the open below.
                    Ok(()) => {}
                    Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(e.into()),
                },
                None => return Ok(None),
                Some(other) => return Err(refusal(shown, &reached, other)),
            }
            dir = dir.open_dir(name).map_err(|e| {
                // A link put in its place since `kind`: `ELOOP` or `ENOTDIR`.
                SemanticIndexError::Other(format!(
                    "refusing the semantic index {}: {} cannot be opened as a directory \
                     without following a link: {e}",
                    shown.display(),
                    reached.display()
                ))
            })?;
        }
        Ok(Some(dir))
    }

    /// Whether the database exists in `dir`, refusing anything but a regular
    /// file at its name.
    fn check_database(&self, shown: &Path, dir: &sys::Dir) -> Result<bool> {
        match dir.kind(&self.name)? {
            None => Ok(false),
            Some(Kind::File) => Ok(true),
            Some(other) => Err(refusal(shown, &self.relative(&self.name), other)),
        }
    }

    /// Make the directories, check the database and its side files, remove a
    /// rollback journal, and create the database when it does not exist: the
    /// name SQLite is to open, which has no link in it when nothing was
    /// swapped meanwhile.
    fn prepare(&self, shown: &Path) -> Result<PathBuf> {
        let dir = self.walk(shown, true)?.ok_or_else(|| {
            SemanticIndexError::Other(format!(
                "the directory of the semantic index {} could not be made",
                shown.display()
            ))
        })?;
        let exists = self.check_database(shown, &dir)?;
        // Played back before the database is read, a journal could name any
        // file for SQLite to delete (see the module documentation).
        if self.side_files(shown, &dir)?.journal {
            match dir.remove_file(&self.side_name(JOURNAL_SUFFIX)) {
                Ok(()) => {}
                // Its own transaction's end removed it meanwhile.
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        // An existing database is left to SQLite, which opens it for reading
        // only when the user cannot write it.
        if !exists {
            dir.create_file(&self.name).map_err(|e| {
                SemanticIndexError::Other(format!(
                    "refusing the semantic index {}: it cannot be created as a regular file \
                     without following a link: {e}",
                    shown.display()
                ))
            })?;
        }
        self.sqlite_name()
    }

    /// Check the database and the files beside it for a read
    /// ([`IndexDb::open_read_only`]), creating, writing and removing
    /// nothing: the name SQLite is to open, and how.
    fn inspect(&self, shown: &Path) -> Result<(PathBuf, ReadOnlyOpen)> {
        let not_found = || SemanticIndexError::IndexNotFound(shown.display().to_string());
        let dir = match self.walk(shown, false) {
            Ok(Some(dir)) => dir,
            Ok(None) => return Err(not_found()),
            // No repository at the root either.
            Err(SemanticIndexError::Io(e)) if e.kind() == ErrorKind::NotFound => {
                return Err(not_found());
            }
            Err(e) => return Err(e),
        };
        if !self.check_database(shown, &dir)? {
            return Err(not_found());
        }
        let side = self.side_files(shown, &dir)?;
        if side.journal {
            return Err(journal_refusal(
                shown,
                &self.relative(&self.side_name(JOURNAL_SUFFIX)),
            ));
        }
        let header = dir.open_file(&self.name).and_then(Header::read).map_err(|e| {
            // Something put in its place since `check_database`.
            SemanticIndexError::Other(format!(
                "refusing the semantic index {}: it cannot be read as a regular file without \
                 following a link: {e}",
                shown.display()
            ))
        })?;
        Ok((self.sqlite_name()?, header.read_only_open(side.wal)))
    }

    /// Which of the files SQLite keeps beside the database are in `dir`,
    /// refusing anything but a regular file at their names.
    fn side_files(&self, shown: &Path, dir: &sys::Dir) -> Result<SideFiles> {
        let mut found = SideFiles::default();
        for suffix in SIDE_FILE_SUFFIXES {
            let side = self.side_name(suffix);
            match dir.kind(&side)? {
                None => {}
                Some(Kind::File) => {
                    found.wal |= suffix == WAL_SUFFIX;
                    found.journal |= suffix == JOURNAL_SUFFIX;
                }
                Some(other) => return Err(refusal(shown, &self.relative(&side), other)),
            }
        }
        Ok(found)
    }

    /// The name of the file SQLite keeps beside the database with `suffix`.
    fn side_name(&self, suffix: &str) -> String {
        format!("{}{suffix}", self.name)
    }

    /// The name SQLite is given for the database, which has no link in it
    /// when nothing was swapped since the checks.
    fn sqlite_name(&self) -> Result<PathBuf> {
        let mut name = sqlite_root(&self.root)?;
        name.extend(&self.dirs);
        name.push(&self.name);
        Ok(name)
    }

    /// `name` in the database's directory, relative to the repository root.
    fn relative(&self, name: &str) -> PathBuf {
        let mut path: PathBuf = self.dirs.iter().collect();
        path.push(name);
        path
    }
}

/// The repository root as SQLite is to be given it. With
/// `SQLITE_OPEN_NOFOLLOW` SQLite refuses a link anywhere in the name, the
/// root's own path included, so on Unix it is the canonical path: the root is
/// the caller's, and a link in its path (macOS's `/tmp`) is followed here.
fn sqlite_root(root: &Path) -> Result<PathBuf> {
    #[cfg(unix)]
    {
        Ok(std::fs::canonicalize(root)?)
    }
    #[cfg(not(unix))]
    {
        Ok(root.to_path_buf())
    }
}

/// The error for the rollback journal `journal` beside the database `shown`
/// when it is to be read: SQLite would play the journal back, or delete it,
/// and a journal can name any file as its super-journal for SQLite to delete
/// (see the module documentation).
fn journal_refusal(shown: &Path, journal: &Path) -> SemanticIndexError {
    SemanticIndexError::Other(format!(
        "refusing to read the semantic index {}: the rollback journal {} is beside it, and a \
         read neither plays a journal back nor removes it; `ah search` in the repository \
         removes it",
        shown.display(),
        journal.display()
    ))
}

/// The error for `what` found at `at` on the way to the database `shown`.
fn refusal(shown: &Path, at: &Path, what: Kind) -> SemanticIndexError {
    SemanticIndexError::Other(format!(
        "refusing the semantic index {}: {} is {}; a repository's index is reached only \
         through directories inside its state directory, never through a link",
        shown.display(),
        at.display(),
        what.describe()
    ))
}

#[cfg(unix)]
mod sys {
    //! Descriptor-relative calls, each on one name of an open directory and
    //! never following a link at it: `openat(2)` with `O_NOFOLLOW`,
    //! `fstatat(2)` with `AT_SYMLINK_NOFOLLOW`, `mkdirat(2)` and `unlinkat(2)`
    //! (<https://man7.org/linux/man-pages/man2/openat.2.html>).

    use super::Kind;
    use std::ffi::CString;
    use std::io;
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
    use std::os::unix::fs::OpenOptionsExt as _;
    use std::path::Path;

    /// An open directory.
    pub(super) struct Dir(OwnedFd);

    /// The mode of a database this creates: SQLite's own for a new database
    /// (`SQLITE_DEFAULT_FILE_PERMISSIONS`), before the umask.
    const DATABASE_MODE: libc::c_uint = 0o644;

    /// `name` as the C string the calls take.
    fn c_name(name: &str) -> io::Result<CString> {
        CString::new(name)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a name with a NUL byte"))
    }

    /// The result of a call that returns 0 or -1 with `errno`.
    fn check(rc: libc::c_int) -> io::Result<()> {
        if rc == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    impl Dir {
        /// The directory `path`, links in `path` itself followed: it is the
        /// caller's (the repository root).
        pub(super) fn open_root(path: &Path) -> io::Result<Self> {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY)
                .open(path)?;
            Ok(Self(file.into()))
        }

        /// The descriptor `openat(2)` returns for `name` with `flags`.
        fn open_at(&self, name: &str, flags: libc::c_int) -> io::Result<OwnedFd> {
            let name = c_name(name)?;
            // SAFETY: `self.0` is an open descriptor and `name` a
            // NUL-terminated string, both alive for the call. The mode is
            // read only with `O_CREAT`, and passed as the `unsigned int` the
            // variadic call promotes it to.
            let fd = unsafe {
                libc::openat(
                    self.0.as_raw_fd(),
                    name.as_ptr(),
                    flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    DATABASE_MODE,
                )
            };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `fd` was just returned by `openat`, and nothing else
            // owns it.
            Ok(unsafe { OwnedFd::from_raw_fd(fd) })
        }

        /// What `name` is, not following a link at it; `None` when there is
        /// nothing by that name.
        pub(super) fn kind(&self, name: &str) -> io::Result<Option<Kind>> {
            let c = c_name(name)?;
            let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
            // SAFETY: as in `open_at`; `stat` is valid for writing one
            // `struct stat`.
            let rc = unsafe {
                libc::fstatat(
                    self.0.as_raw_fd(),
                    c.as_ptr(),
                    stat.as_mut_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if let Err(e) = check(rc) {
                return if e.kind() == io::ErrorKind::NotFound {
                    Ok(None)
                } else {
                    Err(e)
                };
            }
            // SAFETY: `fstatat` returned 0, so it filled `stat`.
            let mode = unsafe { stat.assume_init() }.st_mode & libc::S_IFMT;
            Ok(Some(match mode {
                libc::S_IFDIR => Kind::Dir,
                libc::S_IFREG => Kind::File,
                libc::S_IFLNK => Kind::Link,
                _ => Kind::Other,
            }))
        }

        /// The directory `name`. A link there fails (`ELOOP`, or `ENOTDIR`
        /// with `O_DIRECTORY`), whatever it points at.
        pub(super) fn open_dir(&self, name: &str) -> io::Result<Self> {
            self.open_at(name, libc::O_RDONLY | libc::O_DIRECTORY).map(Self)
        }

        /// Make the directory `name`, with the mode `create_dir_all` uses.
        pub(super) fn make_dir(&self, name: &str) -> io::Result<()> {
            let name = c_name(name)?;
            // SAFETY: as in `open_at`.
            check(unsafe { libc::mkdirat(self.0.as_raw_fd(), name.as_ptr(), 0o777) })
        }

        /// Create the regular file `name` when there is nothing by that name,
        /// with SQLite's mode for a new database, and leave an existing
        /// regular file as it is. A link, or something swapped in that is not
        /// a regular file, is refused.
        pub(super) fn create_file(&self, name: &str) -> io::Result<()> {
            // `O_NONBLOCK`: a FIFO swapped in fails the check below instead of
            // blocking the open.
            let fd = self.open_at(name, libc::O_RDWR | libc::O_CREAT | libc::O_NONBLOCK)?;
            if std::fs::File::from(fd).metadata()?.is_file() {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "it is not a regular file",
                ))
            }
        }

        /// Remove the entry `name` (`unlinkat(2)` without `AT_REMOVEDIR`):
        /// a link would be removed itself, never what it names.
        pub(super) fn remove_file(&self, name: &str) -> io::Result<()> {
            let name = c_name(name)?;
            // SAFETY: as in `open_at`.
            check(unsafe { libc::unlinkat(self.0.as_raw_fd(), name.as_ptr(), 0) })
        }

        /// The file `name`, opened for reading. A link there fails
        /// (`ELOOP`); `O_NONBLOCK`, so that a FIFO swapped in does not block
        /// the open, which the caller's check of the file's type then refuses.
        pub(super) fn open_file(&self, name: &str) -> io::Result<std::fs::File> {
            self.open_at(name, libc::O_RDONLY | libc::O_NONBLOCK).map(std::fs::File::from)
        }
    }
}

#[cfg(not(unix))]
mod sys {
    //! The same operations by path, for platforms without the
    //! descriptor-relative calls (Windows): each name is checked without
    //! following a link (`symlink_metadata`, which reports a symbolic link
    //! or a junction as a link) just before it is used.

    use super::Kind;
    use std::io;
    use std::path::{Path, PathBuf};

    /// A directory, by its path.
    pub(super) struct Dir(PathBuf);

    fn not_a_directory() -> io::Error {
        io::Error::new(io::ErrorKind::InvalidInput, "it is not a directory")
    }

    impl Dir {
        pub(super) fn open_root(path: &Path) -> io::Result<Self> {
            if std::fs::metadata(path)?.is_dir() {
                Ok(Self(path.to_path_buf()))
            } else {
                Err(not_a_directory())
            }
        }

        pub(super) fn kind(&self, name: &str) -> io::Result<Option<Kind>> {
            match std::fs::symlink_metadata(self.0.join(name)) {
                Ok(metadata) => {
                    let kind = metadata.file_type();
                    Ok(Some(if kind.is_symlink() {
                        Kind::Link
                    } else if kind.is_dir() {
                        Kind::Dir
                    } else if kind.is_file() {
                        Kind::File
                    } else {
                        Kind::Other
                    }))
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e),
            }
        }

        pub(super) fn open_dir(&self, name: &str) -> io::Result<Self> {
            match self.kind(name)? {
                Some(Kind::Dir) => Ok(Self(self.0.join(name))),
                _ => Err(not_a_directory()),
            }
        }

        pub(super) fn make_dir(&self, name: &str) -> io::Result<()> {
            std::fs::create_dir(self.0.join(name))
        }

        pub(super) fn create_file(&self, name: &str) -> io::Result<()> {
            match self.kind(name)? {
                None | Some(Kind::File) => {}
                Some(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "it is not a regular file",
                    ));
                }
            }
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(self.0.join(name))
                .map(drop)
        }

        pub(super) fn remove_file(&self, name: &str) -> io::Result<()> {
            std::fs::remove_file(self.0.join(name))
        }

        pub(super) fn open_file(&self, name: &str) -> io::Result<std::fs::File> {
            match self.kind(name)? {
                Some(Kind::File) => std::fs::File::open(self.0.join(name)),
                _ => Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "it is not a regular file",
                )),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DocType, DocumentMeta, SemanticIndex as _};

    fn document(id: &str) -> DocumentMeta {
        DocumentMeta {
            id: id.into(),
            source_path: id.into(),
            doc_type: DocType::Spec,
            title: id.into(),
            last_modified: "2026-12-11T00:00:00Z".into(),
            tags: Vec::new(),
        }
    }

    /// A closed index with one document at `db`, as `ah search` leaves one.
    async fn index_with_a_document(db: &IndexDb) {
        let index = db.open().await.unwrap();
        index
            .index_document(
                &document("specs/Harbour.md"),
                "# Harbour\n\nBoats moor at numbered berths.\n",
            )
            .await
            .unwrap();
    }

    /// The names in `dir`.
    fn names(dir: &Path) -> Vec<std::ffi::OsString> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_joined_path_is_split_at_its_last_state_directory() {
        for (path, root, inside) in [
            ("/w/.ah/semantic-index.db", "/w", ".ah/semantic-index.db"),
            ("/w/.ah/indexes/docs.db", "/w", ".ah/indexes/docs.db"),
            // A workspace inside another one's state directory (a worktree)
            // is its own root.
            (
                "/w/.ah/worktrees/t/.ah/semantic-index.db",
                "/w/.ah/worktrees/t",
                ".ah/semantic-index.db",
            ),
            (".ah/semantic-index.db", ".", ".ah/semantic-index.db"),
        ] {
            let db = IndexDb::from_joined_path(Path::new(path)).unwrap();
            let confined = db.confined.as_ref().expect("reached without following a link");
            assert_eq!(confined.root, Path::new(root), "{path}");
            let mut found: PathBuf = confined.dirs.iter().collect();
            found.push(&confined.name);
            assert_eq!(found, Path::new(inside), "{path}");
        }
    }

    #[test]
    fn a_joined_path_outside_a_state_directory_is_refused() {
        for (path, reason) in [
            (
                "/w/semantic-index.db",
                "not inside a workspace's state directory",
            ),
            (
                "/w/.ahx/semantic-index.db",
                "not inside a workspace's state directory",
            ),
            ("/w/.ah", "names no file inside"),
            ("/w/.ah/../.ah/semantic-index.db", "a `..` in its path"),
            ("/w/.ah/x/../semantic-index.db", "a `..` in its path"),
            ("/w/.ah/C:semantic-index.db", "not a plain file name"),
        ] {
            let error = IndexDb::from_joined_path(Path::new(path)).unwrap_err().to_string();
            assert!(error.contains(reason), "{path}: {error}");
        }
    }

    /// Which files beside the database SQLite may look at follows from the
    /// file's length and header and from whether a `-wal` is there
    /// ([`ReadOnlyOpen`]).
    #[test]
    fn the_read_is_picked_from_what_is_beside_the_database() {
        let header = |len, wal_mode| Header { len, wal_mode };
        for (len, wal_mode, wal, how) in [
            (0, false, false, ReadOnlyOpen::Immutable),
            (0, false, true, ReadOnlyOpen::Immutable),
            (4096, true, true, ReadOnlyOpen::ReadOnlyShm),
            (4096, false, true, ReadOnlyOpen::ReadOnlyShm),
            (4096, true, false, ReadOnlyOpen::Immutable),
            (4096, false, false, ReadOnlyOpen::Plain),
        ] {
            assert_eq!(
                header(len, wal_mode).read_only_open(wal),
                how,
                "length {len}, WAL header {wal_mode}, -wal {wal}"
            );
        }
    }

    /// What `ah voice correct` reads: the vocabulary of the repository's
    /// index, read without writing the file or leaving one beside it; the
    /// index refuses a write.
    #[tokio::test]
    async fn the_vocabulary_is_read_without_writing() {
        let dir = tempfile::tempdir().unwrap();
        let db = IndexDb::locate(dir.path(), &IndexLocation::default());
        index_with_a_document(&db).await;
        let state_dir = dir.path().join(".ah");
        let (bytes, listing) = (std::fs::read(db.path()).unwrap(), names(&state_dir));
        let index = db.open_read_only().await.unwrap();
        assert!(index.vocabulary().await.unwrap().contains(&"berths".to_string()));
        assert!(
            index.index_document(&document("specs/Tides.md"), "# Tides\n").await.is_err(),
            "a read-only index refuses a write"
        );
        drop(index);
        assert_eq!(std::fs::read(db.path()).unwrap(), bytes);
        assert_eq!(names(&state_dir), listing);
    }

    /// A workspace inside another one's state directory, reached through a
    /// link of the user's, is its own root: the link is before the last
    /// `.ah`, the caller's, and is followed.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_workspace_below_a_state_directory_is_read_through_its_root() {
        let dir = tempfile::tempdir().unwrap();
        let checkout = dir.path().join("checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        index_with_a_document(&IndexDb::locate(&checkout, &IndexLocation::default())).await;
        let worktrees = dir.path().join("repo/.ah/worktrees");
        std::fs::create_dir_all(&worktrees).unwrap();
        std::os::unix::fs::symlink(&checkout, worktrees.join("task")).unwrap();
        let joined = worktrees.join("task/.ah/semantic-index.db");
        let index = IndexDb::from_joined_path(&joined).unwrap().open_read_only().await.unwrap();
        assert_eq!(index.document_count().await.unwrap(), 1);
    }

    /// A database used as written is read the same way, links followed: a
    /// rollback journal beside it is refused and left as it is, and a
    /// database that is not there is not created.
    #[tokio::test]
    async fn an_index_used_as_written_is_only_read() {
        let dir = tempfile::tempdir().unwrap();
        let db = IndexDb::at(dir.path().join("user.db"));
        index_with_a_document(&db).await;
        let index = db.open_read_only().await.unwrap();
        assert_eq!(index.document_count().await.unwrap(), 1);
        drop(index);

        let journal = dir.path().join("user.db-journal");
        std::fs::write(&journal, b"planted").unwrap();
        let error = db.open_read_only().await.err().expect("refused").to_string();
        assert!(error.contains("user.db-journal"), "{error}");
        assert_eq!(std::fs::read(&journal).unwrap(), b"planted");

        let missing = IndexDb::at(dir.path().join("missing.db"));
        assert!(matches!(
            missing.open_read_only().await,
            Err(SemanticIndexError::IndexNotFound(_))
        ));
        assert!(!missing.path().exists());
    }
}
