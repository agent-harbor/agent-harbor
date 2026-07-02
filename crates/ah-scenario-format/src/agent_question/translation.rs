// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-agent translation of an [`AgentQuestionData`] event into a concrete
//! question mechanism, with recorded capability degradation.
//!
//! Grounded in the capability matrix in
//! specs/Public/Agent-Question-Automation.md §Per-Agent Mapping & Capability
//! Degradation and in the captured tool schemas tracked by Agent-Request-Fixtures
//! M2.

use serde_json::{Map, Value as JsonValue, json};

use crate::model::{AgentQuestionData, QuestionKind, QuestionOption, QuestionSpec};

/// A supported agent, keyed to how it asks the user a question.
///
/// This is the axis of the capability matrix: each variant maps to exactly one
/// [`QuestionMechanism`] family and a fixed set of supported features.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QuestionAgent {
    /// Claude Code — `AskUserQuestion` (full fidelity).
    Claude,
    /// Gemini CLI — `ask_user`.
    Gemini,
    /// OpenAI Codex — `request_user_input` (Plan mode).
    Codex,
    /// Cline — `ask_followup_question`.
    Cline,
    /// Goose — elicitation / tool-confirmation.
    Goose,
    /// Continue — policy gate (confirmation) / assistant chat text.
    Continue,
    /// OpenCode (Go) — policy gate (confirmation) / assistant chat text.
    OpenCode,
    /// Aider — `confirm_ask` / `prompt_ask`, answered via the TUI.
    Aider,
}

impl QuestionAgent {
    /// Every agent the translation layer knows about, in a stable order.
    pub const ALL: &'static [QuestionAgent] = &[
        QuestionAgent::Claude,
        QuestionAgent::Gemini,
        QuestionAgent::Codex,
        QuestionAgent::Cline,
        QuestionAgent::Goose,
        QuestionAgent::Continue,
        QuestionAgent::OpenCode,
        QuestionAgent::Aider,
    ];

    /// The human-facing agent label used in diagnostics and reports.
    pub fn label(self) -> &'static str {
        match self {
            QuestionAgent::Claude => "Claude Code",
            QuestionAgent::Gemini => "Gemini CLI",
            QuestionAgent::Codex => "OpenAI Codex",
            QuestionAgent::Cline => "Cline",
            QuestionAgent::Goose => "Goose",
            QuestionAgent::Continue => "Continue",
            QuestionAgent::OpenCode => "OpenCode",
            QuestionAgent::Aider => "Aider",
        }
    }

    /// The fixture-directory key under `agent-requests/`, when this agent has a
    /// tracked structured question tool (Agent-Request-Fixtures M2). Agents
    /// without a structured question tool (Continue/OpenCode/Aider, and Goose,
    /// whose elicitation is schema-driven rather than a named tool) return
    /// `None`.
    pub fn fixture_key(self) -> Option<&'static str> {
        match self {
            QuestionAgent::Claude => Some("claude-code"),
            QuestionAgent::Gemini => Some("gemini-cli"),
            QuestionAgent::Codex => Some("codex"),
            QuestionAgent::Cline => Some("cline"),
            QuestionAgent::Goose
            | QuestionAgent::Continue
            | QuestionAgent::OpenCode
            | QuestionAgent::Aider => None,
        }
    }

    /// The exact structured tool name this agent uses for questions, when it has
    /// one (matches `question_tools::TRACKED_QUESTION_TOOLS`).
    pub fn tool_name(self) -> Option<&'static str> {
        match self {
            QuestionAgent::Claude => Some("AskUserQuestion"),
            QuestionAgent::Gemini => Some("ask_user"),
            QuestionAgent::Codex => Some("request_user_input"),
            QuestionAgent::Cline => Some("ask_followup_question"),
            QuestionAgent::Goose
            | QuestionAgent::Continue
            | QuestionAgent::OpenCode
            | QuestionAgent::Aider => None,
        }
    }

    /// Whether this agent supports selecting more than one option per question
    /// (`multi_choice`). Only Claude and Gemini do.
    fn supports_multi_select(self) -> bool {
        matches!(self, QuestionAgent::Claude | QuestionAgent::Gemini)
    }

    /// Whether this agent renders a per-option `preview` artifact. Only Claude.
    fn supports_preview(self) -> bool {
        matches!(self, QuestionAgent::Claude)
    }

    /// Whether this agent carries per-option `description` text.
    /// Claude/Codex/Gemini do; Cline collapses options to bare strings and Goose
    /// drops descriptions in its JSON-schema `enum`.
    fn supports_option_descriptions(self) -> bool {
        matches!(
            self,
            QuestionAgent::Claude | QuestionAgent::Codex | QuestionAgent::Gemini
        )
    }

    /// Whether this agent can present a structured multi-question batch. The
    /// richest tools ask up to four at once; Codex caps at three; the rest ask a
    /// single question.
    fn max_structured_questions(self) -> Option<usize> {
        match self {
            QuestionAgent::Claude | QuestionAgent::Gemini => Some(4),
            QuestionAgent::Codex => Some(3),
            QuestionAgent::Cline => Some(1),
            // Goose elicitation batches fields in one schema; approvals are one at
            // a time. Continue/OpenCode/Aider have no structured batch.
            QuestionAgent::Goose
            | QuestionAgent::Continue
            | QuestionAgent::OpenCode
            | QuestionAgent::Aider => None,
        }
    }

    /// The answer-transport family used when this agent asks structurally.
    fn structured_transport(self) -> super::AnswerTransport {
        match self {
            // Tool-result payloads.
            QuestionAgent::Claude
            | QuestionAgent::Gemini
            | QuestionAgent::Codex
            | QuestionAgent::Cline => super::AnswerTransport::ToolResult,
            // Goose confirmation is an ACP/MCP permission outcome; elicitation is a
            // structured accept payload.
            QuestionAgent::Goose => super::AnswerTransport::Permission,
            // Policy-gate agents answer approvals structurally; free-form/choice
            // fall back to chat text (handled in the mechanism).
            QuestionAgent::Continue | QuestionAgent::OpenCode => super::AnswerTransport::Permission,
            QuestionAgent::Aider => super::AnswerTransport::Tui,
        }
    }
}

/// A capability the translation may or may not preserve for a given agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capability {
    /// Selecting more than one option (`multi_choice`).
    MultiSelect,
    /// Per-option `preview` artifact.
    Preview,
    /// Per-option `description` text.
    OptionDescription,
    /// Presenting more than one question at once.
    MultiQuestion,
    /// A structured question-with-options channel at all (vs. chat text / TUI).
    StructuredChannel,
}

/// One recorded degradation: a capability the source event used that the target
/// agent cannot preserve, so the translation dropped or reshaped it.
///
/// Tests assert on these so the "right thing per agent" is pinned, not guessed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DegradationNote {
    /// The capability that was lost.
    pub capability: Capability,
    /// A human-readable explanation for reports.
    pub detail: String,
}

impl DegradationNote {
    fn new(capability: Capability, detail: impl Into<String>) -> Self {
        Self {
            capability,
            detail: detail.into(),
        }
    }
}

/// The concrete mechanism an `agentQuestion` maps to for a given agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuestionMechanism {
    /// A structured tool call the scripted LLM response instructs the agent to
    /// emit (Claude/Gemini/Codex/Cline). `tool_name` is the exact tool; `input`
    /// is the fully-degraded tool input JSON.
    ToolCall {
        /// Exact tool name (e.g. `AskUserQuestion`).
        tool_name: &'static str,
        /// The tool-input JSON, already capability-degraded for this agent.
        input: JsonValue,
    },
    /// A Goose elicitation request (JSON-schema form) or a tool-confirmation
    /// approval, depending on the question kind.
    GooseElicitation {
        /// The elicitation `requestedSchema` (JSON Schema) or, for confirmation
        /// kinds, `null` (a bare tool-confirmation).
        requested_schema: JsonValue,
        /// Whether this is a confirmation mapped onto tool-confirmation.
        is_confirmation: bool,
    },
    /// An ACP `session/request_permission` request — confirmation only.
    AcpPermission {
        /// The allow/reject × once/always option set, as ACP `optionId`s.
        options: Vec<PermissionOption>,
    },
    /// No structured channel: the question is delivered as plain assistant chat
    /// text and answered via a chat-text reply (Continue/OpenCode choice or
    /// free-form).
    ChatText {
        /// The rendered prompt text the assistant would emit.
        prompt: String,
    },
    /// The question is only rendered in the agent's terminal UI and must be
    /// driven via simulated input (Aider, and any TUI-driven fallback).
    Tui {
        /// The rendered prompt text as it appears on screen.
        prompt: String,
    },
}

/// A single ACP permission option (allow/reject × once/always).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionOption {
    /// The ACP `optionId`.
    pub option_id: String,
    /// The user-facing option name.
    pub name: String,
    /// The ACP option kind (`allow_once`/`allow_always`/`reject_once`/`reject_always`).
    pub kind: String,
}

/// One question after translation to a single agent, carrying the degraded
/// option set and the recorded degradation notes for that question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslatedQuestion {
    /// The stable id (source `id`, else derived from the prompt).
    pub id: String,
    /// The question prompt, verbatim.
    pub prompt: String,
    /// The header/chip label, if the agent renders one.
    pub header: Option<String>,
    /// The effective kind after degradation (e.g. `multi_choice` →
    /// `single_choice` on agents without multi-select).
    pub effective_kind: QuestionKind,
    /// The option set as this agent would present it.
    pub options: Vec<TranslatedQuestionOption>,
}

/// A single option after translation, carrying only the fields the agent keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranslatedQuestionOption {
    /// The option id, if the agent keys on ids (Codex/ACP); else `None`.
    pub id: Option<String>,
    /// The rendered label (with the `(Recommended)` convention applied where the
    /// agent recommends via label).
    pub label: String,
    /// The description, kept only where the agent supports it.
    pub description: Option<String>,
    /// The preview artifact, kept only for Claude single-select.
    pub preview: Option<String>,
}

/// The full result of translating an `agentQuestion` for one agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Translation {
    /// The agent this translation targets.
    pub agent: QuestionAgent,
    /// The concrete mechanism the event maps to.
    pub mechanism: QuestionMechanism,
    /// The per-question degraded view (empty for pure confirmation mechanisms
    /// that carry no option metadata).
    pub questions: Vec<TranslatedQuestion>,
    /// The answer transport used to deliver the `expectedAnswer`.
    pub transport: super::AnswerTransport,
    /// Every capability that had to be degraded, in question order.
    pub degradations: Vec<DegradationNote>,
}

impl Translation {
    /// Whether any capability was degraded for this agent.
    pub fn is_degraded(&self) -> bool {
        !self.degradations.is_empty()
    }

    /// Whether this translation degraded the given capability.
    pub fn degraded(&self, capability: Capability) -> bool {
        self.degradations.iter().any(|d| d.capability == capability)
    }
}

/// Derive a stable question id: prefer the explicit `id`, else a slug of the
/// prompt (Claude keys by question text, Codex/ACP by id — the slug keeps a
/// stable handle in both worlds).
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

/// Render a label with the per-agent `(Recommended)` convention when the source
/// option is recommended (no agent has a dedicated field, per the taxonomy).
pub(crate) fn label_with_recommendation(option: &QuestionOption) -> String {
    if option.recommended == Some(true) && !option.label.contains("(Recommended)") {
        format!("{} (Recommended)", option.label)
    } else {
        option.label.clone()
    }
}

/// Translate an `agentQuestion` event for a single agent.
pub fn translate(agent: QuestionAgent, event: &AgentQuestionData) -> Translation {
    match agent {
        QuestionAgent::Claude
        | QuestionAgent::Gemini
        | QuestionAgent::Codex
        | QuestionAgent::Cline => translate_tool_call(agent, event),
        QuestionAgent::Goose => translate_goose(agent, event),
        QuestionAgent::Continue | QuestionAgent::OpenCode => translate_policy_gate(agent, event),
        QuestionAgent::Aider => translate_aider(agent, event),
    }
}

/// Translate for every known agent.
pub fn translate_all(event: &AgentQuestionData) -> Vec<Translation> {
    QuestionAgent::ALL.iter().map(|agent| translate(*agent, event)).collect()
}

/// Effective kind and degradation for a single question under an agent's
/// capabilities.
fn effective_kind(
    agent: QuestionAgent,
    question: &QuestionSpec,
    degradations: &mut Vec<DegradationNote>,
) -> QuestionKind {
    match question.kind {
        QuestionKind::MultiChoice if !agent.supports_multi_select() => {
            degradations.push(DegradationNote::new(
                Capability::MultiSelect,
                format!(
                    "{} has no multi-select; '{}' collapses to single_choice",
                    agent.label(),
                    question.prompt
                ),
            ));
            QuestionKind::SingleChoice
        }
        other => other,
    }
}

/// Build the degraded option view for one question under an agent.
fn translate_options(
    agent: QuestionAgent,
    question: &QuestionSpec,
    degradations: &mut Vec<DegradationNote>,
) -> Vec<TranslatedQuestionOption> {
    let Some(options) = &question.options else {
        return Vec::new();
    };
    let keep_desc = agent.supports_option_descriptions();
    let keep_preview = agent.supports_preview();
    let keep_id = matches!(agent, QuestionAgent::Codex);

    let mut translated = Vec::with_capacity(options.len());
    for option in options {
        if option.description.is_some() && !keep_desc {
            degradations.push(DegradationNote::new(
                Capability::OptionDescription,
                format!(
                    "{} drops option descriptions; '{}' becomes label-only",
                    agent.label(),
                    option.label
                ),
            ));
        }
        if option.preview.is_some() && !keep_preview {
            degradations.push(DegradationNote::new(
                Capability::Preview,
                format!(
                    "{} does not render option previews; dropped from '{}'",
                    agent.label(),
                    option.label
                ),
            ));
        }
        translated.push(TranslatedQuestionOption {
            id: if keep_id { option.id.clone() } else { None },
            label: label_with_recommendation(option),
            description: if keep_desc {
                option.description.clone()
            } else {
                None
            },
            preview: if keep_preview {
                option.preview.clone()
            } else {
                None
            },
        });
    }
    translated
}

/// Build the per-question degraded views shared by all structured mechanisms,
/// clamping the batch to the agent's structured-question cap.
fn translate_questions(
    agent: QuestionAgent,
    event: &AgentQuestionData,
    degradations: &mut Vec<DegradationNote>,
) -> Vec<TranslatedQuestion> {
    let cap = agent.max_structured_questions().unwrap_or(1);
    if event.questions.len() > cap {
        degradations.push(DegradationNote::new(
            Capability::MultiQuestion,
            format!(
                "{} presents at most {} question(s); {} were requested, extra are truncated",
                agent.label(),
                cap,
                event.questions.len()
            ),
        ));
    }
    event
        .questions
        .iter()
        .take(cap)
        .map(|question| {
            let kind = effective_kind(agent, question, degradations);
            let options = translate_options(agent, question, degradations);
            TranslatedQuestion {
                id: question_id(question),
                prompt: question.prompt.clone(),
                header: question.header.clone(),
                effective_kind: kind,
                options,
            }
        })
        .collect()
}

/// Translate the four structured-tool agents (Claude/Gemini/Codex/Cline).
fn translate_tool_call(agent: QuestionAgent, event: &AgentQuestionData) -> Translation {
    let mut degradations = Vec::new();
    let questions = translate_questions(agent, event, &mut degradations);
    let tool_name = agent.tool_name().expect("structured-tool agent has a tool name");
    let input = build_tool_input(agent, &questions);
    Translation {
        agent,
        mechanism: QuestionMechanism::ToolCall { tool_name, input },
        questions,
        transport: agent.structured_transport(),
        degradations,
    }
}

/// Build the exact tool-input JSON for a structured-tool agent, matching the
/// captured schema shape (Agent-Request-Fixtures M2).
fn build_tool_input(agent: QuestionAgent, questions: &[TranslatedQuestion]) -> JsonValue {
    match agent {
        // Claude `AskUserQuestion`: { questions: [{ question, header, multiSelect, options:[{label, description, preview?}] }] }
        QuestionAgent::Claude => {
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
                        "multiSelect": q.effective_kind == QuestionKind::MultiChoice,
                        "options": options,
                    })
                })
                .collect();
            json!({ "questions": qs })
        }
        // Gemini `ask_user`: choice/text/yesno with label/description/header/placeholder.
        QuestionAgent::Gemini => {
            let qs: Vec<JsonValue> = questions
                .iter()
                .map(|q| {
                    let kind = match q.effective_kind {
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
                            if let Some(d) = &o.description {
                                m.insert("description".into(), json!(d));
                            }
                            JsonValue::Object(m)
                        })
                        .collect();
                    let mut m = Map::new();
                    m.insert("question".into(), json!(q.prompt));
                    m.insert("kind".into(), json!(kind));
                    if let Some(h) = &q.header {
                        m.insert("header".into(), json!(h));
                    }
                    m.insert(
                        "multiSelect".into(),
                        json!(q.effective_kind == QuestionKind::MultiChoice),
                    );
                    if !options.is_empty() {
                        m.insert("options".into(), JsonValue::Array(options));
                    }
                    JsonValue::Object(m)
                })
                .collect();
            json!({ "questions": qs })
        }
        // Codex `request_user_input`: { questions: [{ id, header, question, options:[{label, description}] }] }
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
        // Cline `ask_followup_question`: single question with bare-string options.
        QuestionAgent::Cline => {
            let q = questions.first();
            let options: Vec<JsonValue> = q
                .map(|q| q.options.iter().map(|o| json!(o.label)).collect())
                .unwrap_or_default();
            json!({
                "question": q.map(|q| q.prompt.clone()).unwrap_or_default(),
                "options": options,
            })
        }
        _ => JsonValue::Null,
    }
}

/// Translate for Goose: elicitation (schema form) for free-form/choice,
/// tool-confirmation for confirmation kinds.
fn translate_goose(agent: QuestionAgent, event: &AgentQuestionData) -> Translation {
    let mut degradations = Vec::new();
    // Goose drops descriptions in its JSON-schema enum (handled via
    // supports_option_descriptions == false) and asks a single schema form.
    let questions = translate_questions(agent, event, &mut degradations);
    let first = event.questions.first();
    let is_confirmation = first.is_some_and(|q| q.kind == QuestionKind::Confirmation);

    let requested_schema = if is_confirmation {
        JsonValue::Null
    } else {
        goose_elicitation_schema(&questions)
    };

    Translation {
        agent,
        mechanism: QuestionMechanism::GooseElicitation {
            requested_schema,
            is_confirmation,
        },
        questions,
        transport: agent.structured_transport(),
        degradations,
    }
}

/// Build a Goose elicitation `requestedSchema` (a JSON Schema object) from the
/// degraded questions: each question becomes a property, choice kinds use an
/// `enum` of labels (descriptions are not representable and were already
/// recorded as dropped).
fn goose_elicitation_schema(questions: &[TranslatedQuestion]) -> JsonValue {
    let mut properties = Map::new();
    let mut required = Vec::new();
    for q in questions {
        required.push(json!(q.id));
        let prop = match q.effective_kind {
            QuestionKind::FreeForm => json!({ "type": "string", "title": q.prompt }),
            QuestionKind::Confirmation => json!({ "type": "boolean", "title": q.prompt }),
            QuestionKind::SingleChoice | QuestionKind::MultiChoice => {
                let values: Vec<JsonValue> = q.options.iter().map(|o| json!(o.label)).collect();
                json!({ "type": "string", "title": q.prompt, "enum": values })
            }
        };
        properties.insert(q.id.clone(), prop);
    }
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
    })
}

/// Translate for Continue / OpenCode(Go): confirmation maps onto the boolean
/// policy gate; choice/free-form have no structured channel and are answered via
/// assistant chat text.
fn translate_policy_gate(agent: QuestionAgent, event: &AgentQuestionData) -> Translation {
    let mut degradations = Vec::new();
    let first = event.questions.first();
    let is_confirmation = first.is_some_and(|q| q.kind == QuestionKind::Confirmation);

    if is_confirmation {
        // Boolean policy gate — a structured allow/reject with no option metadata.
        Translation {
            agent,
            mechanism: QuestionMechanism::AcpPermission {
                options: policy_gate_options(),
            },
            questions: Vec::new(),
            transport: super::AnswerTransport::Permission,
            degradations,
        }
    } else {
        // No structured channel: the whole thing collapses to chat text.
        degradations.push(DegradationNote::new(
            Capability::StructuredChannel,
            format!(
                "{} has no structured question channel; rendered as assistant chat text",
                agent.label()
            ),
        ));
        let prompt = render_chat_prompt(event);
        Translation {
            agent,
            mechanism: QuestionMechanism::ChatText { prompt },
            questions: Vec::new(),
            transport: super::AnswerTransport::ChatText,
            degradations,
        }
    }
}

/// Translate for Aider: confirmation + free-form only, answered through the TUI.
fn translate_aider(agent: QuestionAgent, event: &AgentQuestionData) -> Translation {
    let mut degradations = Vec::new();
    let first = event.questions.first();
    // Aider has no options list — choice kinds degrade to a free-form/TUI prompt
    // listing the options in the question text.
    if first.is_some_and(|q| q.kind.is_choice()) {
        degradations.push(DegradationNote::new(
            Capability::StructuredChannel,
            format!(
                "{} has no structured options; choice rendered as free-form TUI prompt",
                agent.label()
            ),
        ));
        if first.is_some_and(|q| q.kind == QuestionKind::MultiChoice) {
            degradations.push(DegradationNote::new(
                Capability::MultiSelect,
                format!(
                    "{} cannot multi-select; TUI free-form answer",
                    agent.label()
                ),
            ));
        }
    }
    let prompt = render_chat_prompt(event);
    Translation {
        agent,
        mechanism: QuestionMechanism::Tui { prompt },
        questions: Vec::new(),
        transport: super::AnswerTransport::Tui,
        degradations,
    }
}

/// The standard boolean policy-gate / ACP option set (allow/reject × once/always).
fn policy_gate_options() -> Vec<PermissionOption> {
    vec![
        PermissionOption {
            option_id: "allow_once".into(),
            name: "Allow once".into(),
            kind: "allow_once".into(),
        },
        PermissionOption {
            option_id: "allow_always".into(),
            name: "Allow always".into(),
            kind: "allow_always".into(),
        },
        PermissionOption {
            option_id: "reject_once".into(),
            name: "Reject once".into(),
            kind: "reject_once".into(),
        },
        PermissionOption {
            option_id: "reject_always".into(),
            name: "Reject always".into(),
            kind: "reject_always".into(),
        },
    ]
}

/// Render an `agentQuestion` as plain assistant chat text (Continue/OpenCode
/// free-form/choice, Aider). Choice options are listed so a chat-text or TUI
/// answer is unambiguous.
fn render_chat_prompt(event: &AgentQuestionData) -> String {
    let mut out = String::new();
    for (i, q) in event.questions.iter().enumerate() {
        if i > 0 {
            out.push_str("\n\n");
        }
        out.push_str(&q.prompt);
        if let Some(options) = &q.options {
            for (n, option) in options.iter().enumerate() {
                out.push_str(&format!(
                    "\n  {}. {}",
                    n + 1,
                    label_with_recommendation(option)
                ));
            }
        }
    }
    out
}
