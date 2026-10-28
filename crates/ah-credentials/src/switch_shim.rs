// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The credential-switching shim's protocol, its native-login writer and
//! both ends of its channel
//! (`specs/3rd-Party-Agents/Credential-Switching-Shim.md`, ACS-AREQ1).
//!
//! The shim runs beside an agent, owns no credential, and writes the native
//! login file the proxy side of the session orders it to write, so that the
//! agent itself presents the new account (M1 and M2 of
//! `specs/3rd-Party-Agents/Credential-Switching.md` § Methods) instead of the
//! proxy rewriting the agent's identity (M6).
//!
//! - [`SwitchOrder`] / [`ShimMessage`]: the line protocol (one JSON object
//!   per line). Every order carries the capture session id and the
//!   per-session [`ShimKey`]; `generation` grows with every order of the
//!   session.
//! - [`NativeLoginWriter`]: applies an order inside the agent's
//!   configuration root (never the user's real home): refuses another
//!   session's order, a wrong key, a stale generation, any path that is
//!   absolute, has a `.`/`..` component or a symbolic link, and replaces each
//!   file atomically (a sibling temporary file with the target's mode,
//!   renamed over it, every step relative to a handle on the root and
//!   without following a link), keeping the entries it does not own in a
//!   shared file.
//! - [`serve_shim_channel`]: the shim's end of the channel over any byte
//!   stream (the session's Unix socket).
//! - [`ShimChannel`] / [`LineShimChannel`]: the proxy side's end, which the
//!   switch coordinator orders through.
//! - [`placeholder_switch_login`] / [`placeholder_switch_files`]: the files
//!   of an order for the agents whose strategy writes a login (OpenCode's
//!   and Goose's ChatGPT logins, M1; Claude Code's claude.ai login and
//!   grok's OIDC login, M1′), from the account's placeholder (remote mode;
//!   the device never holds a real credential), in the format the held-login
//!   placeholders already use, and the identity by which the agent's next
//!   request shows whether it adopted them ([`SwitchIdentity`]).
//! - [`retryable_answer`] / [`credential_error_answer`]: the answer M1 and
//!   M1′ give the pending request, in the provider's error shape the
//!   measurements used.
//!
//! Nothing here logs or formats a document or a key: `Debug` redacts both,
//! and refusals name paths and codes only.

use std::fs;
use std::io::{self, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use cap_fs_ext::{DirExt as _, FollowSymlinks, OpenOptionsFollowExt as _};
use cap_std::fs::{Dir, DirBuilder, OpenOptions};
use chrono::{DateTime, Utc};
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::io::{
    AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader,
};

use crate::held_placeholder::{
    CODEX_PLACEHOLDER_ACCOUNT_ID, PLACEHOLDER_LIFETIME, PlaceholderDescriptor,
};
use crate::types::AgentSoftware;

/// How long the coordinator waits for the shim's answer by default
/// (`deadline_ms` of the spec's example order).
pub const DEFAULT_SWITCH_DEADLINE: Duration = Duration::from_millis(2000);

/// The longest line either end reads; a longer one is refused. A login
/// document is a few kilobytes.
pub const MAX_LINE_BYTES: usize = 256 * 1024;

/// The `method` of a native-file order.
pub const NATIVE_FILE_METHOD: &str = "native-file";

/// The per-session key both ends of a shim channel are handed at launch.
/// It is never written to the agent's environment. `Debug` redacts it and
/// comparison takes the same time whatever the keys' contents.
#[derive(Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ShimKey(String);

impl ShimKey {
    /// A fresh random key (32 bytes, hex).
    pub fn generate() -> Self {
        let bytes: [u8; 32] = rand::random();
        Self(hex::encode(bytes))
    }

    /// A key from its text (as handed to the shim at launch).
    pub fn from_text(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    /// Whether `other` is this key, in time independent of where they differ.
    ///
    /// Both keys are hashed first, so the comparison always runs over the
    /// same 32 bytes and leaks neither where they differ nor the length of
    /// the session's key.
    pub fn matches(&self, other: &ShimKey) -> bool {
        let left = Sha256::digest(self.0.as_bytes());
        let right = Sha256::digest(other.0.as_bytes());
        let difference = left
            .iter()
            .zip(right.iter())
            .fold(0u8, |difference, (a, b)| difference | (a ^ b));
        std::hint::black_box(difference) == 0
    }
}

impl std::fmt::Debug for ShimKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ShimKey(<redacted>)")
    }
}

/// How a file of an order is combined with the file it replaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FileMerge {
    /// The document is the whole file.
    #[default]
    Replace,
    /// The document's top-level entries replace the file's entries of the
    /// same names; the file's other entries are kept (OpenCode's `auth.json`
    /// keeps every provider's login in one object).
    Entries,
}

/// One file of an order.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrderFile {
    /// Relative to the agent's configuration root.
    pub path: String,
    /// The mode of a file that does not exist yet (octal text, `"0600"`); an
    /// existing file keeps its own.
    #[serde(default = "default_mode")]
    pub mode: String,
    /// How the document is combined with the existing file.
    #[serde(default)]
    pub merge: FileMerge,
    /// The agent's lock file beside the login file (a plain file name in the
    /// same directory, grok's `auth.json.lock`), which the shim holds with
    /// an exclusive `flock` while it reads, merges and replaces the file, as
    /// the agent holds it while it reads its login before a refresh
    /// (Credential-Switching-Shim.md § Writing a native login). `None`: the
    /// agent takes no lock the shim knows of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock: Option<String>,
    /// The login document, in the agent's own format.
    pub document: Value,
}

fn default_mode() -> String {
    "0600".to_string()
}

impl std::fmt::Debug for OrderFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrderFile")
            .field("path", &self.path)
            .field("mode", &self.mode)
            .field("merge", &self.merge)
            .field("lock", &self.lock)
            .field("document", &"<redacted>")
            .finish()
    }
}

/// A `switch` order.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SwitchOrder {
    /// The capture session the order is for.
    pub session: String,
    /// The session's shim key.
    pub key: ShimKey,
    /// The order's generation (grows with every order of the session).
    pub generation: u64,
    /// The account the files log in as (a name, never a secret).
    pub account: String,
    /// [`NATIVE_FILE_METHOD`].
    pub method: String,
    /// The files to write.
    pub files: Vec<OrderFile>,
    /// How long the proxy side waits for the answer.
    pub deadline_ms: u64,
}

impl std::fmt::Debug for SwitchOrder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SwitchOrder")
            .field("session", &self.session)
            .field("key", &self.key)
            .field("generation", &self.generation)
            .field("account", &self.account)
            .field("method", &self.method)
            .field("files", &self.files)
            .field("deadline_ms", &self.deadline_ms)
            .finish()
    }
}

/// A file the shim wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WrittenFile {
    /// The order's path.
    pub path: String,
    /// SHA-256 (hex) of the bytes written.
    pub sha256: String,
}

/// A message of the shim channel: an order, or the shim's answer to one.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ShimMessage {
    /// The proxy side's order.
    Switch(SwitchOrder),
    /// Every file of the order is in place.
    Switched {
        /// The order's session.
        session: String,
        /// The order's generation.
        generation: u64,
        /// What was written.
        written: Vec<WrittenFile>,
    },
    /// The order was refused or failed; no file of it was written unless
    /// `reason` says a write failed part-way.
    Failed {
        /// The order's session.
        session: String,
        /// The order's generation.
        generation: u64,
        /// Why ([`ShimRefusal::code`] and a secret-free detail).
        reason: String,
    },
}

/// Why the shim refused or could not apply an order. The text names paths
/// and codes only.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ShimRefusal {
    /// The order is for another capture session.
    #[error("wrong_session: the order is for another capture session")]
    WrongSession,
    /// The order's key is not the session's.
    #[error("bad_key: the order does not carry the session's key")]
    BadKey,
    /// The order is not newer than the newest one applied.
    #[error("stale_generation: generation {generation} is not newer than {newest}")]
    StaleGeneration {
        /// The order's generation.
        generation: u64,
        /// The newest generation applied.
        newest: u64,
    },
    /// Not a native-file order.
    #[error("unsupported_method: {0}")]
    UnsupportedMethod(String),
    /// An order without files.
    #[error("no_files: the order names no file")]
    NoFiles,
    /// A path that is absolute, empty, or has a `.`/`..` component.
    #[error("invalid_path: {0}")]
    InvalidPath(String),
    /// A path with a symbolic link among its directories, which could lead
    /// the write out of the configuration root (refused wherever it points).
    #[error("path_escapes_root: {0}")]
    PathEscapesRoot(String),
    /// The target exists and is not a regular file.
    #[error("not_a_regular_file: {0}")]
    NotARegularFile(String),
    /// The mode is not an octal permission set.
    #[error("invalid_mode: {0}")]
    InvalidMode(String),
    /// An entries merge with a document or an existing file that is not a
    /// JSON object.
    #[error("not_an_object: {0}")]
    NotAnObject(String),
    /// A filesystem error (kind only).
    #[error("io: {path}: {kind}")]
    Io {
        /// The order's path.
        path: String,
        /// The error kind.
        kind: String,
    },
}

impl ShimRefusal {
    /// The refusal's stable code (the text before the colon).
    pub fn code(&self) -> &'static str {
        match self {
            Self::WrongSession => "wrong_session",
            Self::BadKey => "bad_key",
            Self::StaleGeneration { .. } => "stale_generation",
            Self::UnsupportedMethod(_) => "unsupported_method",
            Self::NoFiles => "no_files",
            Self::InvalidPath(_) => "invalid_path",
            Self::PathEscapesRoot(_) => "path_escapes_root",
            Self::NotARegularFile(_) => "not_a_regular_file",
            Self::InvalidMode(_) => "invalid_mode",
            Self::NotAnObject(_) => "not_an_object",
            Self::Io { .. } => "io",
        }
    }

    fn io(path: &str, error: &io::Error) -> Self {
        Self::Io {
            path: path.to_string(),
            kind: error.kind().to_string(),
        }
    }
}

/// The largest existing file an entries merge reads (a login document is a
/// few kilobytes).
const MAX_MERGED_FILE_BYTES: u64 = 1024 * 1024;

/// A validated file of an order, ready to write.
struct PreparedFile {
    /// The order's path.
    path: String,
    /// The directories from the root to the file's parent, in order.
    dirs: Vec<String>,
    /// The file's name inside its parent.
    name: String,
    /// Validated on every platform (an invalid mode is refused), applied
    /// on Unix only.
    #[cfg_attr(not(unix), allow(dead_code))]
    mode: u32,
    /// The agent's lock file in the file's directory, held while the file
    /// is merged and replaced.
    lock: Option<String>,
    /// How the document is combined with the file (merged again under the
    /// lock, which may have changed it since it was checked).
    merge: FileMerge,
    document: Value,
    bytes: Vec<u8>,
}

/// How long the shim waits for the agent's lock on its login file. The
/// agent holds it only while it reads its login and refreshes it; the
/// order's deadline (2 s by default) bounds the whole order anyway.
const LOCK_WAIT: Duration = Duration::from_millis(1500);

/// The bytes the shim writes for `document` merged by `merge` into the file
/// `name` of `dir` (`None`: its directory does not exist yet). An entries
/// merge reads the existing file, which must be a JSON object.
fn render_document(
    dir: Option<&Dir>,
    name: &str,
    path: &str,
    merge: FileMerge,
    document: &Value,
) -> Result<Vec<u8>, ShimRefusal> {
    let document = match merge {
        FileMerge::Replace => document.clone(),
        FileMerge::Entries => {
            let Some(entries) = document.as_object() else {
                return Err(ShimRefusal::NotAnObject(path.to_string()));
            };
            let existing = match dir {
                Some(dir) => match dir.symlink_metadata(name) {
                    Ok(metadata) if metadata.is_file() => Some(read_regular_file(dir, name, path)?),
                    Ok(_) => return Err(ShimRefusal::NotARegularFile(path.to_string())),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                    Err(error) => return Err(ShimRefusal::io(path, &error)),
                },
                None => None,
            };
            let mut merged = match existing {
                Some(text) => match serde_json::from_slice::<Value>(&text) {
                    Ok(Value::Object(map)) => map,
                    _ => return Err(ShimRefusal::NotAnObject(path.to_string())),
                },
                None => serde_json::Map::new(),
            };
            for (name, value) in entries {
                merged.insert(name.clone(), value.clone());
            }
            Value::Object(merged)
        }
    };
    let mut bytes = serde_json::to_vec_pretty(&document)
        .map_err(|_| ShimRefusal::NotAnObject(path.to_string()))?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// The agents' own login directories in the user's real home, relative to
/// it, which are never a shim's root (nor contain one): Claude Code's
/// `~/.claude`, grok's `~/.grok`, Codex's `~/.codex`, Gemini CLI's
/// `~/.gemini`, Goose's and OpenCode's XDG directories.
const REAL_LOGIN_DIRS: &[&str] = &[
    ".claude",
    ".grok",
    ".codex",
    ".gemini",
    ".config/goose",
    ".config/opencode",
    ".local/share/opencode",
];

/// The shim's writer: applies orders inside one agent's configuration root
/// for one capture session.
///
/// Every filesystem operation is relative to a handle on the root opened at
/// construction, and every directory below it is opened without following a
/// symbolic link (`cap_std`, `openat` with `O_NOFOLLOW` on unix). A path is
/// checked when the order is prepared and walked again the same way when it
/// is written, so a link put in the path between the two (by the agent, which
/// owns the same home) fails the write instead of redirecting it: there is no
/// window between a check and the rename in which the write could leave the
/// root.
pub struct NativeLoginWriter {
    root: PathBuf,
    root_dir: Dir,
    session: String,
    key: ShimKey,
    newest: Option<u64>,
}

impl std::fmt::Debug for NativeLoginWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeLoginWriter")
            .field("root", &self.root)
            .field("session", &self.session)
            .field("key", &self.key)
            .field("newest", &self.newest)
            .finish()
    }
}

impl NativeLoginWriter {
    /// A writer for `session` under `root` (the session's isolated home,
    /// `CODEX_HOME`, `GOOSE_PATH_ROOT`, ...), which must exist.
    ///
    /// The shim writes only inside a session's isolated home: a `root` that is
    /// the user's real home (the passwd entry's, not `HOME`, which the session
    /// redirects) or one of its ancestors is refused (`PermissionDenied`), so
    /// a launch that got the root wrong can never rewrite the user's own
    /// logins.
    pub fn new(root: &Path, session: impl Into<String>, key: ShimKey) -> io::Result<Self> {
        Self::with_host_home(root, session, key, real_user_home().as_deref())
    }

    /// [`Self::new`] with the user's real home given (`None`: unknown).
    fn with_host_home(
        root: &Path,
        session: impl Into<String>,
        key: ShimKey,
        host_home: Option<&Path>,
    ) -> io::Result<Self> {
        let root = fs::canonicalize(root)?;
        if !root.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                "the configuration root is not a directory",
            ));
        }
        if let Some(home) = host_home {
            let home = fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
            if home.starts_with(&root) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "the configuration root is the user's real home or contains it; the \
                     credential shim writes only inside a session's isolated home",
                ));
            }
            // A root that is (or is inside) one of the real home's own agent
            // login directories: a `GROK_HOME` or Claude Code secure-storage
            // root (M1′) pointed there would rewrite the user's real login.
            if REAL_LOGIN_DIRS.iter().any(|dir| root.starts_with(home.join(dir))) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "the configuration root is one of the user's own agent login \
                     directories; the credential shim writes only inside a session's \
                     isolated home",
                ));
            }
        }
        let root_dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority())?;
        Ok(Self {
            root,
            root_dir,
            session: session.into(),
            key,
            newest: None,
        })
    }

    /// The configuration root (canonical).
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The newest generation applied.
    pub fn newest_generation(&self) -> Option<u64> {
        self.newest
    }

    /// Apply `order` and answer it. Every check runs before anything is
    /// written or created, so a refused order changes nothing.
    pub fn apply(&mut self, order: &SwitchOrder) -> ShimMessage {
        match self.try_apply(order) {
            Ok(written) => {
                tracing::info!(
                    session = %order.session,
                    generation = order.generation,
                    account = %order.account,
                    files = written.len(),
                    "credential shim wrote the ordered native login"
                );
                ShimMessage::Switched {
                    session: order.session.clone(),
                    generation: order.generation,
                    written,
                }
            }
            Err(refusal) => {
                tracing::warn!(
                    session = %order.session,
                    generation = order.generation,
                    code = refusal.code(),
                    reason = %refusal,
                    "credential shim refused an order"
                );
                ShimMessage::Failed {
                    session: order.session.clone(),
                    generation: order.generation,
                    reason: refusal.to_string(),
                }
            }
        }
    }

    fn try_apply(&mut self, order: &SwitchOrder) -> Result<Vec<WrittenFile>, ShimRefusal> {
        if order.session != self.session {
            return Err(ShimRefusal::WrongSession);
        }
        if !self.key.matches(&order.key) {
            return Err(ShimRefusal::BadKey);
        }
        if let Some(newest) = self.newest {
            if order.generation <= newest {
                return Err(ShimRefusal::StaleGeneration {
                    generation: order.generation,
                    newest,
                });
            }
        }
        if order.method != NATIVE_FILE_METHOD {
            return Err(ShimRefusal::UnsupportedMethod(order.method.clone()));
        }
        if order.files.is_empty() {
            return Err(ShimRefusal::NoFiles);
        }
        let prepared = order
            .files
            .iter()
            .map(|file| self.prepare(file))
            .collect::<Result<Vec<_>, _>>()?;
        // The order is accepted: an older one arriving later is ignored
        // whatever happens to the writes below.
        self.newest = Some(order.generation);
        prepared.iter().map(|file| write_prepared(&self.root_dir, file)).collect()
    }

    /// Validate one file and compute what is written. Reads only: a missing
    /// directory is created when the file is written, not here.
    fn prepare(&self, file: &OrderFile) -> Result<PreparedFile, ShimRefusal> {
        let (dirs, name) = split_order_path(&file.path)?;
        let io_refusal = |error: io::Error| ShimRefusal::io(&file.path, &error);
        // The existing directories of the path, each opened without following
        // a link; `None` once one is missing (the rest is created on write).
        let mut parent = Some(self.root_dir.try_clone().map_err(io_refusal)?);
        for dir in &dirs {
            let Some(current) = parent.take() else {
                break;
            };
            parent = open_existing_dir(&current, dir, &file.path)?;
        }
        let existing = match &parent {
            Some(dir) => match dir.symlink_metadata(&name) {
                Ok(metadata) if metadata.is_file() => Some(metadata),
                Ok(_) => return Err(ShimRefusal::NotARegularFile(file.path.clone())),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(io_refusal(error)),
            },
            None => None,
        };
        let mode = match &existing {
            Some(metadata) => file_mode(metadata),
            None => parse_mode(&file.mode)?,
        };
        // The lock is a plain name beside the file (never the file itself),
        // and an existing one must be a regular file: a link or a FIFO there
        // is refused before anything is written.
        if let Some(lock) = &file.lock {
            let (lock_dirs, lock_name) = split_order_path(lock)?;
            if !lock_dirs.is_empty() || lock_name == name {
                return Err(ShimRefusal::InvalidPath(lock.clone()));
            }
            if let Some(dir) = &parent {
                match dir.symlink_metadata(&lock_name) {
                    Ok(metadata) if metadata.is_file() => {}
                    Ok(_) => return Err(ShimRefusal::NotARegularFile(lock.clone())),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(io_refusal(error)),
                }
            }
        }
        let bytes = render_document(
            parent.as_ref().filter(|_| existing.is_some()),
            &name,
            &file.path,
            file.merge,
            &file.document,
        )?;
        Ok(PreparedFile {
            path: file.path.clone(),
            dirs,
            name,
            mode,
            lock: file.lock.clone(),
            merge: file.merge,
            document: file.document.clone(),
            bytes,
        })
    }
}

/// Hold the agent's lock `name` of `dir` exclusively (`flock`, as grok
/// takes `auth.json.lock`), creating it (mode `0600`, without following a
/// link) when the agent has not yet, waiting up to [`LOCK_WAIT`]. The lock
/// is released when the returned file is dropped.
fn acquire_lock(dir: &Dir, name: &str, path: &str) -> Result<fs::File, ShimRefusal> {
    use fs2::FileExt as _;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt as _;
        // A FIFO swapped in must not block the shim before its type is
        // checked on the open handle.
        options.mode(0o600).custom_flags(libc::O_NONBLOCK);
    }
    let file = dir.open_with(name, &options).map_err(|error| {
        #[cfg(unix)]
        if error.raw_os_error() == Some(libc::ELOOP) {
            return ShimRefusal::NotARegularFile(path.to_string());
        }
        ShimRefusal::io(path, &error)
    })?;
    if !file.metadata().map_err(|error| ShimRefusal::io(path, &error))?.is_file() {
        return Err(ShimRefusal::NotARegularFile(path.to_string()));
    }
    let file = file.into_std();
    let deadline = std::time::Instant::now() + LOCK_WAIT;
    loop {
        match file.try_lock_exclusive() {
            Ok(()) => return Ok(file),
            Err(error) if crate::storage::is_lock_contention(&error) => {
                if std::time::Instant::now() >= deadline {
                    return Err(ShimRefusal::io(
                        path,
                        &io::Error::new(io::ErrorKind::TimedOut, "the agent holds its lock"),
                    ));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(ShimRefusal::io(path, &error)),
        }
    }
}

/// The directories and the file name of an order's `path`: a relative path
/// of plain components (no root, no `.` or `..`, not empty).
fn split_order_path(path: &str) -> Result<(Vec<String>, String), ShimRefusal> {
    let invalid = || ShimRefusal::InvalidPath(path.to_string());
    let relative = Path::new(path);
    if path.is_empty() || relative.is_absolute() {
        return Err(invalid());
    }
    let mut components = relative
        .components()
        .map(|component| match component {
            Component::Normal(part) => part.to_str().map(str::to_string).ok_or_else(invalid),
            _ => Err(invalid()),
        })
        .collect::<Result<Vec<_>, _>>()?;
    let name = components.pop().ok_or_else(invalid)?;
    Ok((components, name))
}

/// Open the directory `name` of `parent` without following a link:
/// `Ok(None)` when it does not exist, a refusal when it is a link (it could
/// lead anywhere) or not a directory.
fn open_existing_dir(parent: &Dir, name: &str, path: &str) -> Result<Option<Dir>, ShimRefusal> {
    match parent.symlink_metadata(name) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err(ShimRefusal::PathEscapesRoot(path.to_string()))
        }
        Ok(metadata) if metadata.is_dir() => parent
            .open_dir_nofollow(name)
            .map(Some)
            .map_err(|error| refuse_open_dir(path, &error)),
        Ok(_) => Err(ShimRefusal::io(
            path,
            &io::Error::from(io::ErrorKind::NotADirectory),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(ShimRefusal::io(path, &error)),
    }
}

/// A no-follow directory open that failed: a link swapped in since the check
/// (`ELOOP`/`ENOTDIR` on unix) is an escape attempt, anything else an I/O
/// error.
fn refuse_open_dir(path: &str, error: &io::Error) -> ShimRefusal {
    #[cfg(unix)]
    if matches!(error.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) {
        return ShimRefusal::PathEscapesRoot(path.to_string());
    }
    ShimRefusal::io(path, error)
}

/// Read the regular file `name` of `dir` without following a link, bounded
/// by [`MAX_MERGED_FILE_BYTES`].
fn read_regular_file(dir: &Dir, name: &str, path: &str) -> Result<Vec<u8>, ShimRefusal> {
    use std::io::Read as _;
    let io_refusal = |error: io::Error| ShimRefusal::io(path, &error);
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt as _;
        // A FIFO put in its place must not block the shim before its type
        // is checked on the open handle.
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = dir.open_with(name, &options).map_err(|error| {
        #[cfg(unix)]
        if error.raw_os_error() == Some(libc::ELOOP) {
            return ShimRefusal::NotARegularFile(path.to_string());
        }
        io_refusal(error)
    })?;
    if !file.metadata().map_err(io_refusal)?.is_file() {
        return Err(ShimRefusal::NotARegularFile(path.to_string()));
    }
    let mut bytes = Vec::new();
    file.take(MAX_MERGED_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(io_refusal)?;
    if bytes.len() as u64 > MAX_MERGED_FILE_BYTES {
        return Err(ShimRefusal::NotAnObject(path.to_string()));
    }
    Ok(bytes)
}

#[cfg(unix)]
fn file_mode(metadata: &cap_std::fs::Metadata) -> u32 {
    use cap_std::fs::PermissionsExt as _;
    metadata.permissions().mode() & 0o7777
}

#[cfg(not(unix))]
fn file_mode(_metadata: &cap_std::fs::Metadata) -> u32 {
    0o600
}

/// Parse an octal permission set (`"0600"`, `"600"`).
fn parse_mode(text: &str) -> Result<u32, ShimRefusal> {
    u32::from_str_radix(text.trim(), 8)
        .ok()
        .filter(|mode| *mode <= 0o777)
        .ok_or_else(|| ShimRefusal::InvalidMode(text.to_string()))
}

/// Write one prepared file below `root`: walk its directories again without
/// following a link (creating a missing one with mode `0700`), create a
/// sibling temporary file with the target's mode, sync it, rename it over the
/// target and sync the directory; the agent reads either the old file or the
/// new one. A temporary file is removed when any step after its creation
/// fails.
fn write_prepared(root: &Dir, file: &PreparedFile) -> Result<WrittenFile, ShimRefusal> {
    let refusal = |error: io::Error| ShimRefusal::io(&file.path, &error);
    let mut dir = root.try_clone().map_err(refusal)?;
    for component in &file.dirs {
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = DirBuilder::new();
        #[cfg(unix)]
        {
            use cap_std::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        match dir.create_dir_with(component, &builder) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(refusal(error)),
        }
        dir = dir
            .open_dir_nofollow(component)
            .map_err(|error| refuse_open_dir(&file.path, &error))?;
    }
    // Under the agent's lock the file is merged again: the agent may have
    // rewritten it (a refresh) since the order was checked.
    let _lock = match &file.lock {
        Some(lock) => Some(acquire_lock(&dir, lock, &file.path)?),
        None => None,
    };
    let relocked;
    let bytes = match (&file.lock, file.merge) {
        (Some(_), FileMerge::Entries) => {
            relocked = render_document(
                Some(&dir),
                &file.name,
                &file.path,
                file.merge,
                &file.document,
            )?;
            &relocked
        }
        _ => &file.bytes,
    };
    let temp = format!(
        ".{}.ah-switch.{}.{:016x}.tmp",
        file.name,
        std::process::id(),
        rand::random::<u64>()
    );
    let mut options = OpenOptions::new();
    options.write(true).create_new(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt as _;
        options.mode(file.mode);
    }
    // Nothing exists yet if this fails (`create_new`), so nothing is removed.
    let mut handle = dir.open_with(&temp, &options).map_err(refusal)?;
    let result = (|| -> io::Result<()> {
        // The umask may have narrowed the mode; set it exactly.
        #[cfg(unix)]
        {
            use cap_std::fs::PermissionsExt as _;
            handle.set_permissions(cap_std::fs::Permissions::from_mode(file.mode))?;
        }
        handle.write_all(bytes)?;
        handle.sync_all()?;
        drop(handle);
        dir.rename(&temp, &dir, &file.name)
    })();
    if let Err(error) = result {
        let _ = dir.remove_file(&temp);
        return Err(refusal(error));
    }
    // The rename is durable once the directory is synced; the new file is in
    // place either way, so a failure here is reported but removes nothing.
    #[cfg(unix)]
    {
        // The handle `cap_std` holds on a directory may be an `O_PATH` one,
        // which cannot be synced: open the directory itself for reading.
        let mut options = OpenOptions::new();
        options.read(true).follow(FollowSymlinks::No);
        dir.open_with(".", &options)
            .and_then(|handle| handle.sync_all())
            .map_err(refusal)?;
    }
    Ok(WrittenFile {
        path: file.path.clone(),
        sha256: hex::encode(Sha256::digest(bytes)),
    })
}

/// The user's real home: the passwd entry's directory (unix), which a
/// session's redirected `HOME` does not change; the profile directory
/// elsewhere (`dirs::home_dir`, which ignores `HOME` on Windows). `None`
/// when the lookup fails.
///
/// `ah_core::user_home::resolve_real_user_home` answers the same question,
/// but `ah-core` depends on this crate.
#[cfg(unix)]
fn real_user_home() -> Option<PathBuf> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt as _;
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: `passwd` is plain old data that `getpwuid_r` fills in.
    let mut passwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: every pointer is valid for the call and `buffer.len()` is the
    // buffer's size; the strings `passwd` points to live in `buffer`.
    let status = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut passwd,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut result,
        )
    };
    if status != 0 || result.is_null() || passwd.pw_dir.is_null() {
        return None;
    }
    // SAFETY: `pw_dir` is a NUL-terminated string inside `buffer`, which
    // outlives this borrow.
    let dir = unsafe { CStr::from_ptr(passwd.pw_dir) };
    let dir = Path::new(OsStr::from_bytes(dir.to_bytes()));
    (!dir.as_os_str().is_empty()).then(|| dir.to_path_buf())
}

#[cfg(not(unix))]
fn real_user_home() -> Option<PathBuf> {
    dirs::home_dir()
}

/// Serve the shim's end of a channel: read one order per line from
/// `reader`, apply it with `writer`, answer each on `output`, until the
/// stream ends. A line that is not an order is answered with a `failed`
/// message for generation 0 and no file is touched.
pub async fn serve_shim_channel<R, W>(
    reader: R,
    mut output: W,
    writer: &mut NativeLoginWriter,
) -> io::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut lines = BufReader::new(reader);
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = (&mut lines)
            .take(MAX_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut line)
            .await?;
        if read == 0 {
            return Ok(());
        }
        let answer = if line.len() > MAX_LINE_BYTES {
            // Skip the rest of the oversized line (bounded reads, so an
            // endless line costs no memory).
            while line.last() != Some(&b'\n') {
                line.clear();
                let read =
                    (&mut lines).take(MAX_LINE_BYTES as u64).read_until(b'\n', &mut line).await?;
                if read == 0 {
                    break;
                }
            }
            ShimMessage::Failed {
                session: writer.session.clone(),
                generation: 0,
                reason: "bad_message: the line is too long".to_string(),
            }
        } else {
            match serde_json::from_slice::<ShimMessage>(&line) {
                // Applying may wait for the agent's lock (grok's, up to
                // `LOCK_WAIT`): on a multi-threaded runtime (the device relay's)
                // that wait must not hold up the other tasks of the worker.
                Ok(ShimMessage::Switch(order)) => {
                    match tokio::runtime::Handle::current().runtime_flavor() {
                        tokio::runtime::RuntimeFlavor::MultiThread => {
                            tokio::task::block_in_place(|| writer.apply(&order))
                        }
                        _ => writer.apply(&order),
                    }
                }
                _ => ShimMessage::Failed {
                    session: writer.session.clone(),
                    generation: 0,
                    reason: "bad_message: not a switch order".to_string(),
                },
            }
        };
        let mut encoded = serde_json::to_vec(&answer).map_err(io::Error::other)?;
        encoded.push(b'\n');
        output.write_all(&encoded).await?;
        output.flush().await?;
    }
}

/// Where the launch rooted the agent's configuration, which decides the
/// relative path of its login file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConfigRoot {
    /// The session home: OpenCode's `.local/share/opencode`, Goose's
    /// `.config/goose`, grok's `.grok`, Claude Code's `.claude`.
    Home,
    /// Goose's `GOOSE_PATH_ROOT` (`<root>/config`).
    GoosePathRoot,
    /// grok's session-scoped `GROK_HOME` (`<root>/auth.json`), the
    /// directory a remote-mode launch on a held `grok login` makes
    /// (`specs/Remote-LLM-Proxy-Placeholder-Logins.md`).
    GrokHome,
    /// Claude Code's secure-storage directory,
    /// `CLAUDE_SECURESTORAGE_CONFIG_DIR` (`<root>/.credentials.json`), the
    /// directory a remote-mode launch on a held claude.ai login makes
    /// (decisions Q40 and Q43 of `specs/Remote-LLM-Proxy-Placeholder-Logins.md`).
    ClaudeSecureStorage,
}

/// What the proxy side knows about the shim of one session: established
/// when the channel is opened by the launch.
#[derive(Debug, Clone)]
pub struct ShimEndpoint {
    /// The capture session.
    pub session: String,
    /// The session's key.
    pub key: ShimKey,
    /// The agent the shim runs beside.
    pub agent: AgentSoftware,
    /// The version the agent reports, when the launch knows it.
    pub version: Option<String>,
    /// Where the agent's configuration is rooted.
    pub root: ConfigRoot,
}

/// Why the proxy side got no answer from a shim.
#[derive(Debug, thiserror::Error)]
pub enum ShimChannelError {
    /// The stream failed or ended.
    #[error("the shim channel failed: {0}")]
    Io(#[from] io::Error),
    /// The answer did not parse or answers another order.
    #[error("the shim answered out of protocol: {0}")]
    Protocol(String),
}

/// The proxy side's end of a session's shim channel.
pub trait ShimChannel: Send + Sync {
    /// The shim's session, key, agent and layout.
    fn endpoint(&self) -> &ShimEndpoint;

    /// Send `order` and wait for its answer (`switched` or `failed`). The
    /// caller bounds the wait with the order's deadline.
    fn order(&self, order: SwitchOrder) -> BoxFuture<'_, Result<ShimMessage, ShimChannelError>>;
}

/// A [`ShimChannel`] over a byte stream (the session's Unix socket), one
/// order at a time: an order whose answer did not come (the caller's
/// deadline passed) leaves the stream with an unread answer, which the next
/// order skips by its generation.
pub struct LineShimChannel<R, W> {
    endpoint: ShimEndpoint,
    stream: tokio::sync::Mutex<(BufReader<R>, W)>,
}

impl<R, W> LineShimChannel<R, W>
where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
{
    /// A channel to the shim of `endpoint` over `reader` / `writer`.
    pub fn new(endpoint: ShimEndpoint, reader: R, writer: W) -> Self {
        Self {
            endpoint,
            stream: tokio::sync::Mutex::new((BufReader::new(reader), writer)),
        }
    }

    async fn exchange(&self, order: SwitchOrder) -> Result<ShimMessage, ShimChannelError> {
        let mut stream = self.stream.lock().await;
        let (reader, writer) = &mut *stream;
        let mut encoded = serde_json::to_vec(&ShimMessage::Switch(order.clone()))
            .map_err(|error| ShimChannelError::Protocol(error.to_string()))?;
        encoded.push(b'\n');
        writer.write_all(&encoded).await?;
        writer.flush().await?;
        let mut line = Vec::new();
        loop {
            line.clear();
            let read = (&mut *reader)
                .take(MAX_LINE_BYTES as u64 + 1)
                .read_until(b'\n', &mut line)
                .await?;
            if read == 0 {
                return Err(ShimChannelError::Io(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the shim closed its channel",
                )));
            }
            if line.len() > MAX_LINE_BYTES {
                return Err(ShimChannelError::Protocol("the answer is too long".into()));
            }
            let answer: ShimMessage = serde_json::from_slice(&line)
                .map_err(|error| ShimChannelError::Protocol(error.to_string()))?;
            let generation = match &answer {
                ShimMessage::Switched { generation, .. }
                | ShimMessage::Failed { generation, .. } => *generation,
                ShimMessage::Switch(_) => {
                    return Err(ShimChannelError::Protocol("the shim sent an order".into()));
                }
            };
            // An answer to an older order whose wait was given up.
            if generation < order.generation && generation != 0 {
                continue;
            }
            return Ok(answer);
        }
    }
}

impl<R, W> ShimChannel for LineShimChannel<R, W>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    fn endpoint(&self) -> &ShimEndpoint {
        &self.endpoint
    }

    fn order(&self, order: SwitchOrder) -> BoxFuture<'_, Result<ShimMessage, ShimChannelError>> {
        Box::pin(self.exchange(order))
    }
}

/// A shared channel.
pub type SharedShimChannel = Arc<dyn ShimChannel>;

/// What the shim writes to log an agent in as a new account, and how that
/// account shows in the agent's own requests.
#[derive(Clone)]
pub struct SwitchLogin {
    /// The files of the order.
    pub files: Vec<OrderFile>,
    /// How the agent's next request shows whether it adopted them.
    pub identity: SwitchIdentity,
}

impl std::fmt::Debug for SwitchLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SwitchLogin")
            .field("files", &self.files)
            .field("identity", &self.identity)
            .finish()
    }
}

/// How a request of the agent shows which login it carries, by which the
/// coordinator tells whether the agent adopted a switch
/// (Credential-Switching-Shim.md § Sequence, step 4).
#[derive(Clone, PartialEq, Eq)]
pub enum SwitchIdentity {
    /// A header naming the account: the `ChatGPT-Account-Id` OpenCode and
    /// Goose send from their ChatGPT login. A request without the header
    /// says nothing; the first one with it decides.
    Header {
        /// The header's name (lower case).
        name: &'static str,
        /// The new account's value.
        value: String,
    },
    /// The placeholder access token the order wrote, which the agent sends
    /// as `Authorization: Bearer <token>`: Claude Code's and grok's
    /// placeholders name no account (decisions Q27 and Q40 of
    /// `specs/Remote-LLM-Proxy-Placeholder-Logins.md`), so the fresh token
    /// written for the switch (it carries a random `jti`) is what tells the
    /// new login from the old one. The value is a placeholder, never a
    /// credential, but `Debug` redacts it all the same.
    Bearer(String),
}

impl std::fmt::Debug for SwitchIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Header { name, value } => {
                f.debug_struct("Header").field("name", name).field("value", value).finish()
            }
            Self::Bearer(_) => f.write_str("Bearer(<placeholder>)"),
        }
    }
}

impl SwitchIdentity {
    /// What `headers` (a request of the agent) say about the switch:
    /// `Some(true)` when they carry the new login, `Some(false)` when they
    /// carry another, `None` when they carry no identity of this kind.
    pub fn carried_by(&self, headers: &[(String, String)]) -> Option<bool> {
        match self {
            Self::Header { name, value } => headers
                .iter()
                .find(|(header, _)| header.eq_ignore_ascii_case(name))
                .map(|(_, carried)| carried.trim() == value),
            Self::Bearer(token) => bearer_of(headers).map(|presented| presented == token),
        }
    }

    /// SHA-256 (hex) of the bearer token `headers` carry in `Authorization`,
    /// by which the coordinator remembers which logins a session's agent
    /// presented without keeping the tokens themselves. `None` without a
    /// bearer token.
    pub fn bearer_digest(headers: &[(String, String)]) -> Option<String> {
        bearer_of(headers).map(|token| hex::encode(Sha256::digest(token.as_bytes())))
    }
}

/// The bearer token of the `Authorization` header in `headers`, if any.
fn bearer_of(headers: &[(String, String)]) -> Option<&str> {
    headers
        .iter()
        .find(|(header, _)| header.eq_ignore_ascii_case("authorization"))
        .and_then(|(_, carried)| {
            let (scheme, presented) = carried.trim().split_once(' ')?;
            scheme.eq_ignore_ascii_case("bearer").then(|| presented.trim())
        })
}

/// The fresh placeholder access token of a switch: a placeholder of
/// [`crate::held_placeholder`] (the proxy injects the session's account's
/// real token for any placeholder) with a random `jti`, so the agent's
/// request shows whether it re-read the login the order wrote.
fn switch_placeholder_token(now: DateTime<Utc>) -> String {
    let nonce: [u8; 16] = rand::random();
    crate::held_placeholder::placeholder_jwt(now, json!({ "jti": hex::encode(nonce) }))
}

/// The login an order writes to log `agent` in as the account `descriptor`
/// describes, as its placeholder (remote mode), for the agents and logins
/// whose native-file switch was measured, and the identity by which the
/// agent's next request shows that it adopted it. `None` for any other
/// agent, login or layout, which then has no native-file switch.
///
/// - **OpenCode** (M1): the `openai` entry of `auth.json` in its data
///   directory, merged by entry (the file's other providers are kept);
///   identity: the ChatGPT account id.
/// - **Goose** (M1): `chatgpt_codex/tokens.json` in its configuration
///   directory, replaced whole; identity: the ChatGPT account id.
/// - **Claude Code** (M1′): the `claudeAiOauth` entry of `.credentials.json`
///   in its secure-storage directory (`ConfigRoot::ClaudeSecureStorage`; in
///   `.claude` of a home), merged by entry so its other entries (MCP server
///   logins) are kept; identity: the fresh placeholder access token.
///   Measured: on a `401` every version 2.1.140-2.1.300 re-read this file
///   and retried once with it, whatever `~/.claude.json` said
///   (`specs/3rd-Party-Agents/Claude-Code.md` § Credential switching). The
///   placeholder names no account (Q40), so `oauthAccount` in
///   `~/.claude.json` is not written: there is no account identity to put
///   there.
/// - **grok** (M1′): the `https://auth.x.ai::<client-id>` entry of
///   `auth.json` in `GROK_HOME` (or `.grok` of a home), merged by entry (other
///   clients' entries are kept), under grok's own `flock` on
///   `auth.json.lock`; identity: the fresh placeholder token (`key`), since
///   its `user_id` is a placeholder too (Q27). Measured: on a `401` every
///   version 0.2.82-1.0.52 reloaded its login and retried with it
///   (`specs/3rd-Party-Agents/Grok-Build.md` § Credential switching).
pub fn placeholder_switch_login(
    agent: AgentSoftware,
    root: ConfigRoot,
    descriptor: &PlaceholderDescriptor,
    now: DateTime<Utc>,
) -> Option<SwitchLogin> {
    match (agent, descriptor) {
        (
            AgentSoftware::Opencode | AgentSoftware::Goose,
            PlaceholderDescriptor::CodexChatgpt { .. },
        ) => {
            let identity = switch_identity(descriptor)
                .map(|(name, value)| SwitchIdentity::Header { name, value });
            let files = chatgpt_switch_files(agent, root, descriptor, now)?;
            // A ChatGPT placeholder without an account id of its own names
            // every account alike: no switch to it could be observed.
            Some(SwitchLogin {
                files,
                identity: identity?,
            })
        }
        (AgentSoftware::Claude, PlaceholderDescriptor::ClaudeAiOauth { .. }) => {
            let path = match root {
                ConfigRoot::ClaudeSecureStorage => ".credentials.json",
                ConfigRoot::Home => ".claude/.credentials.json",
                ConfigRoot::GoosePathRoot | ConfigRoot::GrokHome => return None,
            };
            let token = switch_placeholder_token(now);
            let mut login = descriptor.native_login_expiring(now, PLACEHOLDER_LIFETIME);
            let oauth = login.get_mut("claudeAiOauth")?.as_object_mut()?;
            oauth.insert("accessToken".to_string(), Value::String(token.clone()));
            Some(SwitchLogin {
                files: vec![OrderFile {
                    path: path.to_string(),
                    mode: default_mode(),
                    merge: FileMerge::Entries,
                    lock: None,
                    document: login,
                }],
                identity: SwitchIdentity::Bearer(token),
            })
        }
        (AgentSoftware::Grok, PlaceholderDescriptor::GrokOidc { .. }) => {
            let dir = match root {
                ConfigRoot::GrokHome => "",
                ConfigRoot::Home => ".grok/",
                ConfigRoot::GoosePathRoot | ConfigRoot::ClaudeSecureStorage => return None,
            };
            let token = switch_placeholder_token(now);
            let mut login = descriptor.native_login_expiring(now, PLACEHOLDER_LIFETIME);
            let entries = login.as_object_mut()?;
            if entries.len() != 1 {
                return None;
            }
            let entry = entries.values_mut().next()?.as_object_mut()?;
            entry.insert("key".to_string(), Value::String(token.clone()));
            Some(SwitchLogin {
                files: vec![OrderFile {
                    path: format!("{dir}auth.json"),
                    mode: default_mode(),
                    merge: FileMerge::Entries,
                    lock: Some(GROK_AUTH_LOCK.to_string()),
                    document: login,
                }],
                identity: SwitchIdentity::Bearer(token),
            })
        }
        _ => None,
    }
}

/// What identifies a model request apart from its retries, so that the
/// coordinator judges a switch's adoption on the agent's retry of the
/// request M1′ answered, not on a parallel side request (a title or status
/// request, which grok 1.0.52 sends beside the turn and does not recover by
/// re-reading its login). The same key as the measurement probe's
/// (`scripts/probe_agent_credential_switch.py`, `body_key`): the model, the
/// number of messages (`messages`, `input` or `contents`, also inside a
/// `request` object) and the last one, but not the system prompt, which
/// Claude Code signs per request (`cch=`) and so differs on a retry. A body
/// that is not a JSON object is identified by its bytes. SHA-256, hex.
pub fn retry_fingerprint(body: &[u8]) -> String {
    let key = match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(value)) => {
            let request = value.get("request").and_then(Value::as_object).unwrap_or(&value);
            let model = value
                .get("model")
                .or_else(|| request.get("model"))
                .cloned()
                .unwrap_or(Value::Null);
            let messages = ["messages", "input", "contents"]
                .iter()
                .find_map(|name| request.get(*name))
                .cloned()
                .unwrap_or(Value::Null);
            let (count, last) = match &messages {
                Value::Array(items) => (items.len(), items.last().cloned().unwrap_or(Value::Null)),
                Value::Null => (0, Value::Null),
                other => (1, other.clone()),
            };
            serde_json::to_vec(&json!([model, count, last])).unwrap_or_default()
        }
        _ => body.to_vec(),
    };
    hex::encode(Sha256::digest(&key))
}

/// grok's lock beside `auth.json`: grok 1.0.52 holds a blocking `flock` on it
/// while it re-reads its login before a refresh (the strings "auth lock:
/// acquired via blocking flock" and `xai-grok-login/src/manager/lock/
/// flock_wait.rs` in its binary), so the shim takes the same lock to write.
pub const GROK_AUTH_LOCK: &str = "auth.json.lock";

/// The files of [`placeholder_switch_login`], without the identity (the
/// launch asks only whether the shim has a writer for a login).
pub fn placeholder_switch_files(
    agent: AgentSoftware,
    root: ConfigRoot,
    descriptor: &PlaceholderDescriptor,
    now: DateTime<Utc>,
) -> Option<Vec<OrderFile>> {
    match (agent, descriptor) {
        (
            AgentSoftware::Opencode | AgentSoftware::Goose,
            PlaceholderDescriptor::CodexChatgpt { .. },
        ) => chatgpt_switch_files(agent, root, descriptor, now),
        _ => placeholder_switch_login(agent, root, descriptor, now).map(|login| login.files),
    }
}

/// OpenCode's and Goose's ChatGPT login files of [`placeholder_switch_login`].
fn chatgpt_switch_files(
    agent: AgentSoftware,
    root: ConfigRoot,
    descriptor: &PlaceholderDescriptor,
    now: DateTime<Utc>,
) -> Option<Vec<OrderFile>> {
    match (agent, root) {
        (AgentSoftware::Opencode, ConfigRoot::Home) => {
            let document = descriptor.opencode_auth_content_expiring(now, PLACEHOLDER_LIFETIME)?;
            Some(vec![OrderFile {
                path: ".local/share/opencode/auth.json".to_string(),
                mode: default_mode(),
                merge: FileMerge::Entries,
                lock: None,
                document,
            }])
        }
        (AgentSoftware::Goose, root) => {
            let (provider, tokens) = descriptor.goose_tokens_expiring(now, PLACEHOLDER_LIFETIME)?;
            let dir = match root {
                ConfigRoot::Home => ".config/goose",
                ConfigRoot::GoosePathRoot => "config",
                ConfigRoot::GrokHome | ConfigRoot::ClaudeSecureStorage => return None,
            };
            Some(vec![OrderFile {
                path: format!("{dir}/{provider}/{}", crate::goose_login::TOKENS_FILE),
                mode: default_mode(),
                merge: FileMerge::Replace,
                lock: None,
                document: tokens,
            }])
        }
        _ => None,
    }
}

/// The identity a request of `agent` carries for the account `descriptor`
/// describes, by which the coordinator tells whether the agent adopted a
/// switch: the header name and its value. For a ChatGPT login that is the
/// `ChatGPT-Account-Id` header OpenCode and Goose send. `None` when the
/// account has no identity of its own (a placeholder without an account id
/// names every account alike), so a switch to it cannot be observed.
pub fn switch_identity(descriptor: &PlaceholderDescriptor) -> Option<(&'static str, String)> {
    match descriptor {
        PlaceholderDescriptor::CodexChatgpt {
            account_id: Some(account_id),
            ..
        } if account_id != CODEX_PLACEHOLDER_ACCOUNT_ID && !account_id.trim().is_empty() => {
            Some(("chatgpt-account-id", account_id.clone()))
        }
        _ => None,
    }
}

/// The answer M1 or M1′ gives the request that met the switch: `status`, in
/// the provider's error shape, without `Retry-After` (the agent's own
/// back-off decides the delay). These are the bodies the measurements
/// faulted with (`scripts/probe_agent_credential_switch.py`,
/// `fault_exchange`): see [`retryable_answer`] and
/// [`credential_error_answer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryableAnswer {
    /// The HTTP status.
    pub status: u16,
    /// `application/json`.
    pub content_type: &'static str,
    /// The body.
    pub body: Vec<u8>,
}

/// M1's [`RetryableAnswer`] for `agent` with `status`: Anthropic's
/// `overloaded_error` for Claude Code or a `529`; Google's `UNAVAILABLE` for
/// Gemini CLI and agy; OpenAI's `server_error` otherwise.
pub fn retryable_answer(agent: AgentSoftware, status: u16) -> RetryableAnswer {
    let body = if agent == AgentSoftware::Claude || status == 529 {
        json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}})
    } else if matches!(agent, AgentSoftware::Gemini | AgentSoftware::AntiGravity) {
        json!({"error": {
            "code": status,
            "message": "The service is currently unavailable.",
            "status": if status == 429 { "RESOURCE_EXHAUSTED" } else { "UNAVAILABLE" },
        }})
    } else {
        json!({"error": {
            "message": "The server is temporarily unavailable; retry.",
            "type": "server_error",
            "code": "server_unavailable",
        }})
    };
    RetryableAnswer {
        status,
        content_type: "application/json",
        body: body.to_string().into_bytes(),
    }
}

/// M1′'s answer (decision Q1, 2026-10-28) for `agent` with `status` (the
/// row's credential status, `401`): the credential error each M1′ agent was
/// measured re-reading its login on, exactly as the probe faulted it
/// (`scripts/probe_agent_credential_switch.py`, `fault_exchange` with
/// `--fault-status 401`; records `agent-credential-switching/claude.jsonl`
/// and `grok.jsonl`, `native-file` / `401`, "B on the 1st retry"):
///
/// - **Claude Code**: Anthropic's
///   `{"type": "error", "error": {"type": "authentication_error", "message":
///   "OAuth token has expired."}}`;
/// - **grok**: the OpenAI-compatible
///   `{"error": {"message": "Your authentication token has expired.", "type":
///   "invalid_request_error", "code": "token_expired"}}` of xAI's API.
///
/// `None` for any other agent, whose reaction to a `401` was not measured to
/// re-read its login (Codex, Gemini CLI and agy fail the turn): such an
/// agent is never sent a credential error.
pub fn credential_error_answer(agent: AgentSoftware, status: u16) -> Option<RetryableAnswer> {
    let body = match agent {
        AgentSoftware::Claude => json!({"type": "error", "error": {
            "type": "authentication_error",
            "message": "OAuth token has expired.",
        }}),
        AgentSoftware::Grok => json!({"error": {
            "message": "Your authentication token has expired.",
            "type": "invalid_request_error",
            "code": "token_expired",
        }}),
        _ => return None,
    };
    Some(RetryableAnswer {
        status,
        content_type: "application/json",
        body: body.to_string().into_bytes(),
    })
}

// The tests drive Unix file modes, inodes, links and socket pairs.
#[cfg(all(test, unix))]
#[path = "switch_shim_tests.rs"]
mod tests;
