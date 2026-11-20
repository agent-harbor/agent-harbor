// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Capability-specific completion (Agent Session Supervision §8, SS-2).
//!
//! A classification path (the REST server's ACP bridge, the daemon's
//! recorder) observes the end of an execution or of a turn as a
//! [`TerminalObservation`]. Whether that observation may close the session's
//! obligation is decided here, against the [`CompletionPredicate`] of the
//! capability revision the obligation recorded, and nowhere else:
//!
//! - a process exit (status zero included), a closed PTY, the end of a
//!   recorder's stream, a lost recorder, a daemon restart and a turn end are
//!   never completion, whatever the capability says
//!   ([`CompletionRefusal::NotCompletionEvidence`]);
//! - a [`CompletionProof`] completes only when its kind is one the selected
//!   revision accepts, and only when that revision is known: an unknown
//!   revision accepts no proof ([`CompletionRefusal::CapabilityUnresolved`]);
//! - an authorized terminal action (cancellation, abandonment, deletion)
//!   closes the obligation by SS-2 items 2 and 3, independently of what the
//!   agent integration can prove; every registry entry declares
//!   [`CompletionProofKind::AuthorizedTerminalDecision`] to say so.
//!
//! The verdict is what a terminal commit records as
//! `CompletionAcceptance::capability_accepts_proof`; the other checks of §8
//! (same session and epoch, no newer claim, durable writes, fenced
//! publishers) belong to that commit.

use ah_domain_types::CompletionProof;
use ah_domain_types::session_supervision::{
    RecoveryEvidence, RecoveryEvidenceError, TerminalObservation,
};
use serde::{Deserialize, Serialize};

use crate::capability::{CompletionPredicate, CompletionProofKind, RecoveryCapability};
use crate::registry::Registry;

/// The [`CompletionProofKind`] a proof is.
pub fn completion_proof_kind(proof: &CompletionProof) -> CompletionProofKind {
    match proof {
        CompletionProof::ProtocolTerminal { .. } => CompletionProofKind::ProtocolTerminal,
        CompletionProof::ProviderTerminalJob { .. } => CompletionProofKind::ProviderTerminalJob,
        CompletionProof::NativeFinalResult { .. } => CompletionProofKind::NativeFinalResult,
    }
}

impl CompletionPredicate {
    /// Whether this predicate accepts proofs of `kind`.
    pub fn accepts(&self, kind: CompletionProofKind) -> bool {
        self.accepted_proofs.contains(&kind)
    }
}

/// Why an observation does not complete the session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "refusal", rename_all = "snake_case")]
pub enum CompletionRefusal {
    /// The observation is of the execution or a turn, not a terminal fact
    /// (SS-2: never sufficient by itself).
    NotCompletionEvidence { observation: String },
    /// The selected revision does not accept proofs of this kind.
    ProofKindNotAccepted {
        kind: CompletionProofKind,
        capability_revision: String,
    },
    /// The obligation's recorded revision is no entry of the registry, so no
    /// proof kind is known to be accepted.
    CapabilityUnresolved { capability_revision: String },
    /// The proof or action lacks a field its validation requires.
    InvalidEvidence { reason: String },
}

/// The decision on one [`TerminalObservation`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verdict", rename_all = "snake_case")]
pub enum CompletionVerdict {
    /// The observation may be committed as the session's terminal fact.
    Accepted {
        kind: CompletionProofKind,
        capability_revision: String,
    },
    Refused {
        refusal: CompletionRefusal,
    },
}

impl CompletionVerdict {
    /// Whether the obligation may close on this observation.
    pub fn is_accepted(&self) -> bool {
        matches!(self, Self::Accepted { .. })
    }
}

fn refused(refusal: CompletionRefusal) -> CompletionVerdict {
    CompletionVerdict::Refused { refusal }
}

fn invalid(error: RecoveryEvidenceError) -> CompletionVerdict {
    refused(CompletionRefusal::InvalidEvidence {
        reason: error.to_string(),
    })
}

/// The candidate kind of `observation`, after validating it; `Err` with the
/// verdict when it is no candidate at all.
fn candidate_kind(
    observation: &TerminalObservation,
) -> Result<CompletionProofKind, CompletionVerdict> {
    match observation {
        TerminalObservation::CompletionProof { proof } => {
            observation.recovery_evidence().map_err(invalid)?;
            Ok(completion_proof_kind(proof))
        }
        TerminalObservation::AuthorizedTerminalAction { .. } => {
            observation.recovery_evidence().map_err(invalid)?;
            Ok(CompletionProofKind::AuthorizedTerminalDecision)
        }
        TerminalObservation::ProcessExited { .. }
        | TerminalObservation::PtyClosed { .. }
        | TerminalObservation::RecorderEndOfStream
        | TerminalObservation::RecorderDisconnected
        | TerminalObservation::DaemonRestarted
        | TerminalObservation::TurnEnded { .. } => {
            Err(refused(CompletionRefusal::NotCompletionEvidence {
                observation: observation.kind_name().to_string(),
            }))
        }
    }
}

impl RecoveryCapability {
    /// Decide whether `observation` completes a session supervised under
    /// this revision (§8: "the proof type is allowed by the selected
    /// capability revision").
    pub fn evaluate_completion(&self, observation: &TerminalObservation) -> CompletionVerdict {
        let kind = match candidate_kind(observation) {
            Ok(kind) => kind,
            Err(verdict) => return verdict,
        };
        let capability_revision = self.revision_id();
        if self.completion.accepts(kind) {
            CompletionVerdict::Accepted {
                kind,
                capability_revision,
            }
        } else {
            refused(CompletionRefusal::ProofKindNotAccepted {
                kind,
                capability_revision,
            })
        }
    }
}

impl Registry {
    /// The entry whose revision id is exactly `revision_id`.
    pub fn entry_by_revision(&self, revision_id: &str) -> Option<&RecoveryCapability> {
        self.entries().iter().find(|entry| entry.revision_id() == revision_id)
    }
}

/// The end of one supervised execution as a classification path judged it:
/// what it observed, whether that may close the obligation, and the §5
/// evidence the supervisor recovers from when it may not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SupervisedExecutionEnd {
    /// The revision the obligation recorded.
    pub capability_revision: String,
    pub observation: TerminalObservation,
    pub verdict: CompletionVerdict,
    /// `None` only when the observation itself is invalid.
    pub evidence: Option<RecoveryEvidence>,
}

impl SupervisedExecutionEnd {
    /// Whether the obligation may close on this end. `false` leaves it open
    /// (SS-2, SS-6).
    pub fn obligation_may_close(&self) -> bool {
        self.verdict.is_accepted()
    }
}

/// Judge `observation` for a session whose obligation recorded
/// `capability_revision`, resolved against `registry`.
///
/// An unresolved revision accepts no completion proof, but an authorized
/// terminal action still closes the obligation (SS-2 items 2 and 3 do not
/// depend on the integration).
pub fn judge_execution_end(
    registry: &Registry,
    capability_revision: &str,
    observation: TerminalObservation,
) -> SupervisedExecutionEnd {
    let verdict = match registry.entry_by_revision(capability_revision) {
        Some(capability) => capability.evaluate_completion(&observation),
        None => match candidate_kind(&observation) {
            Ok(CompletionProofKind::AuthorizedTerminalDecision) => CompletionVerdict::Accepted {
                kind: CompletionProofKind::AuthorizedTerminalDecision,
                capability_revision: capability_revision.to_string(),
            },
            Ok(_) => refused(CompletionRefusal::CapabilityUnresolved {
                capability_revision: capability_revision.to_string(),
            }),
            Err(verdict) => verdict,
        },
    };
    SupervisedExecutionEnd {
        capability_revision: capability_revision.to_string(),
        evidence: observation.recovery_evidence().ok(),
        observation,
        verdict,
    }
}
