// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenCode session file format support.
//!
//! This module provides:
//! - [`OpenCodeSessionWriter`] for generating, trimming, and modifying session files
//!
//! # OpenCode Session Format
//!
//! OpenCode stores sessions as JSON files at:
//! ```text
//! ~/.local/share/opencode/sessions/<session-id>.json
//! ```
//!
//! Unlike Goose and Claude Code which use JSONL, OpenCode uses a single JSON object
//! containing the entire session structure.
//!
//! # Session Structure
//!
//! ```json
//! {
//!   "session_id": "abc123-def456-ghi789",
//!   "created_at": "2025-09-09T23:36:16.000Z",
//!   "updated_at": "2025-09-10T00:15:32.000Z",
//!   "model": "openai/gpt-4",
//!   "messages": [
//!     {"role": "user", "content": "Create a file", "timestamp": "2025-09-09T23:36:20.000Z"},
//!     {"role": "assistant", "content": "I'll create the file.", "timestamp": "2025-09-09T23:36:22.000Z", "tool_calls": [
//!       {"id": "call_abc123", "type": "function", "function": {"name": "write_file", "arguments": "{\"path\":\"test.txt\",\"content\":\"hello\"}"}}
//!     ]},
//!     {"role": "tool", "tool_call_id": "call_abc123", "content": "File created successfully"}
//!   ],
//!   "metadata": {"cwd": "/home/user/projects", "agent": "default", "provider": "openai"}
//! }
//! ```
//!
//! # Message Types
//!
//! - `user`: User messages with content and optional timestamp
//! - `assistant`: Assistant messages with content and optional tool_calls array
//! - `tool`: Tool execution results with tool_call_id and content
//!
//! # Tool Name Mapping
//!
//! Agent Harbor tools are mapped to OpenCode-specific tool names:
//! - Bash -> shell
//! - Read -> read_file
//! - Write -> write_file
//! - Edit -> edit_file
//! - Grep -> search
//! - Glob -> find
//!
//! # Example
//!
//! ```rust,ignore
//! use ah_agents::opencode_session::OpenCodeSessionWriter;
//! use ah_core::{AgentSessionWriter, ObservedEventTimeline, SessionMetadata, AgentType};
//! use std::path::PathBuf;
//!
//! let writer = OpenCodeSessionWriter::new();
//! let metadata = SessionMetadata::new("session-123".to_string(), PathBuf::from("/workspace"));
//! let timeline = ObservedEventTimeline::new(AgentType::OpenCode, metadata.clone());
//!
//! let content = writer.generate_session_file(&timeline, timeline.len(), &metadata)?;
//! println!("Generated {} bytes of JSON", content.len());
//! ```
//!
//! # References
//!
//! - OpenCode project: https://github.com/opencode-ai/opencode
//! - Session format based on reverse engineering of OpenCode session files

mod session_writer;

pub use session_writer::{
    OpenCodeFunction, OpenCodeMessage, OpenCodeMetadata, OpenCodeSession, OpenCodeSessionWriter,
    OpenCodeToolCall,
};
