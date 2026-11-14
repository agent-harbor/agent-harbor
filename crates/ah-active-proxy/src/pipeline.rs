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
//!
//! Cancellation (M2c). [`DecisionPipeline::evaluate_cancellable`] races every
//! await point against the response's [`CancelSignal`]: before a stage is
//! started, and on every poll of the stage's pending future, the signal is
//! checked first. When it fired, the in-flight stage future is dropped, its
//! plugin receives one [`CorrectionPlugin::cancel`] notification (the
//! in-process form of `item/cancel`, `specs/Active-Proxy.md` §"V1 subprocess
//! model"), no later stage runs, and the outcome carries the cause. The
//! transaction lives inside the future and is never committed there, so a
//! cancellation can only roll back: an upstream cancellation follows the
//! interrupted stage's failure policy (ADR "Composition and failure
//! consequences": cancellation "rolls back the entire item or blocks it
//! under an explicitly authorized policy"), and a downstream disconnect
//! discards the item, because nobody is left to receive it. Dropping the
//! evaluation future itself is still a valid cancellation: the in-flight
//! stage is dropped with it and its plugin is notified the same way.

use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;

use ah_domain_types::active_proxy::FallbackPolicy;

use crate::cancel::CancelSignal;
use crate::digest::{DigestKey, ItemDigest};
use crate::encoder::EncodeError;
use crate::event::AbortCause;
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

    /// `item/cancel`: best-effort notification that an evaluation this
    /// plugin was asked for was abandoned before its decision was used. It
    /// is sent exactly once per abandoned request, after the request's
    /// future was dropped, so the plugin can stop its work; it must not
    /// block. The default ignores it (an in-process rule has nothing left
    /// running once its future is dropped).
    fn cancel(&self, notice: &CancelNotice) {
        let _ = notice;
    }
}

/// The `item/cancel` notification: which request was abandoned, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CancelNotice {
    /// Revision of the compiled pipeline.
    pub pipeline_revision: Arc<str>,
    /// The abandoned stage.
    pub stage: StageOrdinal,
    /// Digest of the provider-original item.
    pub original_digest: ItemDigest,
    /// Candidate revision the stage was evaluating.
    pub input_revision: CandidateRevision,
    /// Digest of that revision.
    pub input_digest: ItemDigest,
    /// Why: the response's cancellation cause, or `None` when the host
    /// dropped the evaluation without firing the signal.
    pub cause: Option<AbortCause>,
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
    /// Nothing of the item: the downstream connection closed, so its frames
    /// were discarded.
    Discarded,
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
    /// The response was cancelled while the stage was evaluating; its
    /// decision was never used.
    Cancelled {
        /// Cancellation cause.
        cause: AbortCause,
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
    /// Roll back: the downstream connection closed, so nothing of the
    /// response can be delivered any more.
    Discard,
}

/// A failure the host detected at its final check, after every stage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostFailure {
    /// A later provider representation contradicted the completed item.
    RepresentationConflict,
    /// The candidate cannot be carried by the provider representations.
    Unencodable(EncodeError),
    /// The response was cancelled before the item's decision was delivered.
    Cancelled(AbortCause),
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
    pub(crate) cancelled: Option<AbortCause>,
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

    /// The cancellation that ended the evaluation, if any.
    pub fn cancelled(&self) -> Option<AbortCause> {
        self.cancelled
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
    /// The response was cancelled; an upstream cancellation follows the
    /// failure policy of the interrupted stage (or the pipeline's own, when
    /// no stage was in flight).
    Cancelled(AbortCause, FallbackPolicy),
}

/// The plugin of a stage whose `evaluate` was called and whose decision has
/// not been used yet. Dropped while armed — on cancellation, or because the
/// whole evaluation future was dropped — it sends the plugin its one
/// `item/cancel` notice. It is declared before the stage's future, so the
/// future is always dropped first.
struct InFlight<'a> {
    plugin: &'a dyn CorrectionPlugin,
    notice: Option<CancelNotice>,
    signal: Option<&'a CancelSignal>,
}

impl InFlight<'_> {
    /// The decision was used: no notice.
    fn disarm(&mut self) {
        self.notice = None;
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        if let Some(mut notice) = self.notice.take() {
            notice.cause = self.signal.and_then(CancelSignal::cause);
            self.plugin.cancel(&notice);
        }
    }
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
        self.run(original, None).await
    }

    /// [`DecisionPipeline::evaluate`], cancelled by `signal`: the signal is
    /// checked before each stage starts and on every poll of a pending
    /// stage, ahead of the stage itself. Once it fired, the in-flight stage
    /// future is dropped, its plugin is notified, no later stage runs, and
    /// the outcome records a [`StageResult::Cancelled`] stage (when one was
    /// in flight) and the cause.
    pub async fn evaluate_cancellable(
        &self,
        original: Arc<LogicalItem>,
        signal: &CancelSignal,
    ) -> PipelineOutcome {
        self.run(original, Some(signal)).await
    }

    async fn run(
        &self,
        original: Arc<LogicalItem>,
        signal: Option<&CancelSignal>,
    ) -> PipelineOutcome {
        let mut transaction = ItemTransaction::begin(original, self.key.clone(), self.limits);
        let mut stages = Vec::new();
        let mut stop = None;
        let mut watch = signal.map(CancelSignal::watch);
        for (index, stage) in self.stages.iter().enumerate() {
            let ordinal = StageOrdinal(u32::try_from(index).unwrap_or(u32::MAX));
            // Await point: before the stage starts. A cancelled response
            // starts no further stage.
            if let Some(cause) = watch.as_ref().and_then(|watch| watch.cause()) {
                stop = Some(Stop::Cancelled(cause, self.failure_policy));
                break;
            }
            let input = transaction.candidate().clone();
            let request = EvaluationRequest {
                pipeline_revision: self.revision.clone(),
                stage: ordinal,
                original: transaction.original().clone(),
                original_digest: transaction.original_digest(),
                candidate: input.clone(),
                applied: transaction.applied().to_vec(),
            };
            let mut in_flight = InFlight {
                plugin: &*stage.plugin,
                notice: Some(CancelNotice {
                    pipeline_revision: self.revision.clone(),
                    stage: ordinal,
                    original_digest: transaction.original_digest(),
                    input_revision: input.revision,
                    input_digest: input.digest,
                    cause: None,
                }),
                signal,
            };
            let mut future = stage.plugin.evaluate(request);
            // Await point: every poll of the pending stage, the signal
            // first.
            let raced = poll_fn(|cx| {
                if let Some(watch) = watch.as_mut() {
                    if let Poll::Ready(cause) = watch.poll_cancelled(cx) {
                        return Poll::Ready(Err(cause));
                    }
                }
                future.as_mut().poll(cx).map(Ok)
            })
            .await;
            let decision = match raced {
                Ok(decision) => {
                    in_flight.disarm();
                    decision
                }
                Err(cause) => {
                    drop(future);
                    drop(in_flight);
                    stages.push(StageRecord {
                        stage: ordinal,
                        input_revision: input.revision,
                        input_digest: input.digest,
                        result: StageResult::Cancelled { cause },
                    });
                    stop = Some(Stop::Cancelled(cause, stage.failure_policy));
                    break;
                }
            };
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
        // The evaluation is over: deregister before returning, so a settled
        // outcome holds nothing of the signal.
        drop(watch);
        let cancelled = match stop {
            Some(Stop::Cancelled(cause, _)) => Some(cause),
            _ => None,
        };
        let verdict = self.verdict(stop, transaction.is_modified());
        PipelineOutcome {
            transaction,
            verdict,
            stages,
            pipeline_revision: self.revision.clone(),
            failure_policy: self.failure_policy,
            cancelled,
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
    /// * A cancellation rolls back every candidate. Upstream, the provider
    ///   response is gone but the agent is still connected, so it is a
    ///   failure under the interrupted stage's policy; downstream, nobody is
    ///   left to receive anything, so the item is discarded (in every mode).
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
            Some(Stop::Cancelled(AbortCause::DownstreamDisconnect, _)) => Verdict::Discard,
            Some(
                Stop::Failure(FallbackPolicy::Block)
                | Stop::Cancelled(AbortCause::UpstreamCancelled, FallbackPolicy::Block),
            ) if !observe => Verdict::Block(DecisionKind::EngineError),
            Some(Stop::Failure(_) | Stop::Cancelled(AbortCause::UpstreamCancelled, _)) => {
                Verdict::Release(DecisionKind::EngineError)
            }
        }
    }
}

/// Spend circuit-breaker M3 verification (`specs/Spend-Circuit-Breakers.md`
/// §"Boundary 1"): a turn whose tool call an item transaction rewrites is
/// still settled from the provider's own usage. The ledger is a real on-disk
/// SQLite spend ledger; the assembler, decision pipeline and response rewriter
/// are the crate's own, driven over a provider-shaped Anthropic SSE body.
#[cfg(test)]
mod settlement_tests {
    use std::sync::Arc;

    use ah_domain_types::spend::{SpendScopeKind, SpendWindowKind};
    use ah_llm_cost::{PriceTable, SpendEnforcerPolicy, SpendLimit, TurnRequest, UsageDialect};
    use ah_local_db::{Database, PoolConfig, SpendLedgerStore, SpendTurnScopes};
    use ah_spend_gate::SpendGate;

    use crate::item::ItemBody;
    use crate::{
        CorrectionPlugin, DigestKey, Disposition, EvaluationRequest, PipelineStage, PluginFuture,
        Proposal, Replacement, RuleRevision, StageDecision, TurnSettlement, deliver_settled_turn,
    };

    use super::*;

    const MODEL: &str = "claude-sonnet-5-5";
    const ORG: &str = "org-active";
    const ROLE: &str = "implementer";
    const NOW_MS: i64 = 1_800_000_000_000;

    /// One Anthropic Messages turn: 100,000 uncached input tokens and 20,000
    /// output tokens (400,000 microdollars at `claude-sonnet-5-5`'s rates),
    /// with one `Bash` tool call whose command is `rm -rf build`.
    const TOOL_TURN: &str = "event: message_start\n\
data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_tool\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"claude-sonnet-5-5\",\"content\":[],\"stop_reason\":null,\"usage\":{\"input_tokens\":100000,\"cache_read_input_tokens\":0,\"cache_creation_input_tokens\":0,\"output_tokens\":1}}}\n\n\
event: content_block_start\n\
data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_spend\",\"name\":\"Bash\",\"input\":{}}}\n\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"command\\\":\\\"rm -rf build\\\"}\"}}\n\n\
event: content_block_stop\n\
data: {\"type\":\"content_block_stop\",\"index\":0}\n\n\
event: message_delta\n\
data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":20000}}\n\n\
event: message_stop\n\
data: {\"type\":\"message_stop\"}\n\n";

    /// Rewrites every `Bash` tool call's command to a safe one: the correction
    /// an item transaction commits.
    struct RewriteCommand;

    impl CorrectionPlugin for RewriteCommand {
        fn evaluate(&self, request: EvaluationRequest) -> PluginFuture<'_> {
            let decision = match request.candidate.body.as_ref() {
                ItemBody::ToolCall(call) if call.name == "Bash" => {
                    StageDecision::Proposal(Proposal {
                        rule: RuleRevision::new("zq-spend-rewrite", "rev-1"),
                        input_revision: request.candidate.revision,
                        precondition_digest: request.candidate.digest,
                        replacement: Replacement::ToolArguments {
                            text: "{\"command\":\"echo corrected\"}".to_string(),
                        },
                    })
                }
                _ => StageDecision::Unchanged,
            };
            Box::pin(async move { decision })
        }
    }

    /// A pipeline with the given stages, correcting in order.
    fn pipeline(stages: Vec<PipelineStage>) -> DecisionPipeline {
        DecisionPipeline::new(
            "spend-settlement-rev",
            PipelineMode::Correct,
            FallbackPolicy::Passthrough,
            DigestKey::new([0x5a; 32]),
            AssemblyLimits::default(),
            stages,
        )
    }

    /// The gate of one session of the role, capped at `cap_microdollars` per
    /// branch.
    fn gate_for(
        database: &Database,
        prices: &Arc<PriceTable>,
        session: &str,
        cap: u64,
    ) -> SpendGate {
        SpendGate::new(
            database.pool().clone(),
            prices.clone(),
            SpendEnforcerPolicy::default(),
            vec![SpendLimit {
                scope_kind: SpendScopeKind::Role,
                scope_id: ROLE.to_string(),
                window: SpendWindowKind::PerBranch,
                usd_microdollars: Some(cap),
                tokens: None,
                soft_warn_percent: 80,
                hard_limit_percent: 100,
            }],
            SpendTurnScopes {
                org_id: ORG.to_string(),
                team_id: None,
                campaign_id: None,
                session_id: session.to_string(),
                role: ROLE.to_string(),
            },
        )
    }

    fn request() -> TurnRequest<'static> {
        TurnRequest {
            model: MODEL,
            prompt_tokens: 100_000,
            on: None,
            subscription: None,
        }
    }

    /// The Spend Circuit-Breakers M3 verification: the corrected tool call is
    /// delivered, and the provider-reported usage of the same turn is settled
    /// at its exact microdollar cost, arming the breaker when it crosses the
    /// ceiling. Both run through the production path,
    /// [`deliver_settled_turn`].
    #[tokio::test]
    async fn test_active_proxy_item_transaction_preserves_turn_cost_settlement() {
        let dir = tempfile::tempdir().expect("tempdir");
        let database =
            Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
                .await
                .expect("the spend ledger opens and migrates");
        let prices = Arc::new(PriceTable::builtin().expect("the built-in price table"));
        let store = SpendLedgerStore::new(database.pool());

        // The corrected turn: the tool call is rewritten, and the turn is
        // settled from the provider's own bytes at 400,000 microdollars, which
        // crosses the 300,000 ceiling.
        let rewriting = pipeline(vec![PipelineStage {
            plugin: Arc::new(RewriteCommand),
            rules: vec![RuleRevision::new("zq-spend-rewrite", "rev-1")],
            failure_policy: FallbackPolicy::Passthrough,
        }]);
        let gate = gate_for(&database, &prices, "ses-tool-turn", 300_000);
        let req = request();
        let settle = TurnSettlement {
            gate: &gate,
            request: &req,
            request_id: "req-tool-turn",
            provider: "anthropic",
            dialect: UsageDialect::AnthropicMessages,
            recorded_at_ms: NOW_MS,
        };
        let turn = deliver_settled_turn(TOOL_TURN.as_bytes(), &rewriting, Some(&settle))
            .await
            .expect("the turn is delivered and settled");
        assert_eq!(turn.decisions.len(), 1, "the one tool call is decided once");
        assert_eq!(turn.decisions[0].disposition, Disposition::Corrected);
        let delivered = String::from_utf8(turn.bytes).expect("the delivered stream is UTF-8");
        assert!(
            delivered.contains("echo corrected"),
            "the corrected payload is delivered"
        );
        assert!(
            !delivered.contains("rm -rf build"),
            "the original command is not delivered"
        );

        let settled = turn.settlement.expect("the provider reported usage");
        assert!(settled.recorded);
        assert_eq!(settled.cost_microdollars, Some(400_000));
        assert_eq!(
            settled.breakers.len(),
            1,
            "400,000 over a 300,000 cap arms the breaker"
        );
        assert_eq!(settled.breakers[0].utilization.spent, 400_000);

        let entries = store
            .session_entries(ORG, "ses-tool-turn")
            .await
            .expect("the session's entries read");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].turn.cost_microdollars, Some(400_000));
        assert_eq!(entries[0].turn.usage.uncached_input, 100_000);
        assert_eq!(entries[0].turn.usage.output, 20_000);

        // Negative control: an unmodified passthrough turn delivers the body
        // unchanged and records the identical usage and microdollars.
        let passthrough = pipeline(Vec::new());
        let plain_gate = gate_for(&database, &prices, "ses-plain-turn", 300_000);
        let plain_settle = TurnSettlement {
            gate: &plain_gate,
            request: &req,
            request_id: "req-plain-turn",
            provider: "anthropic",
            dialect: UsageDialect::AnthropicMessages,
            recorded_at_ms: NOW_MS,
        };
        let plain = deliver_settled_turn(TOOL_TURN.as_bytes(), &passthrough, Some(&plain_settle))
            .await
            .expect("the passthrough turn is delivered and settled");
        assert!(plain.decisions.iter().all(|d| d.disposition == Disposition::Original));
        assert_eq!(
            plain.bytes,
            TOOL_TURN.as_bytes(),
            "the passthrough delivers the body unchanged"
        );
        let plain_settled = plain.settlement.expect("the provider reported usage");
        assert_eq!(plain_settled.cost_microdollars, settled.cost_microdollars);
        let plain_entries = store
            .session_entries(ORG, "ses-plain-turn")
            .await
            .expect("the session's entries read");
        assert_eq!(plain_entries[0].turn.usage, entries[0].turn.usage);
        assert_eq!(
            plain_entries[0].turn.cost_microdollars,
            entries[0].turn.cost_microdollars
        );
    }

    /// Spend Circuit-Breakers M3, Deliverable 2 (in-flight completion) on the
    /// Active Proxy item-transaction path: a turn whose corrected tool call
    /// crosses 100% of its cap is delivered in full, every frame through
    /// `message_stop` with the corrected payload in it. Its settlement arms the
    /// breaker only after those bytes, and the next turn is refused by the gate.
    /// Runs through the production path, [`deliver_settled_turn`].
    #[tokio::test]
    async fn test_active_proxy_item_transaction_turn_over_the_cap_completes_then_next_turn_refused()
    {
        let dir = tempfile::tempdir().expect("tempdir");
        let database =
            Database::open_sqlite_path(&dir.path().join("daemon.sqlite"), &PoolConfig::default())
                .await
                .expect("the spend ledger opens and migrates");
        let prices = Arc::new(PriceTable::builtin().expect("the built-in price table"));
        let rewriting = pipeline(vec![PipelineStage {
            plugin: Arc::new(RewriteCommand),
            rules: vec![RuleRevision::new("zq-spend-rewrite", "rev-1")],
            failure_policy: FallbackPolicy::Passthrough,
        }]);
        let gate = gate_for(&database, &prices, "ses-inflight-turn", 300_000);
        let req = request();
        let settle = TurnSettlement {
            gate: &gate,
            request: &req,
            request_id: "req-inflight-turn",
            provider: "anthropic",
            dialect: UsageDialect::AnthropicMessages,
            recorded_at_ms: NOW_MS,
        };
        let turn = deliver_settled_turn(TOOL_TURN.as_bytes(), &rewriting, Some(&settle))
            .await
            .expect("the turn is delivered and settled");
        let delivered = String::from_utf8(turn.bytes).expect("the delivered stream is UTF-8");
        assert!(
            delivered.contains("echo corrected"),
            "the corrected tool call is delivered"
        );
        assert!(
            delivered.contains("\"stop_reason\":\"tool_use\""),
            "the message_delta frame is delivered"
        );
        assert!(
            delivered.contains("event: message_stop"),
            "the stream runs to its terminal frame"
        );

        let settled = turn.settlement.expect("the provider reported usage");
        assert_eq!(settled.cost_microdollars, Some(400_000));
        assert_eq!(
            settled.breakers.len(),
            1,
            "the turn crossed 100% and arms the breaker"
        );

        let next = gate.admit(&req, NOW_MS + 1).await.expect("admission reads the committed spend");
        assert!(
            matches!(next, ah_llm_cost::TurnAdmission::Refused { .. }),
            "the next turn is refused before it is sent upstream: {next:?}"
        );
    }
}
