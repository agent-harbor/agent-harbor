// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitHub Copilot Chat's sessions in VS Code, read as session records.
//!
//! VS Code persists every chat session of its chat view (the Copilot Chat
//! extension is its default agent) as one file per session in the window's
//! storage ([`paths`]): a flat `ISerializableChatData` document (`<id>.json`,
//! before VS Code 1.109) or an append log of mutations to one (`<id>.jsonl`,
//! [`mutation_log`]). Either is turned into the same document and rendered
//! as records ([`render`]), which the one Copilot Chat parser
//! ([`crate::session_watchers::CopilotChatSessionWatcher`]) converts; `ah
//! session-file audit` scans the same rendering to account for every
//! record. `docs/research/VSCode-Copilot-Chat-Session-Format.md` documents
//! the format.
//!
//! This is not the Copilot CLI (`copilot`, [`crate::session_watchers::CopilotSessionWatcher`]),
//! whose sessions are `~/.copilot/session-state/<id>/events.jsonl` event
//! logs of another schema.
//!
//! The files are only read, whole, and never written.

pub mod fixture;
pub mod mutation_log;
pub mod paths;
pub mod render;

use std::path::{Path, PathBuf};

use crate::session_watchers::store_value_bounds::MAX_RECORD_VALUE_BYTES;
use crate::session_watchers::{JsonlFramingLimits, check_parse_cost, read_bounded_blocking};
use serde_json::Value;

pub use paths::{CopilotChatFormat, CopilotChatSourceKind, CopilotChatStore};
pub use render::CopilotChatRecord;

/// Why a session file could not be read.
#[derive(Debug, thiserror::Error)]
pub enum CopilotChatError {
    #[error("cannot read Copilot Chat session {}: {source}", .path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("Copilot Chat session {} is not a JSON document: {source}", .path.display())]
    Json {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error("cannot replay Copilot Chat session log {}: {source}", .path.display())]
    Log {
        path: PathBuf,
        source: mutation_log::ReplayError,
    },
    #[error(
        "Copilot Chat session {} is not a chat session document (no `requests` array)",
        .0.display()
    )]
    NotASession(PathBuf),
}

impl CopilotChatError {
    /// A short class for reports, without the path.
    pub fn class(&self) -> &'static str {
        match self {
            Self::Io { .. } => "io",
            Self::Json { .. } => "not-json",
            Self::Log { source, .. } => match source {
                mutation_log::ReplayError::Empty => "empty-log",
                mutation_log::ReplayError::NoInitialEntry => "log-without-initial-state",
            },
            Self::NotASession(_) => "not-a-session",
        }
    }
}

/// A session file read whole.
#[derive(Debug, Clone, Default)]
pub struct CopilotChatRead {
    /// Every record, in conversation order (the session record first).
    pub records: Vec<CopilotChatRecord>,
    /// The number of requests (turns) the session holds.
    pub request_count: usize,
    /// Log lines that did not apply (a `.jsonl` cut short); zero for a
    /// flat file.
    pub rejected_log_entries: u64,
}

/// The session document of the file at `path`: the flat document, or the
/// state its log leaves.
///
/// # Errors
///
/// [`CopilotChatError`] when the file cannot be read or is no session.
pub fn read_document(path: &Path) -> Result<(Value, u64), CopilotChatError> {
    let log = CopilotChatSourceKind::of_path(path)
        .map(|kind| kind.format == CopilotChatFormat::Log)
        .unwrap_or_else(|| path.extension().is_some_and(|extension| extension == "jsonl"));
    // A flat document is one record; a log is read as a session watcher
    // reads a session, its lines bounded as [`mutation_log::replay`] says.
    // Either is opened without following a symlink or blocking on a FIFO,
    // and a longer one is not read (SEC-681).
    let limits = JsonlFramingLimits::SESSION_WATCHERS;
    let limit = if log {
        limits.max_session_read_bytes
    } else {
        MAX_RECORD_VALUE_BYTES
    };
    let io_error = |source| CopilotChatError::Io {
        path: path.to_path_buf(),
        source,
    };
    let bytes = read_bounded_blocking(path, limit).map_err(io_error)?.ok_or_else(|| {
        io_error(std::io::Error::new(
            std::io::ErrorKind::FileTooLarge,
            format!("longer than the {limit} bytes a Copilot Chat session may be"),
        ))
    })?;
    let (document, rejected) = if log {
        let replayed = mutation_log::replay(&bytes).map_err(|source| CopilotChatError::Log {
            path: path.to_path_buf(),
            source,
        })?;
        (replayed.state, replayed.rejected)
    } else {
        check_parse_cost(&bytes, &limits).map_err(|costly| {
            io_error(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                costly.to_string(),
            ))
        })?;
        let document = serde_json::from_slice(&bytes).map_err(|source| CopilotChatError::Json {
            path: path.to_path_buf(),
            source,
        })?;
        (document, 0)
    };
    if !document.get("requests").is_some_and(Value::is_array) {
        return Err(CopilotChatError::NotASession(path.to_path_buf()));
    }
    Ok((document, rejected))
}

/// Read the session file at `path` and render it ([`render::render`]).
///
/// # Errors
///
/// [`CopilotChatError`] when the file cannot be read or is no session.
pub fn read_session(path: &Path) -> Result<CopilotChatRead, CopilotChatError> {
    let (document, rejected_log_entries) = read_document(path)?;
    let context = render::RenderContext {
        kind: CopilotChatSourceKind::of_path(path),
        workspace: paths::workspace_folder(path),
        path_session_id: path.file_stem().and_then(|stem| stem.to_str()).map(str::to_string),
    };
    let request_count = document.get("requests").and_then(Value::as_array).map_or(0, Vec::len);
    let mut records = render::render(&document, &context);
    if rejected_log_entries > 0 {
        // What those lines held is lost (VS Code itself refuses such a
        // log): a record says so, which converts to `Unknown` with no
        // reason, so that the audit counts it as unknown, not as nothing.
        records.push(render::rejected_log_entries_record(rejected_log_entries));
    }
    Ok(CopilotChatRead {
        records,
        request_count,
        rejected_log_entries,
    })
}
