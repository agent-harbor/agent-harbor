// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The LLM boundary the decision framework talks to, and a scripted test
//! double.
//!
//! The Manager's model is the *only* non-deterministic seam in the framework.
//! Modelling it as a trait keeps that seam mockable: production wires a real
//! provider (or the ACP/loop-driver harness) behind [`ManagerLlm`], while tests
//! drive it with [`ScriptedManagerLlm`] — pre-scripted responses keyed to the
//! situation, exactly like the LLM API Proxy / mock-agent scenario mechanism
//! (`specs/Public/Scenario-Format.md`) that the higher-layer harnesses use.
//! No test in this initiative ever contacts a live provider.

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;

use crate::decision::situation::ManagerSituation;

/// Errors from the Manager LLM boundary.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ManagerLlmError {
    /// The scripted double had no response scripted for the requested
    /// situation.
    #[error("no scripted response for situation {0:?}")]
    NoScriptedResponse(&'static str),
    /// A production provider failure.
    #[error("manager LLM error: {0}")]
    Provider(String),
}

/// The seam the framework calls to get the Manager's response to an assembled
/// prompt. Implementations are expected to send `prompt` to the model and
/// return the raw response text (which the framework then parses into a
/// [`ManagerAction`](crate::decision::ManagerAction)).
#[async_trait]
pub trait ManagerLlm: Send + Sync {
    /// Send the assembled prompt for `situation` and return the raw response
    /// text.
    async fn respond(
        &self,
        situation: ManagerSituation,
        prompt: &str,
    ) -> Result<String, ManagerLlmError>;
}

/// A deterministic [`ManagerLlm`] that replays scripted responses keyed by
/// situation.
///
/// This is the unit-layer analogue of a scenario file's `llmResponse` events:
/// a fixed, replayable script with no live provider. It also records every
/// prompt it was asked to respond to, so tests can assert on prompt assembly
/// (that the injected context actually reached the model).
#[derive(Default)]
pub struct ScriptedManagerLlm {
    responses: HashMap<ManagerSituation, String>,
    recorded_prompts: Mutex<Vec<(ManagerSituation, String)>>,
}

impl ScriptedManagerLlm {
    /// A scripted double with no responses yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Script the response for a situation (builder style).
    pub fn with(mut self, situation: ManagerSituation, response: impl Into<String>) -> Self {
        self.responses.insert(situation, response.into());
        self
    }

    /// The prompts this double was asked to respond to, in call order. Lets
    /// tests assert the injected context reached the model.
    pub fn recorded_prompts(&self) -> Vec<(ManagerSituation, String)> {
        self.recorded_prompts.lock().unwrap().clone()
    }
}

#[async_trait]
impl ManagerLlm for ScriptedManagerLlm {
    async fn respond(
        &self,
        situation: ManagerSituation,
        prompt: &str,
    ) -> Result<String, ManagerLlmError> {
        self.recorded_prompts.lock().unwrap().push((situation, prompt.to_string()));
        self.responses
            .get(&situation)
            .cloned()
            .ok_or(ManagerLlmError::NoScriptedResponse(
                situation.template_stem(),
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn scripted_replays_and_records() {
        let llm = ScriptedManagerLlm::new()
            .with(ManagerSituation::HeartbeatDecision, "resp-a")
            .with(ManagerSituation::AnswerImplementerQuestion, "resp-b");

        let a = llm.respond(ManagerSituation::HeartbeatDecision, "prompt-1").await.unwrap();
        assert_eq!(a, "resp-a");

        let recorded = llm.recorded_prompts();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].1, "prompt-1");
    }

    #[tokio::test]
    async fn missing_script_errors() {
        let llm = ScriptedManagerLlm::new();
        let err = llm.respond(ManagerSituation::HeartbeatDecision, "p").await.unwrap_err();
        assert!(matches!(err, ManagerLlmError::NoScriptedResponse(_)));
    }
}
