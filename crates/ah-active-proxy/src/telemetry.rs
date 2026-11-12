// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! OpenTelemetry spans of item transactions (feature `otel`).
//!
//! `specs/OpenTelemetry-Observability-Export.md` § "Architecture & Distributed
//! Trace Hierarchy": when the Active Proxy evaluates a complete logical item,
//! its transaction is an `ah.active_proxy.transaction` span, a **child of the
//! LLM generation span** (`gen_ai.chat`, `gen_ai.responses`, …) of the
//! exchange the item came from. The span covers the transaction from the
//! start of the pipeline to the settle (its duration is the correction
//! latency of `specs/Active-Proxy.md` § "Audit and observability") and
//! carries:
//!
//! | attribute | value |
//! |---|---|
//! | `ah.active_proxy.status` | [`transaction_status`]: `validated`, `corrected`, `passthrough`, `rolled_back`, `blocked` or `discarded` |
//! | `ah.active_proxy.decision` | the engine decision ([`DecisionKind`], snake case) |
//! | `ah.active_proxy.rule_id` / `ah.active_proxy.rule_revision` | the rule of the last proposal a stage applied, when one did |
//! | `ah.active_proxy.pipeline_revision` | the compiled pipeline's revision |
//!
//! Only metadata: no item content, digest or identifier is put on the span,
//! so nothing here can carry a secret or a dictionary oracle. The span is
//! returned, not exported: the proxy hands it to its
//! `ah_otel::TelemetryEmitter`, which scrubs it before it is queued.
//!
//! A session whose Active Proxy mode is `off` builds no pipeline, runs no
//! transaction and so has no transaction span: [`settle_item_traced`] with no
//! pipeline releases the item unchanged and returns no span.

use std::sync::Arc;

use ah_otel::{SpanKind, SpanRecord, TraceContext};

use crate::item::LogicalItem;
use crate::pipeline::{DecisionKind, DecisionPipeline, Disposition, ItemDecision, StageResult};
use crate::rewriter::{ReleasedFrame, ResponseRewriter};

/// The transaction span's name.
pub const TRANSACTION_SPAN_NAME: &str = "ah.active_proxy.transaction";

/// An item transaction's span, started when the item enters the pipeline.
#[derive(Debug)]
pub struct TransactionSpan {
    span: SpanRecord,
}

impl TransactionSpan {
    /// Start the transaction span as a child of `gen_ai_span`, the LLM
    /// generation span of the exchange the item came from.
    pub fn start(gen_ai_span: &TraceContext) -> Self {
        Self {
            span: SpanRecord::child_of(gen_ai_span, TRANSACTION_SPAN_NAME, SpanKind::Internal),
        }
    }

    /// The span's own context.
    pub fn context(&self) -> &TraceContext {
        &self.span.context
    }

    /// End the span with the settled `decision`.
    pub fn finish(mut self, decision: &ItemDecision) -> SpanRecord {
        let span = &mut self.span;
        span.set_attribute("ah.active_proxy.status", transaction_status(decision));
        span.set_attribute(
            "ah.active_proxy.decision",
            decision_kind_name(decision.kind),
        );
        span.set_attribute(
            "ah.active_proxy.pipeline_revision",
            decision.pipeline_revision.to_string(),
        );
        if let Some(applied) = decision.stages.iter().rev().find_map(|stage| match &stage.result {
            StageResult::Applied(applied) => Some(applied),
            _ => None,
        }) {
            span.set_attribute("ah.active_proxy.rule_id", applied.rule.rule_id.clone());
            span.set_attribute(
                "ah.active_proxy.rule_revision",
                applied.rule.revision.clone(),
            );
        }
        if decision.kind == DecisionKind::EngineError {
            span.set_error("the Active Proxy could not settle the item transaction");
        }
        span.end();
        self.span
    }
}

/// The `ah.active_proxy.status` of a settled item:
///
/// - `corrected`: a committed correction was delivered;
/// - `validated`: every stage accepted the item unchanged;
/// - `passthrough`: `observe` mode delivered the provider original although a
///   stage proposed a correction or a block;
/// - `rolled_back`: every candidate was discarded (an ambiguous or
///   unrepairable item, or an engine failure) and the original was delivered;
/// - `blocked`: nothing of the item was delivered (`enforce` mode, an
///   explicit block, or a failure under the `block` policy);
/// - `discarded`: the agent disconnected, so nothing could be delivered.
pub fn transaction_status(decision: &ItemDecision) -> &'static str {
    match decision.disposition {
        Disposition::Corrected => "corrected",
        Disposition::Blocked => "blocked",
        Disposition::Discarded => "discarded",
        Disposition::Original => match decision.kind {
            DecisionKind::Unchanged => "validated",
            DecisionKind::WouldCorrect | DecisionKind::Blocked => "passthrough",
            // A `Corrected` decision always carries the `Corrected`
            // disposition; listed for exhaustiveness.
            DecisionKind::Corrected
            | DecisionKind::Ambiguous
            | DecisionKind::InvalidUnrepairable
            | DecisionKind::EngineError => "rolled_back",
        },
    }
}

/// The `ah.active_proxy.decision` value of a [`DecisionKind`].
pub fn decision_kind_name(kind: DecisionKind) -> &'static str {
    match kind {
        DecisionKind::Unchanged => "unchanged",
        DecisionKind::WouldCorrect => "would_correct",
        DecisionKind::Corrected => "corrected",
        DecisionKind::Ambiguous => "ambiguous",
        DecisionKind::InvalidUnrepairable => "invalid_unrepairable",
        DecisionKind::Blocked => "blocked",
        DecisionKind::EngineError => "engine_error",
    }
}

/// One complete item, settled by the host.
#[derive(Debug)]
pub struct TracedSettlement {
    /// The settled decision; `None` when the Active Proxy is off.
    pub decision: Option<ItemDecision>,
    /// The frames that became releasable.
    pub released: Vec<ReleasedFrame>,
    /// The transaction span, for the caller's telemetry emitter; `None` when
    /// the Active Proxy is off or the exchange is not traced.
    pub span: Option<SpanRecord>,
}

/// Settle one complete `item` of a response: through the session's
/// `pipeline` (its single commit or rollback in `rewriter`), traced as a
/// child of `gen_ai_span` when the exchange is traced. With no pipeline —
/// Active Proxy `off` — the item's frames are released unchanged, no
/// transaction runs and no span exists.
pub async fn settle_item_traced(
    pipeline: Option<&DecisionPipeline>,
    rewriter: &mut ResponseRewriter,
    item: Arc<LogicalItem>,
    gen_ai_span: Option<&TraceContext>,
) -> TracedSettlement {
    let Some(pipeline) = pipeline else {
        return TracedSettlement {
            decision: None,
            released: rewriter.release_unmodified(item.item_ref),
            span: None,
        };
    };
    let span = gen_ai_span.map(TransactionSpan::start);
    let outcome = pipeline.evaluate(item).await;
    let (decision, released) = rewriter.settle(outcome);
    TracedSettlement {
        span: span.map(|span| span.finish(&decision)),
        decision: Some(decision),
        released,
    }
}
