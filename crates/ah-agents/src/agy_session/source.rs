// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resolve an AntiGravity (`agy`) source reference to the transcript to parse.
//!
//! This implements R1 of `specs/Native-Session-Migration.md`. Every reference
//! an operator is likely to reach for resolves to the same transcript:
//!
//! - a bare conversation ID (UUID), searched for under every data root;
//! - `…/conversations/<id>.db`, the authoritative SQLite store, or the IDE's
//!   sealed `…/conversations/<id>.pb`;
//! - `…/brain/<id>/` (a directory, or a symlink to one);
//! - `…/brain/<id>/.system_generated/logs/transcript.jsonl` or
//!   `transcript_full.jsonl`.
//!
//! Every reference resolves to the most complete copy of the conversation
//! ([`AgyCopyCompleteness`], the rule directory discovery applies too):
//! `transcript_full.jsonl`, else its trajectory store (the `.db` before the
//! `.pb`), which the converter reads step by step (`super::trajectory`) and
//! fills from the transcript beside it where the store lost content
//! (`super::overlay`), else the lossy `transcript.jsonl`. That one elides
//! long fields, so falling back to it is reported as lossy, and
//! [`AgyResolveOptions::require_full`] refuses it. A store is complete,
//! never lossy.
//!
//! # Data roots
//!
//! `agy` keeps one data root per `--app_data_dir` value under the Gemini home
//! (`$GEMINI_DIR`, default `~/.gemini`). Without the flag it writes
//! `~/.gemini/antigravity-cli/{brain,conversations}/…` as real directories.
//! With `--app_data_dir=antigravity` it writes `~/.gemini/antigravity/…`, and
//! `~/.gemini/antigravity-cli/brain/<id>` becomes a symlink into it. Both
//! layouts are real; see `docs/research/AntiGravity-Session-File-Format.md`.
//! The Antigravity IDE app passes its own name as `--app_data_dir`
//! (`antigravity-ide`), and its demo mode moves the data root aside to
//! `~/.gemini/antigravity-backup` until demo mode ends.
//! [`AgyDataRoots`] collects the roots to search: the defaults, any root
//! the operator names (`--agy-data-dir`), the `--app_data_dir` of every
//! running `agy` process that shares the caller's Gemini home, and last the
//! demo-mode backup, whose copy of a conversation a live root's copy
//! shadows.
//!
//! The functions here are library code shared by `ah session-file
//! convert|inspect|list` and `ah session migrate`; they return typed errors
//! and never print.

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::trajectory::AgyStoreKind;

/// The complete transcript `agy` writes next to the lossy one.
pub const TRANSCRIPT_FULL_FILE_NAME: &str = "transcript_full.jsonl";

/// The transcript that elides long fields (`truncated_fields`).
pub const TRANSCRIPT_FILE_NAME: &str = "transcript.jsonl";

/// Data-root directory names under the Gemini home that are always searched:
/// `antigravity` (`--app_data_dir=antigravity`, and the Antigravity app),
/// `antigravity-cli` (the CLI's default) and `antigravity-ide` (the
/// Antigravity IDE app, which passes its product name as `--app_data_dir`).
pub const DEFAULT_DATA_ROOT_NAMES: [&str; 3] =
    ["antigravity", "antigravity-cli", "antigravity-ide"];

/// The data root the Antigravity IDE's demo mode moves the real one to
/// (`~/.gemini/antigravity-backup`, renamed back when demo mode ends). It is
/// searched after every other root, and a conversation another root also
/// holds is read from that root.
pub const BACKUP_DATA_ROOT_NAME: &str = "antigravity-backup";

/// What AntiGravity discovery accepts, phrased for error messages.
pub const ACCEPTED_TRANSCRIPTS_HINT: &str =
    "expected transcript_full.jsonl or transcript.jsonl under brain/<id>/.system_generated/logs/";

/// The logs directory of a `brain/<id>` directory.
pub fn logs_dir_of_brain_dir(brain_dir: &Path) -> PathBuf {
    brain_dir.join(".system_generated").join("logs")
}

/// Is `name` one of the two transcript file names?
pub fn is_transcript_file_name(name: &str) -> bool {
    name == TRANSCRIPT_FULL_FILE_NAME || name == TRANSCRIPT_FILE_NAME
}

/// Does `path` have the transcript layout
/// `brain/<id>/.system_generated/logs/transcript{,_full}.jsonl`?
///
/// Purely structural: it does not touch the filesystem, so it also classifies
/// paths under any data root name (`--app_data_dir` is free-form).
pub fn is_agy_transcript_path(path: &Path) -> bool {
    let name = path.file_name().and_then(|name| name.to_str());
    if !name.is_some_and(is_transcript_file_name) {
        return false;
    }
    brain_dir_of_logs_dir(path.parent().unwrap_or(Path::new(""))).is_some()
}

/// The `brain/<id>` directory a logs directory belongs to, when `logs_dir` is
/// `brain/<id>/.system_generated/logs`.
fn brain_dir_of_logs_dir(logs_dir: &Path) -> Option<&Path> {
    if logs_dir.file_name()? != "logs" {
        return None;
    }
    let generated = logs_dir.parent()?;
    if generated.file_name()? != ".system_generated" {
        return None;
    }
    let brain_dir = generated.parent()?;
    brain_dir.file_name()?;
    if brain_dir.parent()?.file_name()? != "brain" {
        return None;
    }
    Some(brain_dir)
}

/// The `brain/<id>` directory of a reference in the documented layout: the
/// directory itself, its logs directory, or a transcript in it. Structural.
fn brain_dir_of_layout_path(path: &Path) -> Option<&Path> {
    if is_agy_transcript_path(path) {
        return brain_dir_of_logs_dir(path.parent()?);
    }
    if let Some(brain_dir) = brain_dir_of_logs_dir(path) {
        return Some(brain_dir);
    }
    path.parent()?.file_name().is_some_and(|name| name == "brain").then_some(path)
}

/// The conversation a path names by the AntiGravity path rule (R3): the
/// `<id>` of `brain/<id>/` (the directory, its logs directory or a transcript
/// in it), or of `conversations/<id>.db` or `conversations/<id>.pb`. Purely
/// structural: it never reads the filesystem.
pub fn conversation_id_from_path(path: &Path) -> Option<String> {
    if let Some(brain_dir) = brain_dir_of_layout_path(path) {
        return brain_dir.file_name()?.to_str().map(str::to_string);
    }
    let db = database_reference(path)?;
    db.data_root.is_some().then_some(db.id)
}

/// The data root a conversation's file is in, by the layout alone: `<root>`
/// of `<root>/brain/<id>/` (the directory, its logs directory or a
/// transcript in it) or of a trajectory store `<root>/conversations/<id>.db`
/// (or `.pb`). Purely structural: it never reads the filesystem.
pub fn data_root_of_conversation_path(path: &Path) -> Option<PathBuf> {
    if let Some(brain_dir) = brain_dir_of_layout_path(path) {
        return brain_dir.parent()?.parent().map(Path::to_path_buf);
    }
    is_conversation_store_path(path)
        .then(|| path.parent()?.parent().map(Path::to_path_buf))
        .flatten()
}

/// The conversation database next to a transcript (or a `brain/<id>/`
/// directory): `<root>/conversations/<id>.db` for `<root>/brain/<id>/`,
/// after resolving symlinks, when that file exists.
pub fn database_of_transcript(transcript: &Path) -> Option<PathBuf> {
    let transcript = canonical_or_self(transcript);
    let brain_dir = brain_dir_of_layout_path(&transcript)?;
    let id = brain_dir.file_name()?;
    let root = brain_dir.parent()?.parent()?;
    let mut file_name = id.to_os_string();
    file_name.push(".db");
    let db = root.join("conversations").join(file_name);
    db.is_file().then_some(db)
}

/// Is `value` a conversation ID (`agy` uses hyphenated v4 UUIDs)?
pub fn is_conversation_id(value: &str) -> bool {
    uuid::Uuid::parse_str(value.trim()).is_ok()
}

/// Does `path` look like an AntiGravity source reference without the operator
/// having said so (no `--from anti-gravity`)?
///
/// Only unambiguous shapes qualify: a bare UUID that is not an existing path,
/// a `brain/<id>` directory (or symlink), a logs directory, a transcript in
/// the documented layout, or a `<uuid>.db` under a `conversations/` directory
/// whose data root also has a `brain/` directory.
pub fn looks_like_agy_reference(path: &Path) -> bool {
    if !path.exists() {
        return path.to_str().is_some_and(is_conversation_id);
    }
    if path.is_dir() {
        return is_brain_dir(path) || brain_dir_of_logs_dir(path).is_some();
    }
    if is_agy_transcript_path(path) {
        return true;
    }
    database_reference(path)
        .is_some_and(|db| db.data_root.as_deref().is_some_and(|root| root.join("brain").is_dir()))
}

/// Is `path` a trajectory store in the documented layout:
/// `<root>/conversations/<uuid>.db` or `.pb`? Structural.
pub fn is_conversation_store_path(path: &Path) -> bool {
    AgyStoreKind::of_path(path).is_some()
        && path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == "conversations")
}

/// Is `path` an AntiGravity trajectory store: a
/// [`is_conversation_store_path`] whose data root is named like one of
/// AntiGravity's (`antigravity*`) or also holds a `brain/` directory?
/// Inference by path, for input whose agent is not named.
pub fn is_agy_store_path(path: &Path) -> bool {
    if !is_conversation_store_path(path) {
        return false;
    }
    let Some(root) = path.parent().and_then(Path::parent) else {
        return false;
    };
    root.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("antigravity"))
        || root.join("brain").is_dir()
}

/// The trajectory store of conversation `id` in `root` that a reader keeps:
/// the most complete ([`AgyCopyCompleteness`]) of `conversations/<id>.db`
/// and `conversations/<id>.pb`, the `.db` on a tie.
pub fn conversation_store(root: &Path, id: &str) -> Option<PathBuf> {
    conversation_stores(root, id)
        .into_iter()
        .filter_map(|store| Some((AgyCopyCompleteness::of_path(&store)?, store)))
        .min_by_key(|(completeness, _)| *completeness)
        .map(|(_, store)| store)
}

/// The copy of the conversation a trajectory store belongs to that its data
/// root holds and a reader keeps ([`best_copy_in_root`]): the store itself,
/// its sibling store, or a transcript in `<root>/brain/<id>/`, whichever is
/// most complete ([`AgyCopyCompleteness`]). `None` when `store` is not in
/// the `<root>/conversations/` layout.
pub fn conversation_source_of_store(store: &Path) -> Option<FoundTranscript> {
    let reference = database_reference(store)?;
    let root = canonical_or_self(reference.data_root.as_deref()?);
    let logs_dir = logs_dir_of_brain_dir(&root.join("brain").join(&reference.id));
    let stores = conversation_stores(&root, &reference.id);
    best_copy_in_root(&logs_dir, &stores, AgyResolveOptions::default())
        .ok()
        .flatten()
}

/// The transcript that fills what a trajectory store lost
/// ([`super::overlay`]): the best-ranked ([`AgyCopyRank`]) transcript of the
/// store's conversation in the store's own data root and in every
/// AntiGravity data root beside it ([`sibling_data_roots`]), with symlinks
/// resolved. `agy` writes one conversation's copies into more than one root
/// (the IDE's demo-mode backup, a CLI run under another `--app_data_dir`),
/// and the transcript of a store need not sit in the store's root, so the
/// copies are ranked by the rule every other reader of a conversation
/// applies: `transcript_full.jsonl` before the lossy `transcript.jsonl`,
/// then a copy outside the demo-mode backup, then the newest.
pub fn transcript_beside_store(store: &Path) -> Option<PathBuf> {
    let reference = database_reference(&canonical_or_self(store))?;
    let root = reference.data_root?;
    let mut seen = std::collections::HashSet::new();
    sibling_data_roots(&root)
        .into_iter()
        .flat_map(|root| {
            transcript_paths_in_logs_dir(&logs_dir_of_brain_dir(
                &root.join("brain").join(&reference.id),
            ))
        })
        .filter(|path| path.is_file())
        .map(|path| canonical_or_self(&path))
        // A symlinked brain dir (antigravity-cli -> antigravity) is one copy.
        .filter(|path| seen.insert(path.clone()))
        .filter_map(|path| Some((AgyCopyRank::of_path(&path)?, path)))
        // Stable: on a full tie the store's own root is read.
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, path)| path)
}

/// `root` and the AntiGravity data roots beside it under the same Gemini
/// home ([`DEFAULT_DATA_ROOT_NAMES`], then [`BACKUP_DATA_ROOT_NAME`]), when
/// `root` is itself one of the roots `agy` names `antigravity*`; just
/// `root` for any other directory (an operator's `--agy-data-dir`), whose
/// neighbours are not AntiGravity's.
fn sibling_data_roots(root: &Path) -> Vec<PathBuf> {
    let mut roots = vec![root.to_path_buf()];
    let is_agy_root = root
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("antigravity"));
    let Some(gemini_dir) = root.parent().filter(|_| is_agy_root) else {
        return roots;
    };
    for name in DEFAULT_DATA_ROOT_NAMES.into_iter().chain([BACKUP_DATA_ROOT_NAME]) {
        let sibling = gemini_dir.join(name);
        if !roots.contains(&sibling) {
            roots.push(sibling);
        }
    }
    roots
}

/// Every trajectory store of conversation `id` in `root` that exists:
/// `conversations/<id>.db`, then `conversations/<id>.pb`.
fn conversation_stores(root: &Path, id: &str) -> Vec<PathBuf> {
    ["db", "pb"]
        .into_iter()
        .map(|extension| root.join("conversations").join(format!("{id}.{extension}")))
        .filter(|store| store.is_file())
        .collect()
}

// ---------------------------------------------------------------------------
// Which copy of a conversation is read
// ---------------------------------------------------------------------------

/// How complete one copy of an AntiGravity conversation is, most complete
/// first (the derived order). Every reader that picks one copy of a
/// conversation, the resolver here and directory discovery
/// (`ah session-file list|convert|audit`), ranks copies by
/// [`AgyCopyRank`], whose first key this is. The evidence is in
/// `docs/research/AntiGravity-Session-File-Format.md`, "Reading a
/// conversation: which source":
///
/// 1. `transcript_full.jsonl` mirrors every step the conversation shows,
///    with nothing elided, and keeps the content of steps the store later
///    cleared (`status` `CLEARED`). It lacks the call IDs, which the reader
///    takes from the database next to it.
/// 2. A trajectory store, `conversations/<id>.db` then the IDE's `.pb`:
///    every step, complete, with call IDs and sub-agent links, except the
///    content of cleared steps. Its reader fills those, and any step the
///    store lacks, from the transcript beside it ([`super::overlay`]), so
///    choosing the store over a lossy transcript loses nothing.
/// 3. The lossy `transcript.jsonl`: a field over 4 KiB keeps its first and
///    last 2 KiB around `\n<truncated N bytes>\n` (newer releases list it
///    in `truncated_fields`, older ones do not; [`super::overlay::is_cut_text`]).
/// 4. A store file too short to hold a trajectory
///    ([`AgyStoreKind::may_hold_steps`]): read only when nothing else exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgyCopyCompleteness {
    FullTranscript,
    Database,
    Protobuf,
    LossyTranscript,
    EmptyStore,
}

impl AgyCopyCompleteness {
    /// What kind of copy `path` is, by its file name (and, for a store, its
    /// size), or `None` when it is neither a transcript nor a store.
    pub fn of_path(path: &Path) -> Option<Self> {
        match path.file_name().and_then(|name| name.to_str()) {
            Some(TRANSCRIPT_FULL_FILE_NAME) => return Some(Self::FullTranscript),
            Some(TRANSCRIPT_FILE_NAME) => return Some(Self::LossyTranscript),
            _ => {}
        }
        let kind = AgyStoreKind::of_path(path)?;
        let len = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
        Some(match kind {
            _ if !kind.may_hold_steps(len) => Self::EmptyStore,
            AgyStoreKind::Database => Self::Database,
            AgyStoreKind::Protobuf => Self::Protobuf,
        })
    }

    /// Is this a transcript (rather than a store)?
    pub fn is_transcript(self) -> bool {
        matches!(self, Self::FullTranscript | Self::LossyTranscript)
    }
}

/// The rank of one copy of a conversation among its copies; the smallest is
/// read. In order: its [`AgyCopyCompleteness`], a copy outside the
/// demo-mode backup root ([`BACKUP_DATA_ROOT_NAME`]) before one in it, and
/// the most recently modified first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct AgyCopyRank {
    pub completeness: AgyCopyCompleteness,
    pub in_backup: bool,
    pub newest_first: std::cmp::Reverse<Option<std::time::SystemTime>>,
}

impl AgyCopyRank {
    /// The rank of the copy at `path`, or `None` when it is neither a
    /// transcript nor a store.
    pub fn of_path(path: &Path) -> Option<Self> {
        Some(Self {
            completeness: AgyCopyCompleteness::of_path(path)?,
            in_backup: is_in_backup_root(path),
            newest_first: std::cmp::Reverse(
                std::fs::metadata(path).and_then(|metadata| metadata.modified()).ok(),
            ),
        })
    }
}

/// Is `path` under the demo-mode backup root ([`BACKUP_DATA_ROOT_NAME`])?
pub fn is_in_backup_root(path: &Path) -> bool {
    path.components()
        .any(|component| component.as_os_str() == std::ffi::OsStr::new(BACKUP_DATA_ROOT_NAME))
}

/// The copy of one conversation that one data root holds and a reader
/// keeps: the most complete ([`AgyCopyCompleteness`]) of the transcripts in
/// `logs_dir` and the `stores` given (the root's own, or the one store a
/// reference named), the first on a tie. `None` when there is none.
///
/// A lossy transcript chosen here is reported ([`LossyFallback`]), and
/// refused with [`AgyResolveOptions::require_full`].
fn best_copy_in_root(
    logs_dir: &Path,
    stores: &[PathBuf],
    options: AgyResolveOptions,
) -> Result<Option<FoundTranscript>, AgySourceError> {
    let best = transcript_paths_in_logs_dir(logs_dir)
        .into_iter()
        .filter(|path| path.is_file())
        .chain(stores.iter().filter(|store| store.is_file()).cloned())
        .filter_map(|path| Some((AgyCopyCompleteness::of_path(&path)?, path)))
        .min_by_key(|(completeness, _)| *completeness);
    let Some((completeness, path)) = best else {
        return Ok(None);
    };
    found_copy(logs_dir, &path, completeness, options).map(Some)
}

/// `path` as the [`FoundTranscript`] of `logs_dir`'s conversation: with
/// symlinks resolved, and with the lossy fallback reported (or refused).
fn found_copy(
    logs_dir: &Path,
    path: &Path,
    completeness: AgyCopyCompleteness,
    options: AgyResolveOptions,
) -> Result<FoundTranscript, AgySourceError> {
    let transcript = canonical_or_self(path);
    if completeness != AgyCopyCompleteness::LossyTranscript {
        return Ok(FoundTranscript {
            transcript,
            lossy: None,
        });
    }
    let missing_full = canonical_or_self(logs_dir).join(TRANSCRIPT_FULL_FILE_NAME);
    if options.require_full {
        return Err(AgySourceError::FullTranscriptRequired {
            missing_full,
            fallback: transcript,
        });
    }
    Ok(FoundTranscript {
        transcript,
        lossy: Some(LossyFallback { missing_full }),
    })
}

/// The copy of the conversation in a logs directory that a reader keeps
/// ([`best_copy_in_root`] over its transcripts and the stores of its data
/// root): what the resolver returns for a `brain/<id>/`, logs-directory or
/// transcript reference, and what directory discovery reports for a
/// transcript it walks. A logs directory outside the `brain/<id>/` layout
/// has no stores, only its transcripts.
pub fn conversation_source_in_logs_dir(
    logs_dir: &Path,
    options: AgyResolveOptions,
) -> Result<Option<FoundTranscript>, AgySourceError> {
    let canonical_logs = canonical_or_self(logs_dir);
    let stores = brain_dir_of_logs_dir(&canonical_logs)
        .and_then(|brain_dir| {
            let id = brain_dir.file_name()?.to_str()?;
            let root = brain_dir.parent()?.parent()?;
            Some(conversation_stores(root, id))
        })
        .unwrap_or_default();
    best_copy_in_root(logs_dir, &stores, options)
}

/// A `brain/<id>` directory: its parent is named `brain`, or it already has
/// the `.system_generated` subdirectory `agy` creates.
fn is_brain_dir(path: &Path) -> bool {
    path.join(".system_generated").is_dir()
        || path.parent().and_then(Path::file_name).is_some_and(|name| name == "brain")
}

// ---------------------------------------------------------------------------
// Data roots
// ---------------------------------------------------------------------------

/// Why a directory is searched as an AntiGravity data root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgyDataRootOrigin {
    /// One of [`DEFAULT_DATA_ROOT_NAMES`] under the Gemini home.
    Default,
    /// Named by the operator (`--agy-data-dir`).
    Flag,
    /// The `--app_data_dir` of a running `agy` process.
    RunningProcess { pid: u32 },
    /// [`BACKUP_DATA_ROOT_NAME`] under the Gemini home: the IDE's demo-mode
    /// copy of its data root.
    Backup,
}

impl fmt::Display for AgyDataRootOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AgyDataRootOrigin::Default => f.write_str("default"),
            AgyDataRootOrigin::Flag => f.write_str("--agy-data-dir"),
            AgyDataRootOrigin::RunningProcess { pid } => {
                write!(f, "--app_data_dir of running agy pid {pid}")
            }
            AgyDataRootOrigin::Backup => f.write_str("IDE demo-mode backup"),
        }
    }
}

/// One directory searched for `brain/<id>` and `conversations/<id>.db`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgyDataRoot {
    pub path: PathBuf,
    pub origin: AgyDataRootOrigin,
}

/// The ordered, de-duplicated set of AntiGravity data roots to search.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgyDataRoots {
    roots: Vec<AgyDataRoot>,
}

impl AgyDataRoots {
    /// Assemble the roots from their parts: the defaults under `gemini_dir`
    /// (when known), then `flag_roots`, then `process_roots`, then the
    /// demo-mode backup under `gemini_dir`. A root that names the same
    /// directory as an earlier one is dropped.
    pub fn from_parts(
        gemini_dir: Option<&Path>,
        flag_roots: &[PathBuf],
        process_roots: Vec<AgyDataRoot>,
    ) -> Self {
        let mut roots = Self::default();
        if let Some(gemini_dir) = gemini_dir {
            for name in DEFAULT_DATA_ROOT_NAMES {
                roots.push(AgyDataRoot {
                    path: gemini_dir.join(name),
                    origin: AgyDataRootOrigin::Default,
                });
            }
        }
        for path in flag_roots {
            roots.push(AgyDataRoot {
                path: absolute(path),
                origin: AgyDataRootOrigin::Flag,
            });
        }
        for root in process_roots {
            roots.push(root);
        }
        if let Some(gemini_dir) = gemini_dir {
            roots.push(AgyDataRoot {
                path: gemini_dir.join(BACKUP_DATA_ROOT_NAME),
                origin: AgyDataRootOrigin::Backup,
            });
        }
        roots
    }

    /// The roots for the invoking user: the defaults under
    /// [`gemini_dir_for_current_user`], `flag_roots`, and the roots named by
    /// running `agy` processes ([`running_agy_data_roots`]).
    pub fn for_current_user(flag_roots: &[PathBuf]) -> Self {
        let gemini_dir = gemini_dir_for_current_user();
        let process_roots = gemini_dir.as_deref().map(running_agy_data_roots).unwrap_or_default();
        Self::from_parts(gemini_dir.as_deref(), flag_roots, process_roots)
    }

    fn push(&mut self, root: AgyDataRoot) {
        let key = canonical_or_self(&root.path);
        if self.roots.iter().any(|existing| canonical_or_self(&existing.path) == key) {
            return;
        }
        self.roots.push(root);
    }

    pub fn roots(&self) -> &[AgyDataRoot] {
        &self.roots
    }

    /// Is `path` (after resolving symlinks) inside one of the roots?
    pub fn contains(&self, path: &Path) -> bool {
        let Ok(path) = dunce::canonicalize(path) else {
            return false;
        };
        self.roots.iter().any(|root| {
            dunce::canonicalize(&root.path).is_ok_and(|root_path| path.starts_with(root_path))
        })
    }

    /// `path (origin), …` for error messages.
    pub fn describe(&self) -> String {
        if self.roots.is_empty() {
            return "no data roots (the Gemini home is unknown; pass --agy-data-dir)".to_string();
        }
        self.roots
            .iter()
            .map(|root| format!("{} ({})", root.path.display(), root.origin))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// The caller's Gemini home: `$GEMINI_DIR` when set (the only override `agy`
/// honors), else `$HOME/.gemini`.
pub fn gemini_dir_for_current_user() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("GEMINI_DIR").filter(|dir| !dir.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    dirs::home_dir().map(|home| home.join(".gemini"))
}

/// The `--app_data_dir` value in an `agy` argument vector, in any of the
/// forms Go's `flag` package accepts: `--app_data_dir=X`, `-app_data_dir=X`,
/// `--app_data_dir X` and `-app_data_dir X`. agy uses the last occurrence
/// ([`crate::antigravity::app_data_dir_values`]); an empty value names no
/// data root.
pub fn app_data_dir_from_args(args: &[OsString]) -> Option<String> {
    crate::antigravity::app_data_dir_values(args)
        .pop()
        .filter(|value| !value.is_empty())
}

/// The data root an `--app_data_dir` value names: relative values live under
/// the Gemini home. An absolute value names none: agy refuses to start with
/// one (`must not be absolute`, observed with agy 1.2.3 to 1.4.7; see
/// [`crate::antigravity::AGY_APP_DATA_DIR_OPTION`]), so no running agy
/// writes there.
pub fn data_root_for_app_data_dir(gemini_dir: &Path, value: &str) -> Option<PathBuf> {
    let value = Path::new(value);
    (!value.is_absolute() && !value.has_root()).then(|| gemini_dir.join(value))
}

/// Is this process an `agy` CLI? Matches the executable name or the basename
/// of `argv[0]` (a process may be started through a launcher that keeps
/// `argv[0]` but not the executable name).
pub(crate) fn is_agy_process(name: &std::ffi::OsStr, cmd: &[OsString]) -> bool {
    let is_agy = |value: &std::ffi::OsStr| {
        Path::new(value)
            .file_name()
            .is_some_and(|name| name == "agy" || name == "agy.exe")
    };
    is_agy(name) || cmd.first().is_some_and(|arg0| is_agy(arg0))
}

/// Is this process-table entry a process rather than one of its threads? On
/// Linux, sysinfo lists every thread (`/proc/<pid>/task/<tid>`) as an entry
/// of its own, with the process's name and arguments, so a multithreaded
/// `agy` (a Go program) would otherwise be found once per thread, under
/// thread IDs. Kernel threads are skipped too; they are never `agy`.
pub(crate) fn is_whole_process(process: &sysinfo::Process) -> bool {
    process.thread_kind().is_none()
}

/// Does a process with real user ID `uid` belong to the caller? A process
/// whose owner is unknown is not the caller's.
#[cfg(unix)]
pub(crate) fn is_caller_process(uid: Option<&sysinfo::Uid>) -> bool {
    // SAFETY: getuid() takes no arguments, cannot fail and has no side effects.
    let caller = unsafe { libc::getuid() };
    uid.is_some_and(|uid| **uid == caller)
}

/// Off Unix the scan does not filter by owner (sysinfo reports a SID there,
/// not a comparable user ID); the Gemini-home check still applies.
#[cfg(not(unix))]
pub(crate) fn is_caller_process(_uid: Option<&sysinfo::Uid>) -> bool {
    true
}

/// The Gemini home a process uses, read from its environment when readable.
#[cfg(any(not(unix), test))]
fn process_gemini_dir(environ: &[OsString]) -> Option<PathBuf> {
    gemini_dir_from(|key| {
        environ.iter().find_map(|entry| {
            let entry = entry.to_string_lossy();
            let (name, value) = entry.split_once('=')?;
            (name == key).then(|| value.to_string())
        })
    })
}

/// The Gemini home a process's variables name: `GEMINI_DIR`, else
/// `$HOME/.gemini`; an empty variable counts as unset.
fn gemini_dir_from(variable: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let lookup = |key: &str| variable(key).filter(|value| !value.is_empty()).map(PathBuf::from);
    lookup("GEMINI_DIR").or_else(|| lookup("HOME").map(|home| home.join(".gemini")))
}

/// The Gemini home of each candidate, by pid: `None` for a candidate that has
/// exited since the scan (it is dropped), `Some(None)` for one whose
/// environment cannot be read (it is assumed to share the caller's).
///
/// On Unix each candidate's two variables are read from its own environment
/// (`ah_proc_inspect::process_env_var`) after a liveness check of that one
/// process; a second `sysinfo` refresh would walk the whole table again
/// (RA-M6). Elsewhere `sysinfo` reads the candidates' environments, as
/// before.
#[cfg(unix)]
fn candidate_gemini_dirs(
    _system: &mut sysinfo::System,
    _candidates: &[(sysinfo::Pid, String)],
) -> impl Fn(u32) -> Option<Option<PathBuf>> {
    |pid| {
        if !ah_proc_contain::identity::is_running(pid) {
            return None;
        }
        Some(gemini_dir_from(|key| {
            ah_proc_inspect::process_env_var(pid, key).ok().flatten()
        }))
    }
}

#[cfg(not(unix))]
#[allow(clippy::disallowed_methods)] // off Linux sysinfo reads only these pids
fn candidate_gemini_dirs<'a>(
    system: &'a mut sysinfo::System,
    candidates: &[(sysinfo::Pid, String)],
) -> impl Fn(u32) -> Option<Option<PathBuf>> + 'a {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, UpdateKind};
    let pids: Vec<sysinfo::Pid> = candidates.iter().map(|(pid, _)| *pid).collect();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        true,
        ProcessRefreshKind::new().with_environ(UpdateKind::Always),
    );
    let system: &'a sysinfo::System = system;
    move |pid| {
        let process = system.process(sysinfo::Pid::from_u32(pid))?;
        Some(process_gemini_dir(process.environ()))
    }
}

/// Data roots named by the `--app_data_dir` of running `agy` processes that
/// share `gemini_dir`.
///
/// Only the caller's own processes are considered (on Unix, the same real
/// user ID): another user's `agy` writes to that user's store, and its
/// environment is not readable anyway. A process whose environment names a
/// different Gemini home (for example an `agy` that Agent Harbor launched in
/// an isolated home) writes to a different store too; its conversations are
/// addressed with `--agy-data-dir` instead. A process of the caller's whose
/// environment cannot be read is assumed to share the caller's home.
///
/// The scan is best effort and never fails: a process that exits or cannot be
/// inspected mid-scan is skipped. It reads argument vectors for the whole
/// table and environments only for the `agy` processes found.
pub fn running_agy_data_roots(gemini_dir: &Path) -> Vec<AgyDataRoot> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    let mut system = System::new();
    // A discovery scan: what it looks for can be any process of the host,
    // so it reads the whole table by design (RA-M6).
    #[allow(clippy::disallowed_methods)]
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::new()
            .with_cmd(UpdateKind::Always)
            .with_user(UpdateKind::Always),
    );
    let candidates: Vec<(Pid, String)> = system
        .processes()
        .iter()
        .filter(|(_, process)| is_whole_process(process))
        .filter(|(_, process)| is_caller_process(process.user_id()))
        .filter(|(_, process)| is_agy_process(process.name(), process.cmd()))
        .filter_map(|(pid, process)| Some((*pid, app_data_dir_from_args(process.cmd())?)))
        .collect();
    if candidates.is_empty() {
        return Vec::new();
    }
    let candidate_gemini_dir = candidate_gemini_dirs(&mut system, &candidates);

    let ours = canonical_or_self(gemini_dir);
    let mut roots = candidates
        .into_iter()
        .filter_map(|(pid, value)| {
            if let Some(theirs) = candidate_gemini_dir(pid.as_u32())? {
                if canonical_or_self(&theirs) != ours {
                    return None;
                }
            }
            Some(AgyDataRoot {
                path: data_root_for_app_data_dir(gemini_dir, &value)?,
                origin: AgyDataRootOrigin::RunningProcess { pid: pid.as_u32() },
            })
        })
        .collect::<Vec<_>>();
    roots.sort_by(|a, b| a.path.cmp(&b.path));
    roots
}

// ---------------------------------------------------------------------------
// Resolution
// ---------------------------------------------------------------------------

/// Options for [`resolve_agy_source`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AgyResolveOptions {
    /// Refuse to fall back to the lossy `transcript.jsonl`.
    pub require_full: bool,
}

/// The input fell back to the lossy transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LossyFallback {
    /// The `transcript_full.jsonl` that does not exist.
    pub missing_full: PathBuf,
}

/// The transcript an AntiGravity reference resolves to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedAgyTranscript {
    /// The file to parse, with symlinks resolved: the transcript, or the
    /// conversation's trajectory store (`conversations/<id>.db` or `.pb`)
    /// when it has no transcript.
    pub transcript: PathBuf,
    /// Set when the conversation is read from `transcript.jsonl`: neither
    /// `transcript_full.jsonl` nor a store that holds steps exists.
    pub lossy: Option<LossyFallback>,
    /// The `<id>` of `brain/<id>/` or `conversations/<id>.db`, when the
    /// reference has that layout.
    pub conversation_id: Option<String>,
    /// The `brain/<id>` directory, with symlinks resolved.
    pub brain_dir: Option<PathBuf>,
    /// The conversation database next to the brain directory, when it exists.
    pub database: Option<PathBuf>,
}

impl ResolvedAgyTranscript {
    pub fn is_lossy(&self) -> bool {
        self.lossy.is_some()
    }

    /// The one-line lossy-input warning, when the input fell back.
    pub fn lossy_warning(&self) -> Option<String> {
        self.lossy
            .as_ref()
            .map(|lossy| lossy_warning(&lossy.missing_full, &self.transcript))
    }
}

/// The lossy-input warning for a fallback from `missing_full` to `used`.
pub fn lossy_warning(missing_full: &Path, used: &Path) -> String {
    format!(
        "lossy input: {} does not exist, nor does a trajectory store of the conversation, so \
         {} is used; it elides long fields (listed in truncated_fields). Pass --require-full to \
         refuse lossy input.",
        missing_full.display(),
        used.display()
    )
}

/// Why a reference did not resolve.
#[derive(Debug, thiserror::Error)]
pub enum AgySourceError {
    /// A bare ID matched nothing.
    #[error(
        "AntiGravity conversation {id} was not found in any data root; searched {searched}. \
         Pass --agy-data-dir <root> to search another root"
    )]
    NotFound { id: String, searched: String },

    /// A bare ID matched distinct transcripts in more than one root.
    #[error(
        "AntiGravity conversation {id} matches more than one transcript: {}. Pass one of these \
         paths instead of the bare ID",
        display_paths(.matches)
    )]
    Ambiguous { id: String, matches: Vec<PathBuf> },

    /// The reference names a conversation, but no transcript exists for it.
    #[error(
        "no AntiGravity transcript for {}: expected transcript_full.jsonl or transcript.jsonl \
         under {}",
        .reference.display(),
        display_paths(.expected_logs_dirs)
    )]
    NoTranscript {
        reference: PathBuf,
        expected_logs_dirs: Vec<PathBuf>,
    },

    /// `--require-full` and only the lossy transcript exists.
    #[error(
        "{} does not exist and --require-full refuses the lossy {} (it elides long fields \
         listed in truncated_fields)",
        .missing_full.display(),
        .fallback.display()
    )]
    FullTranscriptRequired {
        missing_full: PathBuf,
        fallback: PathBuf,
    },

    /// The path exists but has no AntiGravity reference shape, or does not
    /// exist and is not a conversation ID.
    #[error(
        "{} is not an AntiGravity source reference: pass a conversation ID, \
         conversations/<id>.db, brain/<id>/, or a transcript ({})",
        .0.display(),
        ACCEPTED_TRANSCRIPTS_HINT
    )]
    NotAReference(PathBuf),
}

fn display_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Resolve an AntiGravity source reference (see the module docs) to the
/// transcript to parse.
///
/// Paths are interpreted against the filesystem first; a reference that is
/// not an existing path and parses as a UUID is a bare conversation ID and is
/// searched for under `roots`. An existing directory that is neither a
/// `brain/<id>` nor a logs directory is [`AgySourceError::NotAReference`], so
/// a caller can fall back to directory discovery.
pub fn resolve_agy_source(
    reference: &Path,
    roots: &AgyDataRoots,
    options: AgyResolveOptions,
) -> Result<ResolvedAgyTranscript, AgySourceError> {
    if !reference.exists() {
        return match reference.to_str().map(str::trim) {
            Some(id) if is_conversation_id(id) => search_conversation_id(id, roots, options),
            _ => Err(AgySourceError::NotAReference(reference.to_path_buf())),
        };
    }

    if reference.is_dir() {
        let (logs_dir, brain_dir) = if let Some(brain_dir) = brain_dir_of_logs_dir(reference) {
            (reference.to_path_buf(), Some(brain_dir.to_path_buf()))
        } else if is_brain_dir(reference) {
            (
                logs_dir_of_brain_dir(reference),
                Some(reference.to_path_buf()),
            )
        } else {
            return Err(AgySourceError::NotAReference(reference.to_path_buf()));
        };
        return resolve_logs_dir(reference, &logs_dir, brain_dir.as_deref(), roots, options);
    }

    let file_name = reference.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    if is_transcript_file_name(file_name) {
        // The other transcript sits in the same directory, so a reference to
        // `transcript.jsonl` still resolves to `transcript_full.jsonl`, or
        // to the conversation's store when that is more complete.
        let logs_dir = reference.parent().unwrap_or(Path::new("."));
        let brain_dir = brain_dir_of_logs_dir(logs_dir).map(Path::to_path_buf);
        return resolve_logs_dir(reference, logs_dir, brain_dir.as_deref(), roots, options);
    }

    if let Some(db) = database_reference(reference) {
        return resolve_database(reference, &db, roots, options);
    }

    Err(AgySourceError::NotAReference(reference.to_path_buf()))
}

/// The transcript of a logs directory that every AntiGravity reader uses:
/// `transcript_full.jsonl` when `exists` accepts it, else the lossy
/// `transcript.jsonl` when `exists` accepts that, else `None`.
///
/// This is the one place the precedence lives. `exists` decides what counts
/// as present: [`conversation_source_in_logs_dir`] passes [`Path::is_file`], and the
/// live recorder passes membership in its symlink-free discovery scan. The
/// returned path is `logs_dir` joined with the file name, not canonicalized.
pub fn preferred_transcript_in_logs_dir(
    logs_dir: &Path,
    mut exists: impl FnMut(&Path) -> bool,
) -> Option<PathBuf> {
    transcript_paths_in_logs_dir(logs_dir)
        .into_iter()
        .find(|candidate| exists(candidate))
}

/// Both transcript paths of a logs directory in reader precedence order:
/// `transcript_full.jsonl`, then the lossy `transcript.jsonl`. Not
/// canonicalized and not checked for existence.
pub fn transcript_paths_in_logs_dir(logs_dir: &Path) -> [PathBuf; 2] {
    [
        logs_dir.join(TRANSCRIPT_FULL_FILE_NAME),
        logs_dir.join(TRANSCRIPT_FILE_NAME),
    ]
}

/// Keep one AntiGravity transcript per conversation from a set of discovered
/// paths, for readers that consume every path they are handed (one watcher
/// and one event stream per path).
///
/// `agy` writes the same steps to `transcript_full.jsonl` and the lossy
/// `transcript.jsonl`, so consuming both duplicates every step. Per logs
/// directory this keeps:
///
/// 1. the sibling `is_pinned` accepts (the one a reader already consumes),
///    when `found` contains it. A pinned source is never switched: the other
///    file's line offsets differ, so a reader that switched would re-emit
///    every step already forwarded. If the pinned file is not in `found`, the
///    conversation is dropped from this round rather than switched;
/// 2. otherwise the [`preferred_transcript_in_logs_dir`] choice among `found`.
///
/// Paths that are not AntiGravity transcripts ([`is_agy_transcript_path`])
/// pass through unchanged, and the relative order of `found` is kept.
pub fn keep_one_transcript_per_conversation(
    found: Vec<PathBuf>,
    is_pinned: impl Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let found_set = found.iter().cloned().collect::<std::collections::HashSet<_>>();
    found
        .into_iter()
        .filter(|path| {
            if !is_agy_transcript_path(path) {
                return true;
            }
            let Some(logs_dir) = path.parent() else {
                return true;
            };
            let siblings = transcript_paths_in_logs_dir(logs_dir);
            let kept = match siblings.iter().find(|sibling| is_pinned(sibling)) {
                Some(pinned) => Some(pinned.clone()),
                None => preferred_transcript_in_logs_dir(logs_dir, |candidate| {
                    found_set.contains(candidate)
                }),
            };
            kept.as_deref() == Some(path.as_path())
        })
        .collect()
}

/// Is `path` the lossy `transcript.jsonl` (by file name)?
pub fn is_lossy_transcript_path(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name == TRANSCRIPT_FILE_NAME)
}

/// The copy of a conversation found for a logs directory or a store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundTranscript {
    /// The transcript, or the trajectory store when that is more complete
    /// ([`AgyCopyCompleteness`]), with symlinks resolved.
    pub transcript: PathBuf,
    pub lossy: Option<LossyFallback>,
}

impl FoundTranscript {
    fn into_resolved(self, brain_dir: Option<&Path>) -> ResolvedAgyTranscript {
        let brain_dir = brain_dir.map(canonical_or_self);
        let conversation_id = brain_dir
            .as_deref()
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .map(str::to_string);
        let database =
            brain_dir
                .as_deref()
                .zip(conversation_id.as_deref())
                .and_then(|(brain_dir, id)| {
                    let root = brain_dir.parent()?.parent()?;
                    let db = root.join("conversations").join(format!("{id}.db"));
                    db.is_file().then_some(db)
                });
        ResolvedAgyTranscript {
            transcript: self.transcript,
            lossy: self.lossy,
            conversation_id,
            brain_dir,
            database,
        }
    }
}

/// A `<id>.db` or `<id>.pb` reference: the ID, and the data root when the
/// file sits in a `conversations/` directory.
struct DatabaseReference {
    id: String,
    data_root: Option<PathBuf>,
}

fn database_reference(path: &Path) -> Option<DatabaseReference> {
    let extension = path.extension()?;
    if extension != "db" && extension != "pb" {
        return None;
    }
    let id = path.file_stem()?.to_str()?.to_string();
    let parent = path.parent()?;
    let data_root = (parent.file_name()? == "conversations")
        .then(|| parent.parent().map(Path::to_path_buf))
        .flatten();
    Some(DatabaseReference { id, data_root })
}

fn resolve_database(
    reference: &Path,
    db: &DatabaseReference,
    roots: &AgyDataRoots,
    options: AgyResolveOptions,
) -> Result<ResolvedAgyTranscript, AgySourceError> {
    let lookup = AgyResolveOptions {
        require_full: false,
    };
    let sibling_brain = db.data_root.as_ref().map(|root| root.join("brain").join(&db.id));
    // A reference to one store stands for its data root's stores: it is read
    // as named, never swapped for the sibling store.
    let named_store: Vec<PathBuf> = (is_store_reference(reference) && reference.is_file())
        .then(|| reference.to_path_buf())
        .into_iter()
        .collect();
    // The copy in the named store's own data root comes first: it belongs to
    // the same root, whether or not that root is a known one.
    let own = match &sibling_brain {
        Some(brain_dir) => {
            best_copy_in_root(&logs_dir_of_brain_dir(brain_dir), &named_store, lookup)?
                .map(|found| resolved_copy(found, brain_dir, &db.id))
        }
        None => named_store.first().map(|store| resolved_store(store, None, &db.id)),
    };
    // A more complete copy may be mirrored under another root.
    let id = is_conversation_id(&db.id).then_some(db.id.as_str());
    if let Some(resolved) = prefer_more_complete_elsewhere(own, id, roots)? {
        return refuse_lossy_if_required(with_database(resolved, reference), options);
    }
    let expected_logs_dirs = match sibling_brain {
        Some(brain_dir) => vec![logs_dir_of_brain_dir(&brain_dir)],
        None => roots
            .roots()
            .iter()
            .map(|root| logs_dir_of_brain_dir(&root.path.join("brain").join(&db.id)))
            .collect(),
    };
    Err(AgySourceError::NoTranscript {
        reference: reference.to_path_buf(),
        expected_logs_dirs,
    })
}

/// Resolve a `brain/<id>/`, logs-directory or transcript reference: the
/// copy its data root keeps ([`conversation_source_in_logs_dir`]), or a more
/// complete copy in another root ([`prefer_more_complete_elsewhere`]).
fn resolve_logs_dir(
    reference: &Path,
    logs_dir: &Path,
    brain_dir: Option<&Path>,
    roots: &AgyDataRoots,
    options: AgyResolveOptions,
) -> Result<ResolvedAgyTranscript, AgySourceError> {
    let lookup = AgyResolveOptions {
        require_full: false,
    };
    let own = conversation_source_in_logs_dir(logs_dir, lookup)?
        .map(|found| found.into_resolved(brain_dir));
    let id = brain_dir
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .filter(|id| is_conversation_id(id));
    match prefer_more_complete_elsewhere(own, id, roots)? {
        Some(resolved) => refuse_lossy_if_required(resolved, options),
        None => Err(AgySourceError::NoTranscript {
            reference: reference.to_path_buf(),
            expected_logs_dirs: vec![logs_dir.to_path_buf()],
        }),
    }
}

/// `own` (the copy a path reference resolved to in its own data root), or
/// the copy of conversation `id` that [`search_conversation_id`] finds in
/// the other roots when that one is more complete, so that a path reference
/// and directory discovery read the same copy. Not searched when `own` is
/// already `transcript_full.jsonl`, or the conversation has no ID.
fn prefer_more_complete_elsewhere(
    own: Option<ResolvedAgyTranscript>,
    id: Option<&str>,
    roots: &AgyDataRoots,
) -> Result<Option<ResolvedAgyTranscript>, AgySourceError> {
    let own_completeness =
        own.as_ref().and_then(|own| AgyCopyCompleteness::of_path(&own.transcript));
    let Some(id) = id.filter(|_| own_completeness != Some(AgyCopyCompleteness::FullTranscript))
    else {
        return Ok(own);
    };
    let lookup = AgyResolveOptions {
        require_full: false,
    };
    match search_conversation_id(id, roots, lookup) {
        Ok(elsewhere)
            if outranks_own_copy(
                AgyCopyCompleteness::of_path(&elsewhere.transcript),
                own_completeness,
            ) =>
        {
            Ok(Some(elsewhere))
        }
        Ok(_) | Err(AgySourceError::NotFound { .. } | AgySourceError::NoTranscript { .. }) => {
            Ok(own)
        }
        Err(other) => Err(other),
    }
}

/// Does a copy found in another root (`other`) replace the copy a path
/// reference resolved to in its own root (`own`)? Only when it is more
/// complete; two complete stores (`.db`, `.pb`) are equal here, so a named
/// store is read as named.
fn outranks_own_copy(other: Option<AgyCopyCompleteness>, own: Option<AgyCopyCompleteness>) -> bool {
    use AgyCopyCompleteness::{Database, Protobuf};
    match (other, own) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(Database | Protobuf), Some(Database | Protobuf)) => false,
        (Some(other), Some(own)) => other < own,
    }
}

/// `resolved`, or [`AgySourceError::FullTranscriptRequired`] when it is the
/// lossy transcript and `options` refuses that.
fn refuse_lossy_if_required(
    resolved: ResolvedAgyTranscript,
    options: AgyResolveOptions,
) -> Result<ResolvedAgyTranscript, AgySourceError> {
    match &resolved.lossy {
        Some(lossy) if options.require_full => Err(AgySourceError::FullTranscriptRequired {
            missing_full: lossy.missing_full.clone(),
            fallback: resolved.transcript.clone(),
        }),
        _ => Ok(resolved),
    }
}

/// Is `path` a trajectory store by its file name (`<uuid>.db` or `.pb`)?
fn is_store_reference(path: &Path) -> bool {
    AgyStoreKind::of_path(path).is_some()
}

/// The resolution of the copy [`best_copy_in_root`] found for conversation
/// `id` in `brain_dir`'s data root: a transcript, or a store.
fn resolved_copy(found: FoundTranscript, brain_dir: &Path, id: &str) -> ResolvedAgyTranscript {
    if is_store_reference(&found.transcript) {
        resolved_store(&found.transcript, Some(brain_dir), id)
    } else {
        found.into_resolved(Some(brain_dir))
    }
}

/// The resolution of a conversation read from its store.
fn resolved_store(store: &Path, brain_dir: Option<&Path>, id: &str) -> ResolvedAgyTranscript {
    let store = canonical_or_self(store);
    let database =
        (AgyStoreKind::of_path(&store) == Some(AgyStoreKind::Database)).then(|| store.clone());
    ResolvedAgyTranscript {
        transcript: store,
        lossy: None,
        conversation_id: Some(id.to_string()),
        brain_dir: brain_dir.filter(|dir| dir.is_dir()).map(canonical_or_self),
        database,
    }
}

/// Keep the database the operator named when the resolution did not find one.
fn with_database(mut resolved: ResolvedAgyTranscript, db: &Path) -> ResolvedAgyTranscript {
    if AgyStoreKind::of_path(db) != Some(AgyStoreKind::Database) {
        // A `.pb` is no database for the metadata readers.
        return resolved;
    }
    if resolved.database.is_none() {
        resolved.database = Some(canonical_or_self(db));
    }
    if resolved.conversation_id.is_none() {
        resolved.conversation_id =
            db.file_stem().and_then(|stem| stem.to_str()).map(str::to_string);
    }
    resolved
}

/// Search every root for `brain/<id>` and `conversations/<id>.{db,pb}`.
///
/// Each root contributes the copy it holds that [`best_copy_in_root`]
/// keeps, and the copy read is the one with the smallest [`AgyCopyRank`],
/// the rule directory discovery applies: the most complete, then outside
/// the demo-mode backup root ([`AgyDataRootOrigin::Backup`]), then the most
/// recently modified. Two distinct transcripts that tie on completeness and
/// backup are ambiguous: a bare ID does not say which to read.
fn search_conversation_id(
    id: &str,
    roots: &AgyDataRoots,
    options: AgyResolveOptions,
) -> Result<ResolvedAgyTranscript, AgySourceError> {
    let lookup = AgyResolveOptions {
        require_full: false,
    };
    let mut found: Vec<(AgyCopyRank, ResolvedAgyTranscript)> = Vec::new();
    let mut transcript_less: Vec<PathBuf> = Vec::new();
    for root in roots.roots() {
        let brain_dir = root.path.join("brain").join(id);
        let logs_dir = logs_dir_of_brain_dir(&brain_dir);
        let stores = conversation_stores(&root.path, id);
        let Some(copy) = best_copy_in_root(&logs_dir, &stores, lookup)? else {
            if brain_dir.is_dir() {
                transcript_less.push(logs_dir);
            }
            continue;
        };
        let resolved = resolved_copy(copy, &brain_dir, id);
        // A symlinked brain dir (antigravity-cli -> antigravity) is the same
        // conversation, not a second match.
        if found.iter().any(|(_, other)| other.transcript == resolved.transcript) {
            continue;
        }
        let Some(mut rank) = AgyCopyRank::of_path(&resolved.transcript) else {
            continue;
        };
        rank.in_backup = root.origin == AgyDataRootOrigin::Backup;
        found.push((rank, resolved));
    }
    // Stable: on a full tie the earlier root is read.
    found.sort_by_key(|(rank, _)| *rank);
    let Some(&(best, _)) = found.first() else {
        return if transcript_less.is_empty() {
            Err(AgySourceError::NotFound {
                id: id.to_string(),
                searched: roots.describe(),
            })
        } else {
            Err(AgySourceError::NoTranscript {
                reference: PathBuf::from(id),
                expected_logs_dirs: transcript_less,
            })
        };
    };
    if best.completeness.is_transcript() {
        let tied: Vec<PathBuf> = found
            .iter()
            .filter(|(rank, _)| {
                rank.completeness == best.completeness && rank.in_backup == best.in_backup
            })
            .map(|(_, resolved)| resolved.transcript.clone())
            .collect();
        if tied.len() > 1 {
            return Err(AgySourceError::Ambiguous {
                id: id.to_string(),
                matches: tied,
            });
        }
    }
    refuse_lossy_if_required(found.remove(0).1, options)
}

fn canonical_or_self(path: &Path) -> PathBuf {
    dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A data root with one conversation's logs directory, written by hand.
    fn write_conversation(root: &Path, id: &str, full: bool, lossy: bool) -> PathBuf {
        let logs = logs_dir_of_brain_dir(&root.join("brain").join(id));
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(root.join("conversations")).unwrap();
        std::fs::write(root.join("conversations").join(format!("{id}.db")), b"").unwrap();
        if full {
            std::fs::write(logs.join(TRANSCRIPT_FULL_FILE_NAME), "{}\n").unwrap();
        }
        if lossy {
            std::fs::write(logs.join(TRANSCRIPT_FILE_NAME), "{}\n").unwrap();
        }
        logs
    }

    fn roots_under(gemini: &Path, flags: &[PathBuf]) -> AgyDataRoots {
        AgyDataRoots::from_parts(Some(gemini), flags, Vec::new())
    }

    fn temp_gemini() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let gemini = dunce::canonicalize(temp.path()).unwrap().join(".gemini");
        std::fs::create_dir_all(&gemini).unwrap();
        (temp, gemini)
    }

    #[test]
    #[serial_test::parallel(env)]
    fn app_data_dir_is_read_in_every_go_flag_form() {
        let args = |values: &[&str]| values.iter().map(OsString::from).collect::<Vec<_>>();
        for form in [
            args(&["agy", "--app_data_dir=antigravity"]),
            args(&["agy", "-app_data_dir=antigravity"]),
            args(&["agy", "--hub", "--app_data_dir", "antigravity"]),
            args(&["agy", "-app_data_dir", "antigravity", "--hub"]),
        ] {
            assert_eq!(
                app_data_dir_from_args(&form).as_deref(),
                Some("antigravity"),
                "{form:?}"
            );
        }
        assert_eq!(app_data_dir_from_args(&args(&["agy", "--hub"])), None);
        assert_eq!(
            app_data_dir_from_args(&args(&["agy", "--app_data_dir_other=x"])),
            None
        );
        assert_eq!(
            app_data_dir_from_args(&args(&["agy", "--app_data_dir="])),
            None
        );
        // agy uses the last occurrence, and never another option's value.
        assert_eq!(
            app_data_dir_from_args(&args(&[
                "agy",
                "--app_data_dir=first",
                "--app_data_dir",
                "second"
            ]))
            .as_deref(),
            Some("second")
        );
        assert_eq!(
            app_data_dir_from_args(&args(&["agy", "--add-dir", "--app_data_dir=x"])),
            None
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn app_data_dir_values_resolve_under_the_gemini_home() {
        let gemini = Path::new("/home/u/.gemini");
        assert_eq!(
            data_root_for_app_data_dir(gemini, "antigravity"),
            Some(PathBuf::from("/home/u/.gemini/antigravity"))
        );
        // agy refuses an absolute value, so it names no data root.
        assert_eq!(data_root_for_app_data_dir(gemini, "/srv/agy-root"), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn agy_process_is_recognized_by_executable_or_argv0() {
        let cmd = |arg0: &str| vec![OsString::from(arg0)];
        assert!(is_agy_process("agy".as_ref(), &cmd("/opt/bin/agy")));
        assert!(is_agy_process("sh".as_ref(), &cmd("agy")));
        assert!(!is_agy_process("sh".as_ref(), &cmd("/bin/sh")));
        assert!(!is_agy_process("agyx".as_ref(), &cmd("agyx")));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn process_gemini_home_prefers_gemini_dir_over_home() {
        let env = |entries: &[&str]| entries.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(
            process_gemini_dir(&env(&["HOME=/home/u", "GEMINI_DIR=/g"])),
            Some(PathBuf::from("/g"))
        );
        assert_eq!(
            process_gemini_dir(&env(&["PATH=/bin", "HOME=/home/u"])),
            Some(PathBuf::from("/home/u/.gemini"))
        );
        assert_eq!(process_gemini_dir(&[]), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn roots_are_deduplicated_and_keep_their_origin() {
        let (_temp, gemini) = temp_gemini();
        let extra = gemini.join("custom");
        let roots = AgyDataRoots::from_parts(
            Some(&gemini),
            &[gemini.join("antigravity"), extra.clone()],
            vec![AgyDataRoot {
                path: extra.clone(),
                origin: AgyDataRootOrigin::RunningProcess { pid: 7 },
            }],
        );
        let listed = roots
            .roots()
            .iter()
            .map(|root| (root.path.clone(), root.origin.clone()))
            .collect::<Vec<_>>();
        assert_eq!(
            listed,
            vec![
                (gemini.join("antigravity"), AgyDataRootOrigin::Default),
                (gemini.join("antigravity-cli"), AgyDataRootOrigin::Default),
                (gemini.join("antigravity-ide"), AgyDataRootOrigin::Default),
                (extra, AgyDataRootOrigin::Flag),
                (gemini.join("antigravity-backup"), AgyDataRootOrigin::Backup),
            ]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn transcript_layout_is_recognized_structurally() {
        for path in [
            "/h/.gemini/antigravity/brain/x/.system_generated/logs/transcript_full.jsonl",
            "/h/.gemini/antigravity-cli/brain/x/.system_generated/logs/transcript.jsonl",
            "/any/root/brain/x/.system_generated/logs/transcript.jsonl",
        ] {
            assert!(is_agy_transcript_path(Path::new(path)), "{path}");
        }
        for path in [
            "/h/.gemini/antigravity/brain/x/.system_generated/logs/other.jsonl",
            "/h/brain/x/logs/transcript.jsonl",
            "/h/x/.system_generated/logs/transcript.jsonl",
            "transcript.jsonl",
        ] {
            assert!(!is_agy_transcript_path(Path::new(path)), "{path}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn every_reference_form_resolves_to_the_full_transcript() {
        let (_temp, gemini) = temp_gemini();
        let root = gemini.join("antigravity-cli");
        let id = uuid::Uuid::new_v4().to_string();
        let logs = write_conversation(&root, &id, true, true);
        let roots = roots_under(&gemini, &[]);
        let full = logs.join(TRANSCRIPT_FULL_FILE_NAME);
        let brain = root.join("brain").join(&id);
        let db = root.join("conversations").join(format!("{id}.db"));
        for reference in [
            PathBuf::from(&id),
            db.clone(),
            brain.clone(),
            logs.clone(),
            logs.join(TRANSCRIPT_FILE_NAME),
            full.clone(),
        ] {
            let resolved = resolve_agy_source(&reference, &roots, AgyResolveOptions::default())
                .unwrap_or_else(|err| panic!("{}: {err}", reference.display()));
            assert_eq!(resolved.transcript, full, "{}", reference.display());
            assert!(!resolved.is_lossy());
            assert_eq!(resolved.conversation_id.as_deref(), Some(id.as_str()));
            assert_eq!(resolved.brain_dir.as_deref(), Some(brain.as_path()));
            assert_eq!(resolved.database.as_deref(), Some(db.as_path()));
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn lossy_fallback_is_reported_and_refused_with_require_full() {
        let (_temp, gemini) = temp_gemini();
        let root = gemini.join("antigravity-cli");
        let id = uuid::Uuid::new_v4().to_string();
        let logs = write_conversation(&root, &id, false, true);
        let roots = roots_under(&gemini, &[]);
        let resolved =
            resolve_agy_source(Path::new(&id), &roots, AgyResolveOptions::default()).unwrap();
        assert_eq!(resolved.transcript, logs.join(TRANSCRIPT_FILE_NAME));
        assert_eq!(
            resolved.lossy,
            Some(LossyFallback {
                missing_full: logs.join(TRANSCRIPT_FULL_FILE_NAME)
            })
        );
        let warning = resolved.lossy_warning().unwrap();
        assert!(warning.contains("lossy") && warning.contains(TRANSCRIPT_FULL_FILE_NAME));

        let strict = AgyResolveOptions { require_full: true };
        for reference in [PathBuf::from(&id), logs.join(TRANSCRIPT_FILE_NAME)] {
            let err = resolve_agy_source(&reference, &roots, strict).unwrap_err();
            assert!(
                matches!(err, AgySourceError::FullTranscriptRequired { .. }),
                "{err}"
            );
            assert!(err.to_string().contains(TRANSCRIPT_FULL_FILE_NAME), "{err}");
        }
    }

    /// The one precedence rule, independent of what counts as present: the
    /// live recorder passes its scan, `conversation_source_in_logs_dir` the filesystem.
    #[test]
    #[serial_test::parallel(env)]
    fn preferred_transcript_prefers_full_under_any_presence_test() {
        let logs = Path::new("/r/brain/c/.system_generated/logs");
        let full = logs.join(TRANSCRIPT_FULL_FILE_NAME);
        let lossy = logs.join(TRANSCRIPT_FILE_NAME);
        let pick = |present: &[&PathBuf]| {
            preferred_transcript_in_logs_dir(logs, |candidate| {
                present.iter().any(|path| path.as_path() == candidate)
            })
        };
        assert_eq!(pick(&[&full, &lossy]), Some(full.clone()));
        assert_eq!(pick(&[&lossy]), Some(lossy.clone()));
        assert_eq!(pick(&[&full]), Some(full.clone()));
        assert_eq!(pick(&[]), None);
        assert!(is_lossy_transcript_path(&lossy) && !is_lossy_transcript_path(&full));
    }

    /// One transcript per conversation for readers that consume every path:
    /// the full file when both are present, the lossy file alone as the
    /// fallback, a pinned sibling never switched, other paths untouched.
    #[test]
    #[serial_test::parallel(env)]
    fn keep_one_transcript_per_conversation_prefers_full_and_honours_pins() {
        let both = Path::new("/r/brain/a/.system_generated/logs");
        let lossy_only = Path::new("/r/brain/b/.system_generated/logs");
        let both_full = both.join(TRANSCRIPT_FULL_FILE_NAME);
        let both_lossy = both.join(TRANSCRIPT_FILE_NAME);
        let only_lossy = lossy_only.join(TRANSCRIPT_FILE_NAME);
        let unrelated = PathBuf::from("/r/brain/a/.system_generated/logs/chunks.jsonl");
        let found = vec![
            both_lossy.clone(),
            unrelated.clone(),
            both_full.clone(),
            only_lossy.clone(),
        ];

        assert_eq!(
            keep_one_transcript_per_conversation(found.clone(), |_| false),
            vec![unrelated.clone(), both_full.clone(), only_lossy.clone()],
        );
        assert_eq!(
            keep_one_transcript_per_conversation(found.clone(), |path| path == both_lossy),
            vec![both_lossy.clone(), unrelated.clone(), only_lossy.clone()],
            "a pinned lossy transcript must not be switched to the late full one"
        );
        assert_eq!(
            keep_one_transcript_per_conversation(vec![both_lossy.clone()], |path| path
                == both_full),
            Vec::<PathBuf>::new(),
            "a pinned sibling that vanished must not hand the conversation to the other file"
        );
        assert_eq!(
            transcript_paths_in_logs_dir(both),
            [both_full.clone(), both_lossy.clone()]
        );
    }

    /// The session forker (ah-core, which cannot depend on this crate) names
    /// an AntiGravity fork after the complete transcript: the writer elides
    /// nothing, so readers must not treat a fork as a lossy fallback.
    #[test]
    #[serial_test::parallel(env)]
    fn forked_transcript_is_named_after_the_full_transcript() {
        assert_eq!(
            ah_core::session_forker::ANTIGRAVITY_FORK_TRANSCRIPT_FILE_NAME,
            TRANSCRIPT_FULL_FILE_NAME
        );
        let fork = Path::new("/h/.gemini/antigravity-cli/brain/c/.system_generated/logs")
            .join(ah_core::session_forker::ANTIGRAVITY_FORK_TRANSCRIPT_FILE_NAME);
        assert!(is_agy_transcript_path(&fork) && !is_lossy_transcript_path(&fork));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn unknown_id_lists_every_root_searched() {
        let (_temp, gemini) = temp_gemini();
        let extra = gemini.parent().unwrap().join("elsewhere");
        let roots = roots_under(&gemini, std::slice::from_ref(&extra));
        let id = uuid::Uuid::new_v4().to_string();
        let err =
            resolve_agy_source(Path::new(&id), &roots, AgyResolveOptions::default()).unwrap_err();
        let message = err.to_string();
        assert!(matches!(err, AgySourceError::NotFound { .. }), "{message}");
        for root in [
            gemini.join("antigravity"),
            gemini.join("antigravity-cli"),
            extra,
        ] {
            assert!(
                message.contains(&root.display().to_string()),
                "{message} lacks {}",
                root.display()
            );
        }
        assert!(message.contains("--agy-data-dir"), "{message}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn id_in_two_distinct_roots_is_ambiguous_and_lists_both() {
        let (_temp, gemini) = temp_gemini();
        let id = uuid::Uuid::new_v4().to_string();
        let a = write_conversation(&gemini.join("antigravity"), &id, true, false);
        let b = write_conversation(&gemini.join("antigravity-cli"), &id, true, false);
        let err = resolve_agy_source(
            Path::new(&id),
            &roots_under(&gemini, &[]),
            AgyResolveOptions::default(),
        )
        .unwrap_err();
        let message = err.to_string();
        assert!(matches!(err, AgySourceError::Ambiguous { .. }), "{message}");
        for logs in [a, b] {
            let path = logs.join(TRANSCRIPT_FULL_FILE_NAME);
            assert!(message.contains(&path.display().to_string()), "{message}");
        }
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn symlinked_brain_dir_is_one_match_not_an_ambiguity() {
        let (_temp, gemini) = temp_gemini();
        let id = uuid::Uuid::new_v4().to_string();
        let logs = write_conversation(&gemini.join("antigravity"), &id, true, true);
        let cli_brain = gemini.join("antigravity-cli").join("brain");
        std::fs::create_dir_all(&cli_brain).unwrap();
        std::os::unix::fs::symlink(
            gemini.join("antigravity").join("brain").join(&id),
            cli_brain.join(&id),
        )
        .unwrap();
        let roots = roots_under(&gemini, &[]);
        for reference in [PathBuf::from(&id), cli_brain.join(&id)] {
            let resolved =
                resolve_agy_source(&reference, &roots, AgyResolveOptions::default()).unwrap();
            assert_eq!(resolved.transcript, logs.join(TRANSCRIPT_FULL_FILE_NAME));
            assert_eq!(
                resolved.database,
                Some(gemini.join("antigravity").join("conversations").join(format!("{id}.db")))
            );
        }
        assert!(roots.contains(&cli_brain.join(&id)));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn flag_root_is_searched_for_a_bare_id() {
        let (_temp, gemini) = temp_gemini();
        let extra = gemini.parent().unwrap().join("isolated-root");
        let id = uuid::Uuid::new_v4().to_string();
        let logs = write_conversation(&extra, &id, true, false);
        let without = resolve_agy_source(
            Path::new(&id),
            &roots_under(&gemini, &[]),
            AgyResolveOptions::default(),
        );
        assert!(matches!(without, Err(AgySourceError::NotFound { .. })));
        let with = resolve_agy_source(
            Path::new(&id),
            &roots_under(&gemini, &[extra]),
            AgyResolveOptions::default(),
        )
        .unwrap();
        assert_eq!(with.transcript, logs.join(TRANSCRIPT_FULL_FILE_NAME));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn conversation_without_transcript_names_the_expected_files() {
        let (_temp, gemini) = temp_gemini();
        let root = gemini.join("antigravity-cli");
        let id = uuid::Uuid::new_v4().to_string();
        let logs = write_conversation(&root, &id, false, false);
        // Without a store either: a store-only conversation resolves to its
        // store (`store_only_conversation_resolves_to_its_store`).
        std::fs::remove_file(root.join("conversations").join(format!("{id}.db"))).unwrap();
        let roots = roots_under(&gemini, &[]);
        for reference in [PathBuf::from(&id), root.join("brain").join(&id)] {
            let err =
                resolve_agy_source(&reference, &roots, AgyResolveOptions::default()).unwrap_err();
            let message = err.to_string();
            assert!(
                matches!(err, AgySourceError::NoTranscript { .. }),
                "{message}"
            );
            assert!(
                message.contains(TRANSCRIPT_FULL_FILE_NAME)
                    && message.contains(TRANSCRIPT_FILE_NAME)
                    && message.contains(&logs.display().to_string()),
                "{message}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn path_rule_names_the_conversation_and_never_a_file_stem() {
        let id = "0f3c2a4e-1111-4b22-8c33-444455556666";
        for path in [
            format!("/h/.gemini/antigravity/brain/{id}"),
            format!("/h/.gemini/antigravity/brain/{id}/.system_generated/logs"),
            format!("/h/.gemini/antigravity/brain/{id}/.system_generated/logs/transcript.jsonl"),
            format!("/r/brain/{id}/.system_generated/logs/transcript_full.jsonl"),
            format!("/h/.gemini/antigravity/conversations/{id}.db"),
        ] {
            assert_eq!(
                conversation_id_from_path(Path::new(&path)).as_deref(),
                Some(id),
                "{path}"
            );
        }
        for path in [
            "/tmp/copied/transcript_full.jsonl",
            "/tmp/copied/transcript.jsonl",
            "/tmp/loose.db",
            "/home/brain/x/project/notes.jsonl",
        ] {
            assert_eq!(conversation_id_from_path(Path::new(path)), None, "{path}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn database_of_transcript_finds_the_sibling_store() {
        let (_temp, gemini) = temp_gemini();
        let root = gemini.join("antigravity");
        let id = uuid::Uuid::new_v4().to_string();
        let logs = write_conversation(&root, &id, true, false);
        let db = root.join("conversations").join(format!("{id}.db"));
        assert_eq!(
            database_of_transcript(&logs.join(TRANSCRIPT_FULL_FILE_NAME)),
            Some(db.clone())
        );
        assert_eq!(
            database_of_transcript(&root.join("brain").join(&id)),
            Some(db.clone())
        );
        std::fs::remove_file(&db).unwrap();
        assert_eq!(
            database_of_transcript(&logs.join(TRANSCRIPT_FULL_FILE_NAME)),
            None
        );
    }

    /// The data root of every file of a conversation, by layout alone.
    #[test]
    #[serial_test::parallel(env)]
    fn data_root_of_conversation_path_reads_the_layout() {
        let root = Path::new("/g/antigravity-cli");
        let id = "0b0e2f8e-6666-4666-8666-000000000001";
        let logs = logs_dir_of_brain_dir(&root.join("brain").join(id));
        for path in [
            root.join("brain").join(id),
            logs.clone(),
            logs.join(TRANSCRIPT_FULL_FILE_NAME),
            root.join("conversations").join(format!("{id}.db")),
            root.join("conversations").join(format!("{id}.pb")),
        ] {
            assert_eq!(
                data_root_of_conversation_path(&path).as_deref(),
                Some(root),
                "{}",
                path.display()
            );
        }
        for path in [
            root.join(format!("{id}.db")),
            root.join("conversation_summaries.db"),
            root.join("history.jsonl"),
        ] {
            assert_eq!(
                data_root_of_conversation_path(&path),
                None,
                "{}",
                path.display()
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn plain_directory_is_not_a_reference() {
        let (_temp, gemini) = temp_gemini();
        let err = resolve_agy_source(
            &gemini,
            &roots_under(&gemini, &[]),
            AgyResolveOptions::default(),
        )
        .unwrap_err();
        assert!(matches!(err, AgySourceError::NotAReference(_)), "{err}");
        assert!(!looks_like_agy_reference(&gemini));
        assert!(looks_like_agy_reference(Path::new(
            &uuid::Uuid::new_v4().to_string()
        )));
        assert!(!looks_like_agy_reference(Path::new("not-a-uuid")));
    }

    /// M5/M4: a conversation with no transcript resolves to its trajectory
    /// store, from every reference form, the `.db` before the `.pb`.
    #[test]
    #[serial_test::parallel(env)]
    fn store_only_conversation_resolves_to_its_store() {
        let (_temp, gemini) = temp_gemini();
        let roots = roots_under(&gemini, &[]);
        let cli = gemini.join("antigravity-cli");
        let id = uuid::Uuid::new_v4().to_string();
        let db = cli.join("conversations").join(format!("{id}.db"));
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        std::fs::write(&db, b"").unwrap();
        for reference in [PathBuf::from(&id), db.clone()] {
            let resolved =
                resolve_agy_source(&reference, &roots, AgyResolveOptions { require_full: true })
                    .unwrap_or_else(|err| panic!("{}: {err}", reference.display()));
            assert_eq!(resolved.transcript, db);
            assert_eq!(resolved.database.as_deref(), Some(db.as_path()));
            assert_eq!(resolved.conversation_id.as_deref(), Some(id.as_str()));
            assert!(!resolved.is_lossy());
        }

        let ide = gemini.join("antigravity-ide");
        let pb_id = uuid::Uuid::new_v4().to_string();
        let pb = ide.join("conversations").join(format!("{pb_id}.pb"));
        std::fs::create_dir_all(pb.parent().unwrap()).unwrap();
        std::fs::write(&pb, b"sealed").unwrap();
        // The demo-mode backup's copy is shadowed by the live root's.
        let backup_pb = gemini
            .join(BACKUP_DATA_ROOT_NAME)
            .join("conversations")
            .join(format!("{pb_id}.pb"));
        std::fs::create_dir_all(backup_pb.parent().unwrap()).unwrap();
        std::fs::write(&backup_pb, b"sealed").unwrap();
        let resolved =
            resolve_agy_source(Path::new(&pb_id), &roots, AgyResolveOptions::default()).unwrap();
        assert_eq!(resolved.transcript, pb);
        assert_eq!(resolved.database, None);
        let named = resolve_agy_source(&backup_pb, &roots, AgyResolveOptions::default()).unwrap();
        assert_eq!(
            named.transcript, backup_pb,
            "a named store is read as named"
        );
        std::fs::create_dir_all(ide.join("brain")).unwrap();
        assert!(looks_like_agy_reference(&pb));
        assert!(is_conversation_store_path(&pb) && is_conversation_store_path(&db));
        assert_eq!(
            conversation_id_from_path(&pb).as_deref(),
            Some(pb_id.as_str())
        );
    }

    /// A store that holds a trajectory: one synthetic step, enough for the
    /// size test of [`AgyStoreKind::may_hold_steps`].
    fn write_store_with_steps(root: &Path, id: &str) -> PathBuf {
        use crate::agy_session::trajectory::fixture::{
            FixtureStep, source, status, step_type, write_database,
        };
        let db = root.join("conversations").join(format!("{id}.db"));
        if db.exists() {
            std::fs::remove_file(&db).unwrap();
        }
        write_database(
            &db,
            id,
            &[FixtureStep {
                step_type: step_type::USER_INPUT,
                status: status::DONE,
                source: source::USER_EXPLICIT,
                created_at: 1_700_000_000,
                user_query: Some("synthetic prompt".to_string()),
                ..FixtureStep::default()
            }],
        );
        db
    }

    /// FSA2m residual (failed before the fix: every form resolved to the
    /// lossy `transcript.jsonl`, and `--require-full` refused it): a
    /// conversation with only the lossy transcript and a store that holds
    /// its steps resolves to the store from every reference form, not lossy,
    /// with the brain directory and database kept. `transcript_full.jsonl`
    /// still comes first, and a store too short to hold a trajectory never
    /// shadows the transcript.
    #[test]
    #[serial_test::parallel(env)]
    fn a_store_outranks_the_lossy_transcript_but_not_the_full_one() {
        let (_temp, gemini) = temp_gemini();
        let root = gemini.join("antigravity");
        let id = uuid::Uuid::new_v4().to_string();
        let logs = write_conversation(&root, &id, false, true);
        let db = write_store_with_steps(&root, &id);
        let brain = root.join("brain").join(&id);
        let roots = roots_under(&gemini, &[]);
        let references = [
            PathBuf::from(&id),
            db.clone(),
            brain.clone(),
            logs.clone(),
            logs.join(TRANSCRIPT_FILE_NAME),
        ];
        for options in [
            AgyResolveOptions::default(),
            AgyResolveOptions { require_full: true },
        ] {
            for reference in &references {
                let resolved = resolve_agy_source(reference, &roots, options)
                    .unwrap_or_else(|err| panic!("{}: {err}", reference.display()));
                assert_eq!(resolved.transcript, db, "{}", reference.display());
                assert!(!resolved.is_lossy(), "{}", reference.display());
                assert_eq!(resolved.conversation_id.as_deref(), Some(id.as_str()));
                assert_eq!(resolved.brain_dir.as_deref(), Some(brain.as_path()));
                assert_eq!(resolved.database.as_deref(), Some(db.as_path()));
            }
        }

        // The complete transcript outranks the store.
        std::fs::write(logs.join(TRANSCRIPT_FULL_FILE_NAME), "{}\n").unwrap();
        for reference in &references {
            let resolved =
                resolve_agy_source(reference, &roots, AgyResolveOptions::default()).unwrap();
            assert_eq!(
                resolved.transcript,
                logs.join(TRANSCRIPT_FULL_FILE_NAME),
                "{}",
                reference.display()
            );
        }

        // A store file too short to hold a trajectory does not shadow the
        // lossy transcript.
        std::fs::remove_file(logs.join(TRANSCRIPT_FULL_FILE_NAME)).unwrap();
        std::fs::write(&db, b"").unwrap();
        let resolved =
            resolve_agy_source(Path::new(&id), &roots, AgyResolveOptions::default()).unwrap();
        assert_eq!(resolved.transcript, logs.join(TRANSCRIPT_FILE_NAME));
        assert!(resolved.is_lossy());
    }

    /// The same rule across roots (failed before the fix: the lossy
    /// transcript was read): a store in one root outranks the lossy
    /// transcript of another, from a bare ID, the transcript's path and the
    /// store's path alike, as directory discovery keeps it.
    #[test]
    #[serial_test::parallel(env)]
    fn a_store_in_another_root_outranks_a_lossy_transcript() {
        let (_temp, gemini) = temp_gemini();
        let id = uuid::Uuid::new_v4().to_string();
        let cli = gemini.join("antigravity-cli");
        let logs = write_conversation(&cli, &id, false, true);
        std::fs::remove_file(cli.join("conversations").join(format!("{id}.db"))).unwrap();
        let db = write_store_with_steps(&gemini.join("antigravity"), &id);
        let roots = roots_under(&gemini, &[]);
        for reference in [
            PathBuf::from(&id),
            logs.join(TRANSCRIPT_FILE_NAME),
            db.clone(),
        ] {
            let resolved = resolve_agy_source(&reference, &roots, AgyResolveOptions::default())
                .unwrap_or_else(|err| panic!("{}: {err}", reference.display()));
            assert_eq!(resolved.transcript, db, "{}", reference.display());
            assert!(!resolved.is_lossy(), "{}", reference.display());
        }
    }

    /// A transcript is preferred to a store, and the backup root's
    /// transcript to nothing only: a live root's copy shadows it.
    #[test]
    #[serial_test::parallel(env)]
    fn backup_root_is_searched_last_and_shadowed() {
        let (_temp, gemini) = temp_gemini();
        let roots = roots_under(&gemini, &[]);
        let id = uuid::Uuid::new_v4().to_string();
        let backup = write_conversation(&gemini.join(BACKUP_DATA_ROOT_NAME), &id, true, false);
        let only_backup =
            resolve_agy_source(Path::new(&id), &roots, AgyResolveOptions::default()).unwrap();
        assert_eq!(
            only_backup.transcript,
            backup.join(TRANSCRIPT_FULL_FILE_NAME)
        );
        let live = write_conversation(&gemini.join("antigravity"), &id, true, false);
        let both = resolve_agy_source(Path::new(&id), &roots, AgyResolveOptions::default())
            .expect("the backup's copy is no ambiguity");
        assert_eq!(both.transcript, live.join(TRANSCRIPT_FULL_FILE_NAME));
        let store = gemini.join("antigravity").join("conversations").join(format!("{id}.db"));
        let found = conversation_source_of_store(&store).expect("the store's transcript");
        assert_eq!(found.transcript, live.join(TRANSCRIPT_FULL_FILE_NAME));
    }

    /// FSA2m residual (failed before the fix: only the store's own root was
    /// searched, and a store whose transcript sits in another root was read
    /// unfilled): the transcript that fills a store is the best-ranked
    /// ([`AgyCopyRank`]) copy in any AntiGravity root beside the store's,
    /// the complete transcript before the lossy one and a live root before
    /// the demo-mode backup; a root outside AntiGravity's names searches
    /// only itself.
    #[test]
    #[serial_test::parallel(env)]
    fn the_transcript_beside_a_store_is_found_in_every_root() {
        let (_temp, gemini) = temp_gemini();
        let id = uuid::Uuid::new_v4().to_string();
        let ide = gemini.join("antigravity-ide");
        let store = write_store_with_steps(&ide, &id);
        assert_eq!(transcript_beside_store(&store), None);

        let backup = write_conversation(&gemini.join(BACKUP_DATA_ROOT_NAME), &id, false, true);
        assert_eq!(
            transcript_beside_store(&store),
            Some(canonical_or_self(&backup.join(TRANSCRIPT_FILE_NAME)))
        );
        let cli = write_conversation(&gemini.join("antigravity-cli"), &id, false, true);
        assert_eq!(
            transcript_beside_store(&store),
            Some(canonical_or_self(&cli.join(TRANSCRIPT_FILE_NAME))),
            "a live root's copy shadows the backup's"
        );
        let full = write_conversation(&gemini.join("antigravity"), &id, true, false);
        assert_eq!(
            transcript_beside_store(&store),
            Some(canonical_or_self(&full.join(TRANSCRIPT_FULL_FILE_NAME))),
            "the complete transcript comes first"
        );

        let elsewhere = gemini.join("custom-root");
        let other_store = write_store_with_steps(&elsewhere, &id);
        assert_eq!(transcript_beside_store(&other_store), None);
    }
}
