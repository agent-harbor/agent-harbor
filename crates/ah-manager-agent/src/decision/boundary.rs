// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Consent/safety boundary configuration (deliverable 6): which decisions and
//! questions the Manager may act on vs. defer to the human.
//!
//! Per `specs/Manager-Agent.md` §"The decision the Manager is asked to
//! make" and the shared prompt prefix (§"YOUR STANDING OBJECTIVES" #4), the
//! Manager must "respect the developer's consent/safety boundary … Defer to
//! the human for anything outside your boundary." This type is the machine
//! representation of that boundary, injected into the templates as
//! `{{CONSENT_BOUNDARY}}` and enforced by the framework after the LLM chooses.

use ah_domain_types::AutoAnswerCategory;
use serde::{Deserialize, Serialize};

use crate::decision::action::{ManagerAction, ManagerActionKind};
use crate::decision::context::QuestionGate;

/// Compile a resolved set of [`AutoAnswerCategory`] values (the `--auto-answer`
/// knob) into a [`ConsentBoundary`] fed into
/// [`DecisionFramework::decide`](crate::decision::DecisionFramework::decide).
///
/// Mapping (per `specs/Agent-Question-Automation.md` §"Mapping onto
/// `ConsentBoundary`"):
///
/// - `questions` → `allow_answer_blocking = true` (answering a question)
/// - `permissions` → `allow_answer_permission = true` (answering a
///   permission gate; `questions` alone never permits it, operator decision
///   2026-11-11)
/// - `feedback` → `allow_async_feedback = true`
/// - `product-decisions` → `allow_product_decision = true`
/// - `allow_continue` is **always** `true` (a bare "please continue" is the
///   safest action, permitted even under `--auto-answer none`)
/// - `all` sets every gated flag `true`
/// - `none` (or an empty set) leaves only `allow_continue = true`
///
/// The shortcuts compose with explicit categories: any `all` in the set turns
/// every flag on; `none` contributes nothing (it is the empty-set shorthand).
///
/// `safety-prompts` is deliberately absent from the mapping. It does not
/// describe a decision the Manager makes from a question's text — it permits
/// answering a third-party agent's own confirmation for a destructive
/// command — so it has no boundary flag and is read instead with
/// [`ah_domain_types::safety_prompts_enabled`]
/// (`specs/Agent-Safety-Prompts.md` §"Auto-accepting safety prompts").
pub fn consent_boundary_from_categories(categories: &[AutoAnswerCategory]) -> ConsentBoundary {
    let mut boundary = ConsentBoundary {
        allow_continue: true,
        allow_async_feedback: false,
        allow_answer_blocking: false,
        allow_answer_permission: false,
        allow_product_decision: false,
    };
    for category in categories {
        match category {
            AutoAnswerCategory::Questions => boundary.allow_answer_blocking = true,
            AutoAnswerCategory::Permissions => boundary.allow_answer_permission = true,
            AutoAnswerCategory::Feedback => boundary.allow_async_feedback = true,
            AutoAnswerCategory::ProductDecisions => boundary.allow_product_decision = true,
            AutoAnswerCategory::All => {
                boundary.allow_async_feedback = true;
                boundary.allow_answer_blocking = true;
                boundary.allow_answer_permission = true;
                boundary.allow_product_decision = true;
            }
            // The empty-set shorthand contributes nothing (all gated flags stay
            // whatever the rest of the set implies; on its own it leaves only
            // `allow_continue`).
            AutoAnswerCategory::None => {}
            // Not a boundary flag: see the mapping note above. Named here only
            // because the match is exhaustive.
            AutoAnswerCategory::SafetyPrompts => {}
        }
    }
    boundary
}

/// The consent/safety boundary the Manager operates within.
///
/// The flags mirror the four action kinds, the answer to a blocking wait
/// having two: one for a question, one for a permission gate. A `false` flag
/// means the
/// Manager must **defer to the human** for that action even if it chose it.
/// The framework clamps the chosen action against this boundary
/// ([`ConsentBoundary::evaluate`]), so the boundary is enforced in code, not
/// merely advertised in the prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct ConsentBoundary {
    /// May the Manager tell the implementer to continue / steer it?
    /// (Almost always `true` — a bare "please continue" is the safest action.)
    pub allow_continue: bool,
    /// May the Manager open an async feedback request while steering work?
    pub allow_async_feedback: bool,
    /// May the Manager answer a question the agent is blocked on, on the user's
    /// behalf?
    pub allow_answer_blocking: bool,
    /// May the Manager answer a permission gate the agent is blocked on (and
    /// so decide whether the gated operation runs)? Separate from
    /// [`allow_answer_blocking`](Self::allow_answer_blocking): answering a
    /// gate needs the `permissions` category (`specs/Agent-Question-Automation.md`
    /// § "Mapping onto `ConsentBoundary`"). Absent in a serialized boundary
    /// from before the split, where it reads as not permitted.
    #[serde(default)]
    pub allow_answer_permission: bool,
    /// May the Manager make a product decision itself?
    pub allow_product_decision: bool,
}

impl ConsentBoundary {
    /// The **conservative** default: the Manager may keep work moving (continue
    /// / async feedback) but must defer any answer-a-question or product
    /// decision to the human. This is the low-risk posture used when no
    /// explicit boundary is configured.
    pub const fn conservative() -> Self {
        Self {
            allow_continue: true,
            allow_async_feedback: true,
            allow_answer_blocking: false,
            allow_answer_permission: false,
            allow_product_decision: false,
        }
    }

    /// The **permissive** boundary: the Manager may take any of the four
    /// actions. Combined with a high autonomy bias this lets it decide product
    /// questions aligned with the authoritative requirements.
    pub const fn permissive() -> Self {
        Self {
            allow_continue: true,
            allow_async_feedback: true,
            allow_answer_blocking: true,
            allow_answer_permission: true,
            allow_product_decision: true,
        }
    }

    /// The boundary for answering `gate`: the answer to a blocking wait is
    /// permitted by the flag of the wait it answers. At a permission gate
    /// [`allow_answer_blocking`](Self::allow_answer_blocking) takes the value
    /// of [`allow_answer_permission`](Self::allow_answer_permission), so the
    /// framework's clamp and the boundary the Manager is shown both read the
    /// gate's flag. At a question, or at no wait, the boundary is unchanged.
    pub const fn for_gate(self, gate: Option<QuestionGate>) -> Self {
        match gate {
            Some(QuestionGate::Permission) => Self {
                allow_answer_blocking: self.allow_answer_permission,
                ..self
            },
            Some(QuestionGate::Question) | None => self,
        }
    }

    /// Whether a given action kind is permitted by this boundary. A reframe
    /// and a pass-on are permitted by every boundary: they decide nothing for
    /// the user.
    pub fn allows(&self, kind: ManagerActionKind) -> bool {
        match kind {
            ManagerActionKind::Continue => self.allow_continue,
            ManagerActionKind::ContinueWhileAskingAsync => self.allow_async_feedback,
            ManagerActionKind::AnswerBlockingQuestion => self.allow_answer_blocking,
            ManagerActionKind::MakeProductDecision => self.allow_product_decision,
            // Neither decides anything for the user: a reframe asks the
            // developer, a pass-on leaves the question with them. Whether the
            // Manager evaluates the item at all is the session's consent,
            // checked before it is asked (FM-AREQ55).
            ManagerActionKind::Reframe | ManagerActionKind::PassOn => true,
        }
    }

    /// Evaluate a chosen action against this boundary.
    ///
    /// If the action is permitted, returns [`ConsentDecision::Act`]. If not,
    /// returns [`ConsentDecision::DeferToHuman`] carrying the disallowed action
    /// so the caller can leave the request open for the normal human
    /// Input-Required flow (as the templates instruct).
    pub fn evaluate(&self, action: ManagerAction) -> ConsentDecision {
        if self.allows(action.kind()) {
            ConsentDecision::Act(action)
        } else {
            ConsentDecision::DeferToHuman(action)
        }
    }

    /// Render as a compact deterministic block for `{{CONSENT_BOUNDARY}}`.
    pub(crate) fn render(&self) -> String {
        format!(
            "continue={} async_feedback={} answer_blocking={} product_decision={}",
            self.allow_continue,
            self.allow_async_feedback,
            self.allow_answer_blocking,
            self.allow_product_decision,
        )
    }
}

impl Default for ConsentBoundary {
    /// The [`conservative`](ConsentBoundary::conservative) posture.
    fn default() -> Self {
        Self::conservative()
    }
}

/// The outcome of clamping a chosen action to the consent boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConsentDecision {
    /// The action is within the boundary; the Manager may carry it out (that is
    /// M1's job).
    Act(ManagerAction),
    /// The action is outside the boundary; it must be deferred to the human.
    /// Carries the action the Manager *wanted* so it can be surfaced/logged.
    DeferToHuman(ManagerAction),
}

impl ConsentDecision {
    /// `true` if the Manager may act (within boundary).
    pub fn is_act(&self) -> bool {
        matches!(self, ConsentDecision::Act(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer() -> ManagerAction {
        ManagerAction {
            action: ManagerActionKind::AnswerBlockingQuestion,
            message: None,
            feedback_question: None,
            answer: Some("Use SQLite.".into()),
            decision: None,
            rationale: None,
            reason: None,
            spec_refs: Vec::new(),
            sources: Vec::new(),
            reframed_request_id: None,
        }
    }

    #[test]
    fn conservative_defers_blocking_answer() {
        let d = ConsentBoundary::conservative().evaluate(answer());
        assert!(matches!(d, ConsentDecision::DeferToHuman(_)));
    }

    #[test]
    fn permissive_allows_blocking_answer() {
        let d = ConsentBoundary::permissive().evaluate(answer());
        assert!(d.is_act());
    }

    /// FM-AREQ55: a reframe or a pass-on decides nothing for the user, so
    /// every boundary allows both, down to one that consents to nothing
    /// else (not even `continue`) and at a permission gate. Whether the
    /// Manager evaluates the item at all is the session's consent, checked
    /// before it is asked.
    #[test]
    fn reframe_and_pass_on_are_allowed_by_every_boundary() {
        let nothing = ConsentBoundary {
            allow_continue: false,
            allow_async_feedback: false,
            allow_answer_blocking: false,
            allow_answer_permission: false,
            allow_product_decision: false,
        };
        for boundary in [
            nothing,
            ConsentBoundary::conservative(),
            ConsentBoundary::permissive(),
            consent_boundary_from_categories(&[]),
            consent_boundary_from_categories(&[AutoAnswerCategory::Questions])
                .for_gate(Some(QuestionGate::Permission)),
        ] {
            for kind in [ManagerActionKind::Reframe, ManagerActionKind::PassOn] {
                assert!(boundary.allows(kind), "{kind:?} under {boundary:?}");
            }
        }
    }

    #[test]
    fn continue_is_allowed_even_conservatively() {
        let cont = ManagerAction {
            action: ManagerActionKind::Continue,
            message: Some("please continue".into()),
            feedback_question: None,
            answer: None,
            decision: None,
            rationale: None,
            reason: None,
            spec_refs: Vec::new(),
            sources: Vec::new(),
            reframed_request_id: None,
        };
        assert!(ConsentBoundary::conservative().evaluate(cont).is_act());
    }
}
