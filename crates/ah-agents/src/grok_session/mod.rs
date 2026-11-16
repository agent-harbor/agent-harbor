// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Grok Build CLI session file format support.
//!
//! This module provides [`GrokSessionWriter`] for generating, trimming, and
//! modifying `chat_history.jsonl` session files used by Grok Build CLI.
//!
//! # Grok Session Format
//!
//! Grok stores sessions as JSONL at:
//! ```text
//! ~/.grok/sessions/<url-encoded-cwd>/<session-uuid>/chat_history.jsonl
//! ```
//!
//! Entry types: `system`, `user`, `reasoning`, `assistant`, `tool_result`.
//!
//! [`GrokSessionStore`] installs a written session in that store, with its
//! `summary.json` and its row in the shared search index, so that
//! `grok --resume <id>` resumes it (the `native` AHR import of
//! `specs/Agent-Session-Supervision.md` §7.3).
//!
//! # Example
//!
//! ```rust,ignore
//! use ah_agents::grok_session::GrokSessionWriter;
//! use ah_core::{AgentSessionWriter, ObservedEventTimeline, SessionMetadata, AgentType};
//! use std::path::PathBuf;
//!
//! let writer = GrokSessionWriter::new();
//! let metadata = SessionMetadata::new("session-123".to_string(), PathBuf::from("/workspace"));
//! let timeline = ObservedEventTimeline::new(AgentType::Grok, metadata.clone());
//!
//! let content = writer.generate_session_file(&timeline, timeline.len(), &metadata)?;
//! ```
//!
//! # References
//!
//! - Agent spec: `specs/3rd-Party-Agents/Grok-Build.md`
//! - Research doc: `docs/research/Grok-Session-File-Format.md`

mod session_store;
mod session_writer;

pub use session_store::{
    CHAT_HISTORY_FILE_NAME, GROK_HOME_ENV, GrokIndexSchema, GrokInstall, GrokSessionStore,
    GrokStoreError, INDEX_SCHEMA_TIMEOUT, SEARCH_INDEX_FILE_NAME, SUMMARY_FILE_NAME,
    canonical_working_directory,
};

pub use session_writer::{
    GrokChatEntry, GrokContentBlock, GrokReasoningSummary, GrokSessionWriter, GrokToolCall,
    validate_grok_session_structure,
};
