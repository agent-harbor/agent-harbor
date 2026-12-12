// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Zed's agent threads and text threads, read as session records.
//!
//! `docs/research/Zed-Agent-Thread-Format.md` documents the formats; the
//! sources are Zed's (<https://github.com/zed-industries/zed>, read at
//! commit `9e84b066b55bc3609a30dd965075c12255b38b45`, 2026-10-22, and at the
//! commits named below). Zed keeps a thread in one of three places:
//!
//! | store | path (under Zed's data directory) | read by |
//! |-|-|-|
//! | thread database | `threads/threads.db` (many threads) | [`thread_db`] |
//! | legacy LMDB store | `threads/threads-db.1.mdb/data.mdb` (many threads) | [`lmdb`], [`read_session`] |
//! | text thread | `conversations/<title> - <n>.zed.json` | [`render::render_text_thread`] |
//!
//! - `threads.db` (`ThreadsDatabase` in `crates/agent/src/db.rs`) is a
//!   SQLite table `threads(id, summary, updated_at, data_type, data,
//!   parent_id, folder_paths, folder_paths_order, created_at)`; `data` is
//!   the thread's JSON (a `DbThread`, or a legacy `SerializedThread`),
//!   zstd-compressed when `data_type` is `zstd`, plain when `json`.
//! - Until 2025-06, the threads were values of the LMDB
//!   environment `threads/threads-db.1.mdb`: the named database `threads`,
//!   keyed by the thread id as bincode (a `u64` little-endian length, then
//!   the UTF-8 id), each value the legacy `SerializedThread` as JSON
//!   (`ThreadsDatabase` with `heed::types::SerdeBincode<ThreadId>`, Zed
//!   commit `81ff6f7a3c6f`, 2025-03-03). Zed commit `c874f1fa9d70`
//!   (2025-06-02, "Migrate thread storage to SQLite with zstd compression")
//!   copied them into `threads.db` on start and deleted the environment
//!   after a successful copy. Zed commit `3f1319162af7` (2025-10-17,
//!   "Remove agent1 code") removed that migration. So an environment can
//!   still hold threads that no Zed ever copied: one a migration failed on
//!   (it stops at the first thread that does not parse, keeping the
//!   directory), or one that a Zed newer than 2025-10-17 found first. Each
//!   of its threads is read here ([`lmdb`], a read-only parse: no LMDB
//!   library, no lock file); a thread whose id `threads.db` also holds is
//!   the migrated copy's original, and the audit counts it as a duplicate.
//! - `threads/threads-db.0.mdb` held the threads of Zed's first agent panel
//!   (2025-01 to 2025-03) as bincode, a schema with no field names; Zed
//!   abandoned it ("any threads created before now will be gone", commit
//!   `81ff6f7a3c6f`) and no Zed reads it. It is counted, not converted
//!   ([`ZedStoreFile::unsupported_format`]).
//! - Text threads (`SavedTextThread`, the "assistant context" editor) are
//!   JSON documents in `conversations/`: under the config directory
//!   (`~/.config/zed`) on macOS, the data directory elsewhere, or, when
//!   that does not exist, the state directory (`paths::text_threads_dir`).
//!   Zed removed text threads in 2026 (commit `76c6004b27e1`), leaving the
//!   files.
//!
//! The data directory is `~/Library/Application Support/Zed` (macOS),
//! `$XDG_DATA_HOME/zed` (Linux, default `~/.local/share/zed`) or
//! `%LOCALAPPDATA%\Zed` (Windows); the state directory `~/.local/state/Zed`
//! (macOS), `$XDG_STATE_HOME/zed` (Linux) or `%LOCALAPPDATA%\Zed` (Windows)
//! (`crates/paths/src/paths.rs`).
//!
//! Every store is only read: `threads.db` through `ah_foreign_sqlite` with
//! `ForeignOpenMode::NoSideFiles` (`specs/Fleet-Session-Archive.md` §6,
//! "Read-only on native stores"), the LMDB file and the text threads with
//! plain reads.

pub mod fixture;
pub mod lmdb;
pub mod render;
pub mod thread_db;

use std::collections::HashSet;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::session_watchers::rendered::RenderedRecord;
use crate::session_watchers::store_value_bounds::MAX_RECORD_VALUE_BYTES;
use crate::session_watchers::{JsonlFramingLimits, check_parse_cost, read_bounded_blocking};
pub use render::ThreadRow;

/// A file of Zed's agent stores, by name and place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ZedStoreFile {
    /// `threads/threads.db`: the agent threads, one row each.
    ThreadsDatabase,
    /// `threads/threads.db-wal`, `-shm` or `-journal`: SQLite's companions
    /// of the threads database, read with it.
    ThreadsDatabaseCompanion,
    /// `threads/threads-db.<n>.mdb/data.mdb` (`n` ≥ 1): the LMDB store of
    /// JSON threads that preceded `threads.db`.
    LegacyThreadsLmdb,
    /// `threads/threads-db.0.mdb/data.mdb`: the bincode threads Zed
    /// abandoned in 2025-03.
    BincodeThreadsLmdb,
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
        let lmdb_generation = parent(1)
            .filter(|_| parent(2) == Some("threads"))
            .and_then(|dir| dir.strip_prefix("threads-db.")?.strip_suffix(".mdb"))
            .and_then(|generation| generation.parse::<u32>().ok());
        match name {
            "threads.db" if parent(1) == Some("threads") => Some(Self::ThreadsDatabase),
            "threads.db-wal" | "threads.db-shm" | "threads.db-journal"
                if parent(1) == Some("threads") =>
            {
                Some(Self::ThreadsDatabaseCompanion)
            }
            "data.mdb" if lmdb_generation == Some(0) => Some(Self::BincodeThreadsLmdb),
            "data.mdb" if lmdb_generation.is_some() => Some(Self::LegacyThreadsLmdb),
            "lock.mdb" if lmdb_generation.is_some() => Some(Self::LmdbLock),
            _ if name.ends_with(".zed.json") && parent(1) == Some("conversations") => {
                Some(Self::TextThread)
            }
            _ => None,
        }
    }

    /// What the file at `path` is: by its name and place
    /// ([`Self::of_path`]), else, for a store copied elsewhere, by its first
    /// bytes (SQLite's header, LMDB's meta page) or a `.zed.json` name.
    pub fn of_file(path: &Path) -> Option<Self> {
        if let Some(kind) = Self::of_path(path) {
            return Some(kind);
        }
        let mut head = [0u8; 24];
        // Opened as a session file (SEC-681): a FIFO there cannot block it.
        let read = crate::session_watchers::open_session_file(path)
            .and_then(|mut file| file.read(&mut head))
            .ok()?;
        if read >= 16 && &head[..16] == b"SQLite format 3\0" {
            return Some(Self::ThreadsDatabase);
        }
        if read >= 20 && head[16..20] == 0xBEEF_C0DEu32.to_le_bytes() {
            return Some(Self::LegacyThreadsLmdb);
        }
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".zed.json"))
            .then_some(Self::TextThread)
    }

    /// Whether the file is a session source the reader converts.
    pub fn is_session_source(self) -> bool {
        matches!(
            self,
            Self::ThreadsDatabase | Self::LegacyThreadsLmdb | Self::TextThread
        )
    }

    /// Whether the file holds many threads, read one at a time by id.
    pub fn holds_many_threads(self) -> bool {
        matches!(self, Self::ThreadsDatabase | Self::LegacyThreadsLmdb)
    }

    /// The `unsupported-format:<kind>` kind a thread this file holds is
    /// counted under, for the one store that is counted and not converted
    /// (see the module docs); `None` for every other file.
    pub fn unsupported_format(self) -> Option<&'static str> {
        match self {
            Self::BincodeThreadsLmdb => Some("zed-bincode-thread"),
            _ => None,
        }
    }
}

/// Why a Zed store or thread could not be read.
#[derive(Debug, thiserror::Error)]
pub enum ZedError {
    #[error("cannot open Zed thread store {}: {source}", .path.display())]
    Open {
        path: PathBuf,
        source: Box<ah_foreign_sqlite::ForeignSqliteError>,
    },
    #[error("cannot query Zed thread store {}: {source}", .path.display())]
    Query {
        path: PathBuf,
        source: rusqlite::Error,
    },
    #[error(transparent)]
    Lmdb(#[from] lmdb::LmdbError),
    #[error("cannot read {}: {source}", .path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{} is no Zed thread store or text thread", .0.display())]
    NotAStore(PathBuf),
    #[error("Zed thread store {} holds no thread {id}", .path.display())]
    ThreadMissing { path: PathBuf, id: String },
    #[error("Zed thread store {} holds no thread", .0.display())]
    NoThread(PathBuf),
    #[error("Zed thread {id} has an unknown data type {data_type:?}")]
    DataType { id: String, data_type: String },
    #[error("cannot decompress Zed thread {id}: {source}")]
    Decompress { id: String, source: std::io::Error },
    #[error("Zed thread {id} is more than {limit} bytes long")]
    TooLarge { id: String, limit: u64 },
    /// A thread whose JSON would cost more memory to parse than a session
    /// watcher allows a record (SEC-681, [`check_parse_cost`]).
    #[error("Zed thread {id} is too costly to parse: {detail}")]
    TooCostly { id: String, detail: String },
    #[error("Zed thread {id} is not a JSON object: {detail}")]
    Json { id: String, detail: String },
}

impl ZedError {
    /// A short class for reports, without the path or id.
    pub fn class(&self) -> &'static str {
        match self {
            Self::Open { .. } => "open",
            Self::Query { .. } => "query",
            Self::Lmdb(error) => error.class(),
            Self::Io { .. } => "io",
            Self::NotAStore(_) => "not-a-store",
            Self::ThreadMissing { .. } => "thread-missing",
            Self::NoThread(_) => "no-thread",
            Self::DataType { .. } => "unknown-data-type",
            Self::Decompress { .. } => "zstd",
            Self::TooLarge { .. } => "too-large",
            Self::TooCostly { .. } => "too-costly",
            Self::Json { .. } => "not-json",
        }
    }
}

/// The most a thread may decompress to: as long as a record may be
/// ([`MAX_RECORD_VALUE_BYTES`], the cap on a `json` thread's stored value),
/// so that a few kilobytes of zstd cannot expand into hundreds of
/// megabytes before the parse-cost check sees them (SEC-681). A longer
/// thread is reported as too large, as an over-long JSONL record is.
const MAX_THREAD_BYTES: u64 = MAX_RECORD_VALUE_BYTES;

/// Parse a thread's stored bytes: zstd-compressed (`data_type` `zstd`) or
/// plain JSON (`json`, and every LMDB value).
pub(crate) fn decode_thread(id: &str, data_type: &str, data: &[u8]) -> Result<Value, ZedError> {
    let json = match data_type {
        "json" => data.to_vec(),
        "zstd" => {
            let decoder =
                zstd::stream::read::Decoder::new(data).map_err(|source| ZedError::Decompress {
                    id: id.to_string(),
                    source,
                })?;
            let mut out = Vec::new();
            decoder.take(MAX_THREAD_BYTES + 1).read_to_end(&mut out).map_err(|source| {
                ZedError::Decompress {
                    id: id.to_string(),
                    source,
                }
            })?;
            if out.len() as u64 > MAX_THREAD_BYTES {
                return Err(ZedError::TooLarge {
                    id: id.to_string(),
                    limit: MAX_THREAD_BYTES,
                });
            }
            out
        }
        other => {
            return Err(ZedError::DataType {
                id: id.to_string(),
                data_type: other.to_string(),
            });
        }
    };
    // A thread is one JSON document: its parse is bounded as a JSONL
    // line's is (SEC-681), before it is parsed.
    check_parse_cost(&json, &JsonlFramingLimits::SESSION_WATCHERS).map_err(|costly| {
        ZedError::TooCostly {
            id: id.to_string(),
            detail: costly.to_string(),
        }
    })?;
    let value: Value = serde_json::from_slice(&json).map_err(|error| ZedError::Json {
        id: id.to_string(),
        detail: error.to_string(),
    })?;
    if !value.is_object() {
        return Err(ZedError::Json {
            id: id.to_string(),
            detail: "not an object".to_string(),
        });
    }
    Ok(value)
}

/// One thread of a multi-thread store, as a reader that covers the whole
/// store lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZedThreadListing {
    /// The thread's id.
    pub id: String,
    /// Its working directory (the first folder the user gave it), when it
    /// records one.
    pub cwd: Option<String>,
    /// Its messages; 0 for a thread with nothing to convert.
    pub message_count: u64,
    /// Its last update (RFC 3339), which orders the threads.
    pub updated_at: Option<String>,
}

/// A thread read whole.
#[derive(Debug, Clone, Default)]
pub struct ZedRead {
    /// The thread's id.
    pub session_id: String,
    /// Every record, in thread order (the `thread` record first).
    pub records: Vec<RenderedRecord>,
    /// Its messages.
    pub message_count: u64,
}

/// The id of an LMDB key: bincode's `u64` length and the UTF-8 id, else the
/// key's bytes in hex.
fn lmdb_thread_id(key: &[u8]) -> String {
    if key.len() >= 8 {
        let (len, rest) = key.split_at(8);
        let len = u64::from_le_bytes(len.try_into().unwrap_or_default());
        if len == rest.len() as u64 {
            if let Ok(id) = std::str::from_utf8(rest) {
                return id.to_string();
            }
        }
    }
    hex::encode(key)
}

/// A thread of the LMDB store: its id, and its JSON (or why it does not
/// parse).
type LmdbThread = (String, Result<Value, ZedError>);

/// Every thread of the LMDB store at `path`. An environment without a
/// `threads` database holds none.
fn lmdb_threads(path: &Path) -> Result<Vec<LmdbThread>, ZedError> {
    let file = lmdb::LmdbFile::open(path)?;
    let Some(database) = file.named_database("threads")? else {
        return Ok(Vec::new());
    };
    let mut threads = Vec::new();
    for entry in file.entries(database)? {
        let id = lmdb_thread_id(&entry.key);
        let value = file
            .value(&entry)
            .map_err(ZedError::from)
            .and_then(|bytes| decode_thread(&id, "json", &bytes));
        threads.push((id, value));
    }
    Ok(threads)
}

/// The number of entries of the LMDB store at `path` (its `threads`
/// database; 0 when it has none), for a store that is counted only.
///
/// # Errors
///
/// [`ZedError`] when the file cannot be parsed.
pub fn count_lmdb_threads(path: &Path) -> Result<u64, ZedError> {
    let file = lmdb::LmdbFile::open(path)?;
    match file.named_database("threads")? {
        Some(database) => Ok(file.entries(database)?.len() as u64),
        None => Ok(0),
    }
}

/// The row facts of an LMDB thread, which only its JSON records.
fn lmdb_row(id: &str, thread: &Value) -> ThreadRow {
    ThreadRow {
        id: id.to_string(),
        title: thread.get("summary").and_then(Value::as_str).map(str::to_string),
        updated_at: thread.get("updated_at").and_then(Value::as_str).map(str::to_string),
        store: "lmdb",
        ..ThreadRow::default()
    }
}

/// The threads of the multi-thread store at `path` (`threads.db` or an LMDB
/// `data.mdb`), most recently updated first. A thread whose JSON does not
/// parse is listed with one message, so that its reader reports why.
///
/// # Errors
///
/// [`ZedError`] when the store cannot be read.
pub fn list_threads(path: &Path) -> Result<Vec<ZedThreadListing>, ZedError> {
    let mut listings = match ZedStoreFile::of_file(path) {
        Some(ZedStoreFile::ThreadsDatabase) => thread_db::list(path)?,
        Some(ZedStoreFile::LegacyThreadsLmdb) => lmdb_listings(&lmdb_threads(path)?),
        _ => return Err(ZedError::NotAStore(path.to_path_buf())),
    };
    sort_listings(&mut listings);
    Ok(listings)
}

/// Most recently updated first.
fn sort_listings(listings: &mut [ZedThreadListing]) {
    listings.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
}

/// The listings of the LMDB store's `threads`, unsorted. A thread whose
/// JSON does not parse is listed with one message (see [`list_threads`]).
fn lmdb_listings(threads: &[LmdbThread]) -> Vec<ZedThreadListing> {
    threads
        .iter()
        .map(|(id, thread)| {
            let (cwd, message_count, updated_at) = match thread {
                Ok(thread) => {
                    let row = lmdb_row(id, thread);
                    (
                        render::thread_cwd(&row, thread),
                        render::message_count(thread),
                        row.updated_at,
                    )
                }
                Err(_) => (None, 1, None),
            };
            ZedThreadListing {
                id: id.clone(),
                cwd,
                message_count,
                updated_at,
            }
        })
        .collect()
}

/// The thread ids `threads.db` at `path` holds; only the ids are read.
///
/// # Errors
///
/// [`ZedError`] when the store cannot be read.
pub fn thread_ids(path: &Path) -> Result<HashSet<String>, ZedError> {
    thread_db::ids(path)
}

/// The modification time of `path`, RFC 3339.
fn modified_rfc3339(path: &Path) -> Option<String> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(chrono::DateTime::<chrono::Utc>::from(modified).to_rfc3339())
}

/// Read one session of the Zed source at `path`, rendered (see
/// [`render`]): the thread `thread_id` of a multi-thread store, or, without
/// one, its most recently updated thread that holds messages (else its most
/// recent); or the text thread at `path`.
///
/// # Errors
///
/// [`ZedError`] when the source cannot be read or holds no such thread.
pub fn read_session(path: &Path, thread_id: Option<&str>) -> Result<ZedRead, ZedError> {
    let kind =
        ZedStoreFile::of_file(path).ok_or_else(|| ZedError::NotAStore(path.to_path_buf()))?;
    let pick = |listings: Vec<ZedThreadListing>| -> Result<String, ZedError> {
        if let Some(id) = thread_id {
            return Ok(id.to_string());
        }
        listings
            .iter()
            .find(|listing| listing.message_count > 0)
            .or_else(|| listings.first())
            .map(|listing| listing.id.clone())
            .ok_or_else(|| ZedError::NoThread(path.to_path_buf()))
    };
    let (row, thread) = match kind {
        ZedStoreFile::ThreadsDatabase => {
            let id = pick(if thread_id.is_some() {
                Vec::new()
            } else {
                thread_db::list(path)?
            })?;
            thread_db::read(path, &id)?
        }
        ZedStoreFile::LegacyThreadsLmdb => {
            // One parse of the store serves both the pick and the read.
            let threads = lmdb_threads(path)?;
            let id = match thread_id {
                Some(id) => id.to_string(),
                None => {
                    let mut listings = lmdb_listings(&threads);
                    sort_listings(&mut listings);
                    pick(listings)?
                }
            };
            let thread = threads
                .into_iter()
                .find(|(candidate, _)| *candidate == id)
                .ok_or_else(|| ZedError::ThreadMissing {
                    path: path.to_path_buf(),
                    id: id.clone(),
                })?
                .1?;
            (lmdb_row(&id, &thread), thread)
        }
        ZedStoreFile::TextThread => {
            let stem = path
                .file_name()
                .and_then(|name| name.to_str())
                .map(|name| name.trim_end_matches(".zed.json").to_string())
                .unwrap_or_default();
            // At most a record's length, opened without following a symlink
            // or blocking on a FIFO (SEC-681).
            let bytes = read_bounded_blocking(path, MAX_RECORD_VALUE_BYTES)
                .map_err(|source| ZedError::Io {
                    path: path.to_path_buf(),
                    source,
                })?
                .ok_or_else(|| ZedError::TooLarge {
                    id: stem.clone(),
                    limit: MAX_RECORD_VALUE_BYTES,
                })?;
            let document = decode_thread(&stem, "json", &bytes)?;
            let records =
                render::render_text_thread(&document, &stem, modified_rfc3339(path).as_deref());
            let session_id = document
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.trim().is_empty())
                .unwrap_or(&stem)
                .to_string();
            return Ok(ZedRead {
                session_id,
                message_count: render::text_thread_message_count(&records),
                records,
            });
        }
        _ => return Err(ZedError::NotAStore(path.to_path_buf())),
    };
    Ok(ZedRead {
        session_id: row.id.clone(),
        message_count: render::message_count(&thread),
        records: render::render_thread(&row, &thread),
    })
}

/// The directories of a home holding Zed's agent stores: the data
/// directory's `threads/` and `conversations/` on every platform, the
/// macOS config directory's `conversations/`, and the state directory's
/// `conversations/` (see the module docs). `env` looks a variable up
/// (`XDG_DATA_HOME`, `XDG_CONFIG_HOME`, `XDG_STATE_HOME`, `LOCALAPPDATA`).
pub fn store_dirs(home: &Path, env: &dyn Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let set = |name: &str| env(name).filter(|value| !value.trim().is_empty()).map(PathBuf::from);
    let local_app_data = set("LOCALAPPDATA").unwrap_or_else(|| home.join("AppData").join("Local"));
    let data_dirs = [
        home.join("Library/Application Support/Zed"),
        set("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share")).join("zed"),
        local_app_data.join("Zed"),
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
    dirs.push(home.join(".local/state/Zed/conversations"));
    dirs.push(
        set("XDG_STATE_HOME")
            .unwrap_or_else(|| home.join(".local/state"))
            .join("zed/conversations"),
    );
    let mut seen = HashSet::new();
    dirs.retain(|dir| seen.insert(dir.clone()));
    dirs
}

#[cfg(test)]
mod tests;
