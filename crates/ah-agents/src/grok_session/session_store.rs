// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Grok Build's native session store: where a session must live for
//! `grok --resume <session-id>` to find it, and how Agent Harbor installs one
//! there (`specs/Agent-Session-Supervision.md` §7.3, the `native` import of
//! Grok Build; `specs/3rd-Party-Agents/Grok-Build.md` § Session File Format).
//!
//! Grok keeps one directory per session, grouped by the session's working
//! directory, and one search index shared by every session:
//!
//! ```text
//! $GROK_HOME/sessions/<url-encoded cwd>/<session-uuid>/chat_history.jsonl
//! $GROK_HOME/sessions/<url-encoded cwd>/<session-uuid>/summary.json
//! $GROK_HOME/sessions/session_search.sqlite
//! ```
//!
//! `GROK_HOME` defaults to `~/.grok`. What an install writes is what grok
//! 0.2.82 was measured to need (2026-11-15, the dev shell's binary against the
//! mocked LLM): `grok --resume <id>` resumes a session directory that holds
//! `chat_history.jsonl` and `summary.json`, and reports "not found locally"
//! for one without `summary.json`. Grok rebuilds the rows of its search index
//! from the session directories when it starts, so the index is not needed to
//! resume; the install still adds the session's row, so `grok sessions search`
//! finds the imported session before grok next rebuilds it.
//!
//! The index is Grok's own database, shared with every other session, and is
//! written the way Grok writes it: its schema is read from the installed
//! binary ([`GrokIndexSchema::from_binary`], which lets `grok sessions search`
//! create an empty index in a scratch home), an existing index whose schema
//! differs from the binary's is refused, and the install only inserts one row
//! for the new session. Another session's row is never changed or removed,
//! and an index that already names the session is refused. An index that
//! does not exist yet is not created: Grok creates it, with every session
//! directory's row, when it next starts.
//!
//! An install never replaces anything: a session id that any working
//! directory of the store already holds is refused before anything is
//! written.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{GrokChatEntry, GrokSessionWriter};

/// The environment variable that relocates Grok Build's home, and with it
/// the session store (`specs/3rd-Party-Agents/Grok-Build.md` § Storage
/// layout).
pub const GROK_HOME_ENV: &str = "GROK_HOME";

/// The session store's directory under `GROK_HOME`.
pub const SESSIONS_DIR_NAME: &str = "sessions";

/// The model-facing transcript of a session, which the production writer
/// ([`GrokSessionWriter`]) produces.
pub const CHAT_HISTORY_FILE_NAME: &str = "chat_history.jsonl";

/// The session's metadata, without which grok 0.2.82 does not find the
/// session to resume.
pub const SUMMARY_FILE_NAME: &str = "summary.json";

/// The search index every session of the store shares.
pub const SEARCH_INDEX_FILE_NAME: &str = "session_search.sqlite";

/// How long `grok sessions search` may take to create an empty index. grok
/// 0.2.82 took under a second on the dev shell (2026-11-15); the bound only
/// stops a binary that hangs.
pub const INDEX_SCHEMA_TIMEOUT: Duration = Duration::from_secs(60);

/// How long an install waits for a running grok to release the index.
const INDEX_BUSY_TIMEOUT: Duration = Duration::from_secs(30);

/// The `meta` key under which Grok records its index schema version
/// (`3` in grok 0.2.82).
const SCHEMA_VERSION_KEY: &str = "session_search_schema_version";

/// The tables an install reads or writes. The full-text table and its
/// triggers are Grok's: an insert into `session_docs` fills the full-text
/// table through Grok's own trigger.
const INDEX_TABLES: [&str; 2] = ["meta", "session_docs"];

/// The term an empty index is created for. Any term creates it; this one
/// matches no session.
const SCHEMA_PROBE_TERM: &str = "agent-harbor-index-schema-probe";

/// Why a session could not be installed.
#[derive(Debug, thiserror::Error)]
pub enum GrokStoreError {
    #[error(
        "Grok Build's home is unknown: {GROK_HOME_ENV} is not set and the home directory cannot \
         be determined"
    )]
    NoHome,

    #[error("{0:?} is not a Grok Build session id: Grok names its sessions by UUIDs")]
    InvalidSessionId(String),

    #[error("the session's working directory {} is not absolute", .0.display())]
    RelativeCwd(PathBuf),

    #[error(
        "a Grok Build session with ID {session_id} already exists at {}; it is never \
         overwritten. Pass --session-id <new-uuid> to install the copy under another ID",
        .existing.display()
    )]
    SessionExists {
        session_id: String,
        existing: PathBuf,
    },

    #[error("the session history to install is not Grok's chat_history.jsonl: {0}")]
    History(String),

    #[error(
        "Grok's search index {} already names session {session_id}; it is never overwritten",
        .index.display()
    )]
    IndexHasSession { index: PathBuf, session_id: String },

    #[error(
        "Grok's search index {} has another schema than the installed grok creates ({detail}); \
         Agent Harbor writes only an index of the installed grok's schema",
        .index.display()
    )]
    IndexSchemaMismatch { index: PathBuf, detail: String },

    #[error(
        "Grok's search index {} exists, but the installed grok's schema could not be read: \
         {reason}",
        .index.display()
    )]
    IndexSchemaUnavailable { index: PathBuf, reason: String },

    #[error("failed to update Grok's search index {}: {source}", .index.display())]
    Index {
        index: PathBuf,
        #[source]
        source: rusqlite::Error,
    },

    #[error("failed to scan Grok's session store {}: {source}", .path.display())]
    Scan {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to install the session at {}: {source}", .path.display())]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// The schema of Grok's search index as one grok binary creates it: the
/// `CREATE TABLE` statements of the tables an install reads and writes, and
/// the schema version Grok records in `meta`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GrokIndexSchema {
    /// `(name, sql)` of each of [`INDEX_TABLES`], as `sqlite_master` holds it.
    tables: Vec<(String, String)>,
    /// The `session_search_schema_version` value.
    version: String,
}

impl GrokIndexSchema {
    /// The schema of the index Grok binary `binary` creates: `grok sessions
    /// search` in a scratch home, whose empty `sessions/` directory it indexes
    /// offline (grok 0.2.82, 2026-11-15), then the tables of the index it
    /// leaves. The binary runs with a cleared environment (only `PATH`, so a
    /// wrapper script finds its runtime): no credential, configuration or
    /// session of the caller reaches it, and nothing it writes outlives the
    /// call.
    ///
    /// # Errors
    ///
    /// The binary cannot be run, does not exit within `timeout` (it is then
    /// killed), exits with a failure, or leaves no index with the tables an
    /// install writes and a schema version.
    pub fn from_binary(binary: &Path, timeout: Duration) -> anyhow::Result<Self> {
        use anyhow::{Context as _, bail};
        let scratch = tempfile::tempdir().context("create a scratch home for Grok's index")?;
        let home = scratch.path().join("home");
        let grok_home = scratch.path().join("grok");
        let sessions = grok_home.join(SESSIONS_DIR_NAME);
        for dir in [&home, &sessions] {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        // The binary's diagnostics go to a file: a pipe nobody reads while
        // the loop below waits would stall a binary that writes a lot.
        let stderr_path = scratch.path().join("stderr.log");
        let stderr_file = std::fs::File::create(&stderr_path)
            .with_context(|| format!("create {}", stderr_path.display()))?;
        let mut command = Command::new(binary);
        command
            .args(["sessions", "search", SCHEMA_PROBE_TERM])
            .env_clear()
            .env("HOME", &home)
            .env(GROK_HOME_ENV, &grok_home)
            .current_dir(scratch.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr_file));
        if let Some(path) = std::env::var_os("PATH") {
            command.env("PATH", path);
        }
        let mut child = command
            .spawn()
            .with_context(|| format!("run `{} sessions search`", binary.display()))?;
        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = child.try_wait().context("wait for `grok sessions search`")? {
                break status;
            }
            if Instant::now() >= deadline {
                // The child is the one this call spawned; nothing else is
                // signalled.
                let _ = child.kill();
                let _ = child.wait();
                bail!(
                    "`{} sessions search` did not exit within {timeout:?} while reading Grok's \
                     index schema",
                    binary.display()
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        if !status.success() {
            let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
            bail!(
                "`{} sessions search` failed ({status}) while reading Grok's index schema: {}",
                binary.display(),
                stderr.trim()
            );
        }
        let index = sessions.join(SEARCH_INDEX_FILE_NAME);
        if !index.is_file() {
            bail!(
                "`{} sessions search` left no index at {}",
                binary.display(),
                index.display()
            );
        }
        let connection =
            Connection::open(&index).with_context(|| format!("open {}", index.display()))?;
        Self::read(&connection).with_context(|| format!("read the schema of {}", index.display()))
    }

    /// The schema of the open index `connection`.
    ///
    /// # Errors
    ///
    /// A table an install writes, or the schema version, is missing.
    pub fn read(connection: &Connection) -> anyhow::Result<Self> {
        let mut tables = Vec::new();
        for name in INDEX_TABLES {
            let sql: Option<String> = connection
                .query_row(
                    "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    params![name],
                    |row| row.get(0),
                )
                .optional()?;
            let sql = sql.ok_or_else(|| anyhow::anyhow!("the index has no `{name}` table"))?;
            tables.push((name.to_string(), sql));
        }
        let version: Option<String> = connection
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![SCHEMA_VERSION_KEY],
                |row| row.get(0),
            )
            .optional()?;
        let version =
            version.ok_or_else(|| anyhow::anyhow!("the index records no {SCHEMA_VERSION_KEY}"))?;
        Ok(Self { tables, version })
    }

    /// The schema version Grok records (`3` for grok 0.2.82).
    pub fn version(&self) -> &str {
        &self.version
    }

    /// How `self` (an existing index) differs from `expected`, or `None`.
    fn difference(&self, expected: &Self) -> Option<String> {
        if self.version != expected.version {
            return Some(format!(
                "{SCHEMA_VERSION_KEY} {} instead of {}",
                self.version, expected.version
            ));
        }
        self.tables
            .iter()
            .zip(&expected.tables)
            .find(|(found, wanted)| found != wanted)
            .map(|((name, _), _)| format!("the `{name}` table is defined differently"))
    }
}

/// What [`GrokSessionStore::install`] wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GrokInstall {
    /// The session's directory.
    pub session_dir: PathBuf,
    /// Its `chat_history.jsonl`, the installed history.
    pub chat_history: PathBuf,
    /// Whether a row was added to an existing search index (`false` when no
    /// index exists yet: Grok builds it from the session directories).
    pub indexed: bool,
}

/// A Grok Build session store rooted at a `GROK_HOME`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GrokSessionStore {
    /// `$GROK_HOME`, or `~/.grok`.
    pub grok_home: PathBuf,
}

impl GrokSessionStore {
    /// The store at `grok_home`.
    pub fn new(grok_home: impl Into<PathBuf>) -> Self {
        Self {
            grok_home: grok_home.into(),
        }
    }

    /// The store Grok itself uses for this process environment: `$GROK_HOME`
    /// when set and non-empty, else `~/.grok`.
    ///
    /// # Errors
    ///
    /// Neither is known.
    pub fn from_env() -> Result<Self, GrokStoreError> {
        Self::from_env_value(std::env::var_os(GROK_HOME_ENV), dirs::home_dir())
    }

    /// [`Self::from_env`] with its inputs explicit, for tests.
    ///
    /// # Errors
    ///
    /// Neither input names a directory.
    pub fn from_env_value(
        grok_home: Option<std::ffi::OsString>,
        home: Option<PathBuf>,
    ) -> Result<Self, GrokStoreError> {
        match grok_home.filter(|value| !value.is_empty()) {
            Some(dir) => Ok(Self::new(PathBuf::from(dir))),
            None => home.map(|home| Self::new(home.join(".grok"))).ok_or(GrokStoreError::NoHome),
        }
    }

    /// `<GROK_HOME>/sessions`.
    pub fn sessions_dir(&self) -> PathBuf {
        self.grok_home.join(SESSIONS_DIR_NAME)
    }

    /// The shared search index.
    pub fn search_index(&self) -> PathBuf {
        self.sessions_dir().join(SEARCH_INDEX_FILE_NAME)
    }

    /// Where the session `session_id` recorded in `cwd` belongs:
    /// `sessions/<encoded canonical cwd>/<session-id>/`.
    pub fn session_dir(&self, cwd: &Path, session_id: &str) -> PathBuf {
        self.sessions_dir()
            .join(ah_core::agent_paths::grok_project_dir_name(
                &canonical_working_directory(cwd),
            ))
            .join(session_id)
    }

    /// The model Grok is configured to start with: `[models] default` of
    /// `<GROK_HOME>/config.toml`, when it names one.
    ///
    /// grok 0.2.82 restores a resumed session's model from its
    /// `summary.json` `current_model_id` and does not load a session without
    /// one (2026-11-15: "Session does not exist"); a model its configuration
    /// does not define is sent to xAI's own endpoint. An imported session is
    /// therefore stamped with the configured default, so it resumes on the
    /// model and endpoint a new session would use.
    fn configured_default_model(&self) -> Option<String> {
        let text = std::fs::read_to_string(self.grok_home.join("config.toml")).ok()?;
        let config: toml::Value = toml::from_str(&text).ok()?;
        config
            .get("models")?
            .get("default")?
            .as_str()
            .filter(|model| !model.trim().is_empty())
            .map(str::to_string)
    }

    /// The session directories named `session_id` under any working
    /// directory of the store.
    fn existing_sessions(&self, session_id: &str) -> Result<Vec<PathBuf>, GrokStoreError> {
        let sessions = self.sessions_dir();
        let groups = match std::fs::read_dir(&sessions) {
            Ok(groups) => groups,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => {
                return Err(GrokStoreError::Scan {
                    path: sessions,
                    source,
                });
            }
        };
        let mut found = Vec::new();
        for group in groups {
            let group = group.map_err(|source| GrokStoreError::Scan {
                path: sessions.clone(),
                source,
            })?;
            let candidate = group.path().join(session_id);
            if candidate.exists() {
                found.push(candidate);
            }
        }
        Ok(found)
    }

    /// Install the session `session_id`, recorded in `cwd`, whose history is
    /// `chat_history` (the production [`GrokSessionWriter`]'s
    /// `chat_history.jsonl`), so that `grok --resume <session_id>` run in
    /// `cwd` with this `GROK_HOME` resumes it: its directory with
    /// `chat_history.jsonl` and `summary.json`, and its row in an existing
    /// search index (see the module documentation).
    ///
    /// `index_schema` is asked only when the index exists, for the schema the
    /// installed grok creates; it is usually [`GrokIndexSchema::from_binary`]
    /// of the binary that will resume the session.
    ///
    /// Nothing is written unless everything can be: the id is checked free in
    /// the whole store and in the index, the index's schema is checked, and
    /// the row is committed only after the files are written (they are
    /// removed again when the commit fails).
    ///
    /// # Errors
    ///
    /// [`GrokStoreError`]: the id is no UUID or is taken, the history does not
    /// parse, the index has another schema or already names the session, or a
    /// write fails.
    pub fn install(
        &self,
        cwd: &Path,
        session_id: &str,
        chat_history: &[u8],
        index_schema: impl FnOnce() -> anyhow::Result<GrokIndexSchema>,
    ) -> Result<GrokInstall, GrokStoreError> {
        if uuid::Uuid::parse_str(session_id).is_err() {
            return Err(GrokStoreError::InvalidSessionId(session_id.to_string()));
        }
        if !cwd.is_absolute() {
            return Err(GrokStoreError::RelativeCwd(cwd.to_path_buf()));
        }
        let entries = GrokSessionWriter::parse_jsonl(chat_history)
            .map_err(|error| GrokStoreError::History(format!("{error:#}")))?;
        let document = SessionDocument::of(&entries);
        if let Some(existing) = self.existing_sessions(session_id)?.into_iter().next() {
            return Err(GrokStoreError::SessionExists {
                session_id: session_id.to_string(),
                existing,
            });
        }
        let cwd = canonical_working_directory(cwd);
        let session_dir = self.session_dir(&cwd, session_id);
        let now = chrono::Utc::now();

        // The index first, so a refusal leaves nothing behind.
        let index_path = self.search_index();
        let mut connection = if index_path.is_file() {
            Some(open_index(&index_path, index_schema)?)
        } else {
            None
        };
        let index_error = |source| GrokStoreError::Index {
            index: index_path.clone(),
            source,
        };
        let transaction = match connection.as_mut() {
            Some(connection) => {
                let transaction = connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(index_error)?;
                let taken: Option<i64> = transaction
                    .query_row(
                        "SELECT 1 FROM session_docs WHERE session_id = ?1",
                        params![session_id],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(index_error)?;
                if taken.is_some() {
                    return Err(GrokStoreError::IndexHasSession {
                        index: index_path.clone(),
                        session_id: session_id.to_string(),
                    });
                }
                // A plain INSERT: the row is new, and a conflict fails
                // instead of replacing another session's row.
                transaction
                    .execute(
                        "INSERT INTO session_docs \
                         (session_id, cwd, updated_at, title, content, content_hash, \
                          last_indexed_offset) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)",
                        params![
                            session_id,
                            cwd.to_string_lossy(),
                            now.timestamp(),
                            document.title,
                            document.content,
                            hex::encode(Sha256::digest(document.content.as_bytes())),
                        ],
                    )
                    .map_err(index_error)?;
                Some(transaction)
            }
            None => None,
        };

        let model = self.configured_default_model().or_else(|| document.model.clone());
        let summary = summary_json(session_id, &cwd, &document, model, &now);
        let written = write_session_dir(&session_dir, &summary, chat_history);
        let committed = match (written, transaction) {
            (Err(error), _) => Err(error),
            (Ok(()), Some(transaction)) => transaction.commit().map_err(index_error),
            (Ok(()), None) => Ok(()),
        };
        if let Err(error) = committed {
            // Only the directory this install created is removed.
            let _ = std::fs::remove_dir_all(&session_dir);
            return Err(error);
        }
        Ok(GrokInstall {
            chat_history: session_dir.join(CHAT_HISTORY_FILE_NAME),
            session_dir,
            indexed: connection.is_some(),
        })
    }
}

/// The canonical form of a working directory, as Grok sees it: Grok groups
/// sessions by its process working directory, which the kernel reports with
/// symlinks resolved. A directory that does not exist is used as given.
pub fn canonical_working_directory(cwd: &Path) -> PathBuf {
    dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf())
}

/// Open the existing index at `path` and check that its schema is the one
/// `expected` reports.
fn open_index(
    path: &Path,
    expected: impl FnOnce() -> anyhow::Result<GrokIndexSchema>,
) -> Result<Connection, GrokStoreError> {
    let index_error = |source| GrokStoreError::Index {
        index: path.to_path_buf(),
        source,
    };
    let connection = Connection::open(path).map_err(index_error)?;
    connection.busy_timeout(INDEX_BUSY_TIMEOUT).map_err(index_error)?;
    let found = GrokIndexSchema::read(&connection).map_err(|error| {
        GrokStoreError::IndexSchemaMismatch {
            index: path.to_path_buf(),
            detail: format!("{error:#}"),
        }
    })?;
    let expected = expected().map_err(|error| GrokStoreError::IndexSchemaUnavailable {
        index: path.to_path_buf(),
        reason: format!("{error:#}"),
    })?;
    if let Some(detail) = found.difference(&expected) {
        return Err(GrokStoreError::IndexSchemaMismatch {
            index: path.to_path_buf(),
            detail,
        });
    }
    Ok(connection)
}

/// Create `session_dir` (it must not exist) with `summary.json`, then the
/// history, whose presence marks the session complete.
fn write_session_dir(
    session_dir: &Path,
    summary: &serde_json::Value,
    chat_history: &[u8],
) -> Result<(), GrokStoreError> {
    let write_error = |path: &Path| {
        let path = path.to_path_buf();
        move |source| GrokStoreError::Write { path, source }
    };
    if let Some(parent) = session_dir.parent() {
        std::fs::create_dir_all(parent).map_err(write_error(parent))?;
    }
    // `create_dir`, not `create_dir_all`: a directory that appeared since
    // the scan is another session's, and is left alone.
    std::fs::create_dir(session_dir).map_err(|source| {
        if source.kind() == std::io::ErrorKind::AlreadyExists {
            GrokStoreError::SessionExists {
                session_id: session_dir
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                existing: session_dir.to_path_buf(),
            }
        } else {
            GrokStoreError::Write {
                path: session_dir.to_path_buf(),
                source,
            }
        }
    })?;
    let summary_path = session_dir.join(SUMMARY_FILE_NAME);
    let summary_bytes = serde_json::to_vec_pretty(summary).expect("a JSON value serializes");
    write_new_file(&summary_path, &summary_bytes).map_err(write_error(&summary_path))?;
    let history_path = session_dir.join(CHAT_HISTORY_FILE_NAME);
    write_new_file(&history_path, chat_history).map_err(write_error(&history_path))
}

/// Write `bytes` to the new file `path` (never an existing one).
fn write_new_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// What `summary.json` and the index row say of a session, read from its
/// history.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SessionDocument {
    /// The session's title: its first prompt.
    title: String,
    /// The searchable text: every prompt, as Grok indexes the user turns.
    content: String,
    /// Every entry of the history.
    messages: usize,
    /// The user and assistant entries.
    chat_messages: usize,
    /// The model of the last assistant entry that names one.
    model: Option<String>,
}

/// The longest title an install gives a session, in characters.
const TITLE_MAX_CHARS: usize = 80;

/// The title of a session whose history holds no prompt.
const UNTITLED: &str = "Agent Harbor import";

impl SessionDocument {
    fn of(entries: &[GrokChatEntry]) -> Self {
        let prompts: Vec<String> = entries
            .iter()
            .filter(|entry| entry.entry_type == "user")
            .map(|entry| {
                entry
                    .content_blocks
                    .iter()
                    .flatten()
                    .map(|block| block.text.as_str())
                    .chain(entry.content.as_deref())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .filter(|prompt| !prompt.trim().is_empty())
            .collect();
        let title = prompts
            .first()
            .and_then(|prompt| prompt.lines().find(|line| !line.trim().is_empty()))
            .map(|line| line.trim().chars().take(TITLE_MAX_CHARS).collect())
            .unwrap_or_else(|| UNTITLED.to_string());
        Self {
            title,
            content: prompts.join("\n\n"),
            messages: entries.len(),
            chat_messages: entries
                .iter()
                .filter(|entry| matches!(entry.entry_type.as_str(), "user" | "assistant"))
                .count(),
            model: entries.iter().rev().find_map(|entry| entry.model_id.clone()),
        }
    }
}

/// The `summary.json` of an installed session: the fields grok 0.2.82
/// writes for a session of its own that the resume reads (`info.id`,
/// `info.cwd`, the title, the timestamps, the message counts, the model and
/// the chat format version; `specs/3rd-Party-Agents/Grok-Build.md` §
/// `summary.json`). `model` is Grok's configured default
/// ([`GrokSessionStore::configured_default_model`]), else the history's.
fn summary_json(
    session_id: &str,
    cwd: &Path,
    document: &SessionDocument,
    model: Option<String>,
    now: &chrono::DateTime<chrono::Utc>,
) -> serde_json::Value {
    let now = now.to_rfc3339();
    serde_json::json!({
        "info": {
            "id": session_id,
            "cwd": cwd.to_string_lossy(),
        },
        "session_summary": document.title,
        "generated_title": document.title,
        "created_at": now,
        "updated_at": now,
        "num_messages": document.messages,
        "num_chat_messages": document.chat_messages,
        "current_model_id": model
            .unwrap_or_else(|| ah_domain_types::model_defaults::provider_model("xai")),
        "chat_format_version": 1,
    })
}

#[cfg(test)]
mod tests {
    //! The install against a real directory tree and a real SQLite index. The
    //! index here is created by this test with the schema grok 0.2.82 creates
    //! (`sqlite_master` of the index `grok sessions search` left in an empty
    //! home, 2026-11-15), because the point is what the install does with an
    //! index another session already uses; that a real grok resumes what it
    //! installs is proven by the native resume history matrix
    //! (`tests/e2e-tests/acp-client-runs-scenario`). The stand-in binaries are
    //! shell scripts, because the point there is what this code does with a
    //! binary that misbehaves.
    use super::*;
    use ah_core::{
        AgentSessionWriter as _, ObservedEvent, ObservedEventKind, ObservedEventTimeline,
    };

    /// Grok 0.2.82's index schema (see the module comment).
    const GROK_0_2_82_INDEX: &str = r#"
        CREATE TABLE meta (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );
        CREATE TABLE session_docs (
            session_id TEXT PRIMARY KEY,
            cwd TEXT NOT NULL,
            updated_at INTEGER NOT NULL,
            title TEXT NOT NULL,
            content TEXT NOT NULL,
            content_hash TEXT NOT NULL
        , last_indexed_offset INTEGER NOT NULL DEFAULT 0);
        CREATE VIRTUAL TABLE session_docs_fts USING fts5(
            title,
            content,
            content='session_docs',
            content_rowid='rowid'
        );
        CREATE TRIGGER session_docs_ai AFTER INSERT ON session_docs BEGIN
            INSERT INTO session_docs_fts(rowid, title, content)
            VALUES (new.rowid, new.title, new.content);
        END;
        CREATE TRIGGER session_docs_ad AFTER DELETE ON session_docs BEGIN
            INSERT INTO session_docs_fts(session_docs_fts, rowid, title, content)
            VALUES ('delete', old.rowid, old.title, old.content);
        END;
        CREATE TRIGGER session_docs_au AFTER UPDATE ON session_docs BEGIN
            INSERT INTO session_docs_fts(session_docs_fts, rowid, title, content)
            VALUES ('delete', old.rowid, old.title, old.content);
            INSERT INTO session_docs_fts(rowid, title, content)
            VALUES (new.rowid, new.title, new.content);
        END;
        INSERT INTO meta (key, value) VALUES ('session_search_schema_version', '3');
    "#;

    /// The other session an existing index already holds.
    const OTHER_ID: &str = "01a1df6d-1252-7870-8b0b-95d9493fd467";
    const OTHER_ROW: (&str, &str, i64, &str, &str, &str, i64) = (
        OTHER_ID,
        "/elsewhere",
        1_794_749_829,
        "Other session",
        "OTHER-SESSION-PROMPT",
        "6365b12d12a88bb7f0f1dcfe736fc2d552b2142bafc185e947e079270665ae38",
        359,
    );
    const NEW_ID: &str = "01a1df6d-0002-7000-8000-000000000002";

    fn history(prompt: &str) -> Vec<u8> {
        let metadata = ah_core::SessionMetadata::new(NEW_ID.to_string(), PathBuf::from("/w"));
        let mut timeline = ObservedEventTimeline::new(ah_core::AgentType::Grok, metadata);
        for (index, kind) in [
            ObservedEventKind::UserMessage {
                content: prompt.to_string(),
            },
            ObservedEventKind::AgentMessage {
                content: "done".to_string(),
                is_thinking: false,
            },
        ]
        .into_iter()
        .enumerate()
        {
            timeline.push_event(ObservedEvent::new(format!("e{index}"), kind, index as u64));
        }
        GrokSessionWriter::new()
            .generate_session_file(&timeline, timeline.len(), &timeline.session)
            .expect("the production writer writes the history")
            .bytes
    }

    /// A store with an index holding [`OTHER_ROW`].
    fn store_with_index(root: &Path) -> GrokSessionStore {
        let store = GrokSessionStore::new(root.join("grok"));
        std::fs::create_dir_all(store.sessions_dir()).expect("sessions dir");
        let connection = Connection::open(store.search_index()).expect("open index");
        connection.execute_batch(GROK_0_2_82_INDEX).expect("schema");
        let (id, cwd, updated, title, content, hash, offset) = OTHER_ROW;
        connection
            .execute(
                "INSERT INTO session_docs VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![id, cwd, updated, title, content, hash, offset],
            )
            .expect("other row");
        store
    }

    fn schema_of(store: &GrokSessionStore) -> anyhow::Result<GrokIndexSchema> {
        GrokIndexSchema::read(&Connection::open(store.search_index())?)
    }

    fn rows(store: &GrokSessionStore) -> Vec<(String, String, i64, String, String, String, i64)> {
        let connection = Connection::open(store.search_index()).expect("open index");
        let mut statement = connection
            .prepare("SELECT * FROM session_docs ORDER BY session_id")
            .expect("query");
        statement
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            })
            .expect("rows")
            .collect::<Result<_, _>>()
            .expect("rows")
    }

    fn search(store: &GrokSessionStore, term: &str) -> Vec<String> {
        let connection = Connection::open(store.search_index()).expect("open index");
        let mut statement = connection
            .prepare(
                "SELECT session_docs.session_id FROM session_docs_fts \
                 JOIN session_docs ON session_docs.rowid = session_docs_fts.rowid \
                 WHERE session_docs_fts MATCH ?1",
            )
            .expect("query");
        statement
            .query_map(params![term], |row| row.get(0))
            .expect("search")
            .collect::<Result<_, _>>()
            .expect("search")
    }

    /// The install adds the new session's row to an index another session
    /// uses, leaves that session's row exactly as it was, and makes the new
    /// session findable through Grok's own full-text table.
    #[test]
    fn an_install_adds_its_row_and_keeps_every_other_row() {
        let root = tempfile::tempdir().expect("tempdir");
        let store = store_with_index(root.path());
        std::fs::write(
            store.grok_home.join("config.toml"),
            "[models]\ndefault = \"grok-configured-default\"\n",
        )
        .expect("config");
        let cwd = root.path().join("work");
        std::fs::create_dir_all(&cwd).expect("cwd");
        let installed = store
            .install(&cwd, NEW_ID, &history("IMPORTED-PROMPT first turn"), || {
                schema_of(&store)
            })
            .expect("install");
        assert!(installed.indexed);
        assert_eq!(
            installed.session_dir,
            store.session_dir(&cwd, NEW_ID),
            "grouped under the encoded canonical cwd"
        );
        let summary: serde_json::Value = serde_json::from_slice(
            &std::fs::read(installed.session_dir.join(SUMMARY_FILE_NAME)).expect("summary"),
        )
        .expect("summary JSON");
        assert_eq!(summary["info"]["id"], NEW_ID);
        assert_eq!(
            summary["info"]["cwd"],
            canonical_working_directory(&cwd).to_string_lossy().as_ref()
        );
        assert_eq!(summary["session_summary"], "IMPORTED-PROMPT first turn");
        assert_eq!(summary["current_model_id"], "grok-configured-default");
        assert_eq!(summary["chat_format_version"], 1);
        assert!(
            std::fs::read(&installed.chat_history)
                .expect("history")
                .windows(15)
                .any(|window| window == b"IMPORTED-PROMPT")
        );
        let rows = rows(&store);
        assert_eq!(rows.len(), 2, "{rows:?}");
        let other = OTHER_ROW;
        assert_eq!(
            rows.iter().find(|row| row.0 == OTHER_ID),
            Some(&(
                other.0.to_string(),
                other.1.to_string(),
                other.2,
                other.3.to_string(),
                other.4.to_string(),
                other.5.to_string(),
                other.6
            )),
            "the other session's row is unchanged"
        );
        let new = rows.iter().find(|row| row.0 == NEW_ID).expect("the new row");
        assert_eq!(new.3, "IMPORTED-PROMPT first turn");
        assert_eq!(new.6, 0, "nothing of updates.jsonl is indexed yet");
        assert_eq!(search(&store, "IMPORTED"), vec![NEW_ID.to_string()]);
        assert_eq!(search(&store, "OTHER"), vec![OTHER_ID.to_string()]);
    }

    /// No index yet: the session directory is installed and no index is
    /// created (Grok builds it from the session directories), and the schema
    /// of the installed grok is not even asked for.
    #[test]
    fn without_an_index_none_is_created() {
        let root = tempfile::tempdir().expect("tempdir");
        let store = GrokSessionStore::new(root.path().join("grok"));
        let installed = store
            .install(root.path(), NEW_ID, &history("prompt"), || {
                panic!("no index, no schema needed")
            })
            .expect("install");
        assert!(!installed.indexed);
        assert!(installed.chat_history.is_file());
        assert!(!store.search_index().exists());
    }

    /// Nothing is replaced: an id any working directory holds, a row the
    /// index already has, and an index of another schema are refused, and the
    /// refusal leaves the store as it was.
    #[test]
    fn taken_ids_and_foreign_schemas_are_refused_without_a_trace() {
        let root = tempfile::tempdir().expect("tempdir");
        let store = store_with_index(root.path());
        let before = rows(&store);

        // The id is taken under another working directory.
        let elsewhere = store.sessions_dir().join("%2Felsewhere").join(NEW_ID);
        std::fs::create_dir_all(&elsewhere).expect("other session dir");
        let error = store
            .install(root.path(), NEW_ID, &history("p"), || schema_of(&store))
            .expect_err("taken id");
        assert!(
            matches!(error, GrokStoreError::SessionExists { .. }),
            "{error}"
        );
        std::fs::remove_dir(&elsewhere).expect("remove the stand-in");

        // The index already names the session.
        let error = store
            .install(root.path(), OTHER_ID, &history("p"), || schema_of(&store))
            .expect_err("indexed id");
        assert!(
            matches!(error, GrokStoreError::IndexHasSession { .. }),
            "{error}"
        );

        // The installed grok creates another schema.
        let error = store
            .install(root.path(), NEW_ID, &history("p"), || {
                let mut schema = schema_of(&store)?;
                schema.version = "4".to_string();
                Ok(schema)
            })
            .expect_err("foreign schema");
        assert!(
            matches!(error, GrokStoreError::IndexSchemaMismatch { .. }),
            "{error}"
        );

        // The installed grok's schema cannot be read.
        let error = store
            .install(root.path(), NEW_ID, &history("p"), || {
                anyhow::bail!("no grok")
            })
            .expect_err("no schema");
        assert!(
            matches!(error, GrokStoreError::IndexSchemaUnavailable { .. }),
            "{error}"
        );

        // Not a UUID, not Grok history.
        assert!(matches!(
            store.install(root.path(), "not-a-uuid", &history("p"), || schema_of(
                &store
            )),
            Err(GrokStoreError::InvalidSessionId(_))
        ));
        assert!(matches!(
            store.install(root.path(), NEW_ID, b"{not json", || schema_of(&store)),
            Err(GrokStoreError::History(_))
        ));
        assert!(!store.session_dir(root.path(), NEW_ID).exists());
        assert!(!store.session_dir(root.path(), OTHER_ID).exists());
        assert_eq!(rows(&store), before, "a refusal leaves the index as it was");
    }

    /// `GROK_HOME` relocates the store; otherwise it is `~/.grok`.
    #[test]
    fn the_store_follows_grok_home() {
        assert_eq!(
            GrokSessionStore::from_env_value(Some("/g".into()), Some(PathBuf::from("/h")))
                .expect("store")
                .grok_home,
            PathBuf::from("/g")
        );
        assert_eq!(
            GrokSessionStore::from_env_value(Some("".into()), Some(PathBuf::from("/h")))
                .expect("store")
                .grok_home,
            PathBuf::from("/h/.grok")
        );
        assert!(matches!(
            GrokSessionStore::from_env_value(None, None),
            Err(GrokStoreError::NoHome)
        ));
    }

    #[cfg(unix)]
    fn script(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;
        let path = dir.join("grok");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).expect("write the stand-in");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("make the stand-in executable");
        path
    }

    /// The schema is refused unless the binary leaves an index.
    #[cfg(unix)]
    #[test]
    fn a_binary_that_leaves_no_index_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing =
            GrokIndexSchema::from_binary(Path::new("/nonexistent/grok"), INDEX_SCHEMA_TIMEOUT)
                .expect_err("no binary");
        assert!(
            format!("{missing:#}").contains("sessions search"),
            "{missing:#}"
        );
        let none =
            GrokIndexSchema::from_binary(&script(dir.path(), "exit 0"), INDEX_SCHEMA_TIMEOUT)
                .expect_err("no index");
        assert!(format!("{none:#}").contains("left no index"), "{none:#}");
        let failed = GrokIndexSchema::from_binary(
            &script(dir.path(), "echo broken >&2; exit 3"),
            INDEX_SCHEMA_TIMEOUT,
        )
        .expect_err("a failed run");
        assert!(format!("{failed:#}").contains("broken"), "{failed:#}");
        let hung = GrokIndexSchema::from_binary(
            &script(dir.path(), "exec sleep 30"),
            Duration::from_millis(300),
        )
        .expect_err("a hung run");
        assert!(format!("{hung:#}").contains("did not exit"), "{hung:#}");
    }
}
