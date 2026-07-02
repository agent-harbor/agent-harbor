// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Structured answer transport: given a translated question and the source
//! event's `expectedAnswer`, build the payload the harness delivers back to the
//! agent through the production delivery path (`Session::deliver`).
//!
//! Two transports exist (spec §Per-Agent Mapping): a **structured** answer
//! (ACP/tool result or permission response) where the agent asks via a
//! tool/permission request, and a **TUI-driven** answer (keystrokes) where the
//! agent only renders the question in its terminal UI (see [`super::tui`]).

use serde_json::{Map, Value as JsonValue, json};

use super::translation::{
    QuestionAgent, QuestionMechanism, Translation, label_with_recommendation, question_id,
};
use crate::model::{AgentQuestionData, QuestionKind, QuestionSpec};

/// Which transport carries the answer back to the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerTransport {
    /// Delivered as the structured tool result (Claude/Gemini/Codex/Cline).
    ToolResult,
    /// Delivered as an ACP/MCP permission-request outcome (Goose confirmation,
    /// Continue/OpenCode policy gate).
    Permission,
    /// Delivered as a plain assistant chat-text reply (Continue/OpenCode
    /// free-form/choice).
    ChatText,
    /// Delivered by simulating user input in the terminal (Aider, TUI fallback).
    Tui,
}

/// The structured answer payload for one agent, keyed to its transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StructuredAnswer {
    /// A tool-result JSON payload matching the agent's answer shape.
    ToolResult(JsonValue),
    /// An ACP permission outcome: the selected `optionId`.
    Permission { option_id: String },
    /// A plain chat-text reply.
    ChatText(String),
    /// A TUI-driven answer: no structured payload — drive via [`super::tui`].
    Tui,
}

/// Build the structured answer for a translation of `event`.
///
/// Returns `Tui` for agents that only accept a terminal-driven answer; callers
/// must then use the [`super::tui`] driver over the recorded screen model.
pub fn build_answer(translation: &Translation, event: &AgentQuestionData) -> StructuredAnswer {
    match &translation.mechanism {
        QuestionMechanism::ToolCall { .. } => {
            StructuredAnswer::ToolResult(tool_result_for(translation.agent, event))
        }
        QuestionMechanism::GooseElicitation {
            is_confirmation, ..
        } => {
            if *is_confirmation {
                StructuredAnswer::Permission {
                    option_id: confirmation_option_id(event),
                }
            } else {
                StructuredAnswer::ToolResult(goose_elicitation_result(event))
            }
        }
        QuestionMechanism::AcpPermission { .. } => StructuredAnswer::Permission {
            option_id: confirmation_option_id(event),
        },
        QuestionMechanism::ChatText { .. } => StructuredAnswer::ChatText(chat_text_answer(event)),
        QuestionMechanism::Tui { .. } => StructuredAnswer::Tui,
    }
}

/// The ACP `optionId` for a confirmation answer (`allow_once` / `reject_once`).
fn confirmation_option_id(event: &AgentQuestionData) -> String {
    let confirm = event.questions.first().and_then(|q| q.expected_answer.confirm).unwrap_or(false);
    if confirm {
        "allow_once".into()
    } else {
        "reject_once".into()
    }
}

/// Resolve the selected option labels for a choice question, mapping ids →
/// labels where the answer used ids.
///
/// When `render_recommendation` is set the labels are rendered exactly as the
/// agent presented them (with the `(Recommended)` convention applied), so a
/// structured tool-result answer references the same string the tool input
/// showed. Chat-text answers pass `false` for a natural, unsuffixed reply.
fn selected_labels(question: &QuestionSpec, render_recommendation: bool) -> Vec<String> {
    let answer = &question.expected_answer;
    let render = |option: &crate::model::QuestionOption| {
        if render_recommendation {
            label_with_recommendation(option)
        } else {
            option.label.clone()
        }
    };
    if let Some(labels) = &answer.option_labels {
        if let Some(options) = &question.options {
            return labels
                .iter()
                .map(|label| {
                    options
                        .iter()
                        .find(|o| &o.label == label)
                        .map(render)
                        .unwrap_or_else(|| label.clone())
                })
                .collect();
        }
        return labels.clone();
    }
    if let Some(ids) = &answer.option_ids {
        if let Some(options) = &question.options {
            return ids
                .iter()
                .filter_map(|id| {
                    options.iter().find(|o| o.id.as_deref() == Some(id.as_str())).map(render)
                })
                .collect();
        }
    }
    Vec::new()
}

/// The plain chat-text answer for a free-form/choice question.
fn chat_text_answer(event: &AgentQuestionData) -> String {
    let mut parts = Vec::new();
    for q in &event.questions {
        match q.kind {
            QuestionKind::FreeForm => {
                if let Some(text) = &q.expected_answer.text {
                    parts.push(text.clone());
                }
            }
            QuestionKind::Confirmation => {
                let yes = q.expected_answer.confirm.unwrap_or(false);
                parts.push(if yes {
                    "yes".to_string()
                } else {
                    "no".to_string()
                });
            }
            QuestionKind::SingleChoice | QuestionKind::MultiChoice => {
                parts.push(selected_labels(q, false).join(", "));
            }
        }
    }
    parts.join("\n")
}

/// Build the tool-result payload for a structured-tool agent, matching the
/// agent's answer-keying convention (Claude/Gemini key by question text; Codex
/// by id; Cline by option # or text).
fn tool_result_for(agent: QuestionAgent, event: &AgentQuestionData) -> JsonValue {
    match agent {
        // Claude keys answers by question text: { answers: { "<question>": "<label>" } }.
        QuestionAgent::Claude | QuestionAgent::Gemini => {
            let mut answers = Map::new();
            for q in &event.questions {
                answers.insert(q.prompt.clone(), answer_value_for_question(q));
            }
            json!({ "answers": answers })
        }
        // Codex keys by id: { answers: { "<id>": "<label>" } }.
        QuestionAgent::Codex => {
            let mut answers = Map::new();
            for q in &event.questions {
                let key = q.id.clone().unwrap_or_else(|| q.prompt.clone());
                answers.insert(key, answer_value_for_question(q));
            }
            json!({ "answers": answers })
        }
        // Cline answers a single question by selected text (or the free-form text).
        QuestionAgent::Cline => {
            let first = event.questions.first();
            let value = first.map(answer_value_for_question).unwrap_or(JsonValue::Null);
            json!({ "answer": value })
        }
        _ => JsonValue::Null,
    }
}

/// The answer value for one question: the free-form text, the selected label(s),
/// or the confirmation string.
fn answer_value_for_question(question: &QuestionSpec) -> JsonValue {
    match question.kind {
        QuestionKind::FreeForm => json!(question.expected_answer.text.clone().unwrap_or_default()),
        QuestionKind::Confirmation => {
            let yes = question.expected_answer.confirm.unwrap_or(false);
            json!(if yes { "Yes" } else { "No" })
        }
        QuestionKind::SingleChoice => {
            json!(selected_labels(question, true).first().cloned().unwrap_or_default())
        }
        QuestionKind::MultiChoice => json!(selected_labels(question, true)),
    }
}

/// The Goose elicitation accept payload: a JSON object keyed by the same derived
/// question id the elicitation schema (built in translation) uses.
fn goose_elicitation_result(event: &AgentQuestionData) -> JsonValue {
    let mut content = Map::new();
    for q in &event.questions {
        content.insert(question_id(q), answer_value_for_question(q));
    }
    json!({ "action": "accept", "content": content })
}

/// Convenience: the transport used to deliver an answer for `event` under `agent`.
pub fn transport_for(agent: QuestionAgent, event: &AgentQuestionData) -> AnswerTransport {
    super::translate(agent, event).transport
}
