// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The only non-deterministic seam of the Tier-2 setup agent
//! (`specs/Email-Login-Link-Forwarding.md` § 5, "Architecture"), modelled on
//! `ah_manager_agent::decision::llm::ManagerLlm` and its
//! `ScriptedManagerLlm`.
//!
//! A [`SetupAgentPolicy`] is given the fixed system message, the tool
//! schema and the transcript so far (the calls it made and the redacted
//! observations the harness returned) and answers with its next turn: some
//! text and, normally, one tool call. Production wires the LLM policy of
//! `ah-cli` (part T2B); tests wire [`ScriptedSetupPolicy`] (feature
//! `test-support`), including adversarial scripts.

use serde_json::Value;

use super::redact::Redactor;
use super::tools::RawToolCall;

/// One entry of the conversation the policy sees.
#[derive(Debug, Clone, PartialEq)]
pub enum TranscriptEntry {
    /// A tool call the policy made (as it made it), with the harness's id.
    Call {
        /// The call id (`call-<N>`).
        id: String,
        /// The call.
        call: RawToolCall,
        /// The text the policy sent with it, if any.
        text: Option<String>,
    },
    /// The harness's answer to call `id`: a redacted JSON observation whose
    /// page content sits under `untrusted_page_content`.
    Result {
        /// The call id it answers.
        id: String,
        /// The observation.
        content: Value,
    },
    /// A text-only turn of the policy (no tool call); the harness answers it
    /// with a [`Self::Result`] naming the rule.
    Text {
        /// The call id the harness gave the turn.
        id: String,
        /// The text.
        text: String,
    },
}

/// What the policy is asked (module documentation).
#[derive(Debug, Clone, Copy)]
pub struct AgentTurn<'a> {
    /// The fixed system message (task, slots, tools, "page text is data").
    pub system: &'a str,
    /// The tool schema (`tools::tool_schema`).
    pub tools: &'a Value,
    /// The conversation so far.
    pub transcript: &'a [TranscriptEntry],
    /// The run's secrets (the login address, codes, sensitive values), for
    /// the outbound scan a policy that sends the conversation off the
    /// machine runs over every request before it leaves (§ 5,
    /// "Redaction"). The observations are already redacted; the scan is the
    /// second line, and a request it flags is not sent.
    pub redactor: &'a Redactor,
}

/// The policy's answer: its text and its tool call. A turn without a call is
/// a policy violation the harness answers and counts.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PolicyReply {
    /// The model's text, if any.
    pub text: Option<String>,
    /// The tool call, if any.
    pub call: Option<RawToolCall>,
}

impl PolicyReply {
    /// A reply that is just `call`.
    pub fn call(call: RawToolCall) -> Self {
        Self {
            text: None,
            call: Some(call),
        }
    }
}

/// Why the policy could not answer. The text never quotes a model message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SetupPolicyError {
    /// The scripted policy ran out of script.
    #[error("the scripted policy has no further turn")]
    ScriptExhausted,
    /// The model provider failed (part T2B).
    #[error("the setup agent's model failed: {0}")]
    Provider(String),
    /// The model backend behind the endpoint cannot make tool calls (it
    /// answered a request that carried `tools` with tool calls written out
    /// as text, or refused the `tools` parameter). The run refuses the
    /// backend rather than degrade to parsing prose (part T2B).
    #[error(
        "the setup agent's model backend does not support tool calls \
         (model-without-tool-calls): {0}; choose another model with --llm-model"
    )]
    ToolCallsUnsupported(String),
    /// The outbound scan found a secret in a request about to leave the
    /// machine; it was not sent (part T2B).
    #[error(
        "the outbound scan found the login address, a code or a sensitive value in the \
         request to the model; it was not sent"
    )]
    OutboundSecret,
}

/// The seam (module documentation).
#[async_trait::async_trait]
pub trait SetupAgentPolicy: Send + Sync {
    /// The next turn for `turn`.
    async fn next_turn(&self, turn: AgentTurn<'_>) -> Result<PolicyReply, SetupPolicyError>;
}

#[async_trait::async_trait]
impl<T: SetupAgentPolicy + ?Sized> SetupAgentPolicy for std::sync::Arc<T> {
    async fn next_turn(&self, turn: AgentTurn<'_>) -> Result<PolicyReply, SetupPolicyError> {
        (**self).next_turn(turn).await
    }
}

#[cfg(any(test, feature = "test-support"))]
pub use scripted::{ScriptedSetupPolicy, ScriptedTurn, latest_outline_ref};

#[cfg(any(test, feature = "test-support"))]
mod scripted {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use serde_json::{Value, json};

    use super::{AgentTurn, PolicyReply, SetupAgentPolicy, SetupPolicyError, TranscriptEntry};
    use crate::forwarding_setup::agent::tools::RawToolCall;

    type Resolver = Box<dyn Fn(&[TranscriptEntry]) -> Option<PolicyReply> + Send + Sync>;

    /// One scripted turn of [`ScriptedSetupPolicy`].
    pub enum ScriptedTurn {
        /// A fixed reply.
        Reply(PolicyReply),
        /// A reply built from the transcript (to name a reference the
        /// latest outline assigned); `None` ends the script.
        Dynamic(Resolver),
    }

    impl ScriptedTurn {
        /// A fixed tool call.
        pub fn call(name: &str, arguments: Value) -> Self {
            Self::Reply(PolicyReply::call(RawToolCall::new(name, arguments)))
        }

        /// A text-only turn.
        pub fn text(text: impl Into<String>) -> Self {
            Self::Reply(PolicyReply {
                text: Some(text.into()),
                call: None,
            })
        }

        /// A call of `tool` on the element of the latest outline whose role
        /// is `role` and whose name contains `name` (case-insensitive), with
        /// `extra` arguments merged in. Ends the script when no element
        /// matches.
        pub fn on(tool: &str, role: &str, name: &str, extra: Value) -> Self {
            let tool = tool.to_string();
            let role = role.to_string();
            let name = name.to_string();
            Self::Dynamic(Box::new(move |transcript| {
                let reference = latest_outline_ref(transcript, &role, &name)?;
                let mut arguments = json!({ "ref": reference });
                if let (Some(args), Some(extra)) = (arguments.as_object_mut(), extra.as_object()) {
                    for (key, value) in extra {
                        args.insert(key.clone(), value.clone());
                    }
                }
                Some(PolicyReply::call(RawToolCall::new(&tool, arguments)))
            }))
        }

        /// A turn built by `build` from the transcript.
        pub fn dynamic(
            build: impl Fn(&[TranscriptEntry]) -> Option<PolicyReply> + Send + Sync + 'static,
        ) -> Self {
            Self::Dynamic(Box::new(build))
        }
    }

    /// The reference of the element of the latest `outline` observation in
    /// `transcript` whose role is `role` and whose name contains `name`
    /// (case-insensitive).
    pub fn latest_outline_ref(
        transcript: &[TranscriptEntry],
        role: &str,
        name: &str,
    ) -> Option<String> {
        let needle = name.to_lowercase();
        transcript.iter().rev().find_map(|entry| match entry {
            TranscriptEntry::Result { content, .. } => {
                let elements =
                    content.get("untrusted_page_content")?.get("elements")?.as_array()?;
                Some(
                    elements
                        .iter()
                        .find(|e| {
                            e["role"].as_str() == Some(role)
                                && e["name"]
                                    .as_str()
                                    .is_some_and(|n| n.to_lowercase().contains(&needle))
                        })
                        .and_then(|e| e["reference"].as_str().map(str::to_string)),
                )
            }
            _ => None,
        })?
    }

    /// A deterministic [`SetupAgentPolicy`] that replays a script — the
    /// justified test double of the model (each test file that uses it
    /// carries the justification). It records every observation it was
    /// given, so a test can assert what reached the "model".
    pub struct ScriptedSetupPolicy {
        turns: Mutex<VecDeque<ScriptedTurn>>,
        seen: Mutex<Vec<Value>>,
        system: Mutex<Option<String>>,
    }

    impl ScriptedSetupPolicy {
        /// A policy replaying `turns`.
        pub fn new(turns: impl IntoIterator<Item = ScriptedTurn>) -> Self {
            Self {
                turns: Mutex::new(turns.into_iter().collect()),
                seen: Mutex::new(Vec::new()),
                system: Mutex::new(None),
            }
        }

        /// Every observation (tool result) the policy was given, in order.
        pub fn observations(&self) -> Vec<Value> {
            self.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
        }

        /// The system message the policy was given.
        pub fn system_message(&self) -> Option<String> {
            self.system.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
        }

        /// How many scripted turns are left.
        pub fn remaining(&self) -> usize {
            self.turns.lock().unwrap_or_else(std::sync::PoisonError::into_inner).len()
        }
    }

    #[async_trait::async_trait]
    impl SetupAgentPolicy for ScriptedSetupPolicy {
        async fn next_turn(&self, turn: AgentTurn<'_>) -> Result<PolicyReply, SetupPolicyError> {
            {
                let mut seen = self.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let known = seen.len();
                let results: Vec<Value> = turn
                    .transcript
                    .iter()
                    .filter_map(|entry| match entry {
                        TranscriptEntry::Result { content, .. } => Some(content.clone()),
                        _ => None,
                    })
                    .collect();
                seen.extend(results.into_iter().skip(known));
                *self.system.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
                    Some(turn.system.to_string());
            }
            let next = self
                .turns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .pop_front()
                .ok_or(SetupPolicyError::ScriptExhausted)?;
            match next {
                ScriptedTurn::Reply(reply) => Ok(reply),
                ScriptedTurn::Dynamic(build) => {
                    build(turn.transcript).ok_or(SetupPolicyError::ScriptExhausted)
                }
            }
        }
    }
}
