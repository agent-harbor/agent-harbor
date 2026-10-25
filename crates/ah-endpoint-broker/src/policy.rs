// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-operation decision every inspecting broker makes: the read-only
//! guard first, then the allowlist, then (for `allow-dynamic`) a human.
//!
//! The order matters. `read-only` is a guard no approval lifts: an operation
//! the broker cannot show to be read-only is refused on a read-only
//! endpoint, so a human approving a request cannot turn a read-only endpoint
//! into a writable one by accident. An operation the broker could not parse
//! at all, or that it refuses outright (several statements in one message, a
//! side-effecting function), is refused the same way: the approval surface
//! would be asked to judge something the broker itself does not understand.

use std::collections::HashSet;
use std::sync::Mutex;

use ah_config_types::data_sources::{EndpointSource, OperationPattern};

use crate::gate::{ApprovalOutcome, ApprovalRequest, SessionGate};

/// What the protocol broker made of one operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Classification {
    /// Provably read-only (as far as the protocol shows).
    ReadOnly,
    /// The protocol does not show whether the operation writes (a gRPC
    /// call): only the allowlist or a human admits it, read-only or not.
    Opaque,
    /// May write or change state; `reason` is a stable code.
    MayWrite {
        reason: &'static str,
        detail: String,
    },
    /// Refused whatever the configuration says (unparsable, several
    /// statements, a side-effecting function, a protocol feature the broker
    /// does not relay).
    Refused {
        reason: &'static str,
        detail: String,
    },
}

/// An operation with its canonical text (what the allowlist matches and an
/// approver sees) and its shape (what the audit records).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operation {
    pub canonical: String,
    pub shape: String,
    pub classification: Classification,
}

/// The broker's verdict on one operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Admit {
        reason: &'static str,
        approval: Option<ApprovalOutcome>,
    },
    Refuse {
        reason: &'static str,
        /// What the agent is told.
        message: String,
        approval: Option<ApprovalOutcome>,
    },
}

impl Verdict {
    pub fn is_admitted(&self) -> bool {
        matches!(self, Self::Admit { .. })
    }

    pub fn reason(&self) -> &'static str {
        match self {
            Self::Admit { reason, .. } | Self::Refuse { reason, .. } => reason,
        }
    }

    pub fn approval(&self) -> Option<ApprovalOutcome> {
        match self {
            Self::Admit { approval, .. } | Self::Refuse { approval, .. } => *approval,
        }
    }
}

/// An endpoint's operation policy, with the operations a human approved for
/// the rest of the session.
#[derive(Debug)]
pub struct OperationPolicy {
    source: String,
    protocol: &'static str,
    read_only: bool,
    patterns: Vec<OperationPattern>,
    allow_dynamic: bool,
    ignore_ascii_case: bool,
    approved_for_session: Mutex<HashSet<String>>,
}

impl OperationPolicy {
    /// The policy of `endpoint`; SQL operations match their allowlist
    /// without regard to ASCII case (`ignore_ascii_case`), HTTP and gRPC
    /// operations exactly.
    pub fn new(endpoint: &EndpointSource, ignore_ascii_case: bool) -> Self {
        Self {
            source: endpoint.source.clone(),
            protocol: endpoint.protocol.as_str(),
            read_only: endpoint.read_only,
            patterns: endpoint.allowed_operations.clone(),
            allow_dynamic: endpoint.allow_dynamic,
            ignore_ascii_case,
            approved_for_session: Mutex::new(HashSet::new()),
        }
    }

    /// Whether the endpoint refuses operations that may write.
    pub fn read_only(&self) -> bool {
        self.read_only
    }

    /// Whether `canonical` matches an allowed operation.
    pub fn allowlisted(&self, canonical: &str) -> bool {
        self.patterns
            .iter()
            .any(|pattern| pattern.matches(canonical, self.ignore_ascii_case))
    }

    fn approved_before(&self, canonical: &str) -> bool {
        self.approved_for_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(canonical)
    }

    /// Decide `operation`, asking `gate` for approval when the endpoint
    /// allows dynamic requests and the operation is otherwise admissible.
    pub async fn decide(&self, operation: &Operation, gate: &dyn SessionGate) -> Verdict {
        match &operation.classification {
            Classification::Refused { reason, detail } => {
                return Verdict::Refuse {
                    reason,
                    message: detail.clone(),
                    approval: None,
                };
            }
            Classification::MayWrite { reason, detail } if self.read_only => {
                return Verdict::Refuse {
                    reason,
                    message: format!("the endpoint is read-only: {detail}"),
                    approval: None,
                };
            }
            Classification::MayWrite { .. } | Classification::ReadOnly | Classification::Opaque => {
            }
        }
        if self.allowlisted(&operation.canonical) {
            return Verdict::Admit {
                reason: "allowlisted",
                approval: None,
            };
        }
        if self.approved_before(&operation.canonical) {
            return Verdict::Admit {
                reason: "approved-for-session",
                approval: None,
            };
        }
        if !self.allow_dynamic {
            return Verdict::Refuse {
                reason: "not-allowlisted",
                message: "the operation is not in the endpoint's allowed-operations, and the \
                          endpoint does not allow dynamic requests"
                    .to_string(),
                approval: None,
            };
        }
        let request = ApprovalRequest {
            source: self.source.clone(),
            protocol: self.protocol,
            operation: operation.canonical.clone(),
            read_only: operation.classification == Classification::ReadOnly,
        };
        let outcome = gate.approve(&request).await;
        match outcome {
            ApprovalOutcome::Approved { for_session } => {
                if for_session {
                    self.approved_for_session
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(operation.canonical.clone());
                }
                Verdict::Admit {
                    reason: "approved",
                    approval: Some(outcome),
                }
            }
            ApprovalOutcome::Denied => Verdict::Refuse {
                reason: "approval-denied",
                message: "a human denied the operation".to_string(),
                approval: Some(outcome),
            },
            ApprovalOutcome::TimedOut => Verdict::Refuse {
                reason: "approval-timed-out",
                message: "nobody approved the operation in time, so it was refused".to_string(),
                approval: Some(outcome),
            },
            ApprovalOutcome::Unavailable => Verdict::Refuse {
                reason: "approval-unavailable",
                message: "the operation needs approval, and the approval surface could not be \
                          reached, so it was refused"
                    .to_string(),
                approval: Some(outcome),
            },
        }
    }
}
