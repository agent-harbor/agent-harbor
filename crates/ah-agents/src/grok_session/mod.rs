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
//! - Agent spec: `specs/Public/3rd-Party-Agents/Grok-Build.md`
//! - Research doc: `specs/Research/Grok-Session-File-Format.md`

mod session_writer;

pub use session_writer::{
    GrokChatEntry, GrokContentBlock, GrokReasoningSummary, GrokSessionWriter, GrokToolCall,
    validate_grok_session_structure,
};
