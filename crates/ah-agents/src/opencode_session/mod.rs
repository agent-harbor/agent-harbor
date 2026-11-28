// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenCode session file format support.
//!
//! This module provides:
//! - [`OpenCodeSessionWriter`] for synthesizing a resumable OpenCode
//!   `opencode.db` SQLite database from an observed event timeline.
//!
//! # OpenCode Session Format
//!
//! Every in-window OpenCode release (1.14.x .. 1.17.x) persists sessions into a
//! single SQLite database at:
//! ```text
//! $XDG_DATA_HOME/opencode/opencode.db   (default, every platform: ~/.local/share/opencode/opencode.db)
//! ```
//!
//! `ah_core::agent_paths` resolves the directory; on Windows a store may also
//! sit at `%LOCALAPPDATA%\opencode`, where `XDG_DATA_HOME=%LOCALAPPDATA%` puts it.
//!
//! Sessions live across three tables — `session`, `message`, and `part` — where
//! each `message`/`part` row keeps its identifiers in columns and its payload in
//! a JSON `data` column. The older pre-1.2 multi-file JSON layout
//! (`storage/{session,message,part}/*.json`) is migrated into `opencode.db` on
//! first launch and is not produced by any in-window release, so the writer
//! targets only the SQLite format. See [`session_writer`] for the exact `data`
//! JSON shapes and the version-exact schema-template strategy.
//!
//! The [`OpenCodeSession`] / [`OpenCodeMessage`] / [`OpenCodeToolCall`] /
//! [`OpenCodeFunction`] / [`OpenCodeMetadata`] types describe the legacy
//! pre-1.1.x single-JSON layout and are retained for the read watcher's
//! backwards-compatibility fixtures; the SQLite writer does not use them.
//!
//! # Example
//!
//! ```rust,ignore
//! use ah_agents::opencode_session::OpenCodeSessionWriter;
//! use ah_core::{AgentSessionWriter, ObservedEventTimeline, SessionMetadata, AgentType};
//! use std::path::PathBuf;
//!
//! let writer = OpenCodeSessionWriter::new();
//! let metadata = SessionMetadata::new("ses_123".to_string(), PathBuf::from("/workspace"));
//! let timeline = ObservedEventTimeline::new(AgentType::OpenCode, metadata.clone());
//!
//! let content = writer.generate_session_file(&timeline, timeline.len(), &metadata)?;
//! println!("Generated {} bytes of opencode.db", content.len());
//! ```
//!
//! # References
//!
//! - OpenCode project: https://github.com/sst/opencode

pub mod identifier;
pub(crate) mod schema_template;
mod session_writer;

pub use schema_template::{SCHEMA_TEMPLATE_TIMEOUT, schema_template_from_binary};

pub use session_writer::{
    OpenCodeFunction, OpenCodeMessage, OpenCodeMetadata, OpenCodeSession, OpenCodeSessionWriter,
    OpenCodeToolCall, map_tool_name_to_opencode,
};
