// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! History from the export archives the platforms let a user download, into
//! the `messages` source: a Slack workspace export, a Telegram Desktop
//! export, a Discord data package and WhatsApp's "Export chat" files.
//!
//! An export is a directory (or file) the user saved and names in the
//! account's `path`. The daemon reads it on the host, outside every sandbox,
//! and the sandbox hides the path from sessions like an ungranted directory
//! source (`ah_cli::agent::data_source_grant`). Each parser turns the export
//! into the conversations of the account's partition (channel days, as the
//! API adapters do); [`ExportAdapter`] serves them a page at a time.
//!
//! **Position.** The index of the next conversation, and a fingerprint of
//! the export (the size and modification time of every file read). A pass
//! over an unchanged export after the last one finds nothing to do; a new
//! export (a changed fingerprint) is read again from the start, and the
//! store merges what it already holds.
//!
//! **Bounds.** No file larger than [`MAX_EXPORT_FILE_BYTES`] is read, and an
//! export of more than [`MAX_EXPORT_FILES`] files (in all its directories
//! together, [`ExportWalk`]) is refused, so a planted or runaway directory
//! cannot exhaust the daemon. An attachment is read only when its name or
//! type says it is text, and then only its first [`MAX_ATTACHMENT_BYTES`]
//! ([`read_export_attachment`]).

pub mod discord;
pub mod slack;
pub mod telegram;
pub mod whatsapp;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ah_domain_types::conversation::{ConversationTranscript, MESSAGES_SOURCE};
use ah_local_db::history::{AdapterPage, HistoryAdapter, SyncAccount};
use serde::{Deserialize, Serialize};

use crate::attachments::MAX_ATTACHMENT_BYTES;
use crate::error::AdapterError;
use crate::model::{decode_position, encode_position, read_prefix};

/// The largest export file read (512 MiB).
pub const MAX_EXPORT_FILE_BYTES: u64 = 512 * 1024 * 1024;
/// The most files one export may hold: the entries of all its directories
/// together ([`ExportWalk`]), not of each.
pub const MAX_EXPORT_FILES: usize = 100_000;
/// Conversations per page.
pub const CONVERSATIONS_PER_PAGE: usize = 100;

/// What an export parser reads into the model.
pub trait ExportParser: Send + Sync {
    /// The platform name.
    fn platform(&self) -> &'static str;
    /// Every conversation of the export at `path`, and the files it read.
    ///
    /// # Errors
    ///
    /// When the export cannot be read or is not of this platform.
    fn parse(
        &self,
        path: &Path,
        account: &SyncAccount,
        self_names: &[String],
    ) -> Result<ParsedExport, AdapterError>;
}

/// A parsed export.
#[derive(Debug, Clone, Default)]
pub struct ParsedExport {
    /// Its conversations, in a stable order.
    pub conversations: Vec<ConversationTranscript>,
    /// The files read, for the fingerprint.
    pub files: Vec<PathBuf>,
}

/// Refuse `path` unless it resolves inside the export at `root`.
///
/// A symbolic link anywhere below the root, a planted directory link as much
/// as a linked file, could make the daemon read files of someone else's
/// choosing into the history (an unzipped archive can carry links). Links
/// that stay inside the export are harmless and pass; the root itself may
/// sit under linked directories (the user names it).
fn ensure_inside(platform: &'static str, root: &Path, path: &Path) -> Result<(), AdapterError> {
    let io = |detail: String| AdapterError::Io { platform, detail };
    let real_root =
        std::fs::canonicalize(root).map_err(|error| io(format!("{}: {error}", root.display())))?;
    let real =
        std::fs::canonicalize(path).map_err(|error| io(format!("{}: {error}", path.display())))?;
    if real.starts_with(&real_root) {
        Ok(())
    } else {
        Err(io(format!(
            "{} leads out of the export at {}: a symbolic link is not followed",
            path.display(),
            root.display()
        )))
    }
}

/// Open a file of the export at `root`: a regular file inside the export.
/// Returns the open file and its length when it was opened.
///
/// # Errors
///
/// [`AdapterError::Io`] when it cannot be opened or is not a regular file
/// inside the export.
fn open_export_file(
    platform: &'static str,
    root: &Path,
    path: &Path,
) -> Result<(std::fs::File, u64), AdapterError> {
    let io = |detail: String| AdapterError::Io { platform, detail };
    // A file of an export is a regular file inside it: a symbolic link
    // planted in the export could make the daemon read a file of someone
    // else's choosing into the history.
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| io(format!("{}: {error}", path.display())))?;
    if !metadata.is_file() {
        return Err(io(format!("{} is not a regular file", path.display())));
    }
    ensure_inside(platform, root, path)?;
    let file =
        std::fs::File::open(path).map_err(|error| io(format!("{}: {error}", path.display())))?;
    // What is read is the file opened, so its own metadata decides, not
    // the path's a moment before.
    let opened = file.metadata().map_err(|error| io(format!("{}: {error}", path.display())))?;
    if !opened.is_file() {
        return Err(io(format!("{} is not a regular file", path.display())));
    }
    Ok((file, opened.len()))
}

/// Read a file of the export at `root`, whole, when it holds at most
/// [`MAX_EXPORT_FILE_BYTES`].
///
/// The read itself is bounded: the file's length when it is opened only
/// refuses a file already too large, since the file can grow between that
/// check and the read (it is the export's, and whoever wrote it may still be
/// writing). One byte more than the bound is read at most, and its arrival
/// refuses the file, so nothing past the bound is ever read or kept. The two
/// refusals say which check refused: a file already too large "is larger
/// than" the bound, one that grew past it "grew past" it "while it was read".
///
/// # Errors
///
/// [`AdapterError::Io`] when it cannot be read, is too large (when opened
/// or by the time it is read), or is not a regular file inside the export.
pub fn read_export_file(
    platform: &'static str,
    root: &Path,
    path: &Path,
) -> Result<Vec<u8>, AdapterError> {
    let io = |detail: String| AdapterError::Io { platform, detail };
    let (file, length) = open_export_file(platform, root, path)?;
    if length > MAX_EXPORT_FILE_BYTES {
        return Err(io(format!(
            "{} is larger than {MAX_EXPORT_FILE_BYTES} bytes",
            path.display()
        )));
    }
    let bytes = read_prefix(file, MAX_EXPORT_FILE_BYTES + 1, length)
        .map_err(|error| io(format!("{}: {error}", path.display())))?;
    if bytes.len() as u64 > MAX_EXPORT_FILE_BYTES {
        // It was within the bound when it was opened.
        return Err(io(format!(
            "{} grew past {MAX_EXPORT_FILE_BYTES} bytes while it was read",
            path.display()
        )));
    }
    Ok(bytes)
}

/// The start of an attachment file of the export at `root`: its first
/// [`MAX_ATTACHMENT_BYTES`] bytes at most, whatever its size.
///
/// An attachment is read only for its text, which is decided and extracted
/// from that prefix ("at most 1 MiB read and 64 KiB kept",
/// `specs/Sensitive-Data-Sources.md` § "History adapters as implemented
/// (SDS9)"), so the rest of the file is never read: an attachment of
/// hundreds of MiB costs the daemon one MiB, and the 512 MiB bound of the
/// export's own files ([`MAX_EXPORT_FILE_BYTES`]) does not apply to it.
///
/// # Errors
///
/// [`AdapterError::Io`] when it cannot be read or is not a regular file
/// inside the export.
pub fn read_export_attachment(
    platform: &'static str,
    root: &Path,
    path: &Path,
) -> Result<Vec<u8>, AdapterError> {
    read_export_prefix(platform, root, path, MAX_ATTACHMENT_BYTES as u64)
}

/// The first `cap` bytes at most of a file of the export at `root`; the rest
/// of the file is never read.
///
/// # Errors
///
/// [`AdapterError::Io`] when it cannot be read or is not a regular file
/// inside the export.
pub fn read_export_prefix(
    platform: &'static str,
    root: &Path,
    path: &Path,
    cap: u64,
) -> Result<Vec<u8>, AdapterError> {
    let (file, length) = open_export_file(platform, root, path)?;
    read_prefix(file, cap, length).map_err(|error| AdapterError::Io {
        platform,
        detail: format!("{}: {error}", path.display()),
    })
}

/// Read a JSON file of the export at `root`.
///
/// # Errors
///
/// As [`read_export_file`], or [`AdapterError::Malformed`].
pub fn read_export_json<T: serde::de::DeserializeOwned>(
    platform: &'static str,
    root: &Path,
    path: &Path,
) -> Result<T, AdapterError> {
    let bytes = read_export_file(platform, root, path)?;
    serde_json::from_slice(&bytes)
        .map_err(|error| AdapterError::malformed(platform, format!("{}: {error}", path.display())))
}

/// One parse's walk of the directories of the export at `root`.
///
/// It counts every entry it lists, across all the directories of the
/// export, so [`MAX_EXPORT_FILES`] bounds the export as a whole: an export
/// of many directories, each under the bound, is refused once their entries
/// together pass it (a per-directory bound would let a planted or runaway
/// export hold the bound times its number of directories).
#[derive(Debug)]
pub struct ExportWalk<'a> {
    platform: &'static str,
    root: &'a Path,
    listed: usize,
}

impl<'a> ExportWalk<'a> {
    /// A walk of the export at `root` that has listed nothing yet. A parse
    /// makes one and lists every directory it reads through it.
    pub fn new(platform: &'static str, root: &'a Path) -> Self {
        Self {
            platform,
            root,
            listed: 0,
        }
    }

    /// The entries of `dir`, a directory of the export, sorted.
    ///
    /// # Errors
    ///
    /// [`AdapterError::Io`]: also for a directory that leads out of the
    /// export, and once the entries this walk has listed pass
    /// [`MAX_EXPORT_FILES`].
    pub fn list_dir(&mut self, dir: &Path) -> Result<Vec<PathBuf>, AdapterError> {
        let platform = self.platform;
        let io = |detail: String| AdapterError::Io { platform, detail };
        ensure_inside(platform, self.root, dir)?;
        let entries =
            std::fs::read_dir(dir).map_err(|error| io(format!("{}: {error}", dir.display())))?;
        let mut paths: Vec<PathBuf> = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|error| io(format!("{}: {error}", dir.display())))?;
            self.listed += 1;
            if self.listed > MAX_EXPORT_FILES {
                return Err(io(format!(
                    "the export at {} holds more than {MAX_EXPORT_FILES} entries",
                    self.root.display()
                )));
            }
            paths.push(entry.path());
        }
        paths.sort();
        Ok(paths)
    }
}

/// The fingerprint of the files an export read.
fn fingerprint(files: &[PathBuf]) -> String {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for file in files {
        file.hash(&mut hasher);
        if let Ok(metadata) = std::fs::metadata(file) {
            metadata.len().hash(&mut hasher);
            if let Ok(modified) = metadata.modified() {
                modified.hash(&mut hasher);
            }
        }
    }
    format!("{:016x}", hasher.finish())
}

/// Where an export sync stands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportPosition {
    /// The export the index belongs to.
    #[serde(default)]
    pub fingerprint: String,
    /// The next conversation.
    #[serde(default)]
    pub index: usize,
}

/// An export adapter over a parser.
pub struct ExportAdapter<P: ExportParser> {
    parser: P,
    path: PathBuf,
    account: SyncAccount,
    partition: String,
    self_names: Vec<String>,
    per_page: usize,
    cache: Mutex<Option<(String, Arc<ParsedExport>)>>,
}

impl<P: ExportParser> std::fmt::Debug for ExportAdapter<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExportAdapter")
            .field("platform", &self.parser.platform())
            .field("partition", &self.partition)
            .finish_non_exhaustive()
    }
}

impl<P: ExportParser> ExportAdapter<P> {
    /// The export at `path` of account `account_id` (the configured
    /// `account`); `self_names` are the author names that are the user.
    pub fn new(parser: P, path: PathBuf, account_id: &str, self_names: Vec<String>) -> Self {
        let account = SyncAccount {
            platform: parser.platform().to_string(),
            account_id: account_id.to_string(),
            label: Some(account_id.to_string()),
        };
        Self {
            partition: account.partition(),
            parser,
            path,
            account,
            self_names,
            per_page: CONVERSATIONS_PER_PAGE,
            cache: Mutex::new(None),
        }
    }

    /// The same adapter with another page size (tests).
    pub fn with_per_page(mut self, per_page: usize) -> Self {
        self.per_page = per_page.max(1);
        self
    }

    fn parsed(&self) -> Result<(String, Arc<ParsedExport>), AdapterError> {
        if let Ok(cache) = self.cache.lock() {
            if let Some((print, parsed)) = cache.as_ref() {
                if fingerprint(&parsed.files) == *print {
                    return Ok((print.clone(), Arc::clone(parsed)));
                }
            }
        }
        let parsed = Arc::new(self.parser.parse(&self.path, &self.account, &self.self_names)?);
        let print = fingerprint(&parsed.files);
        if let Ok(mut cache) = self.cache.lock() {
            *cache = Some((print.clone(), Arc::clone(&parsed)));
        }
        Ok((print, parsed))
    }

    /// One page (see the module documentation).
    ///
    /// # Errors
    ///
    /// The parser's, or a foreign position.
    pub fn page(&self, position: Option<&str>) -> Result<AdapterPage, AdapterError> {
        let platform = self.parser.platform();
        let position: ExportPosition = decode_position(platform, position)?;
        let (print, parsed) = self.parsed()?;
        let start = if position.fingerprint == print {
            position.index.min(parsed.conversations.len())
        } else {
            0
        };
        let end = (start + self.per_page).min(parsed.conversations.len());
        let conversations = parsed.conversations[start..end].to_vec();
        Ok(AdapterPage {
            conversations,
            next_position: Some(encode_position(
                platform,
                &ExportPosition {
                    fingerprint: print,
                    index: end,
                },
            )?),
            complete: end >= parsed.conversations.len(),
        })
    }
}

#[async_trait::async_trait]
impl<P: ExportParser + 'static> HistoryAdapter for ExportAdapter<P> {
    fn source(&self) -> &str {
        MESSAGES_SOURCE
    }

    fn partition(&self) -> Option<&str> {
        Some(&self.partition)
    }

    fn account(&self) -> Option<SyncAccount> {
        Some(self.account.clone())
    }

    async fn fetch_page(&self, position: Option<&str>) -> Result<AdapterPage, String> {
        // Parsing reads local files synchronously; a sync runs in its own
        // task, so this delays only that sync.
        self.page(position).map_err(AdapterError::into_seam)
    }
}

/// Whether `name` is one of the user's own names.
pub fn is_self(name: &str, self_names: &[String]) -> bool {
    let name = name.trim();
    !name.is_empty() && self_names.iter().any(|own| own.trim().eq_ignore_ascii_case(name))
}
