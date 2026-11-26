// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST contract types for write-gated tool proposals
//! (`specs/Department-SaaS-Connectors.md` §"Read-Only Default vs. Write-Gated
//! Tool Policies" and §"CLI, REST, and WebUI Surface", Department SaaS
//! Connectors milestone M3).
//!
//! When an agent invokes a write-gated tool of a Department SaaS connector, the
//! Connector Tool Gateway holds the call as a **proposal** instead of running
//! it. These endpoints create, list, show and decide proposals:
//!
//! - `POST /api/v1/proposals` ← [`CreateProposalRequest`] → [`CreateProposalResponse`]
//!   (the gateway: hold a write-gated call)
//! - `GET /api/v1/proposals` → [`ProposalListResponse`] (`?department=`, `?status=`)
//! - `GET /api/v1/proposals/{id}` → [`Proposal`]
//! - `POST /api/v1/proposals/{id}/approve` ← [`DecideProposalRequest`] → [`Proposal`]
//! - `POST /api/v1/proposals/{id}/reject` ← [`DecideProposalRequest`] → [`Proposal`]
//!
//! The wire [`Proposal`] is the server's record minus what is internal to it
//! (the workspace's absolute path): the exact call, the approval route, the
//! decision, and where the effect stands.

use serde::{Deserialize, Serialize};

/// Hold a write-gated tool call (`POST /api/v1/proposals`).
///
/// The server re-evaluates the connector's `[connector_policy]` itself: the
/// request only names the connector and the tool, never its tier, so a client
/// cannot present a write-gated tool as anything else. Nor does the request
/// name the workspace: the server derives it, and with it the organization
/// context that routes the proposal, from its own record of `session_id`, which
/// must be a session it knows (an unknown or missing session is refused).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct CreateProposalRequest {
    /// The connector Extension (`stripe-finance`).
    pub extension: String,
    /// The write-gated tool (`stripe.refunds.create`).
    pub tool: String,
    /// The tool-call arguments: a JSON object.
    #[serde(default)]
    pub arguments: serde_json::Value,
    /// The requesting session: a session the server knows. The proposal's
    /// workspace is that session's workspace.
    pub session_id: String,
    /// Workspace-relative paths of the documents the call cites.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supporting_documents: Vec<String>,
}

/// The gateway's answer: the structured result the agent receives in place of
/// the tool's own.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct CreateProposalResponse {
    /// Always `proposal_queued`.
    pub status: String,
    /// The proposal id (`prop_<ULID>`).
    pub proposal_id: String,
    /// The artifact's workspace-relative path.
    pub artifact_path: String,
    /// The approval category the proposal waits on.
    pub approval_category: String,
    /// The proposal as recorded.
    pub proposal: Proposal,
    /// The current revision of the capability policy the session's workspace
    /// reads (`specs/Interactive-Login-Requests.md` APR-AREQ11): a gateway
    /// notices a change at its next exchange with the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_revision: Option<u64>,
}

/// The member of a `capability-denied` problem's `errors` that names the
/// capability the policy denied (`specs/Department-SaaS-Connectors.md`
/// § "What each effect does to a connector call": "`denied`: refused with
/// `403` `capability-denied`").
pub const DENIED_CAPABILITY_MEMBER: &str = "capability";

/// The member of a `capability-denied` problem's `errors` that names the
/// policy key (or the source) that decided the denial.
pub const DENIED_KEY_MEMBER: &str = "key";

/// The member that carries the current policy revision on a refusal of
/// `POST /api/v1/proposals`, spelled as [`CreateProposalResponse`]'s
/// `policy_revision` so that every answer to the gateway names it the same
/// way (`specs/Interactive-Login-Requests.md` APR-AREQ11: "Every server answer
/// to the gateway [...] carries the current policy revision"). A problem
/// document has no typed place for it, so it is a member of `errors`, whose
/// values are strings: the revision in decimal.
pub const POLICY_REVISION_MEMBER: &str = "policy_revision";

/// The policy revision a refusal carries ([`POLICY_REVISION_MEMBER`]), if it
/// carries one that reads as a revision.
pub fn problem_policy_revision(problem: &crate::ProblemDetails) -> Option<u64> {
    problem.errors.get(POLICY_REVISION_MEMBER)?.first()?.trim().parse().ok()
}

/// An approve or reject decision (`POST /api/v1/proposals/{id}/approve|reject`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct DecideProposalRequest {
    /// The approver's note. Required to reject.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// `GET /api/v1/proposals`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ProposalListResponse {
    /// The matching proposals, oldest first.
    pub proposals: Vec<Proposal>,
}

/// A proposal's decision state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ProposalStatus {
    /// Waiting for an approver.
    Pending,
    /// Approved; see [`Proposal::execution`] for the effect.
    Approved,
    /// Rejected; it will never run.
    Rejected,
}

/// One level of the approval route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ProposalRoutedLevel {
    /// The escalation-chain role asked at this level.
    pub role: String,
    /// The people holding it.
    pub people: Vec<String>,
    /// Those whose spend envelope covers the amount.
    pub covering: Vec<String>,
    /// Whether the role's own spend envelope covers the amount (decides the
    /// routing of a role nobody holds yet).
    #[serde(default)]
    pub role_covers: bool,
}

/// Where a proposal was routed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ProposalRouting {
    /// `spend.approve`, `publication.approve` or `legal.approve`.
    pub category: String,
    /// The amount checked against the envelopes (USD), when the tool has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount_usd: Option<f64>,
    /// The escalation chain's roles, in order.
    pub chain: Vec<String>,
    /// Each level with its people.
    pub levels: Vec<ProposalRoutedLevel>,
    /// The index (into `levels`) approvers were notified at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_level: Option<usize>,
    /// `unrestricted`, `routed`, `envelope_exhausted` or `no_approver`.
    pub outcome: String,
}

/// The decision, once made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ProposalDecisionInfo {
    /// The authenticated principal.
    pub subject: String,
    /// The organization person it mapped to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<String>,
    /// RFC 3339 time.
    pub at: String,
    /// The approver's note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Which proof of the local owner decided: `approver_token` (the
    /// `X-AH-Proposal-Approver` header), `gui_token` (`AhUiToken`) or
    /// `webui_session` (the WebUI's `ah_ui_session` cookie, with
    /// `Sec-Fetch-Site: same-origin` and `X-AH-Requested-With: webui`). Absent
    /// for a signed-in principal and for decisions recorded before it existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

/// An over-envelope approval attempt that was escalated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ProposalEscalation {
    /// Who tried to approve.
    pub from_subject: String,
    /// Their person id, when bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_person: Option<String>,
    /// The chain role it was escalated to; absent when no level covers the amount.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_role: Option<String>,
    /// RFC 3339 time.
    pub at: String,
}

/// The receipt of an ended execution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ProposalExecutionReceipt {
    /// `effect_performed`, `execution_failed` or `dispatch_failed`.
    pub outcome: String,
    /// The idempotency key the effect carried (the proposal id).
    pub idempotency_key: String,
    /// The receiver's HTTP status, when it answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// The receiver's answer.
    pub response: serde_json::Value,
    /// RFC 3339 time.
    pub at: String,
    /// How many sends it took.
    pub attempts: u32,
}

/// Where an approved proposal's effect stands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ProposalExecution {
    /// `not_started`, `executing`, `executed`, `failed` or `ambiguous`.
    pub state: String,
    /// The receipt, for `executed` and `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<ProposalExecutionReceipt>,
    /// For `failed`: whether approving again retries it (nothing was sent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
    /// For `ambiguous`: why the outcome is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// A held write-gated tool call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct Proposal {
    /// `prop_<ULID>`.
    pub id: String,
    /// The connector Extension.
    pub extension: String,
    /// Its department.
    pub department: String,
    /// The write-gated tool.
    pub tool: String,
    /// The approval category.
    pub approval_category: String,
    /// The exact tool-call arguments that run on approval.
    pub arguments: serde_json::Value,
    /// The amount extracted from the arguments (USD).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub amount_usd: Option<f64>,
    /// The requesting session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The current revision of the capability policy the session's workspace
    /// reads, on an answer about one proposal (APR-AREQ11).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_revision: Option<u64>,
    /// The artifact's workspace-relative path.
    pub artifact_path: String,
    /// A one-line description.
    pub summary: String,
    /// The documents the call cites.
    #[serde(default)]
    pub supporting_documents: Vec<String>,
    /// RFC 3339 creation time.
    pub created_at: String,
    /// The approval route.
    pub routing: ProposalRouting,
    /// The decision state.
    pub status: ProposalStatus,
    /// The decision, once made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<ProposalDecisionInfo>,
    /// Escalations of over-envelope approval attempts.
    #[serde(default)]
    pub escalations: Vec<ProposalEscalation>,
    /// The effect's state.
    pub execution: ProposalExecution,
}
