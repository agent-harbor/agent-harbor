// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Post-turn cost settlement of an Active Proxy turn
//! (`specs/Spend-Circuit-Breakers.md` §"Boundary 1", item 3).
//!
//! A turn whose response went through item transactions is billed from the
//! provider's original response bytes, never from the delivered ones. A
//! correction rewrites a tool call; it does not change what the provider
//! reported it consumed. The settlement therefore reads the provider-original
//! body, and whether an item was corrected, blocked or passed through cannot
//! change the recorded usage.

use std::time::Instant;

use ah_llm_cost::{TurnRequest, UsageDialect};
use ah_spend_gate::{SettledTurn, Settlement, SpendGate, usage_of_response};

use crate::item::{Transport, WireFormat};
use crate::limits::AssemblyLimits;
use crate::pipeline::{DecisionPipeline, ItemDecision};
use crate::{AssemblyEvent, ItemAssembler, ItemSelection, ResponseRewriter};

/// Settle the completed turn `request_id` whose provider-original response
/// body is `provider_original`: its usage is read from that body, priced and
/// recorded in `gate`'s ledger, and the limits it crossed are reported.
///
/// Returns `Ok(None)` when the body reports no usage. Nothing was measured, so
/// nothing is recorded.
pub async fn settle_turn_usage(
    gate: &SpendGate,
    request: &TurnRequest<'_>,
    request_id: &str,
    provider: &str,
    dialect: UsageDialect,
    provider_original: &[u8],
    recorded_at_ms: i64,
) -> ah_spend_gate::Result<Option<Settlement>> {
    let Some(usage) = usage_of_response(dialect, provider_original) else {
        return Ok(None);
    };
    let turn = SettledTurn {
        request_id,
        provider,
        credential_account: None,
        usage,
        recorded_at_ms,
    };
    gate.settle(request, &turn).await.map(Some)
}

/// The settlement a delivered turn is billed with: the gate and the request
/// it was admitted under, and the provider's identity for the ledger row.
pub struct TurnSettlement<'a> {
    /// The session's spend gate; its ledger records the turn.
    pub gate: &'a SpendGate,
    /// The turn's request as admission saw it.
    pub request: &'a TurnRequest<'a>,
    /// The request's id within its session.
    pub request_id: &'a str,
    /// The provider the ledger names for the turn.
    pub provider: &'a str,
    /// The usage dialect of the provider's response body.
    pub dialect: UsageDialect,
    /// When the turn settled (ms since the Unix epoch).
    pub recorded_at_ms: i64,
}

/// A turn delivered through the Active Proxy item transactions.
#[derive(Debug)]
pub struct DeliveredTurn {
    /// The bytes the client receives: the corrected items and the untouched
    /// frames around them.
    pub bytes: Vec<u8>,
    /// The decision of every item the pipeline evaluated, in stream order.
    pub decisions: Vec<ItemDecision>,
    /// The settlement of the turn, `None` when no settlement was requested or
    /// the body reports no usage.
    pub settlement: Option<Settlement>,
}

/// Run one provider response body through the Active Proxy item transactions
/// and, when `settle` is given, settle the turn from the provider's original
/// bytes (`settle_turn_usage`). This is the production delivery path: the
/// assembler, the decision pipeline and the response rewriter, then
/// settlement after the last item completes.
pub async fn deliver_settled_turn(
    provider_original: &[u8],
    pipeline: &DecisionPipeline,
    settle: Option<&TurnSettlement<'_>>,
) -> ah_spend_gate::Result<DeliveredTurn> {
    let now = Instant::now();
    let mut assembler = ItemAssembler::new(
        WireFormat::AnthropicMessages,
        Transport::Sse,
        AssemblyLimits::default(),
        ItemSelection::ALL,
    );
    let mut rewriter = ResponseRewriter::new();
    let mut bytes = Vec::new();
    let mut decisions = Vec::new();
    let mut events = assembler.push(provider_original, now);
    events.extend(assembler.finish(now));
    for event in events {
        match event {
            AssemblyEvent::Frame(frame) => {
                bytes.extend(rewriter.admit(frame).into_iter().flat_map(|f| f.bytes.to_vec()));
            }
            AssemblyEvent::ItemCompleted(item) => {
                let (decision, released) = rewriter.settle(pipeline.evaluate(item).await);
                decisions.push(decision);
                bytes.extend(released.into_iter().flat_map(|f| f.bytes.to_vec()));
            }
            AssemblyEvent::ItemFailed(failure) => {
                bytes.extend(
                    rewriter
                        .release_unmodified(failure.item)
                        .into_iter()
                        .flat_map(|f| f.bytes.to_vec()),
                );
            }
            AssemblyEvent::RepresentationConflict { item, .. } => rewriter.note_conflict(item),
            _ => {}
        }
    }
    let settlement = match settle {
        Some(s) => {
            settle_turn_usage(
                s.gate,
                s.request,
                s.request_id,
                s.provider,
                s.dialect,
                provider_original,
                s.recorded_at_ms,
            )
            .await?
        }
        None => None,
    };
    Ok(DeliveredTurn {
        bytes,
        decisions,
        settlement,
    })
}
