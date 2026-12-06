// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST contract types for the configurable egress (domain) broker (EG1).
//!
//! These types surface the egress broker's pending `DomainApprovalRequest`s over
//! REST and carry the [`DomainDecision`] back to the broker. They mirror the
//! sudo-approval contract ([`crate::sudo`]) section-for-section, specialized for
//! network-domain egress: a domain request carries the requested `host` instead
//! of a command, and — unlike sudo — a decision carries NO credential, because a
//! domain grant needs no OS credential (the broker widens the resolver allowlist
//! over a capability channel the guest never holds).
//!
//! Endpoints (per `specs/Sandboxing/Egress-Broker.md`):
//!
//! - `GET  /api/v1/sessions/{id}/domain-approvals` → [`DomainApprovalListResponse`]
//! - `POST /api/v1/sessions/{id}/domain-approvals/{rid}/decision`
//!   ← [`ResolveDomainApprovalRequest`] → [`ResolveDomainApprovalResponse`]
//!
//! The types are kept independent of the broker crate so the API contract has no
//! broker dependency.

use serde::{Deserialize, Serialize};

/// The scope at which a domain decision is persisted. Mirrors the broker's
/// `PolicyScope` (and the sudo contract's `SudoPolicyScope`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum DomainPolicyScope {
    /// Valid only for the current session.
    Session,
    /// Persisted per-user across sessions.
    User,
    /// Persisted per-project.
    Project,
    /// Persisted organization-wide (lowest priority).
    Organization,
}

/// A decision about a pending domain approval. Mirrors the broker's `Decision`.
///
/// Serialized as an internally-tagged object with an `action` discriminator,
/// e.g. `{"action":"allow"}` or `{"action":"allow-persist","scope":"session"}`.
/// Unlike the sudo decision it never carries a credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum DomainDecision {
    /// Allow egress to this host once; do not persist.
    Allow,
    /// Refuse egress to this host once; do not persist.
    Deny,
    /// Allow and persist the approval at the given scope.
    AllowPersist {
        /// Scope at which to persist this approval.
        scope: DomainPolicyScope,
    },
    /// Deny and persist the refusal at the given scope.
    DenyPersist {
        /// Scope at which to persist this refusal.
        scope: DomainPolicyScope,
    },
}

impl DomainDecision {
    /// Whether this decision permits egress to open.
    pub fn is_allow(&self) -> bool {
        matches!(
            self,
            DomainDecision::Allow | DomainDecision::AllowPersist { .. }
        )
    }
}

/// Verified credentials of the requesting peer, surfaced read-only to the
/// approval UI. Mirrors the broker's `PeerIdentity`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct DomainRequester {
    /// POSIX uid of the requesting process, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uid: Option<u32>,
    /// POSIX gid of the requesting process, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gid: Option<u32>,
    /// Windows token SID string, when applicable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sid: Option<String>,
}

/// A pending domain approval surfaced to REST clients.
///
/// Mirrors the broker's `DomainApprovalRequest`. The `requester` is the verified
/// peer identity captured by the broker transport, never anything the agent
/// reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct DomainApproval {
    /// Broker-assigned request id, unique within the session.
    pub id: u64,
    /// Session identifier for the broker instance.
    #[serde(rename = "sessionId")]
    pub session_id: String,
    /// Verified credentials of the requesting peer.
    pub requester: DomainRequester,
    /// The fully-qualified hostname the agent is requesting egress to.
    pub host: String,
    /// Optional human-supplied reason (from `request-domain --reason`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Working directory of the requesting process.
    pub cwd: String,
}

/// Response body for `GET /api/v1/sessions/{id}/domain-approvals`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct DomainApprovalListResponse {
    /// Currently-pending (unresolved) domain approvals, ordered by request id.
    pub items: Vec<DomainApproval>,
}

/// Request body for
/// `POST /api/v1/sessions/{id}/domain-approvals/{rid}/decision`.
///
/// Carries only the [`DomainDecision`] to apply — a domain grant needs no
/// credential (contrast [`crate::sudo::ResolveSudoApprovalRequest`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ResolveDomainApprovalRequest {
    /// The decision to apply (allow/deny, optionally persisted).
    pub decision: DomainDecision,
}

/// Response body for the domain-approval decision endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ResolveDomainApprovalResponse {
    /// The request id the decision was for.
    pub id: u64,
    /// `true` once the decision is accepted: resolved by a broker in the
    /// server's process, or handed on toward the session's launcher's broker,
    /// which acts on the first decision it gets. A request that is not
    /// pending answers `404` instead.
    pub resolved: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_serializes_with_action_tag() {
        let allow = DomainDecision::Allow;
        assert_eq!(
            serde_json::to_string(&allow).unwrap(),
            r#"{"action":"allow"}"#
        );

        let persist = DomainDecision::AllowPersist {
            scope: DomainPolicyScope::Session,
        };
        assert_eq!(
            serde_json::to_string(&persist).unwrap(),
            r#"{"action":"allow-persist","scope":"session"}"#
        );

        let parsed: DomainDecision =
            serde_json::from_str(r#"{"action":"deny-persist","scope":"user"}"#).unwrap();
        assert_eq!(
            parsed,
            DomainDecision::DenyPersist {
                scope: DomainPolicyScope::User
            }
        );
    }

    #[test]
    fn decision_is_allow_classifies_correctly() {
        assert!(DomainDecision::Allow.is_allow());
        assert!(
            DomainDecision::AllowPersist {
                scope: DomainPolicyScope::User
            }
            .is_allow()
        );
        assert!(!DomainDecision::Deny.is_allow());
        assert!(
            !DomainDecision::DenyPersist {
                scope: DomainPolicyScope::Session
            }
            .is_allow()
        );
    }

    #[test]
    fn resolve_request_has_no_credential_field() {
        // A domain grant never carries a credential.
        let body = ResolveDomainApprovalRequest {
            decision: DomainDecision::Allow,
        };
        let json = serde_json::to_string(&body).unwrap();
        assert!(!json.contains("credential"), "no credential: {json}");

        let parsed: ResolveDomainApprovalRequest =
            serde_json::from_str(r#"{"decision":{"action":"allow"}}"#).unwrap();
        assert_eq!(parsed.decision, DomainDecision::Allow);
    }

    #[test]
    fn approval_round_trips_camel_case() {
        let approval = DomainApproval {
            id: 7,
            session_id: "sess-1".to_string(),
            requester: DomainRequester {
                uid: Some(1000),
                gid: Some(1000),
                sid: None,
            },
            host: "api.example.com".to_string(),
            reason: Some("fetch the SDK".to_string()),
            cwd: "/tmp".to_string(),
        };
        let json = serde_json::to_string(&approval).unwrap();
        assert!(json.contains("\"sessionId\""), "{json}");
        assert!(json.contains("\"host\""), "{json}");
        let parsed: DomainApproval = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, approval);
    }
}
