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
//! export of more than [`MAX_EXPORT_FILES`] files is refused, so a planted or
//! runaway directory cannot exhaust the daemon.

pub mod discord;
pub mod slack;
pub mod telegram;
pub mod whatsapp;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ah_domain_types::conversation::{ConversationTranscript, MESSAGES_SOURCE};
use ah_local_db::history::{AdapterPage, HistoryAdapter, SyncAccount};
use serde::{Deserialize, Serialize};

use crate::error::AdapterError;
use crate::model::{decode_position, encode_position};

/// The largest export file read (512 MiB).
pub const MAX_EXPORT_FILE_BYTES: u64 = 512 * 1024 * 1024;
/// The most files one export may hold.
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

/// Read a file of the export at `root`, bounded.
///
/// # Errors
///
/// [`AdapterError::Io`] when it cannot be read, is too large, or is not a
/// regular file inside the export.
pub fn read_export_file(
    platform: &'static str,
    root: &Path,
    path: &Path,
) -> Result<Vec<u8>, AdapterError> {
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
    if metadata.len() > MAX_EXPORT_FILE_BYTES {
        return Err(io(format!(
            "{} is larger than {MAX_EXPORT_FILE_BYTES} bytes",
            path.display()
        )));
    }
    std::fs::read(path).map_err(|error| io(format!("{}: {error}", path.display())))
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

/// The entries of a directory of the export at `root`, sorted, bounded.
///
/// # Errors
///
/// [`AdapterError::Io`], also for a directory that leads out of the export.
pub fn list_dir(
    platform: &'static str,
    root: &Path,
    dir: &Path,
) -> Result<Vec<PathBuf>, AdapterError> {
    ensure_inside(platform, root, dir)?;
    let entries = std::fs::read_dir(dir).map_err(|error| AdapterError::Io {
        platform,
        detail: format!("{}: {error}", dir.display()),
    })?;
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| AdapterError::Io {
            platform,
            detail: format!("{}: {error}", dir.display()),
        })?;
        paths.push(entry.path());
        if paths.len() > MAX_EXPORT_FILES {
            return Err(AdapterError::Io {
                platform,
                detail: format!(
                    "{} holds more than {MAX_EXPORT_FILES} entries",
                    dir.display()
                ),
            });
        }
    }
    paths.sort();
    Ok(paths)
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
    state: Arc<ExportState<P>>,
    partition: String,
    per_page: usize,
}

/// What reading and paging an export needs, shared with the blocking task
/// that reads it (see [`HistoryAdapter::fetch_page`] below).
struct ExportState<P: ExportParser> {
    parser: P,
    path: PathBuf,
    account: SyncAccount,
    self_names: Vec<String>,
    /// The last parse and the fingerprint of the files it read.
    cache: Mutex<Option<(String, Arc<ParsedExport>)>>,
}

impl<P: ExportParser> std::fmt::Debug for ExportAdapter<P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExportAdapter")
            .field("platform", &self.state.parser.platform())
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
            state: Arc::new(ExportState {
                parser,
                path,
                account,
                self_names,
                cache: Mutex::new(None),
            }),
            per_page: CONVERSATIONS_PER_PAGE,
        }
    }

    /// The same adapter with another page size (tests).
    pub fn with_per_page(mut self, per_page: usize) -> Self {
        self.per_page = per_page.max(1);
        self
    }

    /// One page (see the module documentation).
    ///
    /// This reads and parses the export synchronously (on a cache miss);
    /// async callers go through [`HistoryAdapter::fetch_page`], which runs it
    /// on the blocking pool.
    ///
    /// # Errors
    ///
    /// The parser's, or a foreign position.
    pub fn page(&self, position: Option<&str>) -> Result<AdapterPage, AdapterError> {
        self.state.page(position, self.per_page)
    }
}

impl<P: ExportParser> ExportState<P> {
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

    fn page(&self, position: Option<&str>, per_page: usize) -> Result<AdapterPage, AdapterError> {
        let platform = self.parser.platform();
        let position: ExportPosition = decode_position(platform, position)?;
        let (print, parsed) = self.parsed()?;
        let start = if position.fingerprint == print {
            position.index.min(parsed.conversations.len())
        } else {
            0
        };
        let end = (start + per_page).min(parsed.conversations.len());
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
        Some(self.state.account.clone())
    }

    async fn fetch_page(&self, position: Option<&str>) -> Result<AdapterPage, String> {
        // Reading and parsing an export is synchronous file I/O and CPU work
        // over up to MAX_EXPORT_FILES files of up to MAX_EXPORT_FILE_BYTES
        // each. Run inline, it would hold the daemon runtime worker that
        // awaits this sync (inside `POST /api/v1/history/sync`) for the
        // whole parse and stall the daemon's other requests (SDS9's bound
        // rule), so it runs on tokio's blocking pool, the state shared
        // through the `Arc` so the task is `'static`.
        // https://docs.rs/tokio/latest/tokio/task/fn.spawn_blocking.html
        let state = Arc::clone(&self.state);
        let per_page = self.per_page;
        let position = position.map(str::to_owned);
        let platform = self.state.parser.platform();
        match tokio::task::spawn_blocking(move || state.page(position.as_deref(), per_page)).await {
            Ok(page) => page.map_err(AdapterError::into_seam),
            // The parse panicked, or the runtime is shutting down.
            Err(error) => Err(AdapterError::Io {
                platform,
                detail: format!("the export's parse did not finish: {error}"),
            }
            .into_seam()),
        }
    }
}

/// Whether `name` is one of the user's own names.
pub fn is_self(name: &str, self_names: &[String]) -> bool {
    let name = name.trim();
    !name.is_empty() && self_names.iter().any(|own| own.trim().eq_ignore_ascii_case(name))
}
