// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Codex session file format and rollout support.
//!
//! This module provides:
//! - [`CodexSessionWriter`] for generating, trimming, and modifying session files
//! - [`hooks::CodexRolloutHookHandler`] for processing `--rollout-hook` events
//!
//! # Codex Session Format
//!
//! Codex stores sessions as "rollout" JSONL files at:
//! ```text
//! ~/.codex/sessions/YYYY/MM/DD/<session-id>.rollout.jsonl
//! ```
//!
//! Each line in the rollout file is a [`CodexRolloutLine`] JSON object with:
//! - `timestamp`: ISO 8601 timestamp with milliseconds
//! - `type`: Item type discriminator (session_meta, message, local_shell_call, function_call, event_msg)
//! - `payload`: Type-specific payload data
//!
//! # Line 1 - Session Meta Header
//!
//! The first line contains session metadata:
//! ```json
//! {
//!   "timestamp": "2025-08-10T03:12:26.519Z",
//!   "type": "session_meta",
//!   "payload": {
//!     "meta": {
//!       "id": "8f7c4ac2-6141-42da-b4d5-7032a8e8df3b",
//!       "timestamp": "2025-08-10T03:12:26.519Z",
//!       "cwd": "/Users/user/projects/my-app",
//!       "originator": "codex-cli",
//!       "cli_version": "0.130.0",
//!       "instructions": null
//!     },
//!     "git": {
//!       "commit_hash": "abc123...",
//!       "branch": "main",
//!       "repository_url": "https://github.com/user/repo.git"
//!     }
//!   }
//! }
//! ```
//!
//! # Rollout Item Types
//!
//! - `message`: User or assistant messages with content blocks
//! - `local_shell_call`: Shell command executions (mapped from Bash tool)
//! - `function_call`: Generic function/tool calls
//! - `event_msg`: Informational events
//!
//! # Example
//!
//! ```rust,ignore
//! use ah_agents::codex_session::CodexSessionWriter;
//! use ah_core::{AgentSessionWriter, ObservedEventTimeline, SessionMetadata, AgentType};
//! use std::path::PathBuf;
//!
//! let writer = CodexSessionWriter::new("0.130.0".to_string());
//! let metadata = SessionMetadata::new("session-123".to_string(), PathBuf::from("/workspace"));
//! let timeline = ObservedEventTimeline::new(AgentType::Codex, metadata.clone());
//!
//! let content = writer.generate_session_file(&timeline, timeline.len(), &metadata)?;
//! println!("Generated {} bytes of JSONL", content.len());
//! ```
//!
//! # References
//!
//! - Codex CLI source: https://github.com/openai/codex
//! - Rollout format based on reverse engineering of Codex CLI session files

pub mod hooks;
pub mod installed_version;
mod session_writer;

pub use session_writer::{
    CodexContentBlock, CodexEventMsgPayload, CodexFunctionCallPayload, CodexGitState,
    CodexLocalShellCallPayload, CodexMessagePayload, CodexMeta, CodexRolloutItem, CodexRolloutLine,
    CodexSessionMetaPayload, CodexSessionWriter, CodexShellAction,
};
