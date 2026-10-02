// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Atomic item transactions over private candidate revisions.
//!
//! `specs/Active-Proxy.md` §"Terminology" defines an *item transaction* as
//! "the provider-original item, every private candidate revision, final
//! validation, and the single commit or rollback decision". An
//! [`ItemTransaction`] holds the immutable provider-original
//! [`LogicalItem`] (revision 0) and the current private candidate. Each valid
//! [`Proposal`] produces a new candidate revision; nothing else can.
//!
//! * A proposal must name the candidate revision it was computed from and
//!   that revision's [`ItemDigest`]; a stale revision or a different digest is
//!   rejected with a typed [`ProposalRejection`] and leaves the candidate
//!   unchanged (§"V1 subprocess model": "The host rejects a stale digest,
//!   undeclared rule, … identifier mutation, invalid output, … or oversized
//!   result").
//! * A [`Replacement`] carries typed content fields for the item kind only —
//!   tool input or text — never provider-native events, identifiers, the
//!   tool name, or a JSON Patch, so an identifier or tool change cannot be
//!   represented at all.
//! * Candidates are private: no API exposes them to the release path. The
//!   only way to deliver a candidate is [`ItemTransaction::commit`], which is
//!   crate-private and is called once, by [`crate::ResponseRewriter::settle`],
//!   after the host's final encoding check. Dropping a transaction (a failed
//!   stage, a cancelled future) discards every candidate; the immutable
//!   original is never modified.

use std::fmt;
use std::sync::Arc;

use crate::digest::{DigestKey, ItemDigest};
use crate::item::{
    ArgumentCarrier, ItemBody, JsonArguments, LogicalItem, TextItem, ToolCallItem, ToolInput,
};
use crate::limits::{AssemblyLimits, LimitKind, LimitViolation, meter_document};

/// Revision of an item candidate. Revision 0 is the provider-original item;
/// each applied proposal creates the next revision.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CandidateRevision(pub u32);

impl fmt::Display for CandidateRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "r{}", self.0)
    }
}

/// Position of a stage in the host's total pipeline order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StageOrdinal(pub u32);

/// A rule identifier and the immutable revision that produced a decision
/// (`specs/Active-Proxy.md` §"Correction-rule contract": "The revision is
/// recorded with every decision").
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RuleRevision {
    /// Stable rule identifier.
    pub rule_id: String,
    /// Rule revision.
    pub revision: String,
}

impl RuleRevision {
    /// A rule revision.
    pub fn new(rule_id: &str, revision: &str) -> Self {
        Self {
            rule_id: rule_id.to_owned(),
            revision: revision.to_owned(),
        }
    }
}

/// Typed replacement content for the item kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Replacement {
    /// Complete JSON arguments of a tool call whose input is JSON. The text
    /// must be one JSON object. For providers that carry arguments as a
    /// structured value (Anthropic `input`, Gemini `args`) the host stores
    /// the object without insignificant whitespace, so it can be embedded in
    /// a single-line SSE `data:` field.
    ToolArguments {
        /// Complete argument document.
        text: String,
    },
    /// Complete free-form input of a tool call whose input is free-form
    /// (Responses `custom_tool_call`).
    ToolFreeform {
        /// Complete input text.
        text: String,
    },
    /// Complete text of a text item; the channel is preserved.
    Text {
        /// Complete text.
        text: String,
    },
}

impl Replacement {
    fn kind_name(&self) -> &'static str {
        match self {
            Replacement::ToolArguments { .. } => "tool_arguments",
            Replacement::ToolFreeform { .. } => "tool_freeform",
            Replacement::Text { .. } => "text",
        }
    }
}

fn body_kind_name(body: &ItemBody) -> &'static str {
    match body {
        ItemBody::ToolCall(ToolCallItem {
            input: ToolInput::Json(_),
            ..
        }) => "tool_arguments",
        ItemBody::ToolCall(ToolCallItem {
            input: ToolInput::Freeform { .. },
            ..
        }) => "tool_freeform",
        ItemBody::Text(_) => "text",
    }
}

/// A mutating stage's proposal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proposal {
    /// Rule that produced the proposal; it must be declared by the stage.
    pub rule: RuleRevision,
    /// Candidate revision the proposal was computed from.
    pub input_revision: CandidateRevision,
    /// Digest of that candidate revision.
    pub precondition_digest: ItemDigest,
    /// Replacement content.
    pub replacement: Replacement,
}

/// Why the host rejected a proposal. A rejected proposal never changes the
/// candidate.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProposalRejection {
    /// The proposal names a rule its stage did not declare.
    #[error("undeclared rule {}@{}", .rule.rule_id, .rule.revision)]
    UndeclaredRule {
        /// Rule named by the proposal.
        rule: RuleRevision,
    },
    /// The proposal was computed from another candidate revision.
    #[error("stale input revision {proposed}; the current candidate is {current}")]
    StaleRevision {
        /// Current candidate revision.
        current: CandidateRevision,
        /// Revision named by the proposal.
        proposed: CandidateRevision,
    },
    /// The precondition digest does not match the named revision.
    #[error("precondition digest {proposed} does not match the candidate digest {current}")]
    PreconditionDigestMismatch {
        /// Digest of the current candidate.
        current: ItemDigest,
        /// Digest named by the proposal.
        proposed: ItemDigest,
    },
    /// The replacement does not fit the item kind or its input variant.
    #[error("{proposed} replacement for a {expected} item")]
    KindMismatch {
        /// Replacement kind the item accepts.
        expected: &'static str,
        /// Replacement kind proposed.
        proposed: &'static str,
    },
    /// Replacement tool arguments are not one JSON object.
    #[error("invalid replacement arguments: {detail}")]
    InvalidArguments {
        /// Why.
        detail: String,
    },
    /// The replacement exceeds an assembly limit.
    #[error("replacement exceeds a limit: {0}")]
    LimitExceeded(LimitViolation),
}

/// One candidate revision as passed to a stage. The body is shared, never
/// copied, and is private to the transaction: it is never released.
#[derive(Clone, Debug, PartialEq)]
pub struct CandidateSnapshot {
    /// Revision.
    pub revision: CandidateRevision,
    /// Keyed digest of the revision's content.
    pub digest: ItemDigest,
    /// Content of the revision.
    pub body: Arc<ItemBody>,
}

/// Provenance of one applied proposal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppliedRule {
    /// Stage that proposed it.
    pub stage: StageOrdinal,
    /// Rule that produced it.
    pub rule: RuleRevision,
    /// Revision it was applied to.
    pub input_revision: CandidateRevision,
    /// Revision it created.
    pub output_revision: CandidateRevision,
    /// Digest of the created revision.
    pub output_digest: ItemDigest,
}

/// The atomic transaction of one complete logical item.
#[derive(Debug)]
pub struct ItemTransaction {
    original: Arc<LogicalItem>,
    original_digest: ItemDigest,
    key: DigestKey,
    limits: AssemblyLimits,
    candidate: CandidateSnapshot,
    applied: Vec<AppliedRule>,
}

impl ItemTransaction {
    /// Begin a transaction on a provider-original item. Revision 0 is the
    /// original itself.
    pub fn begin(original: Arc<LogicalItem>, key: DigestKey, limits: AssemblyLimits) -> Self {
        let original_digest =
            ItemDigest::compute(&key, original.format, &original.identity, &original.body);
        let candidate = CandidateSnapshot {
            revision: CandidateRevision(0),
            digest: original_digest,
            body: Arc::new(original.body.clone()),
        };
        Self {
            original,
            original_digest,
            key,
            limits,
            candidate,
            applied: Vec::new(),
        }
    }

    /// The immutable provider-original item.
    pub fn original(&self) -> &Arc<LogicalItem> {
        &self.original
    }

    /// Digest of the provider-original item.
    pub fn original_digest(&self) -> ItemDigest {
        self.original_digest
    }

    /// The current private candidate.
    pub fn candidate(&self) -> &CandidateSnapshot {
        &self.candidate
    }

    /// Every proposal applied so far, in order.
    pub fn applied(&self) -> &[AppliedRule] {
        &self.applied
    }

    /// Whether any proposal changed the candidate.
    pub fn is_modified(&self) -> bool {
        self.candidate.revision != CandidateRevision(0)
    }

    /// Validate `proposal` from `stage`, whose declared rules are `declared`,
    /// and apply it as the next private candidate revision.
    ///
    /// Returns `Ok(None)` when the replacement equals the current candidate
    /// (an idempotent no-op that creates no revision).
    pub fn apply(
        &mut self,
        stage: StageOrdinal,
        declared: &[RuleRevision],
        proposal: Proposal,
    ) -> Result<Option<AppliedRule>, ProposalRejection> {
        if !declared.contains(&proposal.rule) {
            return Err(ProposalRejection::UndeclaredRule {
                rule: proposal.rule,
            });
        }
        if proposal.input_revision != self.candidate.revision {
            return Err(ProposalRejection::StaleRevision {
                current: self.candidate.revision,
                proposed: proposal.input_revision,
            });
        }
        if proposal.precondition_digest != self.candidate.digest {
            return Err(ProposalRejection::PreconditionDigestMismatch {
                current: self.candidate.digest,
                proposed: proposal.precondition_digest,
            });
        }
        let body = replace(&self.candidate.body, proposal.replacement, &self.limits)?;
        if body == *self.candidate.body {
            return Ok(None);
        }
        let revision = CandidateRevision(self.candidate.revision.0 + 1);
        let digest = ItemDigest::compute(
            &self.key,
            self.original.format,
            &self.original.identity,
            &body,
        );
        let applied = AppliedRule {
            stage,
            rule: proposal.rule,
            input_revision: self.candidate.revision,
            output_revision: revision,
            output_digest: digest,
        };
        self.candidate = CandidateSnapshot {
            revision,
            digest,
            body: Arc::new(body),
        };
        self.applied.push(applied.clone());
        Ok(Some(applied))
    }

    /// The current candidate as a complete item: the original's identity,
    /// position, and representations with the candidate's content. It is
    /// crate-private, like the candidate itself.
    pub(crate) fn candidate_item(&self) -> LogicalItem {
        LogicalItem {
            body: (*self.candidate.body).clone(),
            ..(*self.original).clone()
        }
    }

    /// The single commit point: the final candidate becomes the corrected
    /// item. Only the response rewriter calls this, after its final check.
    pub(crate) fn commit(self) -> CommittedCorrection {
        let corrected = self.candidate_item();
        CommittedCorrection {
            original: self.original,
            corrected: Arc::new(corrected),
            original_digest: self.original_digest,
            corrected_digest: self.candidate.digest,
            revision: self.candidate.revision,
            applied: self.applied,
        }
    }
}

/// Build the replacement body, validating it against the candidate's kind
/// and the assembly limits.
fn replace(
    current: &ItemBody,
    replacement: Replacement,
    limits: &AssemblyLimits,
) -> Result<ItemBody, ProposalRejection> {
    let mismatch = |replacement: &Replacement| ProposalRejection::KindMismatch {
        expected: body_kind_name(current),
        proposed: replacement.kind_name(),
    };
    let size = |text: &str| {
        let length = text.len() as u64;
        if length > limits.max_item_bytes {
            Err(ProposalRejection::LimitExceeded(LimitViolation::new(
                LimitKind::ItemBytes,
                limits.max_item_bytes,
                length,
            )))
        } else {
            Ok(())
        }
    };
    match (current, replacement) {
        (
            ItemBody::ToolCall(ToolCallItem {
                name,
                input: ToolInput::Json(arguments),
            }),
            Replacement::ToolArguments { text },
        ) => {
            size(&text)?;
            meter_document(text.as_bytes(), limits).map_err(ProposalRejection::LimitExceeded)?;
            match serde_json::from_str::<serde_json::Value>(&text) {
                Ok(serde_json::Value::Object(_)) => {}
                Ok(_) => {
                    return Err(ProposalRejection::InvalidArguments {
                        detail: "arguments are not a JSON object".to_owned(),
                    });
                }
                Err(error) => {
                    return Err(ProposalRejection::InvalidArguments {
                        detail: error.to_string(),
                    });
                }
            }
            let carrier = arguments.carrier();
            let text = match carrier {
                ArgumentCarrier::JsonString => text,
                // A structured value has no significant whitespace: a
                // proposal that differs from the candidate only there is no
                // change, and a changed value is stored canonically.
                ArgumentCarrier::JsonValue
                    if minify_json(&text) == minify_json(arguments.text()) =>
                {
                    return Ok(current.clone());
                }
                ArgumentCarrier::JsonValue => minify_json(&text),
            };
            Ok(ItemBody::ToolCall(ToolCallItem {
                name: name.clone(),
                input: ToolInput::Json(JsonArguments::new(text, carrier)),
            }))
        }
        (
            ItemBody::ToolCall(ToolCallItem {
                name,
                input: ToolInput::Freeform { .. },
            }),
            Replacement::ToolFreeform { text },
        ) => {
            size(&text)?;
            Ok(ItemBody::ToolCall(ToolCallItem {
                name: name.clone(),
                input: ToolInput::Freeform { text },
            }))
        }
        (ItemBody::Text(item), Replacement::Text { text }) => {
            size(&text)?;
            Ok(ItemBody::Text(TextItem {
                channel: item.channel,
                text,
            }))
        }
        (_, replacement) => Err(mismatch(&replacement)),
    }
}

/// Remove insignificant whitespace from a valid JSON document, preserving
/// member order, escapes, and every string byte.
pub(crate) fn minify_json(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut escaped = false;
    for c in text.chars() {
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
        } else if c == '"' {
            in_string = true;
            out.push(c);
        } else if !matches!(c, ' ' | '\t' | '\n' | '\r') {
            out.push(c);
        }
    }
    out
}

/// A committed correction: the immutable provider-original item and the
/// corrected item that replaces it in every downstream representation.
#[derive(Clone, Debug, PartialEq)]
pub struct CommittedCorrection {
    original: Arc<LogicalItem>,
    corrected: Arc<LogicalItem>,
    original_digest: ItemDigest,
    corrected_digest: ItemDigest,
    revision: CandidateRevision,
    applied: Vec<AppliedRule>,
}

impl CommittedCorrection {
    /// The provider-original item, kept as immutable audit evidence.
    pub fn original(&self) -> &Arc<LogicalItem> {
        &self.original
    }

    /// The corrected item: the original's identity, position, and
    /// representations with the committed content.
    pub fn corrected(&self) -> &Arc<LogicalItem> {
        &self.corrected
    }

    /// Digest of the provider-original item.
    pub fn original_digest(&self) -> ItemDigest {
        self.original_digest
    }

    /// Digest of the delivered item.
    pub fn corrected_digest(&self) -> ItemDigest {
        self.corrected_digest
    }

    /// The committed candidate revision.
    pub fn revision(&self) -> CandidateRevision {
        self.revision
    }

    /// Every applied proposal, in order.
    pub fn applied(&self) -> &[AppliedRule] {
        &self.applied
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minify_json_drops_only_insignificant_whitespace() {
        crate::test_log::run_logged("minify_json_drops_only_insignificant_whitespace", |_log| {
            let text = "{ \"b\" :\t[1, 2 ],\r\n \"a\": \"x \\\" y\\\\\", \"c\": \" \\\\\" }";
            assert_eq!(
                minify_json(text),
                "{\"b\":[1,2],\"a\":\"x \\\" y\\\\\",\"c\":\" \\\\\"}"
            );
            let parsed: serde_json::Value = serde_json::from_str(text).expect("valid");
            let minified: serde_json::Value =
                serde_json::from_str(&minify_json(text)).expect("still valid");
            assert_eq!(parsed, minified);
            assert_eq!(minify_json("\"  \""), "\"  \"");
            assert_eq!(CandidateRevision(3).to_string(), "r3");
        });
    }
}
