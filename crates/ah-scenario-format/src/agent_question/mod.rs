// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Per-agent translation of the agent-agnostic [`AgentQuestionData`] event into
//! each supported agent's *concrete* question mechanism, with recorded
//! capability degradation, plus the TUI question model (recognizer + driver)
//! for agents that ask via their terminal UI.
//!
//! This is Agent-Question-Automation **M1**. The M0 event
//! ([`crate::AgentQuestionData`]) describes a question objectively; this module
//! is the pure, deterministic function that maps it to what each agent actually
//! does — the Claude `AskUserQuestion` tool call, the Codex `request_user_input`
//! tool call, the Gemini `ask_user` call, the Cline `ask_followup_question`
//! call, Goose elicitation/tool-confirmation, an ACP `request_permission`, or a
//! plain chat-text / TUI question for agents with no structured channel.
//!
//! See specs/Public/Agent-Question-Automation.md §Per-Agent Mapping &
//! Capability Degradation. The mechanism selection and the *degradation* it
//! records are grounded in the captured question-tool schemas tracked by
//! Agent-Request-Fixtures M2
//! (`crates/llm-api-proxy/src/scenario/question_tools.rs`).
//!
//! Nothing here launches a real agent: [`translate`] is a pure function over the
//! parsed event, and [`tui`] operates on a captured vt100 screen model. The only
//! mocked boundary in the tests that drive these is the LLM/network layer.

mod answer;
mod translation;
pub mod tui;

pub use answer::{AnswerTransport, StructuredAnswer, build_answer, transport_for};
pub use translation::{
    Capability, DegradationNote, PermissionOption, QuestionAgent, QuestionMechanism,
    TranslatedQuestion, TranslatedQuestionOption, Translation, translate, translate_all,
};
