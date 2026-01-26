// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Goose session file format support.
//!
//! This module provides:
//! - [`GooseSessionWriter`] for generating, trimming, and modifying session files
//!
//! # Goose Session Format
//!
//! Goose stores sessions as JSONL files at:
//! ```text
//! ~/.local/share/goose/sessions/YYYYMMDD_HHMMSS.jsonl
//! ```
//!
//! The first line is a header containing session metadata, followed by message entries.
//!
//! # Line 1 - Header
//!
//! ```json
//! {
//!   "working_dir": "/path/to/project",
//!   "description": "Session started at 2025-06-25",
//!   "message_count": 12,
//!   "total_tokens": 4523,
//!   "model": "claude-3-5-sonnet-20241022",
//!   "provider": "anthropic",
//!   "session_id": "abc123-def456",
//!   "created": 1719324750.123
//! }
//! ```
//!
//! # Message Entries (Lines 2+)
//!
//! Each subsequent line is a message with role, content blocks, and timestamp:
//!
//! ```json
//! {"role": "user", "content": [{"type": "text", "text": "List files"}], "created": 1719324751.0}
//! {"role": "assistant", "content": [{"type": "text", "text": "I'll list the files."}, {"type": "toolRequest", "id": "tc_001", "tool_name": "developer__shell", "arguments": {"command": "ls -la"}}], "created": 1719324752.0}
//! {"role": "assistant", "content": [{"type": "toolResponse", "id": "tc_001", "tool_name": "developer__shell", "content": "total 8\ndrwxr-xr-x ..."}], "created": 1719324753.0}
//! ```
//!
//! # Content Block Types
//!
//! - `text`: Plain text content
//! - `toolRequest`: Tool invocation request with id, tool_name, and arguments
//! - `toolResponse`: Tool execution result with id, tool_name, and content
//!
//! # Tool Name Mapping
//!
//! Agent Harbor tools are mapped to Goose-specific tool names:
//! - Bash -> developer__shell
//! - Read -> developer__text_editor
//! - Write -> developer__text_editor
//! - Edit -> developer__text_editor
//! - Grep -> developer__text_editor
//! - Glob -> developer__text_editor
//!
//! # Example
//!
//! ```rust,ignore
//! use ah_agents::goose::GooseSessionWriter;
//! use ah_core::{AgentSessionWriter, ObservedEventTimeline, SessionMetadata, AgentType};
//! use std::path::PathBuf;
//!
//! let writer = GooseSessionWriter::new();
//! let metadata = SessionMetadata::new("session-123".to_string(), PathBuf::from("/workspace"));
//! let timeline = ObservedEventTimeline::new(AgentType::Goose, metadata.clone());
//!
//! let content = writer.generate_session_file(&timeline, timeline.len(), &metadata)?;
//! println!("Generated {} bytes of JSONL", content.len());
//! ```
//!
//! # References
//!
//! - Goose project: https://github.com/block/goose
//! - Session format based on reverse engineering of Goose session files

mod session_writer;

pub use session_writer::{GooseContentBlock, GooseHeader, GooseMessage, GooseSessionWriter};
