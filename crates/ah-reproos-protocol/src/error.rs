// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Refusals: the named reason codes of the protocol.

/// The refusal codes of the spec. The wire spelling is what a host returns
/// in a `refused` response and what the conformance vectors expect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RefusalReason {
    Malformed,
    BoundsExceeded,
    UnsupportedProtocol,
    UnsupportedFamily,
    WrongChannel,
    NotAttached,
    SessionUnknown,
    SessionSecretMismatch,
    SessionNotLive,
    TooManySessions,
    UnknownCapability,
    BadScope,
    ApprovalOnlyGrant,
    IntentNotInSession,
    PathEscape,
    CapabilityNotDeclared,
    CapabilityNotHeld,
    ImmutableTarget,
    UnknownTarget,
    PlanUnknown,
    ApprovalRequired,
    ApprovalUnknown,
    ApprovalWrongSession,
    ApprovalPlanMismatch,
    ApprovalIntentMismatch,
    ApprovalExpired,
    ApprovalConsumed,
    ApprovalStaleEpoch,
    ApprovalStaleBase,
    OperationFailed,
    Cancelled,
    TooLate,
    AuditCorrupt,
    EvidenceUnknown,
    ProviderNotAdmitted,
    /// Another plan is executing on the host; retry after it finishes.
    Busy,
}

impl RefusalReason {
    const TABLE: &'static [(RefusalReason, &'static str)] = &[
        (RefusalReason::Malformed, "malformed"),
        (RefusalReason::BoundsExceeded, "bounds-exceeded"),
        (RefusalReason::UnsupportedProtocol, "unsupported-protocol"),
        (RefusalReason::UnsupportedFamily, "unsupported-family"),
        (RefusalReason::WrongChannel, "wrong-channel"),
        (RefusalReason::NotAttached, "not-attached"),
        (RefusalReason::SessionUnknown, "session-unknown"),
        (
            RefusalReason::SessionSecretMismatch,
            "session-secret-mismatch",
        ),
        (RefusalReason::SessionNotLive, "session-not-live"),
        (RefusalReason::TooManySessions, "too-many-sessions"),
        (RefusalReason::UnknownCapability, "unknown-capability"),
        (RefusalReason::BadScope, "bad-scope"),
        (RefusalReason::ApprovalOnlyGrant, "approval-only-grant"),
        (RefusalReason::IntentNotInSession, "intent-not-in-session"),
        (RefusalReason::PathEscape, "path-escape"),
        (
            RefusalReason::CapabilityNotDeclared,
            "capability-not-declared",
        ),
        (RefusalReason::CapabilityNotHeld, "capability-not-held"),
        (RefusalReason::ImmutableTarget, "immutable-target"),
        (RefusalReason::UnknownTarget, "unknown-target"),
        (RefusalReason::PlanUnknown, "plan-unknown"),
        (RefusalReason::ApprovalRequired, "approval-required"),
        (RefusalReason::ApprovalUnknown, "approval-unknown"),
        (
            RefusalReason::ApprovalWrongSession,
            "approval-wrong-session",
        ),
        (
            RefusalReason::ApprovalPlanMismatch,
            "approval-plan-mismatch",
        ),
        (
            RefusalReason::ApprovalIntentMismatch,
            "approval-intent-mismatch",
        ),
        (RefusalReason::ApprovalExpired, "approval-expired"),
        (RefusalReason::ApprovalConsumed, "approval-consumed"),
        (RefusalReason::ApprovalStaleEpoch, "approval-stale-epoch"),
        (RefusalReason::ApprovalStaleBase, "approval-stale-base"),
        (RefusalReason::OperationFailed, "operation-failed"),
        (RefusalReason::Cancelled, "cancelled"),
        (RefusalReason::TooLate, "too-late"),
        (RefusalReason::AuditCorrupt, "audit-corrupt"),
        (RefusalReason::EvidenceUnknown, "evidence-unknown"),
        (RefusalReason::ProviderNotAdmitted, "provider-not-admitted"),
        (RefusalReason::Busy, "busy"),
    ];

    /// The normative wire spelling.
    pub fn as_str(self) -> &'static str {
        Self::TABLE
            .iter()
            .find(|(r, _)| *r == self)
            .map(|(_, s)| *s)
            .unwrap_or("malformed")
    }

    /// Parse a wire spelling, as found in a host's `refused` response.
    pub fn parse(s: &str) -> Option<Self> {
        Self::TABLE.iter().find(|(_, w)| *w == s).map(|(r, _)| *r)
    }
}

impl std::fmt::Display for RefusalReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A protocol refusal: the machine-readable `reason` plus human detail that
/// is never parsed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{reason}: {detail}")]
pub struct Refusal {
    pub reason: RefusalReason,
    pub detail: String,
}

impl Refusal {
    pub fn new(reason: RefusalReason, detail: impl Into<String>) -> Self {
        Self {
            reason,
            detail: detail.into(),
        }
    }

    pub(crate) fn malformed(detail: impl Into<String>) -> Self {
        Self::new(RefusalReason::Malformed, detail)
    }
}
