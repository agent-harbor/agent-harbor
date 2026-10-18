// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Claude Code session file format and hook support.
//!
//! This module provides:
//! - [`ClaudeCodeSessionWriter`] for generating, trimming, and modifying session files
//! - [`ClaudeCodeHookHandler`] for processing Claude Code hooks and building event timelines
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
//! # Claude Code Hooks
//!
//! Claude Code provides hooks (PreToolUse, PostToolUse, SessionStart, SessionEnd) that
//! execute external commands at key moments. The [`hooks`] module provides handlers for
//! these hooks to:
//! - Capture tool execution events via PostToolUse
//! - Build an [`ObservedEventTimeline`](ah_core::observed_events::ObservedEventTimeline) from hook events
//! - Capture the transcript_path for session comparison
//!
//! # Example: Session Writer
//!
//! ```rust,ignore
//! use ah_agents::claude_code::ClaudeCodeSessionWriter;
//! use ah_core::{AgentSessionWriter, ObservedEventTimeline, SessionMetadata, AgentType};
//! use std::path::PathBuf;
//!
//! // Stamp the version of the `claude` that will resume the session
//! // (`installed_version::installed_claude_version`), never a placeholder.
//! let writer = ClaudeCodeSessionWriter::new("2.1.5".to_string());
//! let metadata = SessionMetadata::new("session-123".to_string(), PathBuf::from("/workspace"));
//! let timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata.clone());
//!
//! let content = writer.generate_session_file(&timeline, timeline.len(), &metadata)?;
//! println!("Generated {} bytes of JSONL", content.len());
//! ```
//!
//! # Example: Hook Handler
//!
//! ```rust,ignore
//! use ah_agents::claude_code::hooks::{ClaudeCodeHookHandler, PostToolUseInput};
//!
//! // Create handler for processing hooks
//! let mut handler = ClaudeCodeHookHandler::new();
//!
//! // Parse hook input from stdin
//! let input: PostToolUseInput = serde_json::from_reader(std::io::stdin())?;
//!
//! // Process the hook event
//! let response = handler.handle_post_tool_use(input)?;
//!
//! // Output response to stdout
//! serde_json::to_writer(std::io::stdout(), &response)?;
//!
//! // Access the observed timeline
//! let timeline = handler.get_observed_timeline();
//! ```

pub mod hooks;
pub mod installed_version;
pub mod session_store;
pub mod session_verify;
mod session_writer;

pub use session_writer::{
    ClaudeCodeSessionWriter, ClaudeContent, ClaudeContentBlock, ClaudeMessage, ClaudeSessionEntry,
    SYNTHETIC_MODEL,
};

// Re-export commonly used hook types at the module level for convenience
pub use hooks::{
    ClaudeCodeHookHandler, ClaudeHookInput, HookError, HookInputKind, HookResponse, HookResult,
    PostToolUseInput, SessionEndInput,
};
