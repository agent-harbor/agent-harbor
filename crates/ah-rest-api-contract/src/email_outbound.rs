// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The first message an agent sends from an agent mailbox to an address it has
//! no thread with (`specs/Communication-Channels.md` EML-AREQ2), and the
//! addresses a mailbox no longer writes to after a bounce or a complaint.
//!
//! The message waits on an approval request ([`crate::approvals`]) unless the
//! session holds a capability that covers it. The server sends it, once, when
//! the request is decided and a caller asks to deliver it: the recipient and
//! the text sent are the approved ones, never values the agent supplies at
//! send time. Wire spellings are camelCase.

use serde::{Deserialize, Serialize};

use crate::approvals::{ApprovalEvidence, ApprovalRequest};

/// The most text a first message may carry (bytes).
pub const MAX_EMAIL_TEXT_BYTES: usize = 32 * 1024;

/// How many pieces of evidence a first message's request may carry.
pub const MAX_EMAIL_EVIDENCE: usize = 20;

/// Body of `POST /api/v1/email/outbound`.
///
/// The text is either the agent's own (`text`; a grant limited to templates
/// never covers it, so it waits for a person) or rendered
/// by Agent Harbor from an approved template of the workspace policy
/// (`template` and `templateFields`; the subject then comes from the
/// template too, and `subject` and `text` must be absent).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SendFirstEmailRequest {
    /// The agent mailbox (a `channels` id of the organization) it leaves
    /// from. Absent: the organization's only mailbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<String>,
    /// The recipient: one plain address (`dealer@example.test`), no display
    /// name.
    pub to: String,
    /// The subject; absent when `template` is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// The agent's own text; absent when `template` is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The approved template to render the message from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// The values for the template's fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template_fields: Option<std::collections::BTreeMap<String, String>>,
    /// What the agent gathered to show the approver.
    #[serde(default)]
    pub evidence: Vec<ApprovalEvidence>,
    /// The task sending it (an SDK caller's own task is used).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// The session that owns the thread, receives its replies and whose
    /// grants may cover the message (an SDK caller's own session is used).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// When the approval request expires (ISO 8601). Absent: 24 hours.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

/// Where a first message is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum FirstEmailState {
    /// Waits on its approval request (or on the cancel window of a grant).
    AwaitingApproval,
    /// Approved (by a person or a grant) and not yet sent: deliver it.
    Approved,
    /// One caller is sending it now; ask again for the outcome.
    Sending,
    /// Sent; `sent` has its ids.
    Sent,
    /// A person rejected it; `reason` is theirs. Nothing was sent.
    Rejected,
    /// The request expired undecided. Nothing was sent.
    Expired,
    /// The request was withdrawn or cancelled. Nothing was sent.
    Withdrawn,
    /// Approved, but not sent: the address is suppressed after a bounce or a
    /// complaint; `reason` says so. Nothing was sent.
    Refused,
}

impl FirstEmailState {
    /// Whether no later call changes the state: the message is sent, or
    /// certainly never will be. A caller that waits for the outcome stops on
    /// a final state.
    pub fn is_final(self) -> bool {
        !matches!(
            self,
            Self::AwaitingApproval | Self::Approved | Self::Sending
        )
    }
}

/// The ids a sent message left with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SentEmailIds {
    /// The RFC 5322 `Message-ID`, without angle brackets.
    pub message_id: String,
    /// The thread it roots (its own `Message-ID`); a reply is matched to it.
    pub thread_id: String,
}

/// A first message and where it is, as the REST API serves it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct FirstEmailStatus {
    /// The approval request that decides it (the id of this resource).
    pub request_id: String,
    /// Where it is.
    pub state: FirstEmailState,
    /// The mailbox address it leaves from.
    pub from: String,
    /// The recipient.
    pub to: String,
    /// The subject.
    pub subject: String,
    /// Set once sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent: Option<SentEmailIds>,
    /// Why nothing was sent: the rejection's reason, or the refusal's cause.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The approval request, with its audit trail.
    pub approval: ApprovalRequest,
}

/// One suppressed address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EmailSuppressionView {
    /// The address.
    pub address: String,
    /// `hard_bounce` (RFC 3464 status 5.x.x) or `complaint` (RFC 5965).
    pub reason: String,
    /// The DSN status code that caused it; empty for a complaint.
    pub code: String,
    /// The mailbox that learned of it.
    pub channel_id: String,
    /// When (ISO 8601).
    pub suppressed_at: String,
}

/// Response of `GET /api/v1/email/suppressions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct EmailSuppressionList {
    /// The suppressed addresses of the organization, newest first.
    pub items: Vec<EmailSuppressionView>,
    /// How many.
    pub total: i64,
}
