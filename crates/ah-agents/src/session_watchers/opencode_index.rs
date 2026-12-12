// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! One OpenCode session, whichever of OpenCode's stores hold it.
//!
//! An OpenCode data directory (`~/.local/share/opencode`, or
//! `$XDG_DATA_HOME/opencode`) can hold the same session more than once:
//!
//! - **Legacy JSON storage** (`storage/session/<projectID>/<id>.json`, with
//!   `storage/message/<id>/*.json` and `storage/part/<messageID>/*.json`),
//!   written by OpenCode before 1.2.
//! - **SQLite stores**: `opencode.db`, or `opencode-<channel>.db` for a
//!   build of another release channel (`opencode-stable.db`,
//!   `opencode-local.db`, `opencode-next.db`, …). OpenCode picks the name per
//!   channel (`Database.path()` in `packages/core/src/database/database.ts`
//!   and `databasePath()` in `packages/cli/src/database-path.ts`), so two
//!   channels used on one machine keep two stores.
//!
//! OpenCode 1.2 introduced SQLite with a one-time migration
//! (`JsonMigration.run` in `packages/opencode/src/storage/json-migration.ts`,
//! v1.2.0, run when the store did not exist yet). It copies every session,
//! message and part of the JSON storage into the store
//! (`INSERT … ON CONFLICT DO NOTHING`) and leaves the JSON storage in place,
//! so after it each migrated session is held twice. From then on OpenCode
//! writes only to its store; the JSON copy is a snapshot taken at migration.
//! A build that still writes JSON (OpenCode before 1.2, started again after
//! the migration) adds to the JSON copy and not to the store.
//!
//! [`OpenCodeSessionIndex::build`] keys every copy by its session id and keeps
//! one per session, the copy written last (see [`rank`]):
//! 1. a copy whose metadata could be read over one whose could not;
//! 2. a later `time.updated` / `time_updated`: the copy whose writer kept
//!    working on the session after the migration (a pre-1.2 build appending
//!    to the JSON copy, or a store build appending to, or reverting, its
//!    row). The migration copies `time.updated` verbatim, so an untouched
//!    copy ties. A message count cannot decide this: a revert
//!    (`SessionRevert.cleanup` in `packages/opencode/src/session/revert.ts`)
//!    deletes the store's messages after the revert point, leaving the
//!    newer copy with fewer;
//! 3. more messages, for copies updated at the same time (the migration
//!    skips a message file it cannot parse, so its store copy can hold
//!    fewer; the JSON copy keeps that file visible to the converter);
//! 4. a SQLite row over the JSON file: after the migration the store is the
//!    copy OpenCode reads and writes, and its rows carry columns the JSON
//!    storage never had;
//! 5. the lower path, so the choice is deterministic.
//!
//! A JSON session missing from every store (its project was not migrated,
//! or no build since 1.2 ever ran) is kept, and so is a store row missing
//! from the JSON storage. On the three macOS hosts of the FSA2m audit every
//! one of the 8717 (m4) and 296 (m1) JSON sessions was also a store row,
//! with the same message and part counts and the same update time.
//!
//! References:
//! - <https://github.com/sst/opencode/blob/v1.2.0/packages/opencode/src/storage/json-migration.ts>
//! - <https://github.com/sst/opencode/blob/v1.2.0/packages/opencode/src/index.ts> (the migration trigger)
//! - <https://github.com/sst/opencode/blob/v1.17.9/packages/core/src/database/database.ts> (store names)
//! - `docs/research/OpenCode-Session-File-Format.md` § "Storage migration"

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use super::SessionWatcherError;
use super::opencode::OpenCodeSessionWatcher;

/// A session metadata file larger than this is not read: OpenCode's are a
/// few hundred bytes, and the index reads every one of them.
const SESSION_JSON_BYTE_LIMIT: u64 = 1024 * 1024;

/// Whether `file_name` is the name OpenCode gives a SQLite store:
/// `opencode.db`, or `opencode-<channel>.db` with the channel sanitized to
/// `[A-Za-z0-9._-]` (`Database.path()` in OpenCode's
/// `packages/core/src/database/database.ts`).
pub fn is_opencode_sqlite_store_name(file_name: &str) -> bool {
    if file_name == "opencode.db" {
        return true;
    }
    file_name
        .strip_prefix("opencode-")
        .and_then(|rest| rest.strip_suffix(".db"))
        .is_some_and(|channel| {
            !channel.is_empty()
                && channel
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        })
}

/// The `storage` directory of a legacy JSON session file
/// (`<storage>/session/<projectID>/<id>.json`), or `None` when `path` is not
/// laid out that way.
pub fn json_session_storage_dir(path: &Path) -> Option<&Path> {
    if path.extension().is_none_or(|extension| extension != "json") {
        return None;
    }
    let session_dir = path.parent()?.parent()?;
    if session_dir.file_name()? != "session" {
        return None;
    }
    session_dir.parent()
}

/// Where one copy of a session is held.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum OpenCodeSessionCopy {
    /// A row of the SQLite store at `store`; read it through a watcher pinned
    /// to the session id ([`OpenCodeSessionWatcher::new_pinned`]).
    Sqlite {
        /// The store file.
        store: PathBuf,
    },
    /// A legacy JSON session file; read it through
    /// [`OpenCodeSessionWatcher::new`].
    Json {
        /// The `storage/session/<projectID>/<id>.json` file.
        path: PathBuf,
    },
}

impl OpenCodeSessionCopy {
    /// The file this copy is read from.
    pub fn path(&self) -> &Path {
        match self {
            Self::Sqlite { store } => store,
            Self::Json { path } => path,
        }
    }

    /// Whether this copy is a SQLite row.
    pub fn is_sqlite(&self) -> bool {
        matches!(self, Self::Sqlite { .. })
    }
}

/// One OpenCode session: the copy to read, and the copies it stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeIndexedSession {
    /// The session id (`ses_…`).
    pub id: String,
    /// The copy to read (see the module docs for how it is chosen).
    pub copy: OpenCodeSessionCopy,
    /// The working directory the chosen copy records.
    pub cwd: Option<String>,
    /// The OpenCode version that created the session, as the chosen copy
    /// records it.
    pub version: Option<String>,
    /// How many messages the chosen copy holds. A session with none has
    /// nothing to convert.
    pub message_count: u64,
    /// When the chosen copy says the session was created (milliseconds
    /// since the Unix epoch).
    pub time_created: Option<i64>,
    /// When the chosen copy was last updated (milliseconds since the Unix
    /// epoch).
    pub time_updated: Option<i64>,
    /// The chosen copy is a JSON file whose metadata could not be read (not
    /// JSON, too large, no `id`). Its message count is still that of its
    /// message directory; a reader lets its converter report the file.
    pub unreadable: bool,
    /// The other copies of the session, which a reader skips.
    pub shadowed: Vec<OpenCodeSessionCopy>,
}

/// A SQLite store the index could not list.
#[derive(Debug)]
pub struct OpenCodeStoreFailure {
    /// The store file.
    pub store: PathBuf,
    /// Why it could not be listed.
    pub error: SessionWatcherError,
}

/// Every session of a set of OpenCode store files, each once.
#[derive(Debug, Default)]
pub struct OpenCodeSessionIndex {
    /// One entry per session id, ordered by id.
    pub sessions: Vec<OpenCodeIndexedSession>,
    /// Each SQLite store listed, with how many sessions it holds.
    pub stores: Vec<(PathBuf, usize)>,
    /// Stores that could not be listed. Their sessions are not in the index,
    /// so a JSON copy of one of them is chosen as the session's only copy.
    pub failed_stores: Vec<OpenCodeStoreFailure>,
    /// Files that are neither a SQLite store (`.db`) nor a legacy JSON
    /// session file (`storage/session/<projectID>/<id>.json`), such as the
    /// pre-1.1 single-file format, passed through unindexed.
    pub unindexed: Vec<PathBuf>,
}

/// One copy as found, before the copies of a session are compared.
#[derive(Debug, Clone)]
struct FoundCopy {
    copy: OpenCodeSessionCopy,
    cwd: Option<String>,
    version: Option<String>,
    message_count: u64,
    time_created: Option<i64>,
    time_updated: Option<i64>,
    unreadable: bool,
}

/// How two copies of one session compare: `Greater` for the one to keep
/// (the order in the module docs).
fn rank(a: &FoundCopy, b: &FoundCopy) -> Ordering {
    (!a.unreadable)
        .cmp(&!b.unreadable)
        .then(a.time_updated.cmp(&b.time_updated))
        .then(a.message_count.cmp(&b.message_count))
        .then(a.copy.is_sqlite().cmp(&b.copy.is_sqlite()))
        // The lower path wins.
        .then(b.copy.path().cmp(a.copy.path()))
}

impl OpenCodeSessionIndex {
    /// Index `candidates`: OpenCode SQLite stores (`.db` files), legacy JSON
    /// session files, and anything else OpenCode discovery accepted (passed
    /// through as [`Self::unindexed`]). A candidate given twice is read once.
    ///
    /// Reads every store with the full untrusted-database hardening
    /// ([`OpenCodeSessionWatcher::list_sqlite_session_rows`]), every JSON
    /// session file, and lists each JSON session's message directory. Never
    /// writes.
    pub fn build<I>(candidates: I) -> Self
    where
        I: IntoIterator<Item = PathBuf>,
    {
        let mut index = Self::default();
        let mut by_id: BTreeMap<String, Vec<FoundCopy>> = BTreeMap::new();
        let mut seen: HashSet<PathBuf> = HashSet::new();
        for path in candidates {
            if !seen.insert(path.clone()) {
                continue;
            }
            if path.extension().is_some_and(|extension| extension == "db") {
                match OpenCodeSessionWatcher::list_sqlite_session_rows(&path) {
                    Ok(rows) => {
                        index.stores.push((path.clone(), rows.len()));
                        for row in rows {
                            by_id.entry(row.id).or_default().push(FoundCopy {
                                copy: OpenCodeSessionCopy::Sqlite {
                                    store: path.clone(),
                                },
                                cwd: row.cwd,
                                version: row.version,
                                message_count: row.message_count,
                                time_created: row.time_created,
                                time_updated: row.time_updated,
                                unreadable: false,
                            });
                        }
                    }
                    Err(error) => {
                        index.failed_stores.push(OpenCodeStoreFailure { store: path, error })
                    }
                }
                continue;
            }
            let Some(storage) = json_session_storage_dir(&path) else {
                index.unindexed.push(path);
                continue;
            };
            match read_json_copy(&path, storage) {
                Some((id, found)) => by_id.entry(id).or_default().push(found),
                None => index.unindexed.push(path),
            }
        }
        index.sessions = by_id
            .into_iter()
            .map(|(id, mut copies)| {
                copies.sort_by(|a, b| rank(b, a));
                let mut copies = copies.into_iter();
                let chosen = copies.next().expect("every id has at least one copy");
                OpenCodeIndexedSession {
                    id,
                    copy: chosen.copy,
                    cwd: chosen.cwd,
                    version: chosen.version,
                    message_count: chosen.message_count,
                    time_created: chosen.time_created,
                    time_updated: chosen.time_updated,
                    unreadable: chosen.unreadable,
                    shadowed: copies.map(|copy| copy.copy).collect(),
                }
            })
            .collect();
        index
    }

    /// The copies a reader skips because another copy of the same session
    /// is read instead.
    pub fn shadowed_copies(&self) -> impl Iterator<Item = &OpenCodeSessionCopy> {
        self.sessions.iter().flat_map(|session| session.shadowed.iter())
    }

    /// The JSON session files a reader skips because another copy of the
    /// same session is read instead. A file-level discovery (`ah
    /// session-file list`) drops these; a store file it keeps, since it holds
    /// other sessions too.
    pub fn shadowed_json_files(&self) -> HashSet<&Path> {
        self.shadowed_copies()
            .filter_map(|copy| match copy {
                OpenCodeSessionCopy::Json { path } => Some(path.as_path()),
                OpenCodeSessionCopy::Sqlite { .. } => None,
            })
            .collect()
    }
}

/// Read the JSON session file `path` (under `storage`): its id and what the
/// index compares. `None` when not even an id can be found: the file is
/// passed through unindexed.
fn read_json_copy(path: &Path, storage: &Path) -> Option<(String, FoundCopy)> {
    let document = read_bounded_json(path);
    let field = |pointer: &str| {
        document
            .as_ref()
            .and_then(|document| document.pointer(pointer))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let declared_id = field("/id");
    let unreadable = declared_id.is_none();
    // OpenCode names the file after the session (`Storage.write(["session",
    // projectID, id])`), so an unreadable file still names its session.
    let id = declared_id.or_else(|| {
        path.file_stem()
            .and_then(|stem| stem.to_str())
            .filter(|stem| stem.starts_with("ses_"))
            .map(str::to_owned)
    })?;
    let time = |pointer: &str| {
        document
            .as_ref()
            .and_then(|document| document.pointer(pointer))
            .and_then(serde_json::Value::as_i64)
    };
    let message_count = count_json_files(&storage.join("message").join(&id));
    Some((
        id,
        FoundCopy {
            copy: OpenCodeSessionCopy::Json {
                path: path.to_path_buf(),
            },
            cwd: field("/directory"),
            version: field("/version"),
            message_count,
            time_created: time("/time/created"),
            time_updated: time("/time/updated"),
            unreadable,
        },
    ))
}

/// `path` parsed as JSON, or `None` when it cannot be read, is larger than
/// [`SESSION_JSON_BYTE_LIMIT`], or is not JSON.
fn read_bounded_json(path: &Path) -> Option<serde_json::Value> {
    // Opened as a session file (SEC-681): one regular file, not through a
    // symlink, and without blocking on a FIFO.
    let contents =
        crate::session_watchers::read_bounded_blocking(path, SESSION_JSON_BYTE_LIMIT).ok()??;
    serde_json::from_slice(&contents).ok()
}

/// How many `.json` files `dir` holds (0 when it does not exist): the
/// messages of a JSON session, one file per message.
fn count_json_files(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|file_type| file_type.is_file()))
        .filter(|entry| entry.path().extension().is_some_and(|extension| extension == "json"))
        .count() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{Context as _, Result};
    use rusqlite::Connection;
    use std::io::Write as _;
    use tempfile::TempDir;

    /// A per-test log (`target/test-logs/opencode-index`), named in assertion
    /// messages so a failure points at the full output.
    struct IndexTestLog {
        path: PathBuf,
    }

    impl IndexTestLog {
        fn new(name: &str) -> Result<Self> {
            let directory =
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/opencode-index");
            std::fs::create_dir_all(&directory)?;
            let path = directory.join(format!(
                "{name}-{}-{}.log",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            std::fs::write(&path, format!("test={name}\n"))?;
            Ok(Self { path })
        }

        fn note(&self, message: impl AsRef<str>) -> Result<()> {
            let mut file = std::fs::OpenOptions::new().append(true).open(&self.path)?;
            writeln!(file, "{}", message.as_ref())?;
            Ok(())
        }

        fn hint(&self) -> String {
            let bytes = std::fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
            format!("log={} ({bytes} bytes)", self.path.display())
        }
    }

    /// A synthetic OpenCode data directory.
    struct DataDir {
        _temp: TempDir,
        root: PathBuf,
    }

    impl DataDir {
        fn new() -> Result<Self> {
            let temp = TempDir::new()?;
            let root = temp.path().join(".local/share/opencode");
            std::fs::create_dir_all(&root)?;
            Ok(Self { _temp: temp, root })
        }

        /// A legacy JSON session with `messages` message files.
        fn json_session(&self, id: &str, updated: i64, messages: usize) -> Result<PathBuf> {
            let storage = self.root.join("storage");
            let path = storage.join("session/prj_1").join(format!("{id}.json"));
            std::fs::create_dir_all(path.parent().context("parent")?)?;
            std::fs::write(
                &path,
                serde_json::json!({"id": id, "version": "1.1.23", "projectID": "prj_1",
                    "directory": "/work/json", "time": {"created": 1, "updated": updated}})
                .to_string(),
            )?;
            for n in 0..messages {
                let message = storage.join("message").join(id).join(format!("msg_{n}.json"));
                std::fs::create_dir_all(message.parent().context("parent")?)?;
                std::fs::write(&message, "{}")?;
            }
            Ok(path)
        }

        /// A SQLite store named `name` holding `(id, updated, messages)`.
        fn store(&self, name: &str, sessions: &[(&str, i64, usize)]) -> Result<PathBuf> {
            let path = self.root.join(name);
            let conn = Connection::open(&path)?;
            conn.execute_batch(
                "CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT, version TEXT, \
                 time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);
                 CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT NOT NULL, \
                 data TEXT NOT NULL, time_created INTEGER NOT NULL);",
            )?;
            for (id, updated, messages) in sessions {
                conn.execute(
                    "INSERT INTO session VALUES (?1, '/work/db', '1.2.0', 1, ?2)",
                    rusqlite::params![id, updated],
                )?;
                for n in 0..*messages {
                    conn.execute(
                        "INSERT INTO message VALUES (?1, ?2, '{}', ?3)",
                        rusqlite::params![format!("{id}_msg_{n}"), id, n as i64],
                    )?;
                }
            }
            Ok(path)
        }
    }

    fn summary(index: &OpenCodeSessionIndex) -> Vec<(String, String, u64, usize)> {
        index
            .sessions
            .iter()
            .map(|session| {
                (
                    session.id.clone(),
                    session.copy.path().file_name().unwrap().to_string_lossy().into_owned(),
                    session.message_count,
                    session.shadowed.len(),
                )
            })
            .collect()
    }

    /// FSA2m class M2: OpenCode's JSON-to-SQLite migration leaves every
    /// migrated session in both the JSON storage and the store. The index
    /// holds it once, read from the store; a session only one of them holds
    /// is kept from that one.
    #[test]
    #[serial_test::parallel(env)]
    fn migrated_json_session_is_one_session_read_from_the_store() -> Result<()> {
        let log = IndexTestLog::new("migrated-json-session-dedup")?;
        let data = DataDir::new()?;
        let json = data.json_session("ses_A", 10, 2)?;
        let json_only = data.json_session("ses_J", 10, 1)?;
        let store = data.store("opencode-stable.db", &[("ses_A", 10, 2), ("ses_D", 5, 3)])?;
        let index = OpenCodeSessionIndex::build([json.clone(), json_only.clone(), store.clone()]);
        log.note(format!("{index:#?}"))?;
        assert_eq!(
            summary(&index),
            vec![
                ("ses_A".into(), "opencode-stable.db".into(), 2, 1),
                ("ses_D".into(), "opencode-stable.db".into(), 3, 0),
                ("ses_J".into(), "ses_J.json".into(), 1, 0),
            ],
            "{}",
            log.hint()
        );
        assert_eq!(
            index.sessions[0].shadowed,
            vec![OpenCodeSessionCopy::Json { path: json.clone() }],
            "{}",
            log.hint()
        );
        assert_eq!(index.sessions[0].version.as_deref(), Some("1.2.0"));
        assert_eq!(index.sessions[2].version.as_deref(), Some("1.1.23"));
        assert_eq!(index.sessions[2].cwd.as_deref(), Some("/work/json"));
        // When the chosen copy says the session was created and last
        // updated: the store's `time_created` / `time_updated` columns, a
        // JSON copy's `time.created` / `time.updated`.
        let times: Vec<_> = index
            .sessions
            .iter()
            .map(|session| (session.time_created, session.time_updated))
            .collect();
        assert_eq!(
            times,
            vec![(Some(1), Some(10)), (Some(1), Some(5)), (Some(1), Some(10))],
            "{}",
            log.hint()
        );
        assert_eq!(
            index.shadowed_json_files(),
            HashSet::from([json.as_path()]),
            "{}",
            log.hint()
        );
        assert_eq!(index.stores, vec![(store, 2)], "{}", log.hint());
        Ok(())
    }

    /// A JSON copy that a pre-1.2 build kept writing after the migration
    /// was updated after the store's copy, and is the one read; so is the
    /// store copy a later build appended to.
    #[test]
    #[serial_test::parallel(env)]
    fn the_copy_a_later_build_kept_writing_is_read() -> Result<()> {
        let log = IndexTestLog::new("copy-with-more-messages-wins")?;
        let data = DataDir::new()?;
        let newer_json = data.json_session("ses_J", 20, 4)?;
        let older_json = data.json_session("ses_S", 10, 1)?;
        let store = data.store("opencode.db", &[("ses_J", 10, 2), ("ses_S", 30, 5)])?;
        let index = OpenCodeSessionIndex::build([newer_json.clone(), older_json.clone(), store]);
        log.note(format!("{index:#?}"))?;
        assert_eq!(
            summary(&index),
            vec![
                ("ses_J".into(), "ses_J.json".into(), 4, 1),
                ("ses_S".into(), "opencode.db".into(), 5, 1),
            ],
            "{}",
            log.hint()
        );
        assert_eq!(
            index.shadowed_json_files(),
            HashSet::from([older_json.as_path()]),
            "{}",
            log.hint()
        );
        Ok(())
    }

    /// A store copy reverted after the migration (OpenCode's
    /// `SessionRevert.cleanup` deletes the messages after the revert point
    /// and bumps `time_updated`) holds fewer messages than the stale JSON
    /// snapshot, and is still the one read; a store copy that the migration
    /// left a message short (an unparsable message file) ties on update time
    /// and loses to the JSON copy that still holds the file.
    #[test]
    #[serial_test::parallel(env)]
    fn the_copy_updated_last_is_read_even_with_fewer_messages() -> Result<()> {
        let log = IndexTestLog::new("copy-updated-last-wins")?;
        let data = DataDir::new()?;
        let stale_json = data.json_session("ses_R", 10, 3)?;
        let fuller_json = data.json_session("ses_P", 10, 2)?;
        let store = data.store("opencode.db", &[("ses_R", 20, 1), ("ses_P", 10, 1)])?;
        let index = OpenCodeSessionIndex::build([stale_json.clone(), fuller_json, store]);
        log.note(format!("{index:#?}"))?;
        assert_eq!(
            summary(&index),
            vec![
                ("ses_P".into(), "ses_P.json".into(), 2, 1),
                ("ses_R".into(), "opencode.db".into(), 1, 1),
            ],
            "{}",
            log.hint()
        );
        assert_eq!(
            index.shadowed_json_files(),
            HashSet::from([stale_json.as_path()]),
            "{}",
            log.hint()
        );
        Ok(())
    }

    /// Two channels' stores (`opencode.db` and `opencode-<channel>.db`)
    /// holding one session: it is read once, from the store updated last.
    #[test]
    #[serial_test::parallel(env)]
    fn a_session_in_two_channel_stores_is_read_once() -> Result<()> {
        let log = IndexTestLog::new("two-channel-stores-dedup")?;
        let data = DataDir::new()?;
        let latest = data.store("opencode.db", &[("ses_A", 10, 2)])?;
        let stable = data.store("opencode-stable.db", &[("ses_A", 20, 2), ("ses_B", 1, 0)])?;
        let index = OpenCodeSessionIndex::build([latest.clone(), stable.clone()]);
        log.note(format!("{index:#?}"))?;
        assert_eq!(
            summary(&index),
            vec![
                ("ses_A".into(), "opencode-stable.db".into(), 2, 1),
                ("ses_B".into(), "opencode-stable.db".into(), 0, 0),
            ],
            "{}",
            log.hint()
        );
        assert_eq!(
            index.sessions[0].shadowed,
            vec![OpenCodeSessionCopy::Sqlite { store: latest }],
            "{}",
            log.hint()
        );
        Ok(())
    }

    /// FSA2m class M3: a JSON session with no message directory is indexed
    /// with no messages (an empty session), not left to the converter.
    #[test]
    #[serial_test::parallel(env)]
    fn json_session_without_messages_has_none() -> Result<()> {
        let log = IndexTestLog::new("json-session-without-messages")?;
        let data = DataDir::new()?;
        let json = data.json_session("ses_B", 10, 0)?;
        let index = OpenCodeSessionIndex::build([json]);
        log.note(format!("{index:#?}"))?;
        assert_eq!(
            summary(&index),
            vec![("ses_B".into(), "ses_B.json".into(), 0, 0)],
            "{}",
            log.hint()
        );
        assert!(!index.sessions[0].unreadable, "{}", log.hint());
        Ok(())
    }

    /// An unreadable JSON session file is keyed by its file name, never
    /// chosen over a readable copy, and left to the converter when it is the
    /// only one; a file outside the storage layout and a store that is not a
    /// database are reported, not dropped.
    #[test]
    #[serial_test::parallel(env)]
    fn unreadable_and_foreign_inputs_are_kept_visible() -> Result<()> {
        let log = IndexTestLog::new("unreadable-and-foreign-inputs")?;
        let data = DataDir::new()?;
        let broken = data.json_session("ses_X", 10, 9)?;
        std::fs::write(&broken, "not json")?;
        let lone_broken = data.json_session("ses_Y", 10, 1)?;
        std::fs::write(&lone_broken, "not json")?;
        let store = data.store("opencode.db", &[("ses_X", 1, 1)])?;
        let not_a_db = data.root.join("opencode-next.db");
        std::fs::write(&not_a_db, b"invented non-database bytes ".repeat(300))?;
        let legacy = data.root.join("sessions/legacy.json");
        std::fs::create_dir_all(legacy.parent().context("parent")?)?;
        std::fs::write(&legacy, "{}")?;
        let index = OpenCodeSessionIndex::build([
            broken.clone(),
            lone_broken.clone(),
            store,
            not_a_db.clone(),
            legacy.clone(),
        ]);
        log.note(format!("{index:#?}"))?;
        assert_eq!(
            summary(&index),
            vec![
                ("ses_X".into(), "opencode.db".into(), 1, 1),
                ("ses_Y".into(), "ses_Y.json".into(), 1, 0),
            ],
            "{}",
            log.hint()
        );
        assert!(index.sessions[1].unreadable, "{}", log.hint());
        assert_eq!(index.unindexed, vec![legacy], "{}", log.hint());
        assert_eq!(index.failed_stores.len(), 1, "{}", log.hint());
        assert_eq!(index.failed_stores[0].store, not_a_db, "{}", log.hint());
        Ok(())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn store_names_follow_opencode_channels() {
        for name in [
            "opencode.db",
            "opencode-stable.db",
            "opencode-local.db",
            "opencode-next.db",
            "opencode-1.2_x.db",
        ] {
            assert!(is_opencode_sqlite_store_name(name), "{name}");
        }
        for name in [
            "opencode-.db",
            "opencode-a b.db",
            "sessions.db",
            "opencode.db-wal",
        ] {
            assert!(!is_opencode_sqlite_store_name(name), "{name}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn json_session_storage_dir_requires_the_storage_layout() {
        let storage = Path::new("/h/.local/share/opencode/storage");
        assert_eq!(
            json_session_storage_dir(&storage.join("session/prj/ses_A.json")),
            Some(storage)
        );
        assert_eq!(
            json_session_storage_dir(&storage.join("message/ses_A/msg_1.json")),
            None
        );
        assert_eq!(
            json_session_storage_dir(Path::new("/h/sessions/a.json")),
            None
        );
    }

    /// A session's JSON is read as a session file (SEC-681): through a
    /// symlink it is not read, and a regular one still is.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn session_json_is_not_read_through_a_symlink() {
        let dir = tempfile::tempdir().expect("tempdir");
        let plain = dir.path().join("ses_plain.json");
        std::fs::write(&plain, r#"{"id":"ses_plain"}"#).expect("write");
        assert_eq!(
            read_bounded_json(&plain).and_then(|value| value["id"].as_str().map(str::to_string)),
            Some("ses_plain".to_string())
        );
        let linked = dir.path().join("ses_linked.json");
        std::os::unix::fs::symlink(&plain, &linked).expect("symlink");
        assert_eq!(
            read_bounded_json(&linked),
            None,
            "the JSON was read through a symlink"
        );
    }
}
