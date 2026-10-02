// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `CorrectionPlugin` interface and the host-owned decision pipeline.
//!
//! `specs/Active-Proxy.md` §"Programmable correction interface": "The core
//! exposes one internal asynchronous `CorrectionPlugin` interface to built-in
//! and external adapters. A mutating plugin receives the immutable
//! provider-original item, the current private candidate revision,
//! prior-stage provenance, and explicitly granted context. It returns a typed
//! decision; only the core may apply that decision, authorize the result,
//! update the ledger, register the effective action, and encode
//! provider-shaped bytes." Built-in rules implement [`CorrectionPlugin`]
//! directly; the M4 subprocess adapter and any later Python, JavaScript, Lua,
//! or Wasm adapter implement the same trait, so every plugin goes through the
//! one [`DecisionPipeline`] below.
//!
//! The pipeline runs the configured mutating stages in their explicit total
//! order, strictly sequentially and feed-forward (§"Rule composition"): each
//! stage receives the original and the current private candidate, each
//! valid proposal becomes the next candidate revision, and no stage is rerun.
//! It returns a [`PipelineOutcome`] that still holds the uncommitted
//! transaction; [`crate::ResponseRewriter::settle`] performs the host's final
//! encoding check and the single commit or rollback.
//!
//! Observers, final validators, applicability filters, write-set ownership,
//! stage deadlines and circuit breakers belong to M4 and plug into this
//! pipeline; the pipeline itself reads no clock and performs no I/O.
//! Cancellation is dropping the future returned by
//! [`DecisionPipeline::evaluate`]: the transaction lives inside it, so
//! nothing has been committed and nothing can be released.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use ah_domain_types::active_proxy::FallbackPolicy;

use crate::digest::{DigestKey, ItemDigest};
use crate::encoder::EncodeError;
use crate::item::{ItemIdentity, ItemRef, LogicalItem};
use crate::limits::AssemblyLimits;
use crate::transaction::{
    AppliedRule, CandidateRevision, CandidateSnapshot, CommittedCorrection, ItemTransaction,
    Proposal, ProposalRejection, RuleRevision, StageOrdinal,
};

/// The future a [`CorrectionPlugin`] returns.
pub type PluginFuture<'a> = Pin<Box<dyn Future<Output = StageDecision> + Send + 'a>>;

/// The one internal asynchronous correction interface.
///
/// A plugin never sees provider frames and never writes downstream bytes;
/// it returns a typed [`StageDecision`] that only the pipeline applies.
pub trait CorrectionPlugin: Send + Sync {
    /// Evaluate one complete item at one pipeline stage.
    fn evaluate(&self, request: EvaluationRequest) -> PluginFuture<'_>;
}

/// Everything a stage receives (`item/evaluate`: "the original digest,
/// current candidate revision and digest, pipeline revision, stage ordinal,
/// and already-applied rule revisions").
#[derive(Clone, Debug)]
pub struct EvaluationRequest {
    /// Revision of the compiled pipeline.
    pub pipeline_revision: Arc<str>,
    /// This stage's position in the total order.
    pub stage: StageOrdinal,
    /// The immutable provider-original item.
    pub original: Arc<LogicalItem>,
    /// Digest of the original.
    pub original_digest: ItemDigest,
    /// The current private candidate.
    pub candidate: CandidateSnapshot,
    /// Proposals already applied by earlier stages.
    pub applied: Vec<AppliedRule>,
}

/// A stage's typed result (the `item/evaluate` result vocabulary).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StageDecision {
    /// Valid, or outside the stage's scope.
    Unchanged,
    /// One typed proposal against the current candidate.
    Proposal(Proposal),
    /// The stage explicitly blocks the item.
    Block {
        /// Stable reason code.
        reason: String,
    },
    /// More than one valid repair, or unresolved semantics.
    Ambiguous {
        /// Stable reason code.
        reason: String,
    },
    /// The rule matched but no valid repair exists.
    InvalidUnrepairable {
        /// Stable reason code.
        reason: String,
    },
    /// The plugin failed (crash, timeout, malformed result, …).
    PluginError {
        /// Stable reason code.
        reason: String,
    },
}

/// One mutating stage of the pipeline.
#[derive(Clone)]
pub struct PipelineStage {
    /// The plugin.
    pub plugin: Arc<dyn CorrectionPlugin>,
    /// Rules the stage may name in a proposal.
    pub rules: Vec<RuleRevision>,
    /// What a failure of this stage does to the item.
    pub failure_policy: FallbackPolicy,
}

/// Active Proxy mode of the session (`off` builds no pipeline at all).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PipelineMode {
    /// Evaluate and record proposals; always deliver the original.
    Observe,
    /// Apply corrections; pass ambiguous or failed items through.
    Correct,
    /// Apply corrections; block in-scope items that cannot be corrected.
    Enforce,
}

/// The engine decision vocabulary of `specs/Active-Proxy.md` §"Correction
/// engine", plus the explicit stage block of the `item/evaluate` results.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecisionKind {
    /// Valid or outside rule scope.
    Unchanged,
    /// Observe-mode proposal.
    WouldCorrect,
    /// One or more ordered corrections applied.
    Corrected,
    /// Multiple valid repairs or unresolved semantics.
    Ambiguous,
    /// Rule scope matched but no valid repair exists.
    InvalidUnrepairable,
    /// A stage explicitly blocked the item.
    Blocked,
    /// Plugin, proposal, encoding, or internal failure.
    EngineError,
}

/// What the agent receives for the item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    /// The provider-original bytes.
    Original,
    /// The committed correction in every representation.
    Corrected,
    /// Nothing of the item; its frames stay withheld.
    Blocked,
}

/// What one stage did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StageResult {
    /// No change (including a proposal equal to the candidate).
    Unchanged,
    /// The proposal became a new candidate revision.
    Applied(AppliedRule),
    /// The host rejected the proposal.
    Rejected(ProposalRejection),
    /// The stage blocked the item.
    Blocked {
        /// Stable reason code.
        reason: String,
    },
    /// The stage found the repair ambiguous.
    Ambiguous {
        /// Stable reason code.
        reason: String,
    },
    /// The stage found no valid repair.
    InvalidUnrepairable {
        /// Stable reason code.
        reason: String,
    },
    /// The plugin failed.
    PluginError {
        /// Stable reason code.
        reason: String,
    },
}

/// Audit record of one stage: retained even when the transaction rolls back
/// (§"Rule composition": "Audit records retain every stage and digest even
/// when the transaction rolls back").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageRecord {
    /// Stage position.
    pub stage: StageOrdinal,
    /// Candidate revision the stage evaluated.
    pub input_revision: CandidateRevision,
    /// Digest of that revision.
    pub input_digest: ItemDigest,
    /// Result.
    pub result: StageResult,
}

/// How the pipeline left the item, before the host's final check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Commit the final candidate if it encodes.
    Commit,
    /// Roll back and deliver the original.
    Release(DecisionKind),
    /// Roll back and deliver nothing of the item.
    Block(DecisionKind),
}

/// A failure the host detected at its final check, after every stage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostFailure {
    /// A later provider representation contradicted the completed item.
    RepresentationConflict,
    /// The candidate cannot be carried by the provider representations.
    Unencodable(EncodeError),
}

/// The pipeline's result: the still-uncommitted transaction and every stage
/// record. Only [`crate::ResponseRewriter::settle`] can commit it.
#[derive(Debug)]
pub struct PipelineOutcome {
    pub(crate) transaction: ItemTransaction,
    pub(crate) verdict: Verdict,
    pub(crate) stages: Vec<StageRecord>,
    pub(crate) pipeline_revision: Arc<str>,
    pub(crate) failure_policy: FallbackPolicy,
}

impl PipelineOutcome {
    /// The evaluated item.
    pub fn original(&self) -> &Arc<LogicalItem> {
        self.transaction.original()
    }

    /// Every stage record.
    pub fn stages(&self) -> &[StageRecord] {
        &self.stages
    }
}

/// The final, settled decision of one item: the `ActiveProxyDecision` audit
/// payload of `specs/Active-Proxy.md` §"Audit and observability" minus the
/// session and capture fields that the proxy adds.
#[derive(Clone, Debug, PartialEq)]
pub struct ItemDecision {
    /// Item.
    pub item: ItemRef,
    /// Provider identifiers.
    pub identity: ItemIdentity,
    /// Revision of the compiled pipeline.
    pub pipeline_revision: Arc<str>,
    /// Decision.
    pub kind: DecisionKind,
    /// What was delivered.
    pub disposition: Disposition,
    /// Keyed digest of the provider-original item.
    pub original_digest: ItemDigest,
    /// Keyed digest of the delivered item; `None` when blocked.
    pub delivered_digest: Option<ItemDigest>,
    /// Every stage, including rolled-back ones.
    pub stages: Vec<StageRecord>,
    /// A failure found at the host's final check.
    pub host_failure: Option<HostFailure>,
    /// The committed correction, when the disposition is `Corrected`.
    pub correction: Option<Arc<CommittedCorrection>>,
}

/// How a stage ended the pipeline early.
enum Stop {
    Block,
    Unrepaired(DecisionKind),
    Failure(FallbackPolicy),
}

/// The host-owned decision pipeline.
pub struct DecisionPipeline {
    revision: Arc<str>,
    mode: PipelineMode,
    failure_policy: FallbackPolicy,
    key: DigestKey,
    limits: AssemblyLimits,
    stages: Vec<PipelineStage>,
}

impl DecisionPipeline {
    /// A pipeline over `stages` in their total order. `failure_policy`
    /// governs failures the host detects after the stages (the
    /// `default-failure-policy` of §"Configuration surface").
    pub fn new(
        revision: &str,
        mode: PipelineMode,
        failure_policy: FallbackPolicy,
        key: DigestKey,
        limits: AssemblyLimits,
        stages: Vec<PipelineStage>,
    ) -> Self {
        Self {
            revision: Arc::from(revision),
            mode,
            failure_policy,
            key,
            limits,
            stages,
        }
    }

    /// Run every stage once, in order, over one complete item.
    pub async fn evaluate(&self, original: Arc<LogicalItem>) -> PipelineOutcome {
        let mut transaction = ItemTransaction::begin(original, self.key.clone(), self.limits);
        let mut stages = Vec::new();
        let mut stop = None;
        for (index, stage) in self.stages.iter().enumerate() {
            let ordinal = StageOrdinal(u32::try_from(index).unwrap_or(u32::MAX));
            let input = transaction.candidate().clone();
            let request = EvaluationRequest {
                pipeline_revision: self.revision.clone(),
                stage: ordinal,
                original: transaction.original().clone(),
                original_digest: transaction.original_digest(),
                candidate: input.clone(),
                applied: transaction.applied().to_vec(),
            };
            let decision = stage.plugin.evaluate(request).await;
            let (result, ended) = match decision {
                StageDecision::Unchanged => (StageResult::Unchanged, None),
                StageDecision::Proposal(proposal) => {
                    match transaction.apply(ordinal, &stage.rules, proposal) {
                        Ok(Some(applied)) => (StageResult::Applied(applied), None),
                        Ok(None) => (StageResult::Unchanged, None),
                        Err(rejection) => (
                            StageResult::Rejected(rejection),
                            Some(Stop::Failure(stage.failure_policy)),
                        ),
                    }
                }
                StageDecision::Block { reason } => {
                    (StageResult::Blocked { reason }, Some(Stop::Block))
                }
                StageDecision::Ambiguous { reason } => (
                    StageResult::Ambiguous { reason },
                    Some(Stop::Unrepaired(DecisionKind::Ambiguous)),
                ),
                StageDecision::InvalidUnrepairable { reason } => (
                    StageResult::InvalidUnrepairable { reason },
                    Some(Stop::Unrepaired(DecisionKind::InvalidUnrepairable)),
                ),
                StageDecision::PluginError { reason } => (
                    StageResult::PluginError { reason },
                    Some(Stop::Failure(stage.failure_policy)),
                ),
            };
            stages.push(StageRecord {
                stage: ordinal,
                input_revision: input.revision,
                input_digest: input.digest,
                result,
            });
            if ended.is_some() {
                stop = ended;
                break;
            }
        }
        let verdict = self.verdict(stop, transaction.is_modified());
        PipelineOutcome {
            transaction,
            verdict,
            stages,
            pipeline_revision: self.revision.clone(),
            failure_policy: self.failure_policy,
        }
    }

    /// Map how the stages ended onto a verdict for the session mode.
    ///
    /// * An item that went through every stage commits when a stage changed
    ///   it (`observe` only records it as `would_correct`).
    /// * "More than one repair means the item is ambiguous and MUST NOT be
    ///   silently changed", and "zero repairs means pass or block according
    ///   to policy" (§"One unambiguous repair"): either rolls back every
    ///   candidate; `enforce` blocks the item (§"Modes and failure
    ///   behavior").
    /// * A failure rolls back every candidate and follows the failing
    ///   stage's policy (§"Capability and failure boundary").
    /// * An explicit block withholds the item except in `observe`, which
    ///   always forwards the original.
    fn verdict(&self, stop: Option<Stop>, modified: bool) -> Verdict {
        let observe = self.mode == PipelineMode::Observe;
        match stop {
            None if !modified => Verdict::Release(DecisionKind::Unchanged),
            None if observe => Verdict::Release(DecisionKind::WouldCorrect),
            None => Verdict::Commit,
            Some(Stop::Block) if observe => Verdict::Release(DecisionKind::Blocked),
            Some(Stop::Block) => Verdict::Block(DecisionKind::Blocked),
            Some(Stop::Unrepaired(kind)) if self.mode == PipelineMode::Enforce => {
                Verdict::Block(kind)
            }
            Some(Stop::Unrepaired(kind)) => Verdict::Release(kind),
            Some(Stop::Failure(FallbackPolicy::Block)) if !observe => {
                Verdict::Block(DecisionKind::EngineError)
            }
            Some(Stop::Failure(_)) => Verdict::Release(DecisionKind::EngineError),
        }
    }
}
