// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tracked correspondence: the record of each external email thread an agent
//! conducts (`specs/Communication-Channels.md` EML-AREQ3).
//!
//! A thread's record says who the counterparty is, what was asked, when the
//! last message went out, whose turn it is and when to follow up. A reply is
//! `new` until someone records what it says; recording it stores the summary.
//! A follow-up is a one-shot Scheduled Task (its `at` trigger) that a reply cancels; when it passes with no reply the server
//! prepares a reminder that waits on an approval request like any other
//! message. Wire spellings are camelCase.

use serde::{Deserialize, Serialize};

use crate::email_outbound::FirstEmailState;

/// The longest text of what was asked, in characters.
pub const MAX_THREAD_ASKED_CHARS: usize = 2000;
/// The longest recorded summary of a reply, in characters.
pub const MAX_REPLY_SUMMARY_CHARS: usize = 4000;
/// The longest closing note, in characters.
pub const MAX_THREAD_NOTE_CHARS: usize = 2000;
/// How far ahead a follow-up may be set, in days.
pub const MAX_FOLLOW_UP_DAYS: i64 = 365;
/// The most threads one list returns.
pub const MAX_THREAD_LIST: i64 = 500;

/// Whose move it is on a thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum EmailThreadTurn {
    /// We wrote last; the counterparty owes an answer.
    Them,
    /// The counterparty answered; the answer is ours to act on.
    Us,
    /// Done; the outcome says how it ended.
    Closed,
}

/// How a closed thread ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum EmailThreadOutcome {
    /// The counterparty quoted.
    Quote,
    /// An order was placed.
    Order,
    /// The counterparty declined.
    Refusal,
    /// The counterparty never answered and we gave up.
    NoAnswer,
    /// Anything else; the note says what.
    Other,
}

/// Whether a reply is new or recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum EmailReplyState {
    /// Arrived; nobody recorded what it says.
    New,
    /// A summary is recorded.
    Recorded,
}

/// Who owns a thread (receives its replies).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EmailThreadOwnerView {
    /// `agent`, `session` or `task`.
    pub kind: String,
    /// The agent name, session id or task id.
    pub id: String,
}

/// One reply that reached a thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EmailThreadReply {
    /// The reply's `Message-ID`, without angle brackets.
    pub message_id: String,
    /// Who wrote it.
    pub from: String,
    /// When it arrived (ISO 8601).
    pub received_at: String,
    /// The start of its text.
    pub excerpt: String,
    /// `new` until a summary is recorded.
    pub state: EmailReplyState,
    /// What the reply says, once recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// When the summary was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_at: Option<String>,
    /// Who recorded it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_by: Option<String>,
}

/// The pending follow-up of a thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EmailFollowUp {
    /// When it is due (ISO 8601, UTC).
    pub at: String,
    /// The one-shot scheduled task that fires it.
    pub task_id: String,
    /// The reminder text prepared for it; absent: the server's default text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reminder_text: Option<String>,
}

/// The newest reminder the server prepared for a thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EmailReminder {
    /// Its approval request (the id of `GET /email/outbound/{id}`).
    pub request_id: String,
    /// Where it is: waiting on the approval, sent, rejected, ...
    pub state: FirstEmailState,
    /// The text it carries (the approved text once decided).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Why nothing was sent, when it was not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// A thread's record, as the REST API serves it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EmailThreadView {
    /// The thread's id: the `Message-ID` of its first message.
    pub id: String,
    /// The mailbox it runs through.
    pub channel_id: String,
    /// Who we write to.
    pub counterparty: String,
    /// The thread's subject.
    pub subject: String,
    /// What was asked.
    pub asked: String,
    /// Who owns it.
    pub owner: EmailThreadOwnerView,
    /// Whose move it is.
    pub turn: EmailThreadTurn,
    /// When the newest message we sent left (ISO 8601).
    pub last_sent_at: String,
    /// The pending follow-up, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_up: Option<EmailFollowUp>,
    /// The newest reminder the server prepared, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reminder: Option<EmailReminder>,
    /// How it ended, once closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<EmailThreadOutcome>,
    /// The closing note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome_note: Option<String>,
    /// How many replies are still `new`.
    pub new_replies: i64,
    /// Whether the thread waits on a person or the agent: it is our turn, or
    /// a reminder waits on its approval.
    pub needs_attention: bool,
    /// The replies, oldest first (only in the single-thread view).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replies: Vec<EmailThreadReply>,
    /// When the record was made (ISO 8601).
    pub created_at: String,
    /// When it last changed (ISO 8601).
    pub updated_at: String,
}

/// Response of `GET /api/v1/email/threads`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct EmailThreadList {
    /// The threads, those needing attention first.
    pub items: Vec<EmailThreadView>,
    /// How many.
    pub total: i64,
}

/// Query of `GET /api/v1/email/threads`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EmailThreadQuery {
    /// Only threads on this turn.
    #[serde(default)]
    pub turn: Option<EmailThreadTurn>,
    /// Only threads that need attention.
    #[serde(default)]
    pub needs_attention: Option<bool>,
    /// At most this many (default 100, at most [`MAX_THREAD_LIST`]).
    #[serde(default)]
    pub limit: Option<i64>,
}

/// Body of `PUT /api/v1/email/threads/{id}/follow-up`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ScheduleFollowUpRequest {
    /// When to follow up: an RFC 3339 instant with an explicit offset
    /// (`2026-12-01T09:00:00+01:00` or `...Z`), in the future and at most
    /// [`MAX_FOLLOW_UP_DAYS`] days ahead.
    pub at: String,
    /// The reminder to send when it passes with no reply. Absent: the server
    /// writes a short default from what was asked. Either way it waits on an
    /// approval request unless a capability grant covers it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reminder_text: Option<String>,
}

/// Body of `POST /api/v1/email/threads/{id}/replies/{messageId}/record`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RecordReplyRequest {
    /// What the reply says (at most [`MAX_REPLY_SUMMARY_CHARS`] characters).
    pub summary: String,
}

/// Body of `POST /api/v1/email/threads/{id}/close`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CloseThreadRequest {
    /// How the thread ended.
    pub outcome: EmailThreadOutcome,
    /// A note (at most [`MAX_THREAD_NOTE_CHARS`] characters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Body of `PATCH /api/v1/email/threads/{id}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct UpdateThreadRequest {
    /// What was asked (at most [`MAX_THREAD_ASKED_CHARS`] characters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asked: Option<String>,
}
