// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The response rewriter: in-order release, the single commit point, and the
//! lossless fast path.
//!
//! A [`ResponseRewriter`] sits between the [`crate::ItemAssembler`] and the
//! downstream connection. It admits every assembler frame into a
//! [`ReleaseGate`], so a frame carrying an item is withheld until that
//! item's transaction is settled, and it encodes every released frame:
//!
//! * a frame that carries no content of a committed correction is released
//!   as the identical `Arc<[u8]>` the assembler produced — the raw fast path
//!   for unchanged known items, opaque and unknown items, unknown events,
//!   comments, and lifecycle frames;
//! * a frame that carries a committed correction is released re-encoded
//!   by splicing the corrected content into each representation it carries.
//!
//! [`ResponseRewriter::settle`] is the transaction's single commit or
//! rollback point (`specs/Active-Proxy.md` §"Rule composition": "The
//! transaction commits once, after all mutators, participating output
//! validators, provider schema checks, and host authority checks accept the
//! same candidate"). Before committing it rejects an item whose provider
//! representations conflicted and checks that every withheld representation
//! can carry the candidate. A candidate that is never committed cannot reach
//! the encoder: the rewriter only encodes [`crate::CommittedCorrection`]s.
//!
//! Downstream disconnect (M2c). [`ResponseRewriter::disconnect`] is the
//! response's terminal state once the agent connection closed: every
//! withheld frame is discarded and nothing is ever released again — not a
//! later frame, not an item settled afterwards (it is recorded as
//! [`Disposition::Discarded`] and never committed), not a failed item
//! released unmodified. An upstream cancellation needs no state of its own:
//! the assembler fails every open item as cancelled, the host releases or
//! keeps those under their policy, and every evaluation still in flight
//! settles as a rollback ([`HostFailure::Cancelled`]); so a frame released
//! after an upstream cancellation is either the provider's own or part of a
//! correction that committed completely before it.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ah_domain_types::active_proxy::FallbackPolicy;

use crate::encoder::{CorrectionPlan, encode_frame};
use crate::event::{AbortCause, FrameCarrier, FrameRecord};
use crate::item::{FrameId, ItemRef};
use crate::pipeline::{
    DecisionKind, Disposition, HostFailure, ItemDecision, PipelineOutcome, Verdict,
};
use crate::release::ReleaseGate;

/// One frame released downstream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleasedFrame {
    /// The assembler frame it was produced from.
    pub id: FrameId,
    /// Bytes to send: the assembler's own `raw` allocation unless rewritten.
    pub bytes: Arc<[u8]>,
    /// Whether the bytes differ from the provider's.
    pub rewritten: bool,
    /// How the frame travels: a slice of the body, or one WebSocket message
    /// of the same kind as the provider's.
    pub carrier: FrameCarrier,
}

/// Release and re-encoding for one response.
#[derive(Debug, Default)]
pub struct ResponseRewriter {
    gate: ReleaseGate,
    plans: HashMap<ItemRef, CorrectionPlan>,
    conflicts: HashSet<ItemRef>,
    disconnected: bool,
    discarded: usize,
}

impl ResponseRewriter {
    /// A rewriter for one response body.
    pub fn new() -> Self {
        Self::default()
    }

    /// Admit the next assembler frame; returns every frame releasable now.
    /// After a downstream disconnect the frame is discarded.
    pub fn admit(&mut self, frame: FrameRecord) -> Vec<ReleasedFrame> {
        if self.disconnected {
            self.discarded += 1;
            return Vec::new();
        }
        let released = self.gate.admit(frame);
        self.encode(released)
    }

    /// The downstream connection closed: discard every withheld frame and
    /// every correction plan, and release nothing from now on. Returns how
    /// many frames were discarded. Idempotent.
    pub fn disconnect(&mut self) -> usize {
        if !self.disconnected {
            self.disconnected = true;
            let held = std::mem::take(&mut self.gate);
            self.discarded += held.held_frames();
            self.plans.clear();
            self.conflicts.clear();
        }
        self.discarded
    }

    /// Whether [`ResponseRewriter::disconnect`] was called.
    pub fn is_disconnected(&self) -> bool {
        self.disconnected
    }

    /// Frames discarded by the disconnect, withheld ones and later ones.
    pub fn discarded_frames(&self) -> usize {
        self.discarded
    }

    /// Record an [`crate::AssemblyEvent::RepresentationConflict`]: a
    /// transaction of `item` that has not been settled can no longer commit.
    pub fn note_conflict(&mut self, item: ItemRef) {
        self.conflicts.insert(item);
    }

    /// Resolve `item` without any correction: a failed item under the
    /// pass-through policy, or a transaction whose evaluation was cancelled
    /// by dropping its future. Its frames are released unchanged. After a
    /// downstream disconnect the gate holds nothing (every withheld frame was
    /// discarded and later ones are never admitted), so nothing is released.
    pub fn release_unmodified(&mut self, item: ItemRef) -> Vec<ReleasedFrame> {
        let released = self.gate.resolve(item);
        self.encode(released)
    }

    /// Settle a pipeline outcome: commit or roll back the transaction, then
    /// release every frame that became releasable. A blocked item stays
    /// unresolved, so none of its frames is ever released. An outcome of a
    /// downstream disconnect disconnects the rewriter, and after a
    /// disconnect every outcome is rolled back and discarded.
    pub fn settle(&mut self, outcome: PipelineOutcome) -> (ItemDecision, Vec<ReleasedFrame>) {
        let PipelineOutcome {
            transaction,
            verdict,
            stages,
            pipeline_revision,
            failure_policy,
            cancelled,
        } = outcome;
        let original = transaction.original().clone();
        let original_digest = transaction.original_digest();
        let mut decision = ItemDecision {
            item: original.item_ref,
            identity: original.identity.clone(),
            pipeline_revision,
            kind: DecisionKind::Unchanged,
            disposition: Disposition::Original,
            original_digest,
            delivered_digest: Some(original_digest),
            stages,
            host_failure: cancelled.map(HostFailure::Cancelled),
            correction: None,
        };
        // Nobody is left to receive the item: whatever the stages decided,
        // it is rolled back and recorded as discarded.
        let discard = |mut decision: ItemDecision| {
            decision.kind = DecisionKind::EngineError;
            decision.disposition = Disposition::Discarded;
            decision.delivered_digest = None;
            decision.host_failure = Some(HostFailure::Cancelled(AbortCause::DownstreamDisconnect));
            (decision, Vec::new())
        };
        if self.disconnected {
            return discard(decision);
        }
        let block = |decision: &mut ItemDecision, kind| {
            decision.kind = kind;
            decision.disposition = Disposition::Blocked;
            decision.delivered_digest = None;
        };
        match verdict {
            Verdict::Release(kind) => decision.kind = kind,
            Verdict::Block(kind) => {
                block(&mut decision, kind);
                return (decision, Vec::new());
            }
            Verdict::Discard => {
                self.disconnect();
                return discard(decision);
            }
            Verdict::Commit => {
                let failure = if self.conflicts.contains(&original.item_ref) {
                    Err(HostFailure::RepresentationConflict)
                } else {
                    let corrected = transaction.candidate_item();
                    let held: HashMap<FrameId, &FrameRecord> =
                        self.gate.held().map(|frame| (frame.id, frame)).collect();
                    CorrectionPlan::new(&corrected, |id| held.get(&id).copied())
                        .map_err(HostFailure::Unencodable)
                };
                match failure {
                    Ok(plan) => {
                        let committed = transaction.commit();
                        decision.kind = DecisionKind::Corrected;
                        decision.disposition = Disposition::Corrected;
                        decision.delivered_digest = Some(committed.corrected_digest());
                        decision.correction = Some(Arc::new(committed));
                        self.plans.insert(original.item_ref, plan);
                    }
                    Err(failure) => {
                        decision.host_failure = Some(failure);
                        if failure_policy == FallbackPolicy::Block {
                            block(&mut decision, DecisionKind::EngineError);
                            return (decision, Vec::new());
                        }
                        decision.kind = DecisionKind::EngineError;
                    }
                }
            }
        }
        let released = self.gate.resolve(original.item_ref);
        (decision, self.encode(released))
    }

    /// Frames currently withheld.
    pub fn held_frames(&self) -> usize {
        self.gate.held_frames()
    }

    fn encode(&self, frames: Vec<FrameRecord>) -> Vec<ReleasedFrame> {
        frames
            .into_iter()
            .map(|frame| match encode_frame(&frame, &self.plans) {
                Some(bytes) => ReleasedFrame {
                    id: frame.id,
                    bytes: Arc::from(bytes),
                    rewritten: true,
                    carrier: frame.carrier,
                },
                None => ReleasedFrame {
                    id: frame.id,
                    bytes: frame.raw,
                    rewritten: false,
                    carrier: frame.carrier,
                },
            })
            .collect()
    }
}
