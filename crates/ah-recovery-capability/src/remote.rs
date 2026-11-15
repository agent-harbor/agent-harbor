// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recovery decision of remote and attach-only strategies
//! (`specs/Agent-Session-Supervision.md` §6, SS-9).
//!
//! An Amp server thread, an ACP adapter session, a GUI conversation and a
//! cloud job are held by someone other than the supervised process tree, so
//! recovery cannot decide from local evidence alone. It first queries the
//! authoritative remote state for the exact identity the launch recorded, and
//! then
//!
//! - attaches to that identity when the state is active;
//! - continues that same identity when it awaits input, only where the entry
//!   is `Supported` and is no attach-only strategy;
//! - refuses, with a typed [`Refusal`], when the state is terminal, not
//!   found, ambiguous, unsupported or the query failed.
//!
//! It never creates a new remote thread, session or job in place of the
//! recorded one. That is structural: [`RemoteAction`] has no variant that
//! creates anything, [`RemoteStateQuery`] has no method that does, and a
//! [`RemoteRecovery`] can only be built here, from the recorded identity, so
//! the id it names is always the recorded one.
//!
//! The decision promises supervision only for a `Supported` entry (SS-7).
//! It may say that attaching to an active job of an `Unproven` entry is the
//! correct action, and then [`RemoteRecovery::supervision`] names the
//! refusal that keeps it unpromised.
//!
//! Production implementations of [`RemoteStateQuery`] (an Amp thread-status
//! client, a cloud provider client, an ACP session query) do not exist yet;
//! the tests drive the decision through scripted providers.

use ah_domain_types::WakeBehavior;
use serde::Serialize;

use crate::capability::{IdentityKind, Operation, RecoveryCapability, TestDisposition};
use crate::key::Backend;
use crate::registry::Refusal;

/// Whether `entry` is a remote or attach-only strategy (SS-9): its durable
/// identity is a server-held thread (Amp), or it is reached through an ACP
/// adapter, a GUI application or a cloud provider.
pub fn is_remote_strategy(entry: &RecoveryCapability) -> bool {
    entry.identity.kind == IdentityKind::ServerThread
        || matches!(
            entry.key.backend,
            Backend::AcpAdapter | Backend::Gui | Backend::Cloud
        )
}

/// The exact identity a launch recorded for its remote thread, session or
/// job: the entry's identity kind and the provider's own id, compared
/// byte for byte.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecordedRemoteIdentity {
    /// The kind of identity the launch recorded.
    pub kind: IdentityKind,
    /// The provider's id, exactly as recorded.
    pub id: String,
}

/// What a query of the authoritative remote state reported for a recorded
/// identity. A state that names an id carries the id the provider reported,
/// which must equal the recorded one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RemoteStateReport {
    /// The thread, session or job is running.
    Active { id: String },
    /// It is idle and awaits input.
    AwaitingInput { id: String },
    /// It ended (completed, failed or cancelled at the provider).
    Terminal { id: String },
    /// The provider has no such id.
    NotFound,
    /// More than one candidate matches the recorded identity.
    Ambiguous { candidates: Vec<String> },
    /// The provider cannot report this state.
    Unsupported { reason: String },
    /// The query failed (network, authentication, malformed answer).
    QueryFailed { reason: String },
}

/// The query of a provider's authoritative state. It has no operation that
/// creates a thread, session or job: recovery of a remote strategy only
/// reads the state of the recorded identity.
pub trait RemoteStateQuery {
    /// The provider's state of `identity` for `entry`.
    fn query_state(
        &self,
        entry: &RecoveryCapability,
        identity: &RecordedRemoteIdentity,
    ) -> RemoteStateReport;
}

/// What recovery does with the recorded identity. There is no variant that
/// creates a new thread, session or job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteAction {
    /// Reconnect to the running thread, session or job.
    Attach,
    /// Continue the same thread or session, which awaits input.
    ContinueSame,
}

/// Whether recovery of the decision promises supervision (SS-7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "supervision", rename_all = "snake_case")]
pub enum RemoteSupervision {
    /// The entry is `Supported` by `evidence_test`.
    Promised { evidence_test: String },
    /// The entry is not `Supported`; `refusal` says why nothing is promised.
    NotPromised { refusal: Refusal },
}

/// A remote recovery decision: the action, on exactly the recorded id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RemoteRecovery {
    action: RemoteAction,
    id: String,
    supervision: RemoteSupervision,
}

impl RemoteRecovery {
    /// What recovery does.
    pub fn action(&self) -> RemoteAction {
        self.action
    }

    /// The id it does it to: always the recorded identity's id.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Whether supervision is promised.
    pub fn supervision(&self) -> &RemoteSupervision {
        &self.supervision
    }

    /// Whether supervision is promised ([`RemoteSupervision::Promised`]).
    pub fn supervision_promised(&self) -> bool {
        matches!(self.supervision, RemoteSupervision::Promised { .. })
    }
}

/// Recover a remote strategy: check the recorded identity against `entry`,
/// query `provider` once for it, and decide ([`decide_remote_recovery`]).
/// Nothing is queried when the entry is no remote strategy or the identity
/// cannot name its thread, session or job.
pub fn recover_remote(
    entry: &RecoveryCapability,
    identity: &RecordedRemoteIdentity,
    provider: &impl RemoteStateQuery,
) -> Result<RemoteRecovery, Refusal> {
    check_identity(entry, identity)?;
    let report = provider.query_state(entry, identity);
    decide_remote_recovery(entry, identity, &report)
}

/// The decision for `report`, the provider's state of the recorded
/// `identity` of `entry` (module documentation). Pure: it reads only its
/// inputs.
pub fn decide_remote_recovery(
    entry: &RecoveryCapability,
    identity: &RecordedRemoteIdentity,
    report: &RemoteStateReport,
) -> Result<RemoteRecovery, Refusal> {
    check_identity(entry, identity)?;
    let key = entry.key.to_string();
    let id = identity.id.clone();
    // A state that names an id must name the recorded one, byte for byte.
    let exact = |reported: &str| -> Result<(), Refusal> {
        if reported == identity.id {
            Ok(())
        } else {
            Err(Refusal::RemoteStateAmbiguous {
                key: key.clone(),
                id: id.clone(),
                detail: format!("the provider reported {reported:?}, not the recorded id"),
            })
        }
    };
    let action = match report {
        RemoteStateReport::Active { id: reported } => {
            exact(reported)?;
            RemoteAction::Attach
        }
        RemoteStateReport::AwaitingInput { id: reported } => {
            exact(reported)?;
            if let Some(reason) = continuation_barrier(entry) {
                return Err(Refusal::RemoteContinuationUnsupported { key, id, reason });
            }
            RemoteAction::ContinueSame
        }
        RemoteStateReport::Terminal { id: reported } => {
            exact(reported)?;
            return Err(Refusal::RemoteStateTerminal { key, id });
        }
        RemoteStateReport::NotFound => return Err(Refusal::RemoteIdentityNotFound { key, id }),
        RemoteStateReport::Ambiguous { candidates } => {
            return Err(Refusal::RemoteStateAmbiguous {
                key,
                id,
                detail: format!("{} candidates match: {candidates:?}", candidates.len()),
            });
        }
        RemoteStateReport::Unsupported { reason } => {
            return Err(Refusal::RemoteQueryUnsupported {
                key,
                reason: reason.clone(),
            });
        }
        RemoteStateReport::QueryFailed { reason } => {
            return Err(Refusal::RemoteQueryFailed {
                key,
                reason: reason.clone(),
            });
        }
    };
    Ok(RemoteRecovery {
        action,
        id,
        supervision: supervision_of(entry),
    })
}

/// The entry must be a remote strategy, and the recorded identity of its
/// identity kind and non-empty.
fn check_identity(
    entry: &RecoveryCapability,
    identity: &RecordedRemoteIdentity,
) -> Result<(), Refusal> {
    if !is_remote_strategy(entry) {
        return Err(Refusal::NotRemoteStrategy {
            key: entry.key.to_string(),
        });
    }
    if identity.kind != entry.identity.kind {
        return Err(Refusal::RemoteIdentityKindMismatch {
            key: entry.key.to_string(),
            expected: entry.identity.kind,
            recorded: identity.kind,
        });
    }
    if identity.id.is_empty() {
        return Err(Refusal::RecordIncomplete {
            field: "remote identity".to_string(),
        });
    }
    Ok(())
}

/// Why `entry` does not continue a thread or session that awaits input, or
/// `None` when it does: it must be `Supported`, no attach-only strategy, and
/// declare its resume operation.
fn continuation_barrier(entry: &RecoveryCapability) -> Option<String> {
    if entry.wake == WakeBehavior::AttachOnly {
        return Some("the entry is attach-only".to_string());
    }
    if !entry.supervision_promised() {
        return Some(format!(
            "the entry is not Supported: {:?}",
            entry.disposition
        ));
    }
    match &entry.operations.resume {
        Operation::Launch { .. } | Operation::Protocol { .. } => None,
        Operation::Unsupported { reason } | Operation::Undeclared { reason } => {
            Some(format!("the entry declares no resume operation: {reason}"))
        }
    }
}

/// The supervision a decision for `entry` promises (SS-7).
fn supervision_of(entry: &RecoveryCapability) -> RemoteSupervision {
    match &entry.disposition {
        TestDisposition::Supported { evidence_test } if entry.supervision_promised() => {
            RemoteSupervision::Promised {
                evidence_test: evidence_test.clone(),
            }
        }
        disposition => RemoteSupervision::NotPromised {
            refusal: Refusal::NotSupported {
                key: entry.key.to_string(),
                disposition: disposition.clone(),
            },
        },
    }
}
