// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The inputs of a one-shot call (specs/One-Shot-LLM-Calls.md § Inputs).

use std::time::Duration;

use ah_domain_types::AgentSoftware;

use crate::schema::AnswerSchema;

/// The user and tenant a call is made for. Required, with no default
/// (§ Where it runs): the call runs on that user's own client or daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Principal {
    pub user: String,
    pub tenant: String,
}

/// The model a call asks for: a tier of the agent's, or the agent's own
/// model name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelChoice {
    /// `fast`, `balanced` or `strongest`, resolved through the caller's
    /// `agent-config.model-tiers`, else ah-lib's world data for the
    /// installed agent version ([`crate::tier_model`]).
    Tier(String),
    /// A model name the agent understands, passed as it is.
    Named(String),
}

impl Default for ModelChoice {
    /// The `fast` tier (§ Inputs: "Default `fast`").
    fn default() -> Self {
        Self::Tier("fast".to_string())
    }
}

/// The form the answer must take.
#[derive(Debug, Clone)]
pub enum AnswerForm {
    /// Plain text, returned trimmed.
    Text,
    /// A JSON value matching the schema.
    Json(AnswerSchema),
}

/// One one-shot call.
///
/// A caller sets `agent` and `model` only from its own configuration, never
/// from the content of a message (§ Inputs).
#[derive(Debug, Clone)]
pub struct OneShotRequest {
    pub principal: Principal,
    /// A stable label naming the caller, such as `voice.contextual_pass`.
    pub purpose: String,
    /// The agent to launch: the principal's default agent unless the caller's
    /// configuration names another.
    pub agent: AgentSoftware,
    pub model: ModelChoice,
    /// The instructions.
    pub system: String,
    /// The question, already redacted by the caller.
    pub input: String,
    pub answer: AnswerForm,
    /// How long the caller waits, from the call's start.
    pub deadline: Duration,
    /// The session, conversation or utterance the call serves, for its record.
    pub context: Option<String>,
}

impl OneShotRequest {
    /// The prompt the agent receives: the instructions, then the question.
    ///
    /// One argument, because not every agent has a system-prompt option, and
    /// a call must behave the same through every agent.
    pub fn prompt(&self) -> String {
        let system = self.system.trim();
        let input = self.input.trim();
        if system.is_empty() {
            input.to_string()
        } else {
            format!("{system}\n\n{input}")
        }
    }
}
