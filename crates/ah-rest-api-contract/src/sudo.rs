// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST contract types for the configurable sudo broker (M6).
//!
//! These types surface the broker's pending [`SudoApprovalRequest`]s over REST
//! and carry the [`SudoDecision`] (plus an OPTIONAL transient credential for the
//! fallback backend) back to the broker. They mirror the in-broker
//! `ah-sudo-broker` `SudoApprovalRequest` / `Decision` / `PolicyScope` vocabulary
//! so the same approval UI (TUI/WebUI/REST) renders sudo decisions, but are kept
//! independent of the broker crate so the API contract has no broker dependency.
//!
//! Endpoints (per `specs/Sandboxing/Sudo-Broker.md` "REST integration"):
//!
//! - `GET  /api/v1/sessions/{id}/sudo-approvals` → [`SudoApprovalListResponse`]
//! - `POST /api/v1/sessions/{id}/sudo-approvals/{rid}/decision`
//!   ← [`ResolveSudoApprovalRequest`] → [`ResolveSudoApprovalResponse`]
//!
//! The transient credential is carried out-of-band of the [`SudoDecision`]
//! precisely because it must never be persisted, logged, or audited.

use serde::{Deserialize, Serialize};

/// The scope at which a sudo decision is persisted. Mirrors the broker's
/// `PolicyScope` (and the sandbox supervisor proto vocabulary).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "lowercase")]
pub enum SudoPolicyScope {
    /// Valid only for the current session.
    Session,
    /// Persisted per-user across sessions.
    User,
    /// Persisted per-project.
    Project,
    /// Persisted organization-wide (lowest priority).
    Organization,
}

/// A decision about a pending sudo approval. Mirrors the broker's `Decision`.
///
/// Serialized as an internally-tagged object with an `action` discriminator,
/// e.g. `{"action":"allow"}` or `{"action":"allow-persist","scope":"session"}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum SudoDecision {
    /// Allow this exact invocation once; do not persist.
    Allow,
    /// Refuse this invocation once; do not persist.
    Deny,
    /// Allow and persist the approval at the given scope.
    AllowPersist {
        /// Scope at which to persist this approval.
        scope: SudoPolicyScope,
    },
    /// Deny and persist the refusal at the given scope.
    DenyPersist {
        /// Scope at which to persist this refusal.
        scope: SudoPolicyScope,
    },
}

impl SudoDecision {
    /// Whether this decision permits the invocation to run.
    pub fn is_allow(&self) -> bool {
        matches!(
            self,
            SudoDecision::Allow | SudoDecision::AllowPersist { .. }
        )
    }
}

/// Verified credentials of the requesting peer, surfaced read-only to the
/// approval UI. Mirrors the broker's `PeerIdentity`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SudoRequester {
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

/// A pending sudo approval surfaced to REST clients.
///
/// Mirrors the broker's `SudoApprovalRequest`. The `requester` is the verified
/// peer identity captured by the broker transport, never anything the agent
/// reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SudoApproval {
    /// Broker-assigned request id, unique within the session.
    pub id: u64,
    /// Session identifier for the broker instance.
    #[serde(rename = "sessionId")]
    pub session_id: String,
    /// Verified credentials of the requesting peer.
    pub requester: SudoRequester,
    /// Canonical target command string (program + args, shell-quoted).
    pub command: String,
    /// Optional human-supplied reason (from `request-sudo --reason`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Working directory of the requesting process.
    pub cwd: String,
    /// Identity the command would run as ("root" / user name).
    #[serde(rename = "runAs")]
    pub run_as: String,
    /// Whether the broker is already armed (no password needed). When `false`,
    /// the surface should collect a password that arms the fallback backend.
    pub armed: bool,
}

/// Response body for `GET /api/v1/sessions/{id}/sudo-approvals`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct SudoApprovalListResponse {
    /// Currently-pending (unresolved) sudo approvals, ordered by request id.
    pub items: Vec<SudoApproval>,
}

/// Request body for
/// `POST /api/v1/sessions/{id}/sudo-approvals/{rid}/decision`.
///
/// Carries the [`SudoDecision`] to apply and, when the broker is unarmed and the
/// decision is an approval, an OPTIONAL transient credential (e.g. a password)
/// used to arm the fallback `sudo -v` backend. The credential is NEVER persisted,
/// logged, or audited — it rides out-of-band of the decision exactly as the M2
/// `ApprovalOutcome.credential` slot defines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ResolveSudoApprovalRequest {
    /// The decision to apply (allow/deny, optionally persisted).
    pub decision: SudoDecision,
    /// Optional transient credential to arm the fallback backend. `None` when
    /// already armed or running via the root daemon. Never persisted/logged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

/// Response body for the sudo-approval decision endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ResolveSudoApprovalResponse {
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
        let allow = SudoDecision::Allow;
        assert_eq!(
            serde_json::to_string(&allow).unwrap(),
            r#"{"action":"allow"}"#
        );

        let persist = SudoDecision::AllowPersist {
            scope: SudoPolicyScope::Session,
        };
        assert_eq!(
            serde_json::to_string(&persist).unwrap(),
            r#"{"action":"allow-persist","scope":"session"}"#
        );

        let parsed: SudoDecision =
            serde_json::from_str(r#"{"action":"deny-persist","scope":"user"}"#).unwrap();
        assert_eq!(
            parsed,
            SudoDecision::DenyPersist {
                scope: SudoPolicyScope::User
            }
        );
    }

    #[test]
    fn decision_is_allow_classifies_correctly() {
        assert!(SudoDecision::Allow.is_allow());
        assert!(
            SudoDecision::AllowPersist {
                scope: SudoPolicyScope::User
            }
            .is_allow()
        );
        assert!(!SudoDecision::Deny.is_allow());
        assert!(
            !SudoDecision::DenyPersist {
                scope: SudoPolicyScope::Session
            }
            .is_allow()
        );
    }

    #[test]
    fn resolve_request_credential_is_optional_and_omitted() {
        let no_cred = ResolveSudoApprovalRequest {
            decision: SudoDecision::Allow,
            credential: None,
        };
        let json = serde_json::to_string(&no_cred).unwrap();
        assert!(!json.contains("credential"), "credential omitted: {json}");

        // Deserialize a body without credential.
        let parsed: ResolveSudoApprovalRequest =
            serde_json::from_str(r#"{"decision":{"action":"allow"}}"#).unwrap();
        assert_eq!(parsed.decision, SudoDecision::Allow);
        assert!(parsed.credential.is_none());
    }

    #[test]
    fn approval_round_trips_camel_case() {
        let approval = SudoApproval {
            id: 7,
            session_id: "sess-1".to_string(),
            requester: SudoRequester {
                uid: Some(1000),
                gid: Some(1000),
                sid: None,
            },
            command: "systemctl restart docker".to_string(),
            reason: Some("docker is dead".to_string()),
            cwd: "/tmp".to_string(),
            run_as: "root".to_string(),
            armed: false,
        };
        let json = serde_json::to_string(&approval).unwrap();
        assert!(json.contains("\"sessionId\""), "{json}");
        assert!(json.contains("\"runAs\""), "{json}");
        let parsed: SudoApproval = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, approval);
    }
}
