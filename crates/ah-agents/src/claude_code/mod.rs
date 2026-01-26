// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Claude Code session file format support.
//!
//! This module provides the [`ClaudeCodeSessionWriter`] implementation for generating,
//! trimming, and modifying Claude Code session files from observed event timelines.
//!
//! # Claude Code Session Format
//!
//! Claude Code stores sessions in JSONL format at:
//! ```text
//! ~/.claude/projects/<base64url-encoded-path>/<session-id>.jsonl
//! ```
//!
//! The path encoding replaces `/` with `-`, so `/home/user/project` becomes
//! `-home-user-project`.
//!
//! Each line in the session file is a JSON object with the following common fields:
//! - `parentUuid`: UUID of the parent entry (null for the first entry)
//! - `isSidechain`: Whether this is part of a side conversation
//! - `userType`: Type of user ("external")
//! - `cwd`: Current working directory
//! - `sessionId`: Unique session identifier
//! - `version`: Claude Code version string
//! - `gitBranch`: Active git branch (optional)
//! - `type`: Entry type ("user" or "assistant")
//! - `uuid`: Unique identifier for this entry
//! - `timestamp`: ISO 8601 timestamp
//! - `message`: The message content
//!
//! # UUID Threading
//!
//! Entries form a linked list via UUID threading:
//! - First entry has `parentUuid: null`
//! - Each subsequent entry's `parentUuid` points to the previous entry's `uuid`
//! - Tool result entries' `parentUuid` points to the corresponding tool_use entry
//!
//! # Example
//!
//! ```rust,ignore
//! use ah_agents::claude_code::ClaudeCodeSessionWriter;
//! use ah_core::{AgentSessionWriter, ObservedEventTimeline, SessionMetadata, AgentType};
//! use std::path::PathBuf;
//!
//! let writer = ClaudeCodeSessionWriter::new("1.0.0".to_string());
//! let metadata = SessionMetadata::new("session-123".to_string(), PathBuf::from("/workspace"));
//! let timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata.clone());
//!
//! let content = writer.generate_session_file(&timeline, timeline.len(), &metadata)?;
//! println!("Generated {} bytes of JSONL", content.len());
//! ```

mod session_writer;

pub use session_writer::{
    ClaudeCodeSessionWriter, ClaudeContent, ClaudeContentBlock, ClaudeMessage, ClaudeSessionEntry,
};
