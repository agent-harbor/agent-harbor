// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for the F.4 session lifecycle crate.

use ah_domain_types::delegated_agent::SessionState;
use thiserror::Error;

/// All failures from the session-manager surface.
#[derive(Debug, Error)]
pub enum SessionError {
    /// The agent referenced by `get_or_create_session` is not in the
    /// store (or belongs to a different tenant).
    #[error("delegated agent not found")]
    AgentNotFound,

    /// The workspace template referenced by the agent is not in the
    /// store.  Surfaced as a 500-class error on the REST surface
    /// because it indicates a stale agent record.
    #[error("workspace template {template_id:?} not found in tenant")]
    TemplateNotFound {
        /// The missing template id.
        template_id: String,
    },

    /// The agent already has `session_max_concurrent` sessions
    /// running.  The caller decides whether to queue the inbound or
    /// reject it.
    #[error("agent {delegated_agent_id} at session_max_concurrent cap of {cap}")]
    AtMaxConcurrent {
        /// The agent id at cap.
        delegated_agent_id: String,
        /// The agent's `session_max_concurrent`.
        cap: u32,
    },

    /// Materialization failed; the partially-created workspace tree
    /// is cleaned up before returning this error.
    #[error("workspace materialization failed: {0}")]
    Materialize(String),

    /// The sandbox provisioner failed.
    #[error("sandbox provisioner failed: {0}")]
    Sandbox(String),

    /// Persistence failed.
    #[error("store error: {0}")]
    Store(String),

    /// The state machine rejected the requested transition.
    #[error("invalid state transition: {from:?} -> {to:?}")]
    InvalidStateTransition {
        /// Current state.
        from: SessionState,
        /// Requested next state.
        to: SessionState,
    },

    /// The session referenced by the operation is not in the store.
    #[error("session {session_id} not found")]
    SessionNotFound {
        /// The missing session id.
        session_id: String,
    },

    /// Assembling the trusted system prompt failed (e.g. reading
    /// `AGENTS.md` from the materialized workspace returned an I/O
    /// error that was not "file not found").
    #[error("system prompt assembly failed: {0}")]
    SystemPrompt(String),

    /// Admission refused the session's execution contract (a workspace that
    /// is not the agent's team's, a sandbox profile the catalog does not
    /// know, a grant that no longer holds). Nothing was materialized.
    #[error("the session was not admitted: {0}")]
    Admission(String),
}

/// Why a session was terminated.  Recorded by the session manager
/// (the audit-log integration ships in F.12; for now the reason is
/// captured in tracing metadata).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminationReason {
    /// The reaper terminated the session because `expires_at` had
    /// passed.
    TtlExpired,
    /// An operator paused the session (e.g. via the REST surface
    /// `POST /api/v1/delegated-agents/{id}/sessions/{sid}/terminate`).
    OperatorPaused,
    /// An operator explicitly requested termination through the F.4
    /// REST surface.  Distinct from `OperatorPaused` so the audit
    /// log can distinguish "soft pause" from "explicit teardown" once
    /// F.12 wires the audit-log integration.
    OperatorRequested {
        /// Free-form reason supplied by the operator (audit-log only).
        reason: Option<String>,
    },
    /// The owning agent was revoked (status flipped to Revoked).
    AgentRevoked,
    /// The session hit its `session_max_messages` cap.
    MaxMessagesReached,
    /// A runtime failure terminated the session.
    Failed(String),
}

impl TerminationReason {
    /// Stable on-disk tag.
    pub fn as_tag(&self) -> &'static str {
        match self {
            TerminationReason::TtlExpired => "ttl_expired",
            TerminationReason::OperatorPaused => "operator_paused",
            TerminationReason::OperatorRequested { .. } => "operator_requested",
            TerminationReason::AgentRevoked => "agent_revoked",
            TerminationReason::MaxMessagesReached => "max_messages_reached",
            TerminationReason::Failed(_) => "failed",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `as_tag` is the stable on-disk tag of each termination reason
    /// (`max_messages_reached` is also the tag the spec's session-lock
    /// section names); payload-carrying variants tag the same whatever
    /// they carry.
    #[test]
    fn termination_reason_tags_are_the_stable_on_disk_tags() {
        let cases = [
            (TerminationReason::TtlExpired, "ttl_expired"),
            (TerminationReason::OperatorPaused, "operator_paused"),
            (
                TerminationReason::OperatorRequested {
                    reason: Some("maintenance window".into()),
                },
                "operator_requested",
            ),
            (
                TerminationReason::OperatorRequested { reason: None },
                "operator_requested",
            ),
            (TerminationReason::AgentRevoked, "agent_revoked"),
            (
                TerminationReason::MaxMessagesReached,
                "max_messages_reached",
            ),
            (TerminationReason::Failed("sandbox died".into()), "failed"),
        ];
        for (reason, tag) in cases {
            assert_eq!(reason.as_tag(), tag, "tag of {reason:?}");
        }
    }
}
