// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`DecisionFramework`] — the M0 "decide" pipeline.
//!
//! Given a [`DecisionPoint`] (a parked question or a turn-end report), the
//! assembled [`DecisionContext`], and a [`ConsentBoundary`], the framework:
//!
//! 1. selects the situation + template from the decision point,
//! 2. assembles the cache-efficient prompt ([`PromptAssembler`]),
//! 3. asks the [`ManagerLlm`] boundary for a response (scripted in tests),
//! 4. parses the response into a typed [`ManagerAction`], and
//! 5. clamps the action to the consent boundary.
//!
//! It stops there: **carrying out** the action (delivering via
//! `Session::deliver`) is **M1** and is intentionally not implemented here.

use crate::decision::action::{ManagerAction, ParseActionError};
use crate::decision::boundary::{ConsentBoundary, ConsentDecision};
use crate::decision::context::{DecisionContext, DecisionPoint};
use crate::decision::llm::{ManagerLlm, ManagerLlmError};
use crate::decision::prompt::{AssembledPrompt, PromptAssembler, PromptError};
use crate::decision::situation::ManagerSituation;

/// Errors from running the decision pipeline.
#[derive(Debug, thiserror::Error)]
pub enum DecisionError {
    /// Prompt assembly failed (missing template, unfilled placeholder).
    #[error(transparent)]
    Prompt(#[from] PromptError),
    /// The Manager LLM boundary failed.
    #[error(transparent)]
    Llm(#[from] ManagerLlmError),
    /// The Manager's response could not be parsed into an action.
    #[error(transparent)]
    Parse(#[from] ParseActionError),
}

/// The result of a decision: which situation was surfaced, the assembled
/// prompt, the parsed action, and the consent-clamped decision.
#[derive(Debug, Clone)]
pub struct DecisionOutcome {
    /// The situation the decision point mapped to.
    pub situation: ManagerSituation,
    /// The assembled prompt (cache prefix + full).
    pub prompt: AssembledPrompt,
    /// The action the Manager chose (as parsed from its response), before the
    /// consent boundary is applied.
    pub chosen: ManagerAction,
    /// The action after clamping to the consent boundary — either
    /// [`ConsentDecision::Act`] (M1 may carry it out) or
    /// [`ConsentDecision::DeferToHuman`].
    pub consent: ConsentDecision,
}

impl DecisionOutcome {
    /// `true` if the Manager may act on this outcome (within boundary).
    pub fn may_act(&self) -> bool {
        self.consent.is_act()
    }
}

/// The M0 decision framework. Holds the prompt assembler and the LLM boundary.
pub struct DecisionFramework<L: ManagerLlm> {
    assembler: PromptAssembler,
    llm: L,
}

impl<L: ManagerLlm> DecisionFramework<L> {
    /// Build the framework over a prompt assembler and an LLM boundary.
    pub fn new(assembler: PromptAssembler, llm: L) -> Self {
        Self { assembler, llm }
    }

    /// Run the full decide pipeline for a decision point.
    pub async fn decide(
        &self,
        decision_point: &DecisionPoint,
        context: &DecisionContext,
        consent: &ConsentBoundary,
    ) -> Result<DecisionOutcome, DecisionError> {
        let situation = decision_point.situation();
        // An answer is permitted by the flag of the wait it answers, and the
        // Manager is shown that boundary (`specs/Agent-Question-Automation.md`
        // § "Mapping onto `ConsentBoundary`").
        let consent = consent.for_gate(decision_point.gate());
        let prompt = self.assembler.assemble(decision_point, context, &consent)?;
        let response = self.llm.respond(situation, &prompt.full).await?;
        let chosen = ManagerAction::parse(&response)?;
        let consent = consent.evaluate(chosen.clone());
        Ok(DecisionOutcome {
            situation,
            prompt,
            chosen,
            consent,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decision::action::ManagerActionKind;
    use crate::decision::llm::ScriptedManagerLlm;
    use ah_lib_loader::AhLib;

    fn framework(llm: ScriptedManagerLlm) -> DecisionFramework<ScriptedManagerLlm> {
        DecisionFramework::new(PromptAssembler::new(AhLib::embedded()), llm)
    }

    #[tokio::test]
    async fn turn_end_yields_continue() {
        let llm = ScriptedManagerLlm::new().with(
            ManagerSituation::HeartbeatDecision,
            r#"On track. {"action":"continue","message":"please continue"}"#,
        );
        let dp = DecisionPoint::turn_end("Implemented parser.", vec!["step".into()]);
        let ctx = DecisionContext::neutral("/repo/specs");
        let out = framework(llm)
            .decide(&dp, &ctx, &ConsentBoundary::conservative())
            .await
            .expect("decide");
        assert_eq!(out.situation, ManagerSituation::HeartbeatDecision);
        assert_eq!(out.chosen.kind(), ManagerActionKind::Continue);
        assert!(out.may_act());
    }

    #[tokio::test]
    async fn parked_answer_deferred_under_conservative_boundary() {
        let llm = ScriptedManagerLlm::new().with(
            ManagerSituation::AnswerImplementerQuestion,
            r#"{"action":"answer_blocking_question","answer":"Use SQLite."}"#,
        );
        let dp = DecisionPoint::parked("fr-1", "Which DB?", vec![]);
        let ctx = DecisionContext::neutral("/repo/specs");
        let out = framework(llm)
            .decide(&dp, &ctx, &ConsentBoundary::conservative())
            .await
            .expect("decide");
        // Chosen answer, but boundary defers it to the human.
        assert_eq!(out.chosen.kind(), ManagerActionKind::AnswerBlockingQuestion);
        assert!(!out.may_act());
        assert!(matches!(out.consent, ConsentDecision::DeferToHuman(_)));
    }
}
