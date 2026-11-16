// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test support for readers of foreign SQLite stores (feature
//! `test-support`): fixtures that put a WAL-mode store in each state its
//! directory can be found in, and an assertion that a read leaves the
//! directory exactly as it was.
//!
//! A read-only connection to a WAL-mode database creates the `-wal` and
//! `-shm` files when they are missing and writes the WAL index into an
//! existing `-shm` (<https://www.sqlite.org/wal.html#readonly>).
//! [`crate::ForeignOpenMode::NoSideFiles`] is the open that does neither.
//! Every crate that reads a store it does not own (a browser's cookie store,
//! an agent's session store) proves its reader uses that open with
//! [`assert_reads_leave_store_untouched`], which drives the reader over
//! every [`SideFileState`] and compares the directory before and after.
//!
//! This module is test code compiled into the library only under the
//! `test-support` feature, which only dev-dependencies enable. It panics on
//! any setup failure, as a test helper should.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use rusqlite::Connection;

/// Per-test log file: every test writes its full output to a unique file and
/// prints nothing on success; on failure, the path and size are printed so
/// the log can be opened without flooding the console (`AGENTS.md`, "Test
/// writing guidelines").
pub struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    /// A new log `<temp>/ah-foreign-sqlite-test-logs/<name>-<unique>.log`.
    pub fn new(name: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join("ah-foreign-sqlite-test-logs");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        let unique = format!(
            "{}-{nanos}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        let path = dir.join(format!("{name}-{unique}.log"));
        let file = File::create(&path).expect("create the test log file");
        Self { path, file }
    }

    /// Append one line.
    pub fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write the test log");
    }

    /// Where the log is.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// One file of a [`DirectorySnapshot`]: everything a write would change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileState {
    pub len: u64,
    pub modified: Option<SystemTime>,
    pub bytes: Vec<u8>,
}

/// Every regular file under a directory, recursively, by path relative to
/// it, with its size, modification time and bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectorySnapshot {
    pub files: BTreeMap<PathBuf, FileState>,
}

impl DirectorySnapshot {
    /// Snapshot `dir`.
    pub fn of(dir: &Path) -> Self {
        let mut files = BTreeMap::new();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(current) = pending.pop() {
            for entry in std::fs::read_dir(&current).expect("list a store directory") {
                let entry = entry.expect("a directory entry");
                let path = entry.path();
                let metadata = std::fs::symlink_metadata(&path).expect("stat a store file");
                if metadata.is_dir() {
                    pending.push(path);
                    continue;
                }
                let relative = path.strip_prefix(dir).expect("under the root").to_path_buf();
                files.insert(
                    relative,
                    FileState {
                        len: metadata.len(),
                        modified: metadata.modified().ok(),
                        bytes: std::fs::read(&path).expect("read a store file"),
                    },
                );
            }
        }
        Self { files }
    }

    /// Names and sizes, for a log; never content.
    pub fn describe(&self) -> String {
        self.files
            .iter()
            .map(|(name, state)| format!("{}={}", name.display(), state.len))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// How `after` differs from `self`: one line per file created, removed,
    /// resized, rewritten or touched. Empty when nothing changed.
    pub fn differences(&self, after: &Self) -> Vec<String> {
        let mut differences = Vec::new();
        for (name, before) in &self.files {
            match after.files.get(name) {
                None => differences.push(format!("removed {}", name.display())),
                Some(now) if now.len != before.len => differences.push(format!(
                    "resized {} from {} to {} bytes",
                    name.display(),
                    before.len,
                    now.len
                )),
                Some(now) if now.bytes != before.bytes => {
                    differences.push(format!("rewrote {}", name.display()))
                }
                Some(now) if now.modified != before.modified => {
                    differences.push(format!("touched {} (mtime changed)", name.display()))
                }
                Some(_) => {}
            }
        }
        for (name, now) in &after.files {
            if !self.files.contains_key(name) {
                differences.push(format!("created {} ({} bytes)", name.display(), now.len));
            }
        }
        differences
    }
}

/// `<path><suffix>`: the `-wal` or `-shm` file beside a database.
pub fn side_file(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Create a closed WAL-mode store at `path` (and its parent directories),
/// run `sql` on it (the reader's schema and rows), and close it. A closed WAL
/// database has no `-wal` or `-shm` file; that is asserted.
pub fn create_closed_wal_store(path: &Path, sql: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create the store's directory");
    }
    let connection = Connection::open(path).expect("create the store");
    let mode: String = connection
        .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
        .expect("set WAL mode");
    assert_eq!(mode, "wal", "the store is in WAL mode");
    connection.execute_batch(sql).expect("fill the store");
    drop(connection);
    for suffix in ["-wal", "-shm"] {
        assert!(
            !side_file(path, suffix).exists(),
            "a closed WAL store has no {suffix} file"
        );
    }
}

/// The state a WAL-mode store's directory is in when a reader opens it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SideFileState {
    /// The owner closed it: no `-wal`, no `-shm` (Firefox's `cookies.sqlite`
    /// after Firefox quit). A plain read-only open creates both.
    Closed,
    /// An empty `-wal` and `-shm` left behind. A plain read-only open writes
    /// the WAL index into the `-shm`.
    StrayEmptySideFiles,
    /// The files a writer leaves when it stops without closing: a committed
    /// frame only in the `-wal`, and that writer's `-shm`.
    CrashedWriter,
}

impl SideFileState {
    /// Every state, in the order [`assert_reads_leave_store_untouched`]
    /// drives them.
    pub const ALL: [Self; 3] = [Self::Closed, Self::StrayEmptySideFiles, Self::CrashedWriter];

    /// A short name, used as the state's directory name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::StrayEmptySideFiles => "stray-empty-side-files",
            Self::CrashedWriter => "crashed-writer",
        }
    }
}

/// Put the closed WAL store at `path` into `state`.
pub fn leave_side_files(path: &Path, state: SideFileState) {
    match state {
        SideFileState::Closed => {}
        SideFileState::StrayEmptySideFiles => {
            std::fs::write(side_file(path, "-wal"), b"").expect("a stray -wal");
            std::fs::write(side_file(path, "-shm"), b"").expect("a stray -shm");
        }
        SideFileState::CrashedWriter => {
            // A writer with automatic checkpoints off commits a frame that is
            // only in the `-wal` (`user_version` changes page 1, so this needs
            // no knowledge of the reader's schema). The three files are
            // copied while it runs; closing it checkpoints and removes the
            // side files, and the copies then put back what a writer that died
            // leaves behind. The writer is in this process only while the
            // files are copied, never while the reader runs, so the reader
            // cannot share its `-shm` mapping.
            let writer = Connection::open(path).expect("the writer's connection");
            writer
                .query_row("PRAGMA wal_autocheckpoint=0", [], |_| Ok(()))
                .expect("turn off automatic checkpoints");
            writer
                .execute_batch("PRAGMA user_version = 7")
                .expect("commit a frame into the WAL");
            let copies: Vec<(PathBuf, Vec<u8>)> = ["", "-wal", "-shm"]
                .into_iter()
                .map(|suffix| {
                    let file = side_file(path, suffix);
                    let bytes = std::fs::read(&file).expect("copy a live store file");
                    (file, bytes)
                })
                .collect();
            drop(writer);
            for (file, bytes) in copies {
                std::fs::write(&file, bytes).expect("restore a crashed writer's file");
            }
            assert!(
                std::fs::metadata(side_file(path, "-wal")).expect("the -wal").len() > 0,
                "the crashed writer's -wal holds its frame"
            );
        }
    }
}

/// Drive `read` over a WAL-mode store in every [`SideFileState`] and assert
/// that each read leaves the store's tree exactly as it was: no file created
/// or removed, and no file's size, bytes or modification time changed.
///
/// For each state, a fresh directory `<root>/<state name>` is made, the store
/// is created at `<that directory>/<store>` with `sql` (the schema and rows
/// the reader needs), put into the state, and `read` is called with the
/// state's directory (the profile root the reader is pointed at). `read` must
/// itself assert that the read succeeded, so that a reader that fails before
/// opening the store cannot pass vacuously.
pub fn assert_reads_leave_store_untouched(
    root: &Path,
    store: &Path,
    sql: &str,
    log: &mut TestLog,
    mut read: impl FnMut(&Path),
) {
    assert!(
        store.is_relative(),
        "the store is named relative to its root"
    );
    let mut failures = Vec::new();
    for state in SideFileState::ALL {
        let case_root = root.join(state.name());
        let path = case_root.join(store);
        create_closed_wal_store(&path, sql);
        leave_side_files(&path, state);
        let before = DirectorySnapshot::of(&case_root);
        log.record(format!("{}: before: {}", state.name(), before.describe()));
        read(&case_root);
        let after = DirectorySnapshot::of(&case_root);
        log.record(format!("{}: after: {}", state.name(), after.describe()));
        let differences = before.differences(&after);
        for difference in &differences {
            log.record(format!("{}: {difference}", state.name()));
        }
        if !differences.is_empty() {
            failures.push(format!("{}: {}", state.name(), differences.join("; ")));
        }
    }
    assert!(
        failures.is_empty(),
        "reading the store changed its directory: {} (log: {})",
        failures.join(" | "),
        log.path().display()
    );
}
