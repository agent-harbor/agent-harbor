// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Qwen Code session file format support.
//!
//! This module provides [`QwenSessionWriter`], which synthesizes a resumable
//! Qwen Code native session (a parentUuid-chained JSONL record log) from an
//! observed event timeline so a real qwen binary can RESUME from it.
//!
//! # STEP-0 empirical finding (SW4): qwen DIVERGED from gemini
//!
//! Qwen Code was originally a Gemini CLI fork, and the SW4 plan assumed it still
//! shares gemini's auto-session (`~/.gemini/tmp/<projId>/chats/session-*.jsonl`,
//! a flat `ConversationRecord` JSONL with `content` + `toolCalls[]`, resumed via
//! `--session-file`). Building and running the in-window qwen releases (0.16.0
//! oldest and 0.19.9 newest) shows this is **no longer true**: qwen has replaced
//! its session subsystem entirely. Both ends of the window now:
//!
//! - store sessions at `~/.qwen/projects/<sanitize(cwd)>/chats/<sessionId>.jsonl`
//!   — a **claude-code-style** layout (`sanitize(cwd)` replaces every
//!   non-alphanumeric char with `-`, identical to claude-code's
//!   `encode_project_path`), NOT gemini's `~/.gemini/tmp/<hash>/chats/`;
//! - name the file `<sessionId>.jsonl` (a UUID), matching
//!   `SESSION_FILE_PATTERN = /^[0-9a-fA-F-]{32,36}\.jsonl$/`, NOT
//!   gemini's `session-<ts>-<id>.jsonl`;
//! - use a **parentUuid-chained record log** (each line has `uuid`,
//!   `parentUuid`, `sessionId`, `timestamp`, `type`, `cwd`, `version`,
//!   `message`) — like claude-code — NOT gemini's flat `MessageRecord`;
//! - carry the conversation inside `message.parts[]` in the Google `Content`
//!   shape (`{text}`, `{functionCall:{id,name,args}}`,
//!   `{functionResponse:{id,name,response:{output}}}`);
//! - RESUME BY SESSION ID via `qwen -r <sessionId>` (the file is discovered by
//!   scanning the project chats dir), NOT gemini's `--session-file <path>`;
//! - drive an OpenAI-compatible backend (`--auth-type openai`,
//!   `--openai-base-url`, `OPENAI_API_KEY`), so the resumed history is replayed
//!   as OpenAI `messages[]` (roles user/assistant/tool), NOT gemini
//!   `generateContent`.
//!
//! This was verified empirically: a synthesized `<sessionId>.jsonl` written in
//! the shape below and resumed with `qwen -r <sessionId>` produced a first LLM
//! request carrying the full synthesized history (all history markers, tool
//! call + tool result, user/assistant/tool roles) on BOTH 0.16.0 and 0.19.9.
//!
//! # Record types (`type` field)
//!
//! - `"user"`       — `message:{role:"user",parts:[{text}]}`
//! - `"assistant"`  — `message:{role:"model",parts:[{text}?,{functionCall}...]}`
//! - `"tool_result"`— `message:{role:"user",parts:[{functionResponse}]}`
//! - `"system"`     — `subtype` telemetry / attribution snapshots; skipped.
//!
//! Records are linked into a single linear chain by `parentUuid` (each record's
//! `parentUuid` is the previous record's `uuid`; the first is `null`). qwen
//! reconstructs history along this chain, so a synthesized file only needs the
//! conversational records chained in order — the `system` telemetry records the
//! live agent interleaves are not required for resume.

mod session_writer;

pub use session_writer::QwenSessionWriter;
