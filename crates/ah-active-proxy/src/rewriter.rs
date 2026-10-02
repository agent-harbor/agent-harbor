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

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use ah_domain_types::active_proxy::FallbackPolicy;

use crate::encoder::{CorrectionPlan, encode_frame};
use crate::event::FrameRecord;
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
}

/// Release and re-encoding for one response.
#[derive(Debug, Default)]
pub struct ResponseRewriter {
    gate: ReleaseGate,
    plans: HashMap<ItemRef, CorrectionPlan>,
    conflicts: HashSet<ItemRef>,
}

impl ResponseRewriter {
    /// A rewriter for one response body.
    pub fn new() -> Self {
        Self::default()
    }

    /// Admit the next assembler frame; returns every frame releasable now.
    pub fn admit(&mut self, frame: FrameRecord) -> Vec<ReleasedFrame> {
        let released = self.gate.admit(frame);
        self.encode(released)
    }

    /// Record an [`crate::AssemblyEvent::RepresentationConflict`]: a
    /// transaction of `item` that has not been settled can no longer commit.
    pub fn note_conflict(&mut self, item: ItemRef) {
        self.conflicts.insert(item);
    }

    /// Resolve `item` without any correction: a failed item under the
    /// pass-through policy, or a transaction whose evaluation was cancelled
    /// by dropping its future. Its frames are released unchanged.
    pub fn release_unmodified(&mut self, item: ItemRef) -> Vec<ReleasedFrame> {
        let released = self.gate.resolve(item);
        self.encode(released)
    }

    /// Settle a pipeline outcome: commit or roll back the transaction, then
    /// release every frame that became releasable. A blocked item stays
    /// unresolved, so none of its frames is ever released.
    pub fn settle(&mut self, outcome: PipelineOutcome) -> (ItemDecision, Vec<ReleasedFrame>) {
        let PipelineOutcome {
            transaction,
            verdict,
            stages,
            pipeline_revision,
            failure_policy,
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
            host_failure: None,
            correction: None,
        };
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
                },
                None => ReleasedFrame {
                    id: frame.id,
                    bytes: frame.raw,
                    rewritten: false,
                },
            })
            .collect()
    }
}
