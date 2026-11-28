// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Building the *genuine* per-agent question-tool call for a Supported
//! `agentQuestion` cell.
//!
//! This is the no-substitution successor to the earlier translation/degradation
//! layer. The validity gate ([`super::capabilities::classify`]) decides whether a
//! cell is Supported at all; this module only shapes the tool-input JSON for a
//! genuinely supported tool call (e.g. Claude `AskUserQuestion`, Codex
//! `request_user_input`), matching the captured schema shape
//! (Agent-Request-Fixtures M2).
//!
//! There is NO cross-mechanism substitution here and NO silent shape-collapse:
//! the ACP `request_permission` approval gate is a separate tool-approval
//! capability (never a question), and unsupported kinds are rejected by
//! `classify`, not reshaped. The only intra-tool behavior kept is the genuine
//! free-form "Other" option the real tools add inside a choice call, which the
//! capability registry records as a supported `FreeForm` kind.

use serde_json::{Map, Value as JsonValue, json};

use super::capabilities::{AnswerTransport, QuestionAgent, QuestionMechanism};
use crate::model::{AgentQuestionData, QuestionKind, QuestionOption, QuestionSpec};

/// One genuinely-supported question shaped for a single agent's question tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShapedQuestion {
    /// The stable id (source `id`, else derived from the prompt).
    pub id: String,
    /// The question prompt, verbatim.
    pub prompt: String,
    /// The header/chip label, if the agent renders one.
    pub header: Option<String>,
    /// The question kind (already validated as genuinely supported).
    pub kind: QuestionKind,
    /// The option set as this agent would present it.
    pub options: Vec<ShapedOption>,
}

/// A single option shaped for a genuine question-tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShapedOption {
    /// The option id, if the agent keys on ids (Codex); else `None`.
    pub id: Option<String>,
    /// The rendered label (with the `(Recommended)` convention applied).
    pub label: String,
    /// The description, kept only where the agent supports it.
    pub description: Option<String>,
    /// The preview artifact, kept only for Claude single-select.
    pub preview: Option<String>,
}

/// The full result of shaping an `agentQuestion` for one agent's genuine tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    /// The agent this call targets.
    pub agent: QuestionAgent,
    /// The exact tool name (e.g. `AskUserQuestion`).
    pub tool_name: &'static str,
    /// The tool-input JSON, matching the captured schema shape.
    pub input: JsonValue,
    /// The per-question shaped view.
    pub questions: Vec<ShapedQuestion>,
    /// The answer transport used to deliver the `expectedAnswer`.
    pub transport: AnswerTransport,
}

/// Derive a stable question id: prefer the explicit `id`, else a slug of the
/// prompt.
pub(crate) fn question_id(question: &QuestionSpec) -> String {
    if let Some(id) = &question.id {
        return id.clone();
    }
    slug(&question.prompt)
}

/// A conservative snake_case slug of a prompt, capped for readability.
fn slug(text: &str) -> String {
    let mut out = String::new();
    let mut last_underscore = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_underscore = false;
        } else if !last_underscore && !out.is_empty() {
            out.push('_');
            last_underscore = true;
        }
        if out.len() >= 40 {
            break;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() {
        out.push_str("question");
    }
    out
}

/// Render a label with the per-agent `(Recommended)` convention.
pub(crate) fn label_with_recommendation(option: &QuestionOption) -> String {
    if option.recommended == Some(true) && !option.label.contains("(Recommended)") {
        format!("{} (Recommended)", option.label)
    } else {
        option.label.clone()
    }
}

/// Build the genuine tool call for a Supported `agentQuestion` cell on `agent`.
///
/// The caller is expected to have classified the cell as
/// [`QuestionValidity::Supported`](super::capabilities::QuestionValidity) first;
/// this function panics if the agent has no genuine `QuestionTool` mechanism.
pub fn build_tool_call(agent: QuestionAgent, event: &AgentQuestionData) -> ToolCall {
    let cap = super::capabilities::REGISTRY
        .iter()
        .find(|c| {
            c.agent == agent && matches!(c.mechanism, Some(QuestionMechanism::QuestionTool { .. }))
        })
        .expect("agent has a QuestionTool capability descriptor");
    let tool_name = match &cap.mechanism {
        Some(QuestionMechanism::QuestionTool { tool_name }) => *tool_name,
        other => panic!("build_tool_call requires a QuestionTool mechanism, got {other:?}"),
    };

    let keep_desc = cap.option_descriptions;
    // ZCode's AskUserQuestion is Claude Code's schema, per-option `preview`
    // included (agent-requests/zcode/0.18.0/tools.json).
    let keep_preview = matches!(agent, QuestionAgent::Claude | QuestionAgent::Zcode);
    let keep_id = matches!(agent, QuestionAgent::Codex);

    let questions: Vec<ShapedQuestion> = event
        .questions
        .iter()
        .map(|q| {
            let options = q
                .options
                .as_ref()
                .map(|opts| {
                    opts.iter()
                        .map(|o| ShapedOption {
                            id: if keep_id { o.id.clone() } else { None },
                            label: label_with_recommendation(o),
                            description: if keep_desc {
                                o.description.clone()
                            } else {
                                None
                            },
                            preview: if keep_preview {
                                o.preview.clone()
                            } else {
                                None
                            },
                        })
                        .collect()
                })
                .unwrap_or_default();
            ShapedQuestion {
                id: question_id(q),
                prompt: q.prompt.clone(),
                header: q.header.clone(),
                kind: q.kind,
                options,
            }
        })
        .collect();

    let input = build_tool_input(agent, tool_name, &questions);
    ToolCall {
        agent,
        tool_name,
        input,
        questions,
        transport: cap.transport.expect("supported tool has a transport"),
    }
}

/// Build the exact tool-input JSON for a genuine question tool, matching the
/// captured schema shape (Agent-Request-Fixtures M2).
fn build_tool_input(
    agent: QuestionAgent,
    _tool_name: &str,
    questions: &[ShapedQuestion],
) -> JsonValue {
    match agent {
        // Claude `AskUserQuestion` and Qwen `ask_user_question` share the SAME
        // shape: `{ questions: [{ question, header, multiSelect, options:[{label,
        // description[, preview]}] }] }`. Qwen (captured from qwen-code 0.14.5) has
        // no per-option `preview`, but `preview` is only emitted for Claude
        // (`keep_preview`), so the shaped options already omit it for Qwen.
        // ZCode's `AskUserQuestion` is Claude Code's schema, captured from 0.18.0
        // (agent-requests/zcode/0.18.0/tools.json).
        QuestionAgent::Claude | QuestionAgent::Qwen | QuestionAgent::Zcode => {
            let qs: Vec<JsonValue> = questions
                .iter()
                .map(|q| {
                    let options: Vec<JsonValue> = q
                        .options
                        .iter()
                        .map(|o| {
                            let mut m = Map::new();
                            m.insert("label".into(), json!(o.label));
                            if let Some(d) = &o.description {
                                m.insert("description".into(), json!(d));
                            }
                            if let Some(p) = &o.preview {
                                m.insert("preview".into(), json!(p));
                            }
                            JsonValue::Object(m)
                        })
                        .collect();
                    json!({
                        "question": q.prompt,
                        "header": q.header.clone().unwrap_or_default(),
                        "multiSelect": q.kind == QuestionKind::MultiChoice,
                        "options": options,
                    })
                })
                .collect();
            json!({ "questions": qs })
        }
        // Gemini `ask_user`. Field names + required fields are pinned to the
        // captured schema (agent-requests/gemini-cli/<version>/tools.json): each
        // question REQUIRES `question`, `header`, and `type` (enum
        // choice|text|yesno; NOT `kind`), and every option REQUIRES both `label`
        // and `description`. Emitting `kind` (the earlier bug) left the
        // required `type` field absent, so gemini-cli's AskUserTool never
        // rendered its interactive picker.
        QuestionAgent::Gemini => {
            let qs: Vec<JsonValue> = questions
                .iter()
                .map(|q| {
                    let question_type = match q.kind {
                        QuestionKind::FreeForm => "text",
                        QuestionKind::Confirmation => "yesno",
                        QuestionKind::SingleChoice | QuestionKind::MultiChoice => "choice",
                    };
                    let options: Vec<JsonValue> = q
                        .options
                        .iter()
                        .map(|o| {
                            let mut m = Map::new();
                            m.insert("label".into(), json!(o.label));
                            // `description` is required per option; default to
                            // an empty string when the abstract option omits it.
                            m.insert(
                                "description".into(),
                                json!(o.description.clone().unwrap_or_default()),
                            );
                            JsonValue::Object(m)
                        })
                        .collect();
                    let mut m = Map::new();
                    m.insert("question".into(), json!(q.prompt));
                    m.insert("type".into(), json!(question_type));
                    // `header` is required; default to an empty string.
                    m.insert("header".into(), json!(q.header.clone().unwrap_or_default()));
                    m.insert(
                        "multiSelect".into(),
                        json!(q.kind == QuestionKind::MultiChoice),
                    );
                    if !options.is_empty() {
                        m.insert("options".into(), JsonValue::Array(options));
                    }
                    JsonValue::Object(m)
                })
                .collect();
            json!({ "questions": qs })
        }
        // Codex `request_user_input`.
        QuestionAgent::Codex => {
            let qs: Vec<JsonValue> = questions
                .iter()
                .map(|q| {
                    let options: Vec<JsonValue> = q
                        .options
                        .iter()
                        .map(|o| {
                            json!({
                                "label": o.label,
                                "description": o.description.clone().unwrap_or_default(),
                            })
                        })
                        .collect();
                    json!({
                        "id": q.id,
                        "header": q.header.clone().unwrap_or_default(),
                        "question": q.prompt,
                        "options": options,
                    })
                })
                .collect();
            json!({ "questions": qs })
        }
        // Grok `ask_user_question` — verified first-hand against grok 0.2.82's
        // live `AskUserQuestionInput` JSON Schema (the tool grok declares over
        // its Responses backend). Each question REQUIRES `question` and
        // `options`, and every option is an OBJECT that REQUIRES both `label`
        // and `description` (optional `preview`); the multi-select flag is
        // `multi_select` (snake_case, nullable). Emitting `options` as bare
        // strings (or the `multiple` key) makes grok's adapter reject the tool
        // call with `invalid type: string …, expected struct QuestionOption`, so
        // the question never surfaces. This is the Claude-family shape with
        // grok's snake_case flag name.
        QuestionAgent::Grok => {
            let qs: Vec<JsonValue> = questions
                .iter()
                .map(|q| {
                    let options: Vec<JsonValue> = q
                        .options
                        .iter()
                        .map(|o| {
                            let mut m = Map::new();
                            m.insert("label".into(), json!(o.label));
                            // `description` is required per grok's schema;
                            // default to an empty string when the abstract
                            // option omits it.
                            m.insert(
                                "description".into(),
                                json!(o.description.clone().unwrap_or_default()),
                            );
                            if let Some(p) = &o.preview {
                                m.insert("preview".into(), json!(p));
                            }
                            JsonValue::Object(m)
                        })
                        .collect();
                    json!({
                        "question": q.prompt,
                        "header": q.header.clone().unwrap_or_default(),
                        "multi_select": q.kind == QuestionKind::MultiChoice,
                        "options": options,
                    })
                })
                .collect();
            json!({ "questions": qs })
        }
        // OpenCode `ask_user_question` — questions with string-label options.
        QuestionAgent::OpenCode => {
            let qs: Vec<JsonValue> = questions
                .iter()
                .map(|q| {
                    let options: Vec<JsonValue> =
                        q.options.iter().map(|o| json!(o.label)).collect();
                    json!({
                        "question": q.prompt,
                        "header": q.header.clone().unwrap_or_default(),
                        "multiple": q.kind == QuestionKind::MultiChoice,
                        "options": options,
                    })
                })
                .collect();
            json!({ "questions": qs })
        }
        // MiniMax Code `ask_user` (0.7.6 schema): one questionnaire whose
        // `steps` each carry `question`, optional `header`, `selectionMode`
        // and 2–4 `options` of `{label[, description]}`. `async: false` makes
        // the call wait and return the answer as its tool result.
        QuestionAgent::MinimaxCode => {
            let steps: Vec<JsonValue> = questions
                .iter()
                .map(|q| {
                    let options: Vec<JsonValue> = q
                        .options
                        .iter()
                        .map(|o| {
                            let mut m = Map::new();
                            m.insert("label".into(), json!(o.label));
                            if let Some(d) = &o.description {
                                m.insert("description".into(), json!(d));
                            }
                            JsonValue::Object(m)
                        })
                        .collect();
                    let mut step = Map::new();
                    if let Some(h) = &q.header {
                        step.insert("header".into(), json!(h));
                    }
                    step.insert("question".into(), json!(q.prompt));
                    step.insert(
                        "selectionMode".into(),
                        json!(if q.kind == QuestionKind::MultiChoice {
                            "multiple"
                        } else {
                            "single"
                        }),
                    );
                    step.insert("options".into(), JsonValue::Array(options));
                    JsonValue::Object(step)
                })
                .collect();
            json!({ "mode": "questionnaire", "async": false, "steps": steps })
        }
        // Goose (elicitation) + the no-genuine-tool agents (Copilot/Cursor/Amp)
        // have no QuestionTool mechanism to shape here (gated earlier by classify).
        _ => JsonValue::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ExpectedAnswer;

    fn single_choice_event() -> AgentQuestionData {
        AgentQuestionData {
            answered_by: crate::model::AnsweredBy::default(),
            timeout_ms: None,
            questions: vec![QuestionSpec {
                id: Some("auth_method".into()),
                prompt: "Which auth method?".into(),
                header: Some("Auth".into()),
                kind: QuestionKind::SingleChoice,
                placeholder: None,
                options: Some(vec![
                    QuestionOption {
                        id: Some("jwt".into()),
                        label: "JWT".into(),
                        description: Some("Stateless".into()),
                        preview: Some("Bearer".into()),
                        recommended: Some(true),
                    },
                    QuestionOption {
                        id: Some("session".into()),
                        label: "Session".into(),
                        description: None,
                        preview: None,
                        recommended: None,
                    },
                ]),
                expected_answer: ExpectedAnswer {
                    option_ids: Some(vec!["jwt".into()]),
                    ..Default::default()
                },
            }],
        }
    }

    #[test]
    fn claude_tool_call_is_full_fidelity() {
        let call = build_tool_call(QuestionAgent::Claude, &single_choice_event());
        assert_eq!(call.tool_name, "AskUserQuestion");
        let q = &call.input["questions"][0];
        assert_eq!(q["options"][0]["label"], "JWT (Recommended)");
        assert_eq!(q["options"][0]["description"], "Stateless");
        assert_eq!(q["options"][0]["preview"], "Bearer");
    }

    /// ZCode's AskUserQuestion takes Claude Code's input, preview included;
    /// without it the proxy scripted a null input and the question was lost.
    #[test]
    fn zcode_tool_call_is_claude_shaped() {
        let call = build_tool_call(QuestionAgent::Zcode, &single_choice_event());
        assert_eq!(call.tool_name, "AskUserQuestion");
        assert_eq!(
            call.input,
            build_tool_call(QuestionAgent::Claude, &single_choice_event()).input
        );
        let q = &call.input["questions"][0];
        assert_eq!(q["question"], "Which auth method?");
        assert_eq!(q["header"], "Auth");
        assert_eq!(q["multiSelect"], false);
        assert_eq!(q["options"][0]["label"], "JWT (Recommended)");
        assert_eq!(q["options"][0]["preview"], "Bearer");
    }

    #[test]
    fn codex_tool_call_keeps_id_drops_preview() {
        let call = build_tool_call(QuestionAgent::Codex, &single_choice_event());
        assert_eq!(call.tool_name, "request_user_input");
        assert_eq!(call.input["questions"][0]["id"], "auth_method");
        assert!(call.input["questions"][0]["options"][0].get("preview").is_none());
    }
}
