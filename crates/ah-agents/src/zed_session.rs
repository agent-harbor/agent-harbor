// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Zed's agent threads: where they are, and how many. Not converted.
//!
//! Zed's agent panel keeps its threads in `<Zed data dir>/threads/threads.db`
//! (`ThreadsDatabase` in `crates/agent/src/db.rs`,
//! <https://github.com/zed-industries/zed/blob/main/crates/agent/src/db.rs>):
//! a SQLite table `threads(id, summary, updated_at, data_type, data, …)`
//! whose `data` is a `DbThread` serialized as JSON, zstd-compressed when
//! `data_type` is `zstd`. Before that store, the threads were in an LMDB
//! environment, `threads/threads-db.1.mdb/` (`data.mdb`, `lock.mdb`), and
//! the older text threads (assistant contexts) are `*.zed.json` documents
//! in `conversations/` (under the config directory on macOS, the data
//! directory elsewhere, as Zed's `paths::prompts_dir` still places its
//! sibling). The data directory is `~/Library/Application Support/Zed`
//! (macOS), `$XDG_DATA_HOME/zed` (Linux, default `~/.local/share/zed`) or
//! `%LOCALAPPDATA%\Zed` (Windows); `crates/paths/src/paths.rs`.
//!
//! **Agent Harbor does not convert Zed threads.** `DbThread` is a large,
//! fast-moving schema (messages with user, agent and resume variants, tool
//! results keyed by call, token usage, sandbox grants, a model, a profile,
//! and an upgrade path from the legacy `SerializedThread` versions), it is
//! compressed with zstd, the LMDB generation needs an LMDB reader, and no
//! audited host holds a Zed thread to check a reader against (the m4 store
//! has an empty `threads` table and an empty LMDB environment). The audit
//! (`ah session-file audit --agents zed`) still finds every Zed store and
//! counts what it holds, so that a host with Zed threads shows them as
//! skipped rather than not at all: each thread row as
//! `unsupported-format:zed-agent-thread`, each LMDB environment and text
//! thread as `unsupported-format:<kind>` ([`ZedStoreFile::unsupported_format`]).
//! `docs/research/Zed-Agent-Thread-Format.md` records the decision.

use std::path::{Path, PathBuf};

/// Zed's name as an [`ah_core::observed_events::AgentType::Unknown`] agent:
/// Agent Harbor knows where Zed keeps its threads but reads none, so Zed is
/// no [`ah_core::observed_events::AgentType`] of its own.
pub const AGENT_NAME: &str = "zed";

/// A file of Zed's agent stores, by name and place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ZedStoreFile {
    /// `threads/threads.db`: the agent threads, one row each.
    ThreadsDatabase,
    /// `threads/threads.db-wal`, `-shm` or `-journal`: SQLite's companions
    /// of the threads database, read with it.
    ThreadsDatabaseCompanion,
    /// `threads/threads-db.<n>.mdb/data.mdb`: the LMDB generation of the
    /// thread store.
    LegacyThreadsLmdb,
    /// `threads/threads-db.<n>.mdb/lock.mdb`: LMDB's lock file.
    LmdbLock,
    /// `conversations/*.zed.json`: a text thread (assistant context).
    TextThread,
}

impl ZedStoreFile {
    /// What `path` is, or `None` when it is no file of Zed's agent stores.
    /// Structural; the file is never opened.
    pub fn of_path(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_str()?;
        let parent = |levels: usize| {
            path.ancestors()
                .nth(levels)
                .and_then(Path::file_name)
                .and_then(|name| name.to_str())
        };
        let in_lmdb = parent(1)
            .is_some_and(|dir| dir.starts_with("threads-db.") && dir.ends_with(".mdb"))
            && parent(2) == Some("threads");
        match name {
            "threads.db" if parent(1) == Some("threads") => Some(Self::ThreadsDatabase),
            "threads.db-wal" | "threads.db-shm" | "threads.db-journal"
                if parent(1) == Some("threads") =>
            {
                Some(Self::ThreadsDatabaseCompanion)
            }
            "data.mdb" if in_lmdb => Some(Self::LegacyThreadsLmdb),
            "lock.mdb" if in_lmdb => Some(Self::LmdbLock),
            _ if name.ends_with(".zed.json") && parent(1) == Some("conversations") => {
                Some(Self::TextThread)
            }
            _ => None,
        }
    }

    /// The `unsupported-format:<kind>` kind a session this file holds is
    /// counted under; `None` for a file that holds no session of its own
    /// (a companion or a lock file, counted by extension only).
    pub fn unsupported_format(self) -> Option<&'static str> {
        match self {
            Self::ThreadsDatabase => Some("zed-agent-thread"),
            Self::LegacyThreadsLmdb => Some("zed-lmdb-thread-store"),
            Self::TextThread => Some("zed-text-thread"),
            Self::ThreadsDatabaseCompanion | Self::LmdbLock => None,
        }
    }
}

/// Why the threads of a `threads.db` could not be counted.
#[derive(Debug, thiserror::Error)]
pub enum ZedStoreError {
    #[error("cannot open Zed thread store {}: {source}", .path.display())]
    Open {
        path: PathBuf,
        source: Box<ah_foreign_sqlite::ForeignSqliteError>,
    },
    #[error("cannot count the threads of Zed thread store {}: {source}", .path.display())]
    Query {
        path: PathBuf,
        source: rusqlite::Error,
    },
}

/// The number of threads of the `threads.db` at `path`. The database is
/// opened read-only, creating and writing no file beside it
/// (`ah_foreign_sqlite::ForeignOpenMode::NoSideFiles`); nothing but the row
/// count is read.
///
/// # Errors
///
/// [`ZedStoreError`] when the store cannot be opened or has no `threads`
/// table.
pub fn count_threads(path: &Path) -> Result<u64, ZedStoreError> {
    let options = ah_foreign_sqlite::ForeignOpenOptions::new()
        .checking_tables(&["threads"])
        .without_side_files();
    let conn = ah_foreign_sqlite::open_foreign_sqlite(path, options).map_err(|source| {
        ZedStoreError::Open {
            path: path.to_path_buf(),
            source: Box::new(source),
        }
    })?;
    let count: i64 =
        conn.query_row("SELECT COUNT(*) FROM threads", [], |row| row.get(0))
            .map_err(|source| ZedStoreError::Query {
                path: path.to_path_buf(),
                source,
            })?;
    Ok(u64::try_from(count).unwrap_or_default())
}

/// The directories of a home holding Zed's agent stores: the data
/// directory's `threads/` and `conversations/` on every platform, and the
/// macOS config directory's `conversations/` (see the module docs). `env`
/// looks a variable up (`XDG_DATA_HOME`, `XDG_CONFIG_HOME`, `LOCALAPPDATA`).
pub fn store_dirs(home: &Path, env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let set = |name: &str| env(name).filter(|value| !value.trim().is_empty()).map(PathBuf::from);
    let data_dirs = [
        home.join("Library/Application Support/Zed"),
        set("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share")).join("zed"),
        set("LOCALAPPDATA")
            .unwrap_or_else(|| home.join("AppData").join("Local"))
            .join("Zed"),
    ];
    let mut dirs: Vec<PathBuf> = data_dirs
        .iter()
        .flat_map(|data| [data.join("threads"), data.join("conversations")])
        .collect();
    dirs.push(
        set("XDG_CONFIG_HOME")
            .unwrap_or_else(|| home.join(".config"))
            .join("zed/conversations"),
    );
    dirs.dedup();
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_files_follow_zeds_layouts() {
        let cases = [
            ("/z/threads/threads.db", Some(ZedStoreFile::ThreadsDatabase)),
            (
                "/z/threads/threads.db-wal",
                Some(ZedStoreFile::ThreadsDatabaseCompanion),
            ),
            (
                "/z/threads/threads-db.1.mdb/data.mdb",
                Some(ZedStoreFile::LegacyThreadsLmdb),
            ),
            (
                "/z/threads/threads-db.1.mdb/lock.mdb",
                Some(ZedStoreFile::LmdbLock),
            ),
            (
                "/c/conversations/Plan - 1.zed.json",
                Some(ZedStoreFile::TextThread),
            ),
            ("/z/db/0-stable/db.sqlite", None),
            ("/z/threads/other.db", None),
        ];
        for (path, expected) in cases {
            assert_eq!(ZedStoreFile::of_path(Path::new(path)), expected, "{path}");
        }
        assert_eq!(
            ZedStoreFile::ThreadsDatabase.unsupported_format(),
            Some("zed-agent-thread")
        );
        assert_eq!(ZedStoreFile::LmdbLock.unsupported_format(), None);
    }

    #[test]
    fn threads_are_counted_without_creating_side_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let threads = dir.path().join("threads");
        std::fs::create_dir_all(&threads).expect("mkdir");
        let path = threads.join("threads.db");
        {
            let conn = rusqlite::Connection::open(&path).expect("create");
            conn.execute_batch(
                "CREATE TABLE threads (id TEXT PRIMARY KEY, summary TEXT NOT NULL, \
                 updated_at TEXT NOT NULL, data_type TEXT NOT NULL, data BLOB NOT NULL);\
                 INSERT INTO threads VALUES ('t1', 'Synthetic', '2026-01-01T00:00:00Z', 'json', x'7b7d');\
                 INSERT INTO threads VALUES ('t2', 'Synthetic', '2026-01-01T00:00:00Z', 'zstd', x'00');",
            )
            .expect("fill");
        }
        let before: Vec<_> =
            std::fs::read_dir(&threads).expect("ls").flatten().map(|e| e.path()).collect();
        assert_eq!(count_threads(&path).expect("count"), 2);
        let after: Vec<_> =
            std::fs::read_dir(&threads).expect("ls").flatten().map(|e| e.path()).collect();
        assert_eq!(before, after);
    }
}
