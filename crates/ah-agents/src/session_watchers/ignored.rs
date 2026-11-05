// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Why a reader deliberately does not convert a native record.
//!
//! Every native record either converts to conversation events, or is one the
//! reader knows and deliberately does not convert, or is of a type the
//! reader does not know. [`IgnoredRecordReason`] names the second case for
//! the readers that share it (Claude Code, Qwen Code, Grok, Copilot, Cursor, VS Code Copilot Chat, and the
//! Codex records handed on as `Unknown`), so that the import audit
//! (`ah session-file audit`, `specs/Fleet-Session-Archive.md` §6) can count
//! them as `ignored` under a fixed reason instead of `unknown`, and
//! `unknown` keeps meaning "not recognised". Codex and AntiGravity records
//! that project to no event carry their own reasons
//! ([`super::CodexNoEventReason`], [`super::AntiGravityNoEventReason`]).
//!
//! Ignoring a record is a conversion decision, not a loss: the record keeps
//! its raw line, and the import carries every record as it is
//! (Fleet-Session-Archive FSA3). Each decision is documented, with its
//! reason, in the format's research document and in
//! `specs/Native-Session-Migration.md`, R2 ("Records not converted by
//! design").

/// Why a reader does not convert a record it knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IgnoredRecordReason {
    /// Session-level state the agent writes beside the conversation and that
    /// is not part of it: titles, modes, cost, the session's linked pull
    /// request, the last prompt's copy, fork references, and the artifact
    /// panel's bookkeeping (Claude Code's `frame-link`,
    /// `artifact-autoreact-ledger`, `artifact-comment-monitor`). Claude Code
    /// keeps these records outside the `parentUuid` thread it replays on
    /// resume.
    SessionMetadata,
    /// The harness's checkpoints of the files the session edited, for undo
    /// (Claude Code's `file-history-*`) or for attributing the edits to the
    /// agent in a commit (Qwen Code's `system/attribution_snapshot`), not a
    /// conversation turn.
    FileHistory,
    /// Copies or digests of the requests sent to the model API, whose
    /// messages are the transcript's own records.
    ApiRequestLog,
    /// The log of the agent's input queue: when a prompt or notification
    /// was queued and when it left the queue. What was delivered is a record
    /// of the conversation of its own.
    QueueLog,
    /// Status lines the agent shows in its own UI (turn timing, hook
    /// summaries, API retries, the compaction boundary); the model does not
    /// see them.
    UiNotice,
    /// Turn bookkeeping: a turn started or ended.
    UiEvent,
    /// The model's instructions: system prompts, memory and instruction
    /// files, tool, skill and agent listings.
    Instructions,
    /// Context the harness injects for the model next to a turn: hook
    /// output, a file's content, an edited file's snippet, task and goal
    /// status.
    InjectedContext,
    /// Model and runtime state: the date, the environment, the model,
    /// permission and token reminders, prompt-cache snapshots.
    RuntimeState,
    /// A message with no text to convert (an image-only prompt, say).
    EmptyContent,
    /// Reasoning without readable text (only an encrypted body).
    UnreadableReasoning,
    /// An error the agent reported in its UI. No AHR conversation event
    /// represents it; it is neither the user's nor the model's message.
    ErrorNotice,
    /// The end of a turn, or an interrupted turn: a boundary, not content.
    TurnBoundary,
    /// The user rolled the last turns back. No AHR event represents a
    /// rollback.
    Rollback,
    /// A compaction summary the agent wrote in place of earlier messages
    /// that the reader converts from their archived copies (Cursor's
    /// `providerOptions.cursor.isSummary` message).
    CompactionSummary,
    /// A copy the agent superseded: a message no checkpoint of the
    /// conversation reaches any more (a retried or reverted turn of a
    /// Cursor store), kept apart from the conversation.
    Superseded,
    /// An edit the agent applied to a workspace file, recorded as the edit
    /// itself (VS Code Copilot Chat's `textEditGroup` and `codeblockUri`
    /// response parts). The tool call that made it, or the response's code
    /// block, is the conversation; the editor's editing session keeps the
    /// edits.
    AppliedEdit,
    /// Telemetry the agent logs about its own work: an API response's token
    /// counts and latency, a tool call's status and duration (Qwen Code's
    /// `system/ui_telemetry`). The response, the call and its result it
    /// describes are records of the transcript of their own.
    Telemetry,
    /// A record the agent wrote again, whole: Claude Code 2.1 sometimes
    /// appends a transcript record a second time (the same `uuid` and
    /// `parentUuid`) far after the first copy, and keys a transcript's
    /// messages by `uuid` when it loads one. The first copy converted; the
    /// copy, a line identical to it, is the same message.
    DuplicateRecord,
}

impl IgnoredRecordReason {
    /// A stable kebab-case name, for reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionMetadata => "session-metadata",
            Self::FileHistory => "file-history",
            Self::ApiRequestLog => "api-request-log",
            Self::QueueLog => "queue-log",
            Self::UiNotice => "ui-notice",
            Self::UiEvent => "ui-event",
            Self::Instructions => "instructions",
            Self::InjectedContext => "injected-context",
            Self::RuntimeState => "runtime-state",
            Self::EmptyContent => "empty-content",
            Self::UnreadableReasoning => "unreadable-reasoning",
            Self::ErrorNotice => "error-notice",
            Self::TurnBoundary => "turn-boundary",
            Self::Rollback => "rollback",
            Self::CompactionSummary => "compaction-summary",
            Self::Superseded => "superseded",
            Self::AppliedEdit => "applied-edit",
            Self::Telemetry => "telemetry",
            Self::DuplicateRecord => "duplicate-record",
        }
    }
}
