// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Gemini CLI session file format support.
//!
//! This module provides [`GeminiSessionWriter`], which synthesizes a resumable
//! Gemini CLI auto-session (`ConversationRecord`) JSONL file from an observed
//! event timeline so a real gemini binary can RESUME from it.
//!
//! # On-disk format (empirically confirmed, Gemini CLI 0.43.0 / 0.47.0 / 0.50.0)
//!
//! Gemini CLI persists a full, resumable conversation record as JSONL at:
//! ```text
//! ~/.gemini/tmp/<projId>/chats/session-<ts>-<id>.jsonl
//! ```
//!
//! STEP-0 empirical finding (corrects the stale "checkpoint-only" hypothesis):
//! the auto-session `session-*.jsonl` is a fully resumable native session that
//! carries tool calls. Modern Gemini CLI reconstructs history from it via
//! `convertSessionToClientHistory`, which — for a `gemini` message that carries
//! `toolCalls[]` — rebuilds the `functionCall` model parts AND the matching
//! `functionResponse` user parts (verified in the `third-party/gemini-cli`
//! source at v0.43.0 and v0.50.0, and by launching real Gemini releases and
//! capturing the outgoing resumed LLM request, which contained the full
//! `functionCall`/`functionResponse` history). Current Gemini discovers this
//! record through its per-project registry and loads it with
//! `gemini --resume <session-id>`, so the writer targets the auto-session — the
//! same format the read watcher
//! ([`crate::session_watchers::GeminiSessionWatcher`]) parses (a clean write→read
//! round-trip) — rather than the interactive-only named checkpoint
//! (`checkpoint-<tag>.json`), which cannot be loaded non-interactively.
//!
//! # File shape
//!
//! Line 1 is a partial `ConversationRecord` metadata object; every subsequent
//! line is a `MessageRecord`:
//!
//! ```json
//! {"sessionId":"…","projectHash":"…","startTime":"…","lastUpdated":"…","kind":"main"}
//! {"id":"…","type":"user","content":"List files","timestamp":"…"}
//! {"id":"…","type":"gemini","content":"On it.","toolCalls":[{"id":"call_1","name":"run_shell_command","args":{"command":"ls"},"result":"file1.txt","status":"success","timestamp":"…"}],"timestamp":"…"}
//! ```
//!
//! # References
//!
//! - Gemini CLI: https://github.com/google-gemini/gemini-cli
//!   (`packages/core/src/services/chatRecordingService.ts`,
//!   `packages/core/src/utils/sessionUtils.ts`,
//!   `packages/cli/src/gemini.tsx`)

mod session_writer;

pub use session_writer::{GeminiSessionWriter, map_tool_name_to_gemini};
