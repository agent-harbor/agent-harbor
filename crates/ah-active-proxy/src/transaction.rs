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
            match crate::plain_json::from_str(&text) {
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
    //! Besides the transaction helpers, this module holds the OpenTelemetry
    //! export M2 verification of the `ah.active_proxy.transaction` span
    //! (`specs/OpenTelemetry-Observability-Export.md`, feature `otel`).
    //!
    //! No mocks: the response is the documented Anthropic Messages SSE wire
    //! fixture (`tests/fixtures/anthropic_messages_tools.sse`), driven through
    //! the real `ItemAssembler`, `DecisionPipeline` and `ResponseRewriter`
    //! exactly as the proxy drives them. The correcting stage is a real
    //! deterministic `CorrectionPlugin` (the direnv-enforcement repair of
    //! `specs/Active-Proxy.md` § "Pilot 1"), not a stand-in for anything:
    //! plugins are the pipeline's input. The parent `gen_ai.chat` span is a
    //! real `ah_otel::SpanRecord` in a session trace; the proxy that will
    //! start it lives downstream of this crate.
    use super::*;

    #[test]
    fn minify_json_drops_only_insignificant_whitespace() {
        crate::test_log::run_logged("minify_json_drops_only_insignificant_whitespace", |_log| {
            let text = "{ \"b\" :\t[1, 2 ],\r\n \"a\": \"x \\\" y\\\\\", \"c\": \" \\\\\" }";
            assert_eq!(
                minify_json(text),
                "{\"b\":[1,2],\"a\":\"x \\\" y\\\\\",\"c\":\" \\\\\"}"
            );
            let parsed = crate::plain_json::from_str(text).expect("valid");
            let minified = crate::plain_json::from_str(&minify_json(text)).expect("still valid");
            assert_eq!(parsed, minified);
            assert_eq!(minify_json("\"  \""), "\"  \"");
            assert_eq!(CandidateRevision(3).to_string(), "r3");
        });
    }

    /// The direnv-enforcement repair: a `Bash` tool call's command is run
    /// through `direnv exec .` (`specs/Active-Proxy.md` § "Pilot 1").
    struct DirenvEnforcer;

    const DIRENV_RULE: &str = "direnv-enforcer";
    const DIRENV_REVISION: &str = "rev-7";

    impl crate::CorrectionPlugin for DirenvEnforcer {
        fn evaluate(&self, request: crate::EvaluationRequest) -> crate::PluginFuture<'_> {
            let decision = match &*request.candidate.body {
                ItemBody::ToolCall(ToolCallItem {
                    name,
                    input: ToolInput::Json(arguments),
                }) if name == "Bash" => {
                    let command = arguments
                        .value()
                        .and_then(|value| value.get("command"))
                        .and_then(|command| command.as_str())
                        .unwrap_or_default();
                    if command.starts_with("direnv exec . ") {
                        crate::StageDecision::Unchanged
                    } else {
                        crate::StageDecision::Proposal(Proposal {
                            rule: RuleRevision::new(DIRENV_RULE, DIRENV_REVISION),
                            input_revision: request.candidate.revision,
                            precondition_digest: request.candidate.digest,
                            replacement: Replacement::ToolArguments {
                                text: serde_json::json!({
                                    "command": format!("direnv exec . {command}")
                                })
                                .to_string(),
                            },
                        })
                    }
                }
                _ => crate::StageDecision::Unchanged,
            };
            Box::pin(async move { decision })
        }
    }

    /// Poll a future whose every await is immediately ready (the plugins
    /// here are in-process and synchronous).
    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        loop {
            if let std::task::Poll::Ready(output) = future.as_mut().poll(&mut cx) {
                return output;
            }
        }
    }

    /// Drive the fixture through the assembler and settle every completed
    /// item with `pipeline` (`None`: Active Proxy off). Returns the bytes
    /// released downstream, the decisions, and the transaction spans.
    fn run_response(
        pipeline: Option<&crate::DecisionPipeline>,
        gen_ai_span: &ah_otel::TraceContext,
        body: &[u8],
    ) -> (Vec<u8>, Vec<crate::ItemDecision>, Vec<ah_otel::SpanRecord>) {
        let mut assembler = crate::ItemAssembler::new(
            crate::WireFormat::AnthropicMessages,
            crate::Transport::Sse,
            AssemblyLimits::default(),
            crate::ItemSelection::ALL,
        );
        let mut rewriter = crate::ResponseRewriter::new();
        let now = std::time::Instant::now();
        let mut events = Vec::new();
        // Provider-sized chunks that split events mid-line.
        for chunk in body.chunks(97) {
            events.extend(assembler.push(chunk, now));
        }
        events.extend(assembler.finish(now));
        let (mut delivered, mut decisions, mut spans) = (Vec::new(), Vec::new(), Vec::new());
        for event in events {
            let released = match event {
                crate::AssemblyEvent::Frame(frame) => rewriter.admit(frame),
                crate::AssemblyEvent::ItemCompleted(item) => {
                    let settled = block_on(crate::telemetry::settle_item_traced(
                        pipeline,
                        &mut rewriter,
                        item,
                        Some(gen_ai_span),
                    ));
                    decisions.extend(settled.decision);
                    spans.extend(settled.span);
                    settled.released
                }
                crate::AssemblyEvent::ItemFailed(failure) => {
                    rewriter.release_unmodified(failure.item)
                }
                _ => Vec::new(),
            };
            for frame in released {
                delivered.extend_from_slice(&frame.bytes);
            }
        }
        (delivered, decisions, spans)
    }

    #[test]
    fn test_active_proxy_correction_emits_child_span_with_rule_metadata() {
        crate::test_log::run_logged(
            "test_active_proxy_correction_emits_child_span_with_rule_metadata",
            |log| {
                use std::io::Write;
                let body: &[u8] = include_bytes!("../tests/fixtures/anthropic_messages_tools.sse");
                // The exchange's LLM span, inside a session trace.
                let session = ah_otel::SessionTraceIds::derive("campaign-ap", "session-ap").session;
                let gen_ai = ah_otel::SpanRecord::child_of(
                    &session,
                    "chat claude-sonnet-4-5",
                    ah_otel::SpanKind::Client,
                );
                let pipeline = crate::DecisionPipeline::new(
                    "pipeline-rev-3",
                    crate::PipelineMode::Correct,
                    ah_domain_types::active_proxy::FallbackPolicy::Passthrough,
                    DigestKey::new([0x5a; 32]),
                    AssemblyLimits::default(),
                    vec![crate::PipelineStage {
                        plugin: Arc::new(DirenvEnforcer),
                        rules: vec![RuleRevision::new(DIRENV_RULE, DIRENV_REVISION)],
                        failure_policy: ah_domain_types::active_proxy::FallbackPolicy::Passthrough,
                    }],
                );

                let (delivered, decisions, spans) =
                    run_response(Some(&pipeline), &gen_ai.context, body);
                let _ = writeln!(log, "decisions: {decisions:#?}");
                let _ = writeln!(log, "spans: {spans:#?}");
                let delivered = String::from_utf8(delivered).expect("UTF-8 response");
                // The repair really ran: the agent receives the rewritten call.
                assert!(
                    delivered.contains("direnv exec . ls -la src"),
                    "the corrected command was not delivered"
                );
                assert_eq!(
                    decisions
                        .iter()
                        .filter(|d| d.disposition == crate::Disposition::Corrected)
                        .count(),
                    1,
                    "exactly the Bash call is corrected"
                );
                assert_eq!(spans.len(), decisions.len(), "one span per transaction");

                // Vacuity guard: the repaired call's span, parented under the
                // gen_ai span, with the exact rule metadata.
                let attribute = |span: &ah_otel::SpanRecord, key: &str| match span.attribute(key) {
                    Some(ah_otel::AttributeValue::String(value)) => Some(value.clone()),
                    _ => None,
                };
                let corrected: Vec<_> = spans
                    .iter()
                    .filter(|span| {
                        attribute(span, "ah.active_proxy.status").as_deref() == Some("corrected")
                    })
                    .collect();
                assert_eq!(corrected.len(), 1);
                let corrected = corrected[0];
                assert_eq!(corrected.name, "ah.active_proxy.transaction");
                assert_eq!(corrected.kind, ah_otel::SpanKind::Internal);
                assert_eq!(corrected.parent_span_id, Some(gen_ai.context.span_id));
                assert_eq!(corrected.context.trace_id, gen_ai.context.trace_id);
                assert_ne!(corrected.context.span_id, gen_ai.context.span_id);
                assert_eq!(
                    attribute(corrected, "ah.active_proxy.rule_id").as_deref(),
                    Some(DIRENV_RULE)
                );
                assert_eq!(
                    attribute(corrected, "ah.active_proxy.rule_revision").as_deref(),
                    Some(DIRENV_REVISION)
                );
                assert_eq!(
                    attribute(corrected, "ah.active_proxy.decision").as_deref(),
                    Some("corrected")
                );
                assert_eq!(
                    attribute(corrected, "ah.active_proxy.pipeline_revision").as_deref(),
                    Some("pipeline-rev-3")
                );
                // Transaction latency: a closed interval.
                assert!(corrected.start_unix_nanos > 0);
                assert!(corrected.end_unix_nanos >= corrected.start_unix_nanos);
                // Every other item was validated unchanged, under the same parent,
                // and names no rule.
                for span in spans.iter().filter(|span| !std::ptr::eq(*span, corrected)) {
                    assert_eq!(
                        attribute(span, "ah.active_proxy.status").as_deref(),
                        Some("validated")
                    );
                    assert_eq!(span.parent_span_id, Some(gen_ai.context.span_id));
                    assert!(span.attribute("ah.active_proxy.rule_id").is_none());
                }
                // Only metadata: no item content reached a span.
                let rendered = format!("{spans:?}");
                assert!(!rendered.contains("ls -la"), "item content on a span");

                // Negative control: Active Proxy disabled — the same response
                // passes through byte for byte, with no transaction span.
                let (passthrough, decisions, spans) = run_response(None, &gen_ai.context, body);
                assert_eq!(
                    passthrough, body,
                    "the off path delivers the provider bytes"
                );
                assert!(decisions.is_empty());
                assert!(
                    spans.is_empty(),
                    "no ah.active_proxy.transaction span when disabled"
                );
            },
        );
    }
}
