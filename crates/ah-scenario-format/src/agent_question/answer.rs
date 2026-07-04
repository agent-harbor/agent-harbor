// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Structured answer transport for a genuinely-supported question tool: given a
//! Supported cell's [`ToolCall`](super::translation::ToolCall) and the source
//! event's `expectedAnswer`, build the payload the harness delivers back to the
//! agent through the production delivery path (`Session::deliver`).
//!
//! There is NO chat-text or approval-gate answer path here: those were
//! substitution mechanisms removed in M9. An answer is either a structured tool
//! result (the genuine question tools) or TUI-driven (TUI-only agents).

use serde_json::{Map, Value as JsonValue, json};

use super::capabilities::{AnswerTransport, QuestionAgent};
use super::translation::{ToolCall, label_with_recommendation};
use crate::model::{AgentQuestionData, QuestionKind, QuestionSpec};

/// The structured answer payload for a genuine question-tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StructuredAnswer {
    /// A tool-result JSON payload matching the agent's answer shape.
    ToolResult(JsonValue),
    /// A Goose elicitation accept payload.
    GooseAccept(JsonValue),
    /// A TUI-driven answer: no structured payload — drive via [`super::tui`].
    Tui,
}

/// Build the structured answer for a supported tool call over `event`.
pub fn build_answer(call: &ToolCall, event: &AgentQuestionData) -> StructuredAnswer {
    match call.transport {
        AnswerTransport::ToolResult => {
            StructuredAnswer::ToolResult(tool_result_for(call.agent, event))
        }
        AnswerTransport::StructuredMcp => {
            StructuredAnswer::GooseAccept(goose_elicitation_result(event))
        }
        AnswerTransport::Tui => StructuredAnswer::Tui,
    }
}

/// Resolve the selected option labels for a choice question, mapping ids →
/// labels where the answer used ids.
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

/// Build the tool-result payload for a genuine question tool, keyed to the
/// agent's answer-keying convention.
fn tool_result_for(agent: QuestionAgent, event: &AgentQuestionData) -> JsonValue {
    match agent {
        // Claude/Gemini/Grok/OpenCode key answers by question text.
        QuestionAgent::Claude
        | QuestionAgent::Gemini
        | QuestionAgent::Grok
        | QuestionAgent::OpenCode => {
            let mut answers = Map::new();
            for q in &event.questions {
                answers.insert(q.prompt.clone(), answer_value_for_question(q));
            }
            json!({ "answers": answers })
        }
        // Codex keys by id.
        QuestionAgent::Codex => {
            let mut answers = Map::new();
            for q in &event.questions {
                let key = q.id.clone().unwrap_or_else(|| q.prompt.clone());
                answers.insert(key, answer_value_for_question(q));
            }
            json!({ "answers": answers })
        }
        // Cline answers a single question by selected text.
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

/// The Goose elicitation accept payload.
fn goose_elicitation_result(event: &AgentQuestionData) -> JsonValue {
    let mut content = Map::new();
    for q in &event.questions {
        content.insert(
            super::translation::question_id(q),
            answer_value_for_question(q),
        );
    }
    json!({ "action": "accept", "content": content })
}
