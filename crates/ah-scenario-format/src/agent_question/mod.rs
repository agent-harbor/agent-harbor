// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fixture-grounded, no-substitution capability model for the agent-agnostic
//! [`AgentQuestionData`] event (Agent-Question-Automation **M9**), plus the
//! genuine per-agent tool-call shaping and the TUI question model.
//!
//! - [`capabilities`] is the authored, version-aware capability registry (the
//!   SOURCE OF TRUTH) and the validity gate
//!   [`classify`]`(agentQuestion, agent, version, mode) -> QuestionValidity`.
//!   When a question cannot be genuinely realized on an agent/version the cell is
//!   `Invalid` (skipped as inapplicable) — never substituted onto a different
//!   mechanism (the ACP `request_permission` approval gate is a *separate*
//!   tool-approval capability, never a question) and never silently
//!   shape-collapsed (`multi_choice` → `single_choice`, etc.).
//! - [`translation`] shapes the genuine question-tool call for a *Supported*
//!   cell (Claude `AskUserQuestion`, Codex `request_user_input`, …), matching the
//!   captured schema shape (Agent-Request-Fixtures M2).
//! - [`tui`] operates on a captured vt100 screen model for TUI-driven agents.
//!
//! A test in `crates/llm-api-proxy/tests/capability_registry_fixtures.rs`
//! asserts the registry stays consistent with every captured
//! `agent-requests/{agent}/{version}/{tools,request}.json`, failing on drift so a
//! human updates the registry deliberately.
//!
//! Nothing here launches a real agent: these are pure functions over the parsed
//! event / captured screen model. The only mocked boundary in the tests that
//! drive them is the LLM/network layer.

mod answer;
pub mod capabilities;
pub mod config_facet;
pub mod config_facet_records;
mod launch;
pub mod modes;
pub mod screen_facts;
mod translation;
pub mod tui;
pub mod upkeep;

pub use answer::{StructuredAnswer, build_answer};
pub use capabilities::{
    AgentCapability, AgentMode, AnswerTransport, InvalidReason, ModeEntryMechanism, ModeResolution,
    QuestionAgent, QuestionMechanism, QuestionTransport, QuestionValidity, REGISTRY, VersionScope,
    capability_for, classify, classify_native, classify_question, genuine_question_tool_names,
    resolve_mode_entry, resolve_version_scoped, version_at_or_above,
};
pub use config_facet::{
    Basis, CONFIG_FACETS, CONFIG_KEYS, CheckExpectation, CommandFile, ConfigFacet, ConfigFacetDiff,
    ConfigFacetDiffKind, ConfigFacetEntry, ConfigFacets, ConfigKey, ConfigObservation,
    ConfigSupport, HookDialect, HookRegistration, NativeForm, Observed, ProxyConversation,
    ProxyReadForm, RuleFile, SubagentFile, TemplateDialect, ToolRestriction, ValueMapping, Via,
    config_facet, config_facet_check_plan, config_facet_diff, normalize_agent_version,
};
pub use launch::question_agent_from_software;
pub use modes::{
    AgentModeDescriptor, ApprovalBehavior, FeatureResolution, MODES, ModeFacets, mode_descriptor,
    mode_offers_tool, modes_for, question_available_in_mode, resolve_feature,
};
pub use screen_facts::{
    SCREEN_FACTS, ScreenFact, ScreenFactsEntry, recognize_screen_facts, screen_facts,
    screen_facts_diff, screen_footer,
};
pub use translation::{ShapedOption, ShapedQuestion, ToolCall, build_tool_call};
pub use upkeep::{
    GateDecision, Proposal, TrackingRecord, UpkeepTestReport, detect_new_versions, landing_gate,
    propose_model_update,
};
