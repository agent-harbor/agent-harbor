// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing **M9** — Moderated Driving (Suggest-and-Approve).
//!
//! The **proposal → approval → deliver** pipeline (`Session-Sharing.md`
//! §"Moderated Driving (Suggest-and-Approve)"). A suggester (a `suggest`-grant
//! grantee, a drive grantee capped at suggest, or an advisor agent) submits a
//! **proposal**; it is *not* delivered to the agent, but recorded as a pending
//! proposal and published to the approver(s). An approver **approves**,
//! **edits-and-approves**, or **dismisses**; only on approval is the message
//! delivered — with nested attribution `[from: X (suggested), approved by Y]`.
//!
//! This module holds the *pure* contract vocabulary + the **auto-approval
//! framework**: the request/response DTOs the REST surface speaks, and
//! [`resolve_auto_approval`], which decides — per the grant's
//! [`ApprovalPolicy`](crate::sharing::ApprovalPolicy) and the suggester's
//! org-context authority — whether a proposal auto-approves within a consent
//! boundary, auto-approves after a delay, or is always held for a human. The
//! answering-policy / autonomy-curve engine that would *populate* the
//! authority does not exist yet (M3 confirmed org context is unbuilt), so
//! [`resolve_auto_approval`] consumes the authority as an input a real resolver
//! will fill; the *decision shape* is real and unit-tested.

use serde::{Deserialize, Serialize};

use crate::sharing::ApprovalPolicy;

/// Lifecycle status of a proposal in the approval queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum SuggestionStatus {
    /// Awaiting an approval decision. Never in the agent's context.
    Pending,
    /// Approved (verbatim or edited) and delivered to the agent.
    Approved,
    /// Dismissed by an approver; never delivered.
    Dismissed,
    /// The approval window lapsed without a decision.
    Expired,
}

impl SuggestionStatus {
    /// The stable snake_case tag persisted in `session_suggestions.status`.
    pub fn as_str(self) -> &'static str {
        match self {
            SuggestionStatus::Pending => "pending",
            SuggestionStatus::Approved => "approved",
            SuggestionStatus::Dismissed => "dismissed",
            SuggestionStatus::Expired => "expired",
        }
    }

    /// Parse a persisted status tag.
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "pending" => SuggestionStatus::Pending,
            "approved" => SuggestionStatus::Approved,
            "dismissed" => SuggestionStatus::Dismissed,
            "expired" => SuggestionStatus::Expired,
            _ => return None,
        })
    }
}

/// A proposal in the approval queue, as returned to approvers / suggesters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Suggestion {
    /// Unique proposal id.
    pub id: String,
    /// The session the proposal targets.
    pub session_id: String,
    /// The suggester's roster participant id.
    pub suggester_id: String,
    /// The suggester's participant kind wire tag (`collaborator` | `agent` | etc.).
    pub suggester_kind: String,
    /// The suggester's display name (for the nested attribution header).
    pub suggester_display: String,
    /// The proposed message body.
    pub body: String,
    /// The org-context request category the proposal is scoped to, if named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// Current lifecycle status.
    pub status: SuggestionStatus,
    /// Stable durable delivery operation reserved for an approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_operation_id: Option<String>,
    /// Honest delivery progress (`pending`, `in_flight`, `uncertain`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_operation_state: Option<String>,
    /// The edited body an `edit_and_approve` delivered instead of `body`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_body: Option<String>,
    /// Who resolved the proposal (approver / editor / dismisser), when decided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    /// Dismiss reason returned to the suggester, when dismissed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Creation time (unix epoch seconds).
    pub created_at: i64,
}

/// Request body for `POST /api/v1/sessions/{id}/suggestions` (submit a
/// proposal). The suggester identity is resolved server-side (from the share
/// token or the caller credential); the body carries only the content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SubmitSuggestionRequest {
    /// The proposed message (aliased `body` for callers that use that name).
    #[serde(alias = "body")]
    pub input: String,
    /// Optional display-name override for the suggester's attribution header.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Optional org-context request category the proposal is scoped to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
}

/// Response body for a submitted proposal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SubmitSuggestionResponse {
    /// The persisted proposal.
    pub suggestion: Suggestion,
    /// `true` when the approval policy automatically initiated approval on
    /// submit. The proposal and delivery-operation fields distinguish immediate
    /// delivery from durable queuing during provisioning/resume.
    pub auto_approved: bool,
    /// The host-generated attribution the agent saw, when delivery is already
    /// acknowledged and finalized. Omitted while the operation is queued.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<String>,
}

/// Response body for `GET /api/v1/sessions/{id}/suggestions` (list pending).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ListSuggestionsResponse {
    /// The proposals matching the query (pending unless `?status=` overrides).
    pub suggestions: Vec<Suggestion>,
}

/// Request body for `POST /suggestions/{sid}/approve`. An `editedBody` turns the
/// approve into **edit-and-approve** (deliver the edited text).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ApproveSuggestionRequest {
    /// The edited message to deliver instead of the original proposal.
    #[serde(
        default,
        alias = "edited_body",
        alias = "editedInput",
        skip_serializing_if = "Option::is_none"
    )]
    pub edited_body: Option<String>,
}

/// Request body for `POST /suggestions/{sid}/dismiss`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DismissSuggestionRequest {
    /// Optional reason returned to the suggester.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Response body for a resolved proposal (approve / edit-and-approve / dismiss).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ResolveSuggestionResponse {
    /// The updated proposal.
    pub suggestion: Suggestion,
    /// `true` only when the operation has been acknowledged and finalized into
    /// delivered history; `false` for a dismiss or a durably queued approval.
    pub delivered: bool,
    /// The host-generated nested attribution the agent saw, when delivered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<String>,
}

/// Request body for the batch approve / dismiss endpoints.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BatchResolveRequest {
    /// The proposal ids to resolve.
    pub ids: Vec<String>,
    /// A shared dismiss reason (dismiss batch only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Response body for a batch approve / dismiss.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BatchResolveResponse {
    /// The proposals successfully resolved.
    pub resolved: Vec<Suggestion>,
    /// Ids that could not be resolved (unknown, already decided, or wrong
    /// session), paired with a short reason.
    #[serde(default)]
    pub failed: Vec<BatchFailure>,
}

/// One failed entry in a batch resolve.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BatchFailure {
    /// The proposal id that failed.
    pub id: String,
    /// A short human-readable reason.
    pub reason: String,
}

// ── Auto-approval framework (answering policy / autonomy curve) ───────────────

/// The org-context authority a **suggester** holds, deciding whether their
/// proposal can auto-approve.
///
/// **Framework input, not yet resolved.** Mirrors
/// [`OrgContextAuthority`](crate::sharing::OrgContextAuthority) but for the
/// *approval* decision: the `.ah/org/` role grants that would populate
/// `holds_grant` do not exist yet (M3 confirmed), so a real resolver will fill
/// these fields from the suggester's bound identity and project role. Until
/// then the server passes the conservative default (everything `false`), which
/// keeps every proposal held for a human.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SuggesterAuthority {
    /// The suggester is authenticated (signed in).
    pub authenticated: bool,
    /// The suggester resolves to a bound person / trusted agent.
    pub bound_identity: bool,
    /// The suggester's org role itself holds the relevant request-category
    /// grant (`task.steer` for steering, `product.decision`, …) — the authority
    /// that makes a proposal auto-approvable. "A thumbs-up from the product
    /// owner is decision authority; from a contributor it is sentiment."
    pub holds_grant: bool,
}

/// The auto-approval decision for a proposal, per the grant's
/// [`ApprovalPolicy`] and the suggester's [`SuggesterAuthority`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoApprovalDecision {
    /// Auto-approve now — deliver on submit (within the consent boundary).
    AutoApprove,
    /// Hold for an explicit human approval decision.
    HoldForHuman,
    /// Auto-approve after a delay if no human intervenes; held until then.
    AutoApproveAfterDelay,
}

/// Decide whether a proposal auto-approves, is held for a human, or auto-approves
/// after a delay — the moderated-driving realization of the shared
/// answering-policy / autonomy-curve dial (`Session-Sharing.md` §"Approval as a
/// trust gate"; `Agent-Question-Automation.md` §"Answering Policy").
///
/// Order (fail-closed):
/// 1. An **under-granted or unbound** suggester is **always held** for a human,
///    regardless of the grant's policy — "one from an under-granted or unbound
///    suggester is always held". This is the trust floor.
/// 2. Otherwise the grant's [`ApprovalPolicy`] decides:
///    - `AlwaysHuman` (or no policy) → held for a human.
///    - `AutoWithinBoundary` → auto-approve (the suggester's role holds the
///      grant, so their proposal carries decision authority within the boundary).
///    - `AutoAfterDelay` → auto-approve after a delay.
pub fn resolve_auto_approval(
    policy: Option<ApprovalPolicy>,
    authority: SuggesterAuthority,
) -> AutoApprovalDecision {
    // Trust floor: an under-granted / unbound / unauthenticated suggester is
    // never auto-approved, whatever the policy says.
    if !authority.authenticated || !authority.bound_identity || !authority.holds_grant {
        return AutoApprovalDecision::HoldForHuman;
    }
    match policy {
        None | Some(ApprovalPolicy::AlwaysHuman) => AutoApprovalDecision::HoldForHuman,
        Some(ApprovalPolicy::AutoWithinBoundary) => AutoApprovalDecision::AutoApprove,
        Some(ApprovalPolicy::AutoAfterDelay) => AutoApprovalDecision::AutoApproveAfterDelay,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full_authority() -> SuggesterAuthority {
        SuggesterAuthority {
            authenticated: true,
            bound_identity: true,
            holds_grant: true,
        }
    }

    #[test]
    fn under_granted_or_unbound_is_always_held() {
        // A role that holds the grant but under one of the other conditions is
        // still held.
        let unbound = SuggesterAuthority {
            authenticated: true,
            bound_identity: false,
            holds_grant: true,
        };
        assert_eq!(
            resolve_auto_approval(Some(ApprovalPolicy::AutoWithinBoundary), unbound),
            AutoApprovalDecision::HoldForHuman
        );

        let under_granted = SuggesterAuthority {
            authenticated: true,
            bound_identity: true,
            holds_grant: false,
        };
        assert_eq!(
            resolve_auto_approval(Some(ApprovalPolicy::AutoWithinBoundary), under_granted),
            AutoApprovalDecision::HoldForHuman
        );

        // Even AutoAfterDelay does not auto-approve an unbound suggester.
        assert_eq!(
            resolve_auto_approval(Some(ApprovalPolicy::AutoAfterDelay), under_granted),
            AutoApprovalDecision::HoldForHuman
        );
    }

    #[test]
    fn role_holding_grant_auto_approves_within_boundary() {
        assert_eq!(
            resolve_auto_approval(Some(ApprovalPolicy::AutoWithinBoundary), full_authority()),
            AutoApprovalDecision::AutoApprove
        );
        assert_eq!(
            resolve_auto_approval(Some(ApprovalPolicy::AutoAfterDelay), full_authority()),
            AutoApprovalDecision::AutoApproveAfterDelay
        );
    }

    #[test]
    fn always_human_or_no_policy_holds_even_a_full_authority() {
        assert_eq!(
            resolve_auto_approval(Some(ApprovalPolicy::AlwaysHuman), full_authority()),
            AutoApprovalDecision::HoldForHuman
        );
        assert_eq!(
            resolve_auto_approval(None, full_authority()),
            AutoApprovalDecision::HoldForHuman
        );
    }

    #[test]
    fn status_round_trips() {
        for s in [
            SuggestionStatus::Pending,
            SuggestionStatus::Approved,
            SuggestionStatus::Dismissed,
            SuggestionStatus::Expired,
        ] {
            assert_eq!(SuggestionStatus::parse(s.as_str()), Some(s));
        }
        assert_eq!(SuggestionStatus::parse("nonsense"), None);
    }
}
